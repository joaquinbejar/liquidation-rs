use crate::error::AnalyticsError;

use super::types::{
    BookDepthModel, CascadeConfig, CascadeReport, CascadeRoundSummary, DepthCursor, DownWatchEntry,
    SimulatedAccount, TriggerClass, TriggerEntry, UpWatchEntry, classify_trigger,
};
use super::watch::{
    WatchBounds, WatchQueues, check_always_watch, is_account_breached, scaled_health_components,
    schedule_watch_account,
};

#[inline]
pub(super) fn replenish_level(level: &mut DepthCursor, rho: f64, current_round: u32) {
    if rho <= 0.0 || level.last_round >= current_round {
        return;
    }
    let delta = current_round - level.last_round;
    if level.remaining_qty < level.initial_qty {
        if rho == 1.0 {
            if delta == 1 {
                let c = level.initial_qty - level.remaining_qty;
                if c > 0.0 {
                    level.remaining_qty += c;
                }
            } else {
                level.remaining_qty = level.initial_qty;
            }
        } else if delta <= 32 {
            let init = level.initial_qty;
            let mut rem = level.remaining_qty;
            for _ in 0..delta {
                let c = init - rem;
                if c <= 0.0 {
                    break;
                }
                rem += rho * c;
            }
            level.remaining_qty = rem;
        } else {
            let decay = libm::pow(1.0 - rho, delta as f64);
            level.remaining_qty = (level.initial_qty
                - (level.initial_qty - level.remaining_qty) * decay)
                .clamp(0.0, level.initial_qty);
        }
    }
    level.last_round = current_round;
}

#[derive(Clone, Copy)]
pub(super) struct ConsumeDepthContext {
    pub(super) rho: f64,
    pub(super) current_round: u32,
    pub(super) mark_price: f64,
    pub(super) fallback_price: Option<f64>,
    pub(super) max_unfilled_slippage_pct: f64,
    pub(super) is_sell: bool,
}

pub(super) fn consume_depth(
    levels: &mut [DepthCursor],
    cursor: &mut usize,
    qty_to_fill: f64,
    ctx: ConsumeDepthContext,
) -> (f64, f64) {
    let mut rem = qty_to_fill;
    let mut notional = 0.0_f64;

    while *cursor < levels.len() && rem > 0.0 {
        let level = &mut levels[*cursor];
        if ctx.rho > 0.0 && level.last_round < ctx.current_round {
            replenish_level(level, ctx.rho, ctx.current_round);
        }
        // Consume book depth sequentially in caller-provided best-to-worst order,
        // skipping previously depleted levels via the per-side cursor.
        if level.remaining_qty <= 0.0 {
            *cursor += 1;
            continue;
        }
        let fill = if rem < level.remaining_qty {
            rem
        } else {
            level.remaining_qty
        };
        level.remaining_qty -= fill;
        rem -= fill;
        notional += fill * level.price;
        if level.remaining_qty <= 0.0 {
            *cursor += 1;
        }
    }

    if rem > 0.0 {
        let base_ref = ctx.fallback_price.unwrap_or(ctx.mark_price);
        let fallback_px = if ctx.is_sell {
            base_ref * (1.0 - ctx.max_unfilled_slippage_pct)
        } else {
            base_ref * (1.0 + ctx.max_unfilled_slippage_pct)
        };
        let safe_px = if fallback_px > 0.0 {
            fallback_px
        } else {
            1.0e-12
        };
        notional += rem * safe_px;
    }

    let vwap = notional / qty_to_fill;
    (notional, vwap)
}

