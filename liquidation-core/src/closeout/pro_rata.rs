use crate::scratch::{CachedProRataLeg, CloseSide, LiquidationScratch, RankedCloseCandidate};
use crate::traits::{
    BookLiquidityView, MarginModel, MonotonicityGuarantee, MonotonicityQuery, PredicateContext,
    ProRataLegContext,
};
use crate::types::{AccountSnapshot, CloseoutOutcome, CloseoutTarget, LiquidationError};

use super::{
    CloseoutConfig, advance_depth_cursor, depth_cursor_index, emit_close_order, fill_deltas,
    init_depth_cursors, is_target_met, level_within_limit, reset_depth_cursors,
    slippage_limit_ticks, validate_slippage_inputs,
};

const PRO_RATA_SCALE_BPS: u64 = 10_000;
const DUMMY_PRO_RATA_LEG_CONTEXT: ProRataLegContext<'static> = ProRataLegContext {
    instrument_id: 0,
    side_sign: 0,
    available_levels: &[],
    lot_size: 1,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn run_pro_rata_portfolio<M, B>(
    account_id: u64,
    target: CloseoutTarget,
    non_monotone_grid_steps: u32,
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
    scratch.saved_qty_buf.clear();
    for pos in &scratch.positions_buf {
        scratch.saved_qty_buf.push(pos.quantity_lots);
    }

    // Validate all open positions before snapshotting book depth once per unique
    // `(instrument_id, side)` in reusable scratch Vecs (zero allocations when warm).
    init_depth_cursors(scratch);
    for pos in &scratch.positions_buf {
        if pos.quantity_lots != 0 {
            let _ = validate_slippage_inputs(pos, config)?;
        }
    }

    scratch.pro_rata_levels_buf.clear();
    if config.max_levels > 0 {
        for cursor in &mut scratch.depth_cursors_buf {
            let is_sell = matches!(cursor.side, CloseSide::Sell);
            let levels = book.opposite_levels(cursor.instrument_id, is_sell);
            let level_start = scratch.pro_rata_levels_buf.len();
            scratch
                .pro_rata_levels_buf
                .extend(levels.iter().take(config.max_levels).copied());
            let level_len = scratch.pro_rata_levels_buf.len() - level_start;
            let copied = &scratch.pro_rata_levels_buf[level_start..level_start + level_len];
            cursor.level_start = level_start;
            cursor.level_len = level_len;
            cursor.is_price_ordered = copied.windows(2).all(|w| {
                if is_sell {
                    w[0].price_ticks >= w[1].price_ticks
                } else {
                    w[0].price_ticks <= w[1].price_ticks
                }
            });
        }
    }

    scratch.pro_rata_legs_buf.clear();
    for (idx, pos) in scratch.positions_buf.iter().enumerate() {
        if pos.quantity_lots == 0 {
            continue;
        }
        let is_sell = pos.quantity_lots > 0;
        let limit_ticks = slippage_limit_ticks(pos, config)?;
        let Some(cursor_idx) =
            depth_cursor_index(&scratch.depth_cursors_buf, pos.instrument_id, is_sell)
        else {
            continue;
        };
        let cursor = &mut scratch.depth_cursors_buf[cursor_idx];
        let level_start = cursor.level_start;
        let cache_len = cursor.limit_cache_len as usize;
        let level_len = if let Some((_, cached_len)) = cursor.limit_cache[..cache_len]
            .iter()
            .find(|&&(cached_limit, _)| cached_limit == limit_ticks)
        {
            *cached_len
        } else {
            let shared_slice =
                &scratch.pro_rata_levels_buf[level_start..level_start + cursor.level_len];
            let computed_len = if cursor.is_price_ordered {
                shared_slice.partition_point(|lvl| {
                    level_within_limit(is_sell, lvl.price_ticks, limit_ticks)
                })
            } else {
                shared_slice
                    .iter()
                    .take_while(|lvl| level_within_limit(is_sell, lvl.price_ticks, limit_ticks))
                    .count()
            };
            if cache_len < cursor.limit_cache.len() {
                cursor.limit_cache[cache_len] = (limit_ticks, computed_len);
                cursor.limit_cache_len += 1;
            } else {
                let slot = (cursor.limit_cache_next as usize) & 3;
                cursor.limit_cache[slot] = (limit_ticks, computed_len);
                cursor.limit_cache_next = (cursor.limit_cache_next + 1) & 3;
            }
            computed_len
        };
        scratch.pro_rata_legs_buf.push(CachedProRataLeg {
            pos_index: idx,
            cursor_idx,
            is_sell,
            abs_qty: pos.quantity_lots.unsigned_abs(),
            level_start,
            level_len,
        });
    }

    let (chosen_num, chosen_den) = if target == CloseoutTarget::Flat {
        (PRO_RATA_SCALE_BPS, PRO_RATA_SCALE_BPS)
    } else {
        let leg_count = scratch.pro_rata_legs_buf.len();
        scratch
            .pro_rata_contexts_buf
            .resize(leg_count, DUMMY_PRO_RATA_LEG_CONTEXT);
        let contexts_buf = core::mem::take(&mut scratch.pro_rata_contexts_buf);
        let mut leg_iter_idx = 0_usize;
        let mut contexts: Vec<ProRataLegContext<'_>> = contexts_buf
            .into_iter()
            .map(|_| {
                let leg = scratch.pro_rata_legs_buf[leg_iter_idx];
                let pos = &scratch.positions_buf[leg.pos_index];
                leg_iter_idx += 1;
                ProRataLegContext {
                    instrument_id: pos.instrument_id,
                    side_sign: if leg.is_sell { -1 } else { 1 },
                    available_levels: &scratch.pro_rata_levels_buf
                        [leg.level_start..leg.level_start + leg.level_len],
                    lot_size: pos.lot_size,
                }
            })
            .collect();
        let guarantee = {
            let ctx = PredicateContext {
                snapshot: base_snap,
                positions: &scratch.positions_buf,
                target,
                taker_fee_num: config.taker_fee_num,
                taker_fee_den: config.taker_fee_den,
                query: MonotonicityQuery::ProRataPortfolio { legs: &contexts },
            };
            model.monotone_domain(&ctx)
        };
        contexts.clear();
        scratch.pro_rata_contexts_buf = contexts
            .into_iter()
            .map(|_| DUMMY_PRO_RATA_LEG_CONTEXT)
            .collect();

        match guarantee {
            MonotonicityGuarantee::PredicateMonotone => {
                // Mandatory endpoint check at alpha = 1.0 (not charged against `max_search_evals`).
                let full_cures = eval_pro_rata_alpha(
                    PRO_RATA_SCALE_BPS,
                    PRO_RATA_SCALE_BPS,
                    *proj_cash,
                    *proj_collateral,
                    base_snap.marks_known,
                    target,
                    config,
                    model,
                    scratch,
                )?;
                if !full_cures {
                    (PRO_RATA_SCALE_BPS, PRO_RATA_SCALE_BPS)
                } else {
                    let mut left = 1_u64;
                    let mut right = PRO_RATA_SCALE_BPS;
                    while left < right {
                        let mid = left + (right - left) / 2;
                        if *evals_used >= config.max_search_evals {
                            // Fall back to the smallest verified curing alpha (`right`).
                            left = right;
                            break;
                        }
                        *evals_used += 1;
                        let cures = eval_pro_rata_alpha(
                            mid,
                            PRO_RATA_SCALE_BPS,
                            *proj_cash,
                            *proj_collateral,
                            base_snap.marks_known,
                            target,
                            config,
                            model,
                            scratch,
                        )?;
                        if cures {
                            right = mid;
                        } else {
                            left = mid + 1;
                        }
                    }
                    (left, PRO_RATA_SCALE_BPS)
                }
            }
            MonotonicityGuarantee::NotGuaranteed => {
                if !config.allow_non_monotone_fallback {
                    return Ok(CloseoutOutcome::UnsupportedNonMonotone);
                }
                let steps = u64::from(non_monotone_grid_steps.max(1));
                let mut found_step: Option<u64> = None;
                for step in 1..=steps {
                    if *evals_used >= config.max_search_evals {
                        return Ok(CloseoutOutcome::BudgetExhausted);
                    }
                    *evals_used += 1;
                    let cures = eval_pro_rata_alpha(
                        step,
                        steps,
                        *proj_cash,
                        *proj_collateral,
                        base_snap.marks_known,
                        target,
                        config,
                        model,
                        scratch,
                    )?;
                    if cures {
                        found_step = Some(step);
                        break;
                    }
                }
                (found_step.unwrap_or(steps), steps)
            }
        }
    };

    apply_pro_rata_alpha(
        account_id,
        chosen_num,
        chosen_den,
        target,
        base_snap.marks_known,
        config,
        model,
        proj_cash,
        proj_collateral,
        proj_equity,
        next_intent_id,
        scratch,
    )
}

