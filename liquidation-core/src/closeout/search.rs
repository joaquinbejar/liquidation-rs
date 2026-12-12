use crate::scratch::LiquidationScratch;
use crate::traits::{
    BookLiquidityView, InstrumentMarginProfile, MarginModel, MonotonicityGuarantee,
    MonotonicityQuery, PredicateContext, SingleLegStepCertificate,
};
use crate::types::{
    AccountSnapshot, CloseoutOrdering, CloseoutOutcome, CloseoutTarget, LiquidationError,
};

use super::affine::{affine_band_cannot_cure, solve_affine_band_level};
use super::ranking::{estimate_linear_tiers_min_k, rank_closeout_candidates};
use super::{
    BandSearchOutcome, CloseoutConfig, LevelStepCert, advance_depth_cursor, depth_cursor_index,
    emit_close_order, eval_single_level_k_counted, eval_single_level_k_detail, fill_deltas,
    init_depth_cursors, is_target_met, level_within_limit, restore_stage3_on_abort,
    slippage_limit_ticks,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn run_stepped_sweep<M, B>(
    account_id: u64,
    ordering: CloseoutOrdering,
    target: CloseoutTarget,
    init_im: i128,
    init_mm: i128,
    base_snap: &AccountSnapshot,
    config: &CloseoutConfig,
    model: &M,
    book: &B,
    proj_cash: &mut i128,
    proj_collateral: &mut i128,
    proj_equity: &mut i128,
    next_intent_id: &mut u64,
    evals_used: &mut u32,
    scratch: &mut LiquidationScratch,
) -> Result<CloseoutOutcome, LiquidationError>
where
    M: MarginModel + ?Sized,
    B: BookLiquidityView + ?Sized,
{
    let stage3_intent_start = scratch.intents_buf.len();
    let saved_cash = *proj_cash;
    let saved_col = *proj_collateral;
    let saved_eq = *proj_equity;
    scratch.saved_qty_buf.clear();
    for pos in &scratch.positions_buf {
        scratch.saved_qty_buf.push(pos.quantity_lots);
    }

    rank_closeout_candidates(ordering, scratch);
    let mut open_positions = scratch.ranked_buf.len();
    if target == CloseoutTarget::Flat && open_positions == 0 {
        return Ok(CloseoutOutcome::TargetMet);
    }

    init_depth_cursors(scratch);
    let additive = target != CloseoutTarget::Flat && model.is_additive_per_position();
    let mut running_im = init_im;
    let mut running_mm = init_mm;

    for cand_idx in 0..scratch.ranked_buf.len() {
        let pos_idx = scratch.ranked_buf[cand_idx].pos_index;
        let orig = scratch.positions_buf[pos_idx];
        let is_sell = orig.quantity_lots > 0;
        let limit = slippage_limit_ticks(&orig, config)?;
        let levels = book.opposite_levels(orig.instrument_id, is_sell);
        let cap_levels = levels.len().min(config.max_levels);
        let Some(cursor_idx) =
            depth_cursor_index(&scratch.depth_cursors_buf, orig.instrument_id, is_sell)
        else {
            continue;
        };
        let mut rem_lots = orig.quantity_lots.unsigned_abs();

        let (base_other_im, base_other_mm) = if additive && target != CloseoutTarget::Flat {
            match target {
                CloseoutTarget::Maintenance => {
                    let pos_mm =
                        model.position_maintenance_margin(&scratch.positions_buf[pos_idx])?;
                    let other_mm = running_mm
                        .checked_sub(pos_mm)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    (0_i128, other_mm)
                }
                CloseoutTarget::Initial => {
                    let (pos_im, pos_mm) =
                        model.position_margin(&scratch.positions_buf[pos_idx])?;
                    let other_im = running_im
                        .checked_sub(pos_im)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    let other_mm = running_mm
                        .checked_sub(pos_mm)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    (other_im, other_mm)
                }
                CloseoutTarget::Flat => (0_i128, 0_i128),
            }
        } else {
            (0_i128, 0_i128)
        };

        let (mut pos_cert, cert_worst_px, cert_best_px) = if target == CloseoutTarget::Flat {
            (SingleLegStepCertificate::PredicateMonotone, limit, limit)
        } else {
            let start_cursor = scratch.depth_cursors_buf[cursor_idx];
            let mut first_active_px: Option<u128> = None;
            for (rel_idx, lvl) in levels
                .iter()
                .take(cap_levels)
                .skip(start_cursor.next_level_idx)
                .enumerate()
            {
                if !level_within_limit(is_sell, lvl.price_ticks, limit) {
                    break;
                }
                let avail = if rel_idx == 0 {
                    lvl.qty_lots.saturating_sub(start_cursor.used_lots_at_level)
                } else {
                    lvl.qty_lots
                };
                if avail > 0 {
                    first_active_px = Some(lvl.price_ticks);
                    break;
                }
            }
            let Some(best_px) = first_active_px else {
                continue;
            };
            let mut cur_snap = *base_snap;
            cur_snap.cash = *proj_cash;
            cur_snap.collateral = *proj_collateral;
            cur_snap.equity = *proj_equity;
            let pos_ctx = PredicateContext {
                snapshot: &cur_snap,
                positions: &scratch.positions_buf,
                target,
                taker_fee_num: config.taker_fee_num,
                taker_fee_den: config.taker_fee_den,
                query: MonotonicityQuery::SingleLegCloseAtIndex {
                    instrument_id: orig.instrument_id,
                    position_index: pos_idx,
                    price_ticks: limit,
                    level_lots: rem_lots,
                },
            };
            let mut cert =
                model.single_leg_step_certificate(&pos_ctx, pos_idx, limit, best_px, rem_lots);
            let mut worst_px = limit;
            let mut refined_best_px = best_px;
            if matches!(
                cert,
                SingleLegStepCertificate::MarginOnlyMonotone
                    | SingleLegStepCertificate::BoundedStep { .. }
                    | SingleLegStepCertificate::NotGuaranteed
            ) && cap_levels.saturating_sub(start_cursor.next_level_idx) <= 64
            {
                let mut vis_worst: Option<u128> = None;
                let mut vis_best: Option<u128> = None;
                let mut vis_lots = 0_u64;
                for (rel_idx, lvl) in levels
                    .iter()
                    .take(cap_levels)
                    .skip(start_cursor.next_level_idx)
                    .enumerate()
                {
                    if !level_within_limit(is_sell, lvl.price_ticks, limit) {
                        break;
                    }
                    let avail = if rel_idx == 0 {
                        lvl.qty_lots.saturating_sub(start_cursor.used_lots_at_level)
                    } else {
                        lvl.qty_lots
                    };
                    if avail == 0 {
                        continue;
                    }
                    vis_lots = vis_lots.saturating_add(avail);
                    vis_worst = Some(match vis_worst {
                        None => lvl.price_ticks,
                        Some(w) => {
                            if is_sell {
                                w.min(lvl.price_ticks)
                            } else {
                                w.max(lvl.price_ticks)
                            }
                        }
                    });
                    vis_best = Some(match vis_best {
                        None => lvl.price_ticks,
                        Some(b) => {
                            if is_sell {
                                b.max(lvl.price_ticks)
                            } else {
                                b.min(lvl.price_ticks)
                            }
                        }
                    });
                }
                if let (Some(vw), Some(vb)) = (vis_worst, vis_best) {
                    let eff_lots = rem_lots.min(vis_lots);
                    if vw != limit || vb != best_px || eff_lots < rem_lots {
                        worst_px = vw;
                        refined_best_px = vb;
                        let vis_ctx = PredicateContext {
                            query: MonotonicityQuery::SingleLegCloseAtIndex {
                                instrument_id: orig.instrument_id,
                                position_index: pos_idx,
                                price_ticks: vw,
                                level_lots: eff_lots,
                            },
                            ..pos_ctx
                        };
                        cert =
                            model.single_leg_step_certificate(&vis_ctx, pos_idx, vw, vb, eff_lots);
                    }
                }
            }
            (cert, worst_px, refined_best_px)
        };

        while rem_lots > 0 {
            let cursor = scratch.depth_cursors_buf[cursor_idx];
            if cursor.next_level_idx >= cap_levels {
                break;
            }
            let lvl = levels[cursor.next_level_idx];
            if !level_within_limit(is_sell, lvl.price_ticks, limit) {
                break;
            }
            if lvl.qty_lots <= cursor.used_lots_at_level {
                scratch.depth_cursors_buf[cursor_idx].next_level_idx += 1;
                scratch.depth_cursors_buf[cursor_idx].used_lots_at_level = 0;
                continue;
            }
            let avail_lots = lvl.qty_lots - cursor.used_lots_at_level;
            let close_cap = rem_lots.min(avail_lots);

            if target == CloseoutTarget::Flat {
                let cur = scratch.positions_buf[pos_idx];
                let was_open = cur.quantity_lots != 0;
                let (cd, cold, nq) = fill_deltas(&cur, close_cap, lvl.price_ticks, config)?;
                *proj_cash = proj_cash
                    .checked_add(cd)
                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                *proj_collateral = proj_collateral
                    .checked_add(cold)
                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                *proj_equity = proj_equity
                    .checked_add(cold)
                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                scratch.positions_buf[pos_idx].quantity_lots = nq;
                if was_open && nq == 0 {
                    open_positions -= 1;
                }
                rem_lots -= close_cap;
                advance_depth_cursor(
                    &mut scratch.depth_cursors_buf[cursor_idx],
                    lvl.qty_lots,
                    close_cap,
                );
                emit_close_order(
                    account_id,
                    orig.instrument_id,
                    is_sell,
                    close_cap,
                    lvl.price_ticks,
                    config.tif,
                    next_intent_id,
                    &mut scratch.intents_buf,
                );
                if open_positions == 0 {
                    return Ok(CloseoutOutcome::TargetMet);
                }
                continue;
            }

            // Check predicate monotonicity on the current projected snapshot before interpreting
            // a failed endpoint evaluation, reusing the position-wide certificate when valid.
            let in_cert_band = if is_sell {
                lvl.price_ticks >= cert_worst_px && lvl.price_ticks <= cert_best_px
            } else {
                lvl.price_ticks <= cert_worst_px && lvl.price_ticks >= cert_best_px
            };
            let level_cert = if pos_cert == SingleLegStepCertificate::Unknown {
                let mut cur_snap = *base_snap;
                cur_snap.cash = *proj_cash;
                cur_snap.collateral = *proj_collateral;
                cur_snap.equity = *proj_equity;
                let ctx = PredicateContext {
                    snapshot: &cur_snap,
                    positions: &scratch.positions_buf,
                    target,
                    taker_fee_num: config.taker_fee_num,
                    taker_fee_den: config.taker_fee_den,
                    query: MonotonicityQuery::SingleLegCloseAtIndex {
                        instrument_id: orig.instrument_id,
                        position_index: pos_idx,
                        price_ticks: lvl.price_ticks,
                        level_lots: close_cap,
                    },
                };
                let g = model.single_leg_monotone_for_position(
                    &ctx,
                    pos_idx,
                    lvl.price_ticks,
                    close_cap,
                );
                if g == MonotonicityGuarantee::PredicateMonotone {
                    LevelStepCert::PredicateMonotone
                } else if config.allow_non_monotone_fallback
                    && model.single_leg_margin_only_monotone(
                        &ctx,
                        pos_idx,
                        lvl.price_ticks,
                        close_cap,
                    )
                {
                    LevelStepCert::MarginOnlyMonotone
                } else {
                    LevelStepCert::NotGuaranteed
                }
            } else if in_cert_band && pos_cert == SingleLegStepCertificate::PredicateMonotone {
                LevelStepCert::PredicateMonotone
            } else if in_cert_band
                && config.allow_non_monotone_fallback
                && pos_cert == SingleLegStepCertificate::MarginOnlyMonotone
            {
                LevelStepCert::MarginOnlyMonotone
            } else if let (
                true,
                true,
                SingleLegStepCertificate::AffineBand {
                    margin_slope_num,
                    margin_slope_den,
                    margin_slack_quanta,
                    cash_slope_num,
                    cash_slope_den,
                    cash_slack_quanta,
                },
            ) = (in_cert_band, config.allow_non_monotone_fallback, pos_cert)
                && (cert_worst_px == cert_best_px
                    || affine_band_cannot_cure(
                        additive,
                        target,
                        base_snap.marks_known,
                        running_im,
                        running_mm,
                        *proj_collateral,
                        *proj_cash,
                        close_cap,
                        margin_slope_num,
                        margin_slope_den,
                        margin_slack_quanta,
                        cash_slope_num,
                        cash_slope_den,
                        cash_slack_quanta,
                    ))
            {
                LevelStepCert::AffineBand {
                    margin_slope_num,
                    margin_slope_den,
                    margin_slack_quanta,
                    cash_slope_num,
                    cash_slope_den,
                    cash_slack_quanta,
                }
            } else if let (
                true,
                true,
                SingleLegStepCertificate::BoundedStep {
                    max_net_margin_step,
                    max_cash_delta_per_lot,
                },
            ) = (in_cert_band, config.allow_non_monotone_fallback, pos_cert)
                && bounded_step_cannot_cure(
                    additive,
                    target,
                    base_snap.marks_known,
                    running_im,
                    running_mm,
                    *proj_collateral,
                    *proj_cash,
                    close_cap,
                    max_net_margin_step,
                    max_cash_delta_per_lot,
                )
            {
                LevelStepCert::BoundedStep {
                    max_net_margin_step,
                    max_cash_delta_per_lot,
                }
            } else {
                let mut cur_snap = *base_snap;
                cur_snap.cash = *proj_cash;
                cur_snap.collateral = *proj_collateral;
                cur_snap.equity = *proj_equity;
                let ctx = PredicateContext {
                    snapshot: &cur_snap,
                    positions: &scratch.positions_buf,
                    target,
                    taker_fee_num: config.taker_fee_num,
                    taker_fee_den: config.taker_fee_den,
                    query: MonotonicityQuery::SingleLegCloseAtIndex {
                        instrument_id: orig.instrument_id,
                        position_index: pos_idx,
                        price_ticks: lvl.price_ticks,
                        level_lots: close_cap,
                    },
                };
                match model.single_leg_step_certificate(
                    &ctx,
                    pos_idx,
                    lvl.price_ticks,
                    lvl.price_ticks,
                    close_cap,
                ) {
                    SingleLegStepCertificate::PredicateMonotone => LevelStepCert::PredicateMonotone,
                    SingleLegStepCertificate::MarginOnlyMonotone => {
                        LevelStepCert::MarginOnlyMonotone
                    }
                    SingleLegStepCertificate::BoundedStep {
                        max_net_margin_step,
                        max_cash_delta_per_lot,
                    } => LevelStepCert::BoundedStep {
                        max_net_margin_step,
                        max_cash_delta_per_lot,
                    },
                    SingleLegStepCertificate::AffineBand {
                        margin_slope_num,
                        margin_slope_den,
                        margin_slack_quanta,
                        cash_slope_num,
                        cash_slope_den,
                        cash_slack_quanta,
                    } => LevelStepCert::AffineBand {
                        margin_slope_num,
                        margin_slope_den,
                        margin_slack_quanta,
                        cash_slope_num,
                        cash_slope_den,
                        cash_slack_quanta,
                    },
                    SingleLegStepCertificate::NotGuaranteed => LevelStepCert::NotGuaranteed,
                    SingleLegStepCertificate::Unknown => {
                        pos_cert = SingleLegStepCertificate::Unknown;
                        let g = model.single_leg_monotone_for_position(
                            &ctx,
                            pos_idx,
                            lvl.price_ticks,
                            close_cap,
                        );
                        if g == MonotonicityGuarantee::PredicateMonotone {
                            LevelStepCert::PredicateMonotone
                        } else if config.allow_non_monotone_fallback
                            && model.single_leg_margin_only_monotone(
                                &ctx,
                                pos_idx,
                                lvl.price_ticks,
                                close_cap,
                            )
                        {
                            LevelStepCert::MarginOnlyMonotone
                        } else {
                            LevelStepCert::NotGuaranteed
                        }
                    }
                }
            };
            if !matches!(level_cert, LevelStepCert::PredicateMonotone)
                && !config.allow_non_monotone_fallback
            {
                restore_stage3_on_abort(
                    stage3_intent_start,
                    saved_cash,
                    saved_col,
                    saved_eq,
                    proj_cash,
                    proj_collateral,
                    proj_equity,
                    scratch,
                );
                return Ok(CloseoutOutcome::UnsupportedNonMonotone);
            }

            // Mandatory per-level endpoint check (not charged against `max_search_evals`).
            let eval_cap = eval_single_level_k_detail(
                pos_idx,
                close_cap,
                lvl.price_ticks,
                *proj_cash,
                *proj_collateral,
                base_snap.marks_known,
                target,
                additive,
                base_other_im,
                base_other_mm,
                config,
                model,
                scratch,
            )?;

            match level_cert {
                LevelStepCert::PredicateMonotone => {
                    if !eval_cap.cures {
                        // Monotonicity + !cures_at_cap proves no crossing inside 1..=close_cap.
                        *proj_cash = proj_cash
                            .checked_add(eval_cap.cash_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_collateral = proj_collateral
                            .checked_add(eval_cap.col_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_equity = proj_equity
                            .checked_add(eval_cap.col_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        scratch.positions_buf[pos_idx].quantity_lots = eval_cap.new_qty;
                        if additive {
                            match target {
                                CloseoutTarget::Maintenance => {
                                    running_mm = base_other_mm
                                        .checked_add(eval_cap.new_pos_mm)
                                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                                }
                                CloseoutTarget::Initial => {
                                    running_im = base_other_im
                                        .checked_add(eval_cap.new_pos_im)
                                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                                    running_mm = base_other_mm
                                        .checked_add(eval_cap.new_pos_mm)
                                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                                }
                                CloseoutTarget::Flat => {}
                            }
                        }
                        rem_lots -= close_cap;
                        advance_depth_cursor(
                            &mut scratch.depth_cursors_buf[cursor_idx],
                            lvl.qty_lots,
                            close_cap,
                        );
                        emit_close_order(
                            account_id,
                            orig.instrument_id,
                            is_sell,
                            close_cap,
                            lvl.price_ticks,
                            config.tif,
                            next_intent_id,
                            &mut scratch.intents_buf,
                        );
                        continue;
                    }

                    // Crossing lies in 1..=close_cap; use closed-form tight bracket for LinearTiers.
                    let chosen_k = if close_cap == 1 {
                        1_u64
                    } else {
                        let mut left = 1_u64;
                        let mut right = close_cap;
                        let mut best_verified_k = close_cap;
                        let mut exact_found: Option<u64> = None;

                        if additive
                            && let InstrumentMarginProfile::LinearTiers {
                                im_rate_num,
                                mm_rate_num,
                                rate_den,
                            } = model.profile(orig.instrument_id)
                        {
                            let (target_rate_num, cur_target_margin) = match target {
                                CloseoutTarget::Initial => (im_rate_num, running_im),
                                CloseoutTarget::Maintenance | CloseoutTarget::Flat => {
                                    (mm_rate_num, running_mm)
                                }
                            };
                            if let Some(k_est) = estimate_linear_tiers_min_k(
                                &scratch.positions_buf[pos_idx],
                                lvl.price_ticks,
                                *proj_cash,
                                *proj_collateral,
                                cur_target_margin,
                                target_rate_num,
                                rate_den,
                                config.taker_fee_num,
                                config.taker_fee_den,
                                close_cap,
                            ) {
                                match eval_single_level_k_counted(
                                    pos_idx,
                                    k_est,
                                    lvl.price_ticks,
                                    *proj_cash,
                                    *proj_collateral,
                                    base_snap.marks_known,
                                    target,
                                    additive,
                                    base_other_im,
                                    base_other_mm,
                                    config,
                                    model,
                                    scratch,
                                    evals_used,
                                )? {
                                    None => {
                                        exact_found = Some(best_verified_k);
                                    }
                                    Some(ev) if ev.cures => {
                                        right = k_est;
                                        best_verified_k = best_verified_k.min(k_est);
                                        if k_est == 1 {
                                            exact_found = Some(1);
                                        } else {
                                            match eval_single_level_k_counted(
                                                pos_idx,
                                                k_est - 1,
                                                lvl.price_ticks,
                                                *proj_cash,
                                                *proj_collateral,
                                                base_snap.marks_known,
                                                target,
                                                additive,
                                                base_other_im,
                                                base_other_mm,
                                                config,
                                                model,
                                                scratch,
                                                evals_used,
                                            )? {
                                                None => {
                                                    exact_found = Some(best_verified_k);
                                                }
                                                Some(ev_prev) if !ev_prev.cures => {
                                                    exact_found = Some(k_est);
                                                }
                                                Some(_) => {
                                                    right = k_est - 1;
                                                    best_verified_k =
                                                        best_verified_k.min(k_est - 1);
                                                    let lo_probe = k_est.saturating_sub(4).max(1);
                                                    if lo_probe < right {
                                                        match eval_single_level_k_counted(
                                                            pos_idx,
                                                            lo_probe,
                                                            lvl.price_ticks,
                                                            *proj_cash,
                                                            *proj_collateral,
                                                            base_snap.marks_known,
                                                            target,
                                                            additive,
                                                            base_other_im,
                                                            base_other_mm,
                                                            config,
                                                            model,
                                                            scratch,
                                                            evals_used,
                                                        )? {
                                                            None => {
                                                                exact_found = Some(best_verified_k);
                                                            }
                                                            Some(ev_lo) if ev_lo.cures => {
                                                                right = lo_probe;
                                                                best_verified_k =
                                                                    best_verified_k.min(lo_probe);
                                                                if right == 1 {
                                                                    exact_found = Some(1);
                                                                }
                                                            }
                                                            Some(_) => {
                                                                left = lo_probe + 1;
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    Some(_) => {
                                        left = k_est + 1;
                                        let hi_probe = (k_est + 4).min(close_cap);
                                        if hi_probe > left && hi_probe < close_cap {
                                            match eval_single_level_k_counted(
                                                pos_idx,
                                                hi_probe,
                                                lvl.price_ticks,
                                                *proj_cash,
                                                *proj_collateral,
                                                base_snap.marks_known,
                                                target,
                                                additive,
                                                base_other_im,
                                                base_other_mm,
                                                config,
                                                model,
                                                scratch,
                                                evals_used,
                                            )? {
                                                None => {
                                                    exact_found = Some(best_verified_k);
                                                }
                                                Some(ev_hi) if ev_hi.cures => {
                                                    right = hi_probe;
                                                    best_verified_k = best_verified_k.min(hi_probe);
                                                }
                                                Some(_) => {
                                                    left = hi_probe + 1;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if let Some(k) = exact_found {
                            k
                        } else {
                            while left < right {
                                let mid = left + (right - left) / 2;
                                let Some(ev) = eval_single_level_k_counted(
                                    pos_idx,
                                    mid,
                                    lvl.price_ticks,
                                    *proj_cash,
                                    *proj_collateral,
                                    base_snap.marks_known,
                                    target,
                                    additive,
                                    base_other_im,
                                    base_other_mm,
                                    config,
                                    model,
                                    scratch,
                                    evals_used,
                                )?
                                else {
                                    // Fall back to the smallest verified curing k (`best_verified_k`).
                                    left = best_verified_k;
                                    break;
                                };
                                if ev.cures {
                                    right = mid;
                                    best_verified_k = best_verified_k.min(mid);
                                } else {
                                    left = mid + 1;
                                }
                            }
                            left
                        }
                    };

                    if chosen_k == close_cap {
                        *proj_cash = proj_cash
                            .checked_add(eval_cap.cash_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_collateral = proj_collateral
                            .checked_add(eval_cap.col_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_equity = proj_equity
                            .checked_add(eval_cap.col_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        scratch.positions_buf[pos_idx].quantity_lots = eval_cap.new_qty;
                    } else {
                        let cur = scratch.positions_buf[pos_idx];
                        let (cd, cold, nq) = fill_deltas(&cur, chosen_k, lvl.price_ticks, config)?;
                        *proj_cash = proj_cash
                            .checked_add(cd)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_collateral = proj_collateral
                            .checked_add(cold)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_equity = proj_equity
                            .checked_add(cold)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        scratch.positions_buf[pos_idx].quantity_lots = nq;
                    }
                    emit_close_order(
                        account_id,
                        orig.instrument_id,
                        is_sell,
                        chosen_k,
                        lvl.price_ticks,
                        config.tif,
                        next_intent_id,
                        &mut scratch.intents_buf,
                    );
                    return Ok(CloseoutOutcome::TargetMet);
                }
                LevelStepCert::MarginOnlyMonotone
                | LevelStepCert::BoundedStep { .. }
                | LevelStepCert::AffineBand { .. }
                | LevelStepCert::NotGuaranteed => {
                    let chosen_opt = match level_cert {
                        LevelStepCert::MarginOnlyMonotone => {
                            if !eval_cap.margin_ok {
                                // Margin leg is non-decreasing and fails at close_cap -> no k in 1..=close_cap cures.
                                None
                            } else if *proj_cash < 0 && eval_cap.cash_delta <= 0 {
                                // MarginOnlyMonotone guarantees per-lot cash delta <= 0 and eval_cap confirms
                                // cash does not improve at this level, so negative cash cannot cure.
                                None
                            } else if close_cap == 1 {
                                if eval_cap.cures { Some(1) } else { None }
                            } else {
                                // Bisect in O(log k) for a = first k with margin_ok(k), then check cash_ok(a).
                                let mut left = 1_u64;
                                let mut right = close_cap;
                                let mut right_cures = eval_cap.cures;
                                let mut best_verified_k = if eval_cap.cures {
                                    Some(close_cap)
                                } else {
                                    None
                                };
                                let mut budget_hit = false;
                                // Deterministic analytic probe (LinearTiers estimate, or 1) before
                                // bisection so small-budget runs find exact early cures immediately.
                                let probe_k = if additive
                                    && target != CloseoutTarget::Flat
                                    && base_snap.marks_known
                                    && let InstrumentMarginProfile::LinearTiers {
                                        im_rate_num,
                                        mm_rate_num,
                                        rate_den,
                                    } = model.profile(orig.instrument_id)
                                {
                                    let (target_rate_num, cur_target_margin) = match target {
                                        CloseoutTarget::Initial => (im_rate_num, running_im),
                                        CloseoutTarget::Maintenance | CloseoutTarget::Flat => {
                                            (mm_rate_num, running_mm)
                                        }
                                    };
                                    estimate_linear_tiers_min_k(
                                        &scratch.positions_buf[pos_idx],
                                        lvl.price_ticks,
                                        *proj_cash,
                                        *proj_collateral,
                                        cur_target_margin,
                                        target_rate_num,
                                        rate_den,
                                        config.taker_fee_num,
                                        config.taker_fee_den,
                                        close_cap,
                                    )
                                    .unwrap_or(1)
                                } else {
                                    1
                                };
                                if probe_k < close_cap {
                                    match eval_single_level_k_counted(
                                        pos_idx,
                                        probe_k,
                                        lvl.price_ticks,
                                        *proj_cash,
                                        *proj_collateral,
                                        base_snap.marks_known,
                                        target,
                                        additive,
                                        base_other_im,
                                        base_other_mm,
                                        config,
                                        model,
                                        scratch,
                                        evals_used,
                                    )? {
                                        None => {
                                            budget_hit = true;
                                        }
                                        Some(ev_probe) => {
                                            if ev_probe.cures {
                                                best_verified_k = Some(
                                                    best_verified_k
                                                        .map_or(probe_k, |b| b.min(probe_k)),
                                                );
                                            }
                                            if ev_probe.margin_ok {
                                                right = probe_k;
                                                right_cures = ev_probe.cures;
                                                if probe_k > 1 {
                                                    match eval_single_level_k_counted(
                                                        pos_idx,
                                                        probe_k - 1,
                                                        lvl.price_ticks,
                                                        *proj_cash,
                                                        *proj_collateral,
                                                        base_snap.marks_known,
                                                        target,
                                                        additive,
                                                        base_other_im,
                                                        base_other_mm,
                                                        config,
                                                        model,
                                                        scratch,
                                                        evals_used,
                                                    )? {
                                                        None => {
                                                            budget_hit = true;
                                                        }
                                                        Some(ev_prev) => {
                                                            if ev_prev.cures {
                                                                best_verified_k =
                                                                    Some(best_verified_k.map_or(
                                                                        probe_k - 1,
                                                                        |b| b.min(probe_k - 1),
                                                                    ));
                                                            }
                                                            if ev_prev.margin_ok {
                                                                right = probe_k - 1;
                                                                right_cures = ev_prev.cures;
                                                            } else {
                                                                left = probe_k;
                                                            }
                                                        }
                                                    }
                                                }
                                            } else {
                                                left = probe_k + 1;
                                            }
                                        }
                                    }
                                } else {
                                    // `probe_k == close_cap` and `eval_cap.margin_ok` is already true:
                                    // probe `close_cap - 1` so an exact boundary stops in 1 eval.
                                    match eval_single_level_k_counted(
                                        pos_idx,
                                        close_cap - 1,
                                        lvl.price_ticks,
                                        *proj_cash,
                                        *proj_collateral,
                                        base_snap.marks_known,
                                        target,
                                        additive,
                                        base_other_im,
                                        base_other_mm,
                                        config,
                                        model,
                                        scratch,
                                        evals_used,
                                    )? {
                                        None => {
                                            budget_hit = true;
                                        }
                                        Some(ev_prev) => {
                                            if ev_prev.cures {
                                                best_verified_k = Some(
                                                    best_verified_k.map_or(close_cap - 1, |b| {
                                                        b.min(close_cap - 1)
                                                    }),
                                                );
                                            }
                                            if ev_prev.margin_ok {
                                                right = close_cap - 1;
                                                right_cures = ev_prev.cures;
                                            } else {
                                                left = close_cap;
                                            }
                                        }
                                    }
                                }
                                while !budget_hit && left < right {
                                    let mid = left + (right - left) / 2;
                                    let Some(ev) = eval_single_level_k_counted(
                                        pos_idx,
                                        mid,
                                        lvl.price_ticks,
                                        *proj_cash,
                                        *proj_collateral,
                                        base_snap.marks_known,
                                        target,
                                        additive,
                                        base_other_im,
                                        base_other_mm,
                                        config,
                                        model,
                                        scratch,
                                        evals_used,
                                    )?
                                    else {
                                        budget_hit = true;
                                        break;
                                    };
                                    if ev.cures {
                                        best_verified_k =
                                            Some(best_verified_k.map_or(mid, |b| b.min(mid)));
                                    }
                                    if ev.margin_ok {
                                        right = mid;
                                        right_cures = ev.cures;
                                    } else {
                                        left = mid + 1;
                                    }
                                }
                                if budget_hit {
                                    if best_verified_k.is_some() {
                                        best_verified_k
                                    } else if scratch.intents_buf.len() > stage3_intent_start {
                                        return Ok(CloseoutOutcome::PartialCloseout);
                                    } else {
                                        restore_stage3_on_abort(
                                            stage3_intent_start,
                                            saved_cash,
                                            saved_col,
                                            saved_eq,
                                            proj_cash,
                                            proj_collateral,
                                            proj_equity,
                                            scratch,
                                        );
                                        return Ok(CloseoutOutcome::BudgetExhausted);
                                    }
                                } else if right_cures {
                                    Some(right)
                                } else {
                                    None
                                }
                            }
                        }
                        LevelStepCert::AffineBand {
                            margin_slope_num,
                            margin_slope_den,
                            margin_slack_quanta,
                            cash_slope_num,
                            cash_slope_den,
                            cash_slack_quanta,
                        } if additive
                            && target != CloseoutTarget::Flat
                            && base_snap.marks_known =>
                        {
                            match solve_affine_band_level(
                                pos_idx,
                                lvl.price_ticks,
                                target,
                                running_im,
                                running_mm,
                                *proj_collateral,
                                *proj_cash,
                                close_cap,
                                margin_slope_num,
                                margin_slope_den,
                                margin_slack_quanta,
                                cash_slope_num,
                                cash_slope_den,
                                cash_slack_quanta,
                                &eval_cap,
                                base_snap.marks_known,
                                additive,
                                base_other_im,
                                base_other_mm,
                                config,
                                model,
                                scratch,
                                evals_used,
                            )? {
                                BandSearchOutcome::Found(opt) => opt,
                                BandSearchOutcome::BudgetHitNoCure => {
                                    if scratch.intents_buf.len() > stage3_intent_start {
                                        return Ok(CloseoutOutcome::PartialCloseout);
                                    }
                                    restore_stage3_on_abort(
                                        stage3_intent_start,
                                        saved_cash,
                                        saved_col,
                                        saved_eq,
                                        proj_cash,
                                        proj_collateral,
                                        proj_equity,
                                        scratch,
                                    );
                                    return Ok(CloseoutOutcome::BudgetExhausted);
                                }
                            }
                        }
                        LevelStepCert::BoundedStep {
                            max_net_margin_step,
                            max_cash_delta_per_lot,
                        } if !eval_cap.cures
                            && bounded_step_cannot_cure(
                                additive,
                                target,
                                base_snap.marks_known,
                                running_im,
                                running_mm,
                                *proj_collateral,
                                *proj_cash,
                                close_cap,
                                max_net_margin_step,
                                max_cash_delta_per_lot,
                            ) =>
                        {
                            None
                        }
                        _ => {
                            let mut found_interior: Option<u64> = None;
                            for k in 1..close_cap {
                                let Some(ev) = eval_single_level_k_counted(
                                    pos_idx,
                                    k,
                                    lvl.price_ticks,
                                    *proj_cash,
                                    *proj_collateral,
                                    base_snap.marks_known,
                                    target,
                                    additive,
                                    base_other_im,
                                    base_other_mm,
                                    config,
                                    model,
                                    scratch,
                                    evals_used,
                                )?
                                else {
                                    if eval_cap.cures {
                                        found_interior = Some(close_cap);
                                        break;
                                    }
                                    if scratch.intents_buf.len() > stage3_intent_start {
                                        return Ok(CloseoutOutcome::PartialCloseout);
                                    }
                                    restore_stage3_on_abort(
                                        stage3_intent_start,
                                        saved_cash,
                                        saved_col,
                                        saved_eq,
                                        proj_cash,
                                        proj_collateral,
                                        proj_equity,
                                        scratch,
                                    );
                                    return Ok(CloseoutOutcome::BudgetExhausted);
                                };
                                if ev.cures {
                                    found_interior = Some(k);
                                    break;
                                }
                            }

                            if found_interior.is_some() {
                                found_interior
                            } else if eval_cap.cures {
                                Some(close_cap)
                            } else {
                                None
                            }
                        }
                    };

                    if let Some(chosen_k) = chosen_opt {
                        if chosen_k == close_cap {
                            *proj_cash = proj_cash
                                .checked_add(eval_cap.cash_delta)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            *proj_collateral = proj_collateral
                                .checked_add(eval_cap.col_delta)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            *proj_equity = proj_equity
                                .checked_add(eval_cap.col_delta)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            scratch.positions_buf[pos_idx].quantity_lots = eval_cap.new_qty;
                        } else {
                            let cur = scratch.positions_buf[pos_idx];
                            let (cd, cold, nq) =
                                fill_deltas(&cur, chosen_k, lvl.price_ticks, config)?;
                            *proj_cash = proj_cash
                                .checked_add(cd)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            *proj_collateral = proj_collateral
                                .checked_add(cold)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            *proj_equity = proj_equity
                                .checked_add(cold)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            scratch.positions_buf[pos_idx].quantity_lots = nq;
                        }
                        emit_close_order(
                            account_id,
                            orig.instrument_id,
                            is_sell,
                            chosen_k,
                            lvl.price_ticks,
                            config.tif,
                            next_intent_id,
                            &mut scratch.intents_buf,
                        );
                        return Ok(CloseoutOutcome::TargetMet);
                    }

                    // Verified across 1..=close_cap that no lot count cures on this level.
                    *proj_cash = proj_cash
                        .checked_add(eval_cap.cash_delta)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    *proj_collateral = proj_collateral
                        .checked_add(eval_cap.col_delta)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    *proj_equity = proj_equity
                        .checked_add(eval_cap.col_delta)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    scratch.positions_buf[pos_idx].quantity_lots = eval_cap.new_qty;
                    if additive {
                        match target {
                            CloseoutTarget::Maintenance => {
                                running_mm = base_other_mm
                                    .checked_add(eval_cap.new_pos_mm)
                                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                            }
                            CloseoutTarget::Initial => {
                                running_im = base_other_im
                                    .checked_add(eval_cap.new_pos_im)
                                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                                running_mm = base_other_mm
                                    .checked_add(eval_cap.new_pos_mm)
                                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                            }
                            CloseoutTarget::Flat => {}
                        }
                    }
                    rem_lots -= close_cap;
                    advance_depth_cursor(
                        &mut scratch.depth_cursors_buf[cursor_idx],
                        lvl.qty_lots,
                        close_cap,
                    );
                    emit_close_order(
                        account_id,
                        orig.instrument_id,
                        is_sell,
                        close_cap,
                        lvl.price_ticks,
                        config.tif,
                        next_intent_id,
                        &mut scratch.intents_buf,
                    );
                }
            }
        }
    }

    let (final_im, final_mm) = if !base_snap.marks_known || target == CloseoutTarget::Flat {
        (0_i128, 0_i128)
    } else if additive {
        (running_im, running_mm)
    } else {
        model.margin_for(&scratch.positions_buf)?
    };
    if is_target_met(
        *proj_cash,
        *proj_collateral,
        final_im,
        final_mm,
        base_snap.marks_known,
        &scratch.positions_buf,
        target,
    ) {
        Ok(CloseoutOutcome::TargetMet)
    } else {
        Ok(CloseoutOutcome::PartialCloseout)
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn bounded_step_cannot_cure(
    additive: bool,
    target: CloseoutTarget,
    marks_known: bool,
    running_im: i128,
    running_mm: i128,
    proj_collateral: i128,
    proj_cash: i128,
    close_cap: u64,
    max_net_margin_step: i128,
    max_cash_delta_per_lot: i128,
) -> bool {
    if !additive || target == CloseoutTarget::Flat {
        return false;
    }
    if !marks_known {
        return true;
    }
    let cur_target_margin = match target {
        CloseoutTarget::Initial => running_im,
        CloseoutTarget::Maintenance => running_mm,
        CloseoutTarget::Flat => return false,
    };
    let margin_gap = cur_target_margin.saturating_sub(proj_collateral).max(0);
    if margin_gap > 0
        && (max_net_margin_step <= 0
            || i128::from(close_cap)
                .checked_mul(max_net_margin_step)
                .is_some_and(|max_gain| max_gain < margin_gap))
    {
        return true;
    }
    let cash_gap = proj_cash.saturating_neg().max(0);
    cash_gap > 0
        && (max_cash_delta_per_lot <= 0
            || i128::from(close_cap)
                .checked_mul(max_cash_delta_per_lot)
                .is_some_and(|max_gain| max_gain < cash_gap))
}