/// Runs a deterministic multi-round reflexive liquidation cascade simulation.
///
/// Uses [`liquidation_core::health::assess_health`] in fixed account index order to detect newly breached
/// accounts at each round's mark price, executes forced closeouts sequentially
/// against the opposite side of `book`, updates the mark price endogenously using
/// permanent market impact `gamma`, and draws deficits from the insurance fund
/// before tracking any residual ADL shortfall.
///
/// # Errors
/// Returns [`AnalyticsError`] when inputs are invalid or intermediate quantities
/// become non-finite.
pub fn simulate_cascade(
    accounts: &[SimulatedAccount],
    book: &BookDepthModel,
    config: &CascadeConfig,
) -> Result<CascadeReport, AnalyticsError> {
    config.validate()?;
    book.validate()?;

    let mut max_abs_qty = 0.0_f64;
    let mut max_margin_rate = 0.0_f64;
    let mut max_entry_price = 0.0_f64;
    let mut max_abs_cash = 0.0_f64;

    for acct in accounts {
        if !acct.initial_cash.is_finite()
            || !acct.position_qty.is_finite()
            || !acct.entry_price.is_finite()
            || acct.entry_price <= 0.0
            || !acct.initial_margin_rate.is_finite()
            || acct.initial_margin_rate < 0.0
            || !acct.maintenance_margin_rate.is_finite()
            || acct.maintenance_margin_rate < 0.0
        {
            return Err(AnalyticsError::InvalidCascadeConfig(
                "account contains non-finite or invalid position/margin parameters",
            ));
        }
        if acct.position_qty != 0.0 {
            let abs_qty = if acct.position_qty >= 0.0 {
                acct.position_qty
            } else {
                -acct.position_qty
            };
            if abs_qty > max_abs_qty {
                max_abs_qty = abs_qty;
            }
            if acct.initial_margin_rate > max_margin_rate {
                max_margin_rate = acct.initial_margin_rate;
            }
            if acct.maintenance_margin_rate > max_margin_rate {
                max_margin_rate = acct.maintenance_margin_rate;
            }
            if acct.entry_price > max_entry_price {
                max_entry_price = acct.entry_price;
            }
            let abs_cash = acct.initial_cash.abs();
            if abs_cash > max_abs_cash {
                max_abs_cash = abs_cash;
            }
        }
    }

    let mut sorted_longs = Vec::new();
    let mut sorted_shorts = Vec::new();
    let mut always_watch = Vec::new();

    for (idx, acct) in accounts.iter().enumerate() {
        if acct.position_qty == 0.0 {
            continue;
        }
        match classify_trigger(acct) {
            TriggerClass::Downward(threshold) => {
                sorted_longs.push(TriggerEntry { threshold, idx });
            }
            TriggerClass::Upward(threshold) => {
                sorted_shorts.push(TriggerEntry { threshold, idx });
            }
            TriggerClass::AlwaysWatch => {
                always_watch.push(idx);
            }
        }
    }

    sorted_longs.sort_unstable_by(|a, b| {
        b.threshold
            .total_cmp(&a.threshold)
            .then_with(|| a.idx.cmp(&b.idx))
    });
    sorted_shorts.sort_unstable_by(|a, b| {
        a.threshold
            .total_cmp(&b.threshold)
            .then_with(|| a.idx.cmp(&b.idx))
    });

    let bid_fallback_price = book
        .bid_levels
        .last()
        .map(|lvl| (lvl.price_ticks as f64) * book.tick_scale);
    let ask_fallback_price = book
        .ask_levels
        .last()
        .map(|lvl| (lvl.price_ticks as f64) * book.tick_scale);

    // Zero-quantity levels never fill, trade, or replenish; dropping them up front
    // keeps `consume_depth` O(1) in any leading or interior zero runs while
    // `*_fallback_price` preserves the exact unfiltered `last()` reference price.
    let mut bid_book: Vec<DepthCursor> = book
        .bid_levels
        .iter()
        .filter(|lvl| lvl.qty_lots > 0)
        .map(|lvl| {
            let qty = (lvl.qty_lots as f64) * book.lot_scale;
            DepthCursor {
                price: (lvl.price_ticks as f64) * book.tick_scale,
                initial_qty: qty,
                remaining_qty: qty,
                last_round: 0,
            }
        })
        .collect();
    let mut ask_book: Vec<DepthCursor> = book
        .ask_levels
        .iter()
        .filter(|lvl| lvl.qty_lots > 0)
        .map(|lvl| {
            let qty = (lvl.qty_lots as f64) * book.lot_scale;
            DepthCursor {
                price: (lvl.price_ticks as f64) * book.tick_scale,
                initial_qty: qty,
                remaining_qty: qty,
                last_round: 0,
            }
        })
        .collect();

    let mut bid_cursor = 0_usize;
    let mut ask_cursor = 0_usize;
    let mut long_cursor = 0_usize;
    let mut short_cursor = 0_usize;
    let mut queues = WatchQueues::new(always_watch, accounts.len());
    let mut round_breached: Vec<usize> = Vec::new();
    let mut liquidated = vec![false; accounts.len()];

    let shocked_mark = config.initial_mark_price * (1.0 + config.initial_shock_pct);
    let min_mark_floor = config.initial_mark_price * 1.0e-6;
    let mut current_mark = if shocked_mark > min_mark_floor {
        shocked_mark
    } else {
        min_mark_floor
    };

    let mut remaining_insurance = config.initial_insurance_fund;
    let mut accounts_liquidated = 0_usize;
    let mut total_closeout_notional = 0.0_f64;
    let mut peak_insurance_draw = 0.0_f64;
    let mut total_adl_shortfall = 0.0_f64;
    let mut insurance_exhausted = false;
    let mut per_round_trace = Vec::new();

    for round in 0..config.max_rounds {
        round_breached.clear();

        let overflow_possible = !((current_mark * max_abs_qty).is_finite()
            && ((current_mark * max_abs_qty) * max_margin_rate).is_finite()
            && (max_abs_cash + max_abs_qty * (current_mark + max_entry_price)).is_finite());

        if overflow_possible {
            for (idx, acct) in accounts.iter().enumerate() {
                if liquidated[idx] || acct.position_qty == 0.0 {
                    continue;
                }
                if is_account_breached(acct, current_mark)? {
                    round_breached.push(idx);
                }
            }
        } else {
            while let Some(&top) = queues.band_down.peek() {
                if current_mark > top.threshold {
                    break;
                }
                queues.band_down.pop();
                if liquidated[top.idx] || top.generation != queues.watch_gen[top.idx] {
                    continue;
                }
                if current_mark < top.lower_limit {
                    queues.watch_gen[top.idx] += 1;
                    let generation = queues.watch_gen[top.idx];
                    queues.band_up.push(UpWatchEntry {
                        threshold: top.lower_limit,
                        lower_limit: top.lower_limit,
                        upper_limit: top.upper_limit,
                        idx: top.idx,
                        generation,
                    });
                    continue;
                }
                let (eq_i, mm_i, breached) =
                    scaled_health_components(&accounts[top.idx], current_mark)?;
                if breached {
                    queues.watch_gen[top.idx] += 1;
                    round_breached.push(top.idx);
                } else if !schedule_watch_account(
                    top.idx,
                    &accounts[top.idx],
                    WatchBounds {
                        current_mark,
                        min_mark_floor,
                        lower_limit: top.lower_limit,
                        upper_limit: top.upper_limit,
                    },
                    eq_i,
                    mm_i,
                    &mut queues,
                ) {
                    queues.watch_gen[top.idx] += 1;
                    queues.always_watch.push(top.idx);
                }
            }

            while long_cursor < sorted_longs.len()
                && current_mark <= sorted_longs[long_cursor].threshold
            {
                let entry = sorted_longs[long_cursor];
                long_cursor += 1;
                if liquidated[entry.idx] {
                    continue;
                }
                let (eq_i, mm_i, breached) =
                    scaled_health_components(&accounts[entry.idx], current_mark)?;
                if breached {
                    queues.watch_gen[entry.idx] += 1;
                    round_breached.push(entry.idx);
                } else if !schedule_watch_account(
                    entry.idx,
                    &accounts[entry.idx],
                    WatchBounds {
                        current_mark,
                        min_mark_floor,
                        lower_limit: min_mark_floor,
                        upper_limit: entry.threshold,
                    },
                    eq_i,
                    mm_i,
                    &mut queues,
                ) {
                    queues.always_watch.push(entry.idx);
                }
            }

            while let Some(&top) = queues.band_up.peek() {
                if current_mark < top.threshold {
                    break;
                }
                queues.band_up.pop();
                if liquidated[top.idx] || top.generation != queues.watch_gen[top.idx] {
                    continue;
                }
                if current_mark > top.upper_limit {
                    queues.watch_gen[top.idx] += 1;
                    let generation = queues.watch_gen[top.idx];
                    queues.band_down.push(DownWatchEntry {
                        threshold: top.upper_limit,
                        lower_limit: top.lower_limit,
                        upper_limit: top.upper_limit,
                        idx: top.idx,
                        generation,
                    });
                    continue;
                }
                let (eq_i, mm_i, breached) =
                    scaled_health_components(&accounts[top.idx], current_mark)?;
                if breached {
                    queues.watch_gen[top.idx] += 1;
                    round_breached.push(top.idx);
                } else if !schedule_watch_account(
                    top.idx,
                    &accounts[top.idx],
                    WatchBounds {
                        current_mark,
                        min_mark_floor,
                        lower_limit: top.lower_limit,
                        upper_limit: top.upper_limit,
                    },
                    eq_i,
                    mm_i,
                    &mut queues,
                ) {
                    queues.watch_gen[top.idx] += 1;
                    queues.always_watch.push(top.idx);
                }
            }

            while short_cursor < sorted_shorts.len()
                && current_mark >= sorted_shorts[short_cursor].threshold
            {
                let entry = sorted_shorts[short_cursor];
                short_cursor += 1;
                if liquidated[entry.idx] {
                    continue;
                }
                let (eq_i, mm_i, breached) =
                    scaled_health_components(&accounts[entry.idx], current_mark)?;
                if breached {
                    queues.watch_gen[entry.idx] += 1;
                    round_breached.push(entry.idx);
                } else if !schedule_watch_account(
                    entry.idx,
                    &accounts[entry.idx],
                    WatchBounds {
                        current_mark,
                        min_mark_floor,
                        lower_limit: entry.threshold,
                        upper_limit: f64::INFINITY,
                    },
                    eq_i,
                    mm_i,
                    &mut queues,
                ) {
                    queues.always_watch.push(entry.idx);
                }
            }

            if !queues.always_watch.is_empty() {
                check_always_watch(
                    accounts,
                    &liquidated,
                    current_mark,
                    min_mark_floor,
                    &mut queues,
                    &mut round_breached,
                )?;
            }

            if round_breached.len() > 1 {
                round_breached.sort_unstable();
            }
        }

        if round_breached.is_empty() {
            per_round_trace.push(CascadeRoundSummary {
                round,
                mark_price: current_mark,
                newly_liquidated: 0,
                closeout_notional: 0.0,
                signed_net_flow: 0.0,
                insurance_draw: 0.0,
                adl_shortfall: 0.0,
                endogenous_price_delta: 0.0,
            });
            break;
        }

        let current_round = u32::try_from(round).map_err(|_| {
            AnalyticsError::InvalidCascadeConfig("cascade round index exceeded u32::MAX")
        })?;
        let newly_liquidated = round_breached.len();
        let mut round_notional = 0.0_f64;
        let mut round_signed_flow = 0.0_f64;
        let mut round_ins_draw = 0.0_f64;
        let mut round_adl = 0.0_f64;

        for &idx in &round_breached {
            let acct = &accounts[idx];
            liquidated[idx] = true;

            let abs_qty = if acct.position_qty >= 0.0 {
                acct.position_qty
            } else {
                -acct.position_qty
            };
            let is_sell = acct.position_qty > 0.0;
            let fallback_price = if is_sell {
                bid_fallback_price
            } else {
                ask_fallback_price
            };
            let ctx = ConsumeDepthContext {
                rho: book.replenishment_rate,
                current_round,
                mark_price: current_mark,
                fallback_price,
                max_unfilled_slippage_pct: config.max_unfilled_slippage_pct,
                is_sell,
            };
            let (fill_notional, fill_vwap) = if is_sell {
                consume_depth(&mut bid_book, &mut bid_cursor, abs_qty, ctx)
            } else {
                consume_depth(&mut ask_book, &mut ask_cursor, abs_qty, ctx)
            };

            let fee = fill_notional * config.closeout_fee_rate;
            let realized_equity =
                acct.initial_cash + acct.position_qty * (fill_vwap - acct.entry_price) - fee;
            let shortfall = if realized_equity < 0.0 {
                -realized_equity
            } else {
                0.0
            };

            if shortfall > 0.0 {
                let draw = if shortfall <= remaining_insurance {
                    shortfall
                } else {
                    remaining_insurance
                };
                remaining_insurance -= draw;
                round_ins_draw += draw;
                let spillover = shortfall - draw;
                if spillover > 0.0 {
                    round_adl += spillover;
                    insurance_exhausted = true;
                }
                if remaining_insurance <= 0.0 {
                    insurance_exhausted = true;
                }
            }

            round_notional += fill_notional;
            // Closing a long sells (-qty); closing a short buys (+qty).
            round_signed_flow -= acct.position_qty;
        }

        let raw_next_mark = current_mark + config.permanent_impact_gamma * round_signed_flow;
        let next_mark = if raw_next_mark > min_mark_floor {
            raw_next_mark
        } else {
            min_mark_floor
        };
        let endogenous_price_delta = next_mark - current_mark;

        accounts_liquidated += newly_liquidated;
        total_closeout_notional += round_notional;
        peak_insurance_draw += round_ins_draw;
        total_adl_shortfall += round_adl;

        per_round_trace.push(CascadeRoundSummary {
            round,
            mark_price: current_mark,
            newly_liquidated,
            closeout_notional: round_notional,
            signed_net_flow: round_signed_flow,
            insurance_draw: round_ins_draw,
            adl_shortfall: round_adl,
            endogenous_price_delta,
        });

        current_mark = next_mark;
        if book.replenishment_rate > 0.0 {
            bid_cursor = 0;
            ask_cursor = 0;
        }

        if !current_mark.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "cascade mark price became non-finite",
            ));
        }
    }

    let total_endogenous_slippage_pct = if shocked_mark > 0.0 {
        let diff = current_mark - shocked_mark;
        (if diff >= 0.0 { diff } else { -diff }) / shocked_mark
    } else {
        0.0
    };

    Ok(CascadeReport {
        terminal_price: current_mark,
        total_endogenous_slippage_pct,
        accounts_liquidated,
        total_closeout_notional,
        peak_insurance_draw,
        remaining_insurance_fund: remaining_insurance,
        insurance_exhausted,
        total_adl_shortfall,
        rounds_to_converge: per_round_trace.len(),
        per_round_trace,
    })
}