#[allow(clippy::too_many_arguments)]
fn eval_pro_rata_alpha<M>(
    alpha_num: u64,
    alpha_den: u64,
    base_cash: i128,
    base_collateral: i128,
    marks_known: bool,
    target: CloseoutTarget,
    config: &CloseoutConfig,
    model: &M,
    scratch: &mut LiquidationScratch,
) -> Result<bool, LiquidationError>
where
    M: MarginModel + ?Sized,
{
    reset_depth_cursors(scratch);
    let mut cand_cash = base_cash;
    let mut cand_col = base_collateral;

    for leg_idx in 0..scratch.pro_rata_legs_buf.len() {
        let leg = scratch.pro_rata_legs_buf[leg_idx];
        let pos = scratch.positions_buf[leg.pos_index];
        let target_close =
            ((u128::from(leg.abs_qty) * u128::from(alpha_num)) / u128::from(alpha_den)) as u64;
        if target_close == 0 {
            continue;
        }
        let cursor_idx = leg.cursor_idx;
        let mut rem = target_close;
        let mut closed_total = 0_u64;

        while rem > 0 {
            let cursor = scratch.depth_cursors_buf[cursor_idx];
            if cursor.next_level_idx >= leg.level_len {
                break;
            }
            let lvl = scratch.pro_rata_levels_buf[leg.level_start + cursor.next_level_idx];
            if lvl.qty_lots <= cursor.used_lots_at_level {
                scratch.depth_cursors_buf[cursor_idx].next_level_idx += 1;
                scratch.depth_cursors_buf[cursor_idx].used_lots_at_level = 0;
                continue;
            }
            let avail_lots = lvl.qty_lots - cursor.used_lots_at_level;
            let take = rem.min(avail_lots);
            let (cd, cold, _) = fill_deltas(&pos, take, lvl.price_ticks, config)?;
            cand_cash = cand_cash
                .checked_add(cd)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            cand_col = cand_col
                .checked_add(cold)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            rem -= take;
            closed_total += take;
            advance_depth_cursor(
                &mut scratch.depth_cursors_buf[cursor_idx],
                lvl.qty_lots,
                take,
            );
        }
        let closed_i =
            i64::try_from(closed_total).map_err(|_| LiquidationError::ArithmeticOverflow)?;
        scratch.positions_buf[leg.pos_index].quantity_lots = if leg.is_sell {
            pos.quantity_lots - closed_i
        } else {
            pos.quantity_lots + closed_i
        };
    }

    let margin_res = model.margin_for(&scratch.positions_buf);
    let target_ok = match margin_res {
        Ok((im, mm)) => Ok(is_target_met(
            cand_cash,
            cand_col,
            im,
            mm,
            marks_known,
            &scratch.positions_buf,
            target,
        )),
        Err(err) => Err(err),
    };

    for (pos_ref, &saved_q) in scratch
        .positions_buf
        .iter_mut()
        .zip(scratch.saved_qty_buf.iter())
    {
        pos_ref.quantity_lots = saved_q;
    }

    target_ok
}

#[allow(clippy::too_many_arguments)]
fn apply_pro_rata_alpha<M>(
    account_id: u64,
    alpha_num: u64,
    alpha_den: u64,
    target: CloseoutTarget,
    marks_known: bool,
    config: &CloseoutConfig,
    model: &M,
    proj_cash: &mut i128,
    proj_collateral: &mut i128,
    proj_equity: &mut i128,
    next_intent_id: &mut u64,
    scratch: &mut LiquidationScratch,
) -> Result<CloseoutOutcome, LiquidationError>
where
    M: MarginModel + ?Sized,
{
    // Sort open positions deterministically by (instrument_id, pos_index) ascending for emitted intents.
    reset_depth_cursors(scratch);
    scratch.ranked_buf.clear();
    for (leg_idx, leg) in scratch.pro_rata_legs_buf.iter().enumerate() {
        let pos = scratch.positions_buf[leg.pos_index];
        scratch.ranked_buf.push(RankedCloseCandidate {
            pos_index: leg.pos_index,
            instrument_id: pos.instrument_id,
            sort_key: leg_idx as i128,
        });
    }
    scratch
        .ranked_buf
        .sort_unstable_by_key(|c| (c.instrument_id, c.pos_index));

    for cand_idx in 0..scratch.ranked_buf.len() {
        let cand = scratch.ranked_buf[cand_idx];
        let pos_idx = cand.pos_index;
        let pos = scratch.positions_buf[pos_idx];
        let abs_qty = pos.quantity_lots.unsigned_abs();
        let target_close =
            ((u128::from(abs_qty) * u128::from(alpha_num)) / u128::from(alpha_den)) as u64;
        if target_close == 0 {
            continue;
        }
        let leg = scratch.pro_rata_legs_buf[cand.sort_key as usize];
        let cursor_idx = leg.cursor_idx;
        let mut rem = target_close;

        while rem > 0 {
            let cursor = scratch.depth_cursors_buf[cursor_idx];
            if cursor.next_level_idx >= leg.level_len {
                break;
            }
            let lvl = scratch.pro_rata_levels_buf[leg.level_start + cursor.next_level_idx];
            if lvl.qty_lots <= cursor.used_lots_at_level {
                scratch.depth_cursors_buf[cursor_idx].next_level_idx += 1;
                scratch.depth_cursors_buf[cursor_idx].used_lots_at_level = 0;
                continue;
            }
            let avail_lots = lvl.qty_lots - cursor.used_lots_at_level;
            let take = rem.min(avail_lots);
            let cur = scratch.positions_buf[pos_idx];
            let (cd, cold, new_qty) = fill_deltas(&cur, take, lvl.price_ticks, config)?;
            *proj_cash = proj_cash
                .checked_add(cd)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            *proj_collateral = proj_collateral
                .checked_add(cold)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            *proj_equity = proj_equity
                .checked_add(cold)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            scratch.positions_buf[pos_idx].quantity_lots = new_qty;
            rem -= take;
            advance_depth_cursor(
                &mut scratch.depth_cursors_buf[cursor_idx],
                lvl.qty_lots,
                take,
            );
            emit_close_order(
                account_id,
                pos.instrument_id,
                leg.is_sell,
                take,
                lvl.price_ticks,
                config.tif,
                next_intent_id,
                &mut scratch.intents_buf,
            );
        }
    }

    let (final_im, final_mm) = if !marks_known || target == CloseoutTarget::Flat {
        (0_i128, 0_i128)
    } else {
        model.margin_for(&scratch.positions_buf)?
    };
    if is_target_met(
        *proj_cash,
        *proj_collateral,
        final_im,
        final_mm,
        marks_known,
        &scratch.positions_buf,
        target,
    ) {
        Ok(CloseoutOutcome::TargetMet)
    } else {
        Ok(CloseoutOutcome::PartialCloseout)
    }
}
