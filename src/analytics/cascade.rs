//! Multi-round deterministic liquidation cascade and reflexivity simulator.
//!
//! Models exogenous price shocks triggering sequential maintenance-margin
//! breaches, forced closeouts against simulated opposite-side order-book depth
//! with configurable per-round replenishment `rho`, permanent impact reflexivity,
//! and insurance-fund exhaustion spilling into ADL shortfall.

use crate::analytics::AnalyticsError;
use crate::health::assess_health;
use crate::traits::LiquidityLevel;
use crate::types::{AccountHealth, AccountSnapshot};

const SNAPSHOT_SCALE: f64 = 1_000_000.0;
const SNAPSHOT_CLAMP: f64 = 1.0e28;

/// Simulated leveraged account in a stress-test population.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SimulatedAccount {
    /// Deterministic caller-assigned account identifier.
    pub account_id: u64,
    /// Cash collateral at simulation start before price shocks.
    pub initial_cash: f64,
    /// Signed open derivative quantity (`> 0.0` long, `< 0.0` short).
    pub position_qty: f64,
    /// Reference mark/entry price at which `initial_cash` applies.
    pub entry_price: f64,
    /// Initial margin fraction (e.g., `0.10` for 10%).
    pub initial_margin_rate: f64,
    /// Maintenance margin fraction (e.g., `0.05` for 5%).
    pub maintenance_margin_rate: f64,
}

/// Deterministic order-book depth curve with partial round-by-round recovery.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BookDepthModel {
    /// Bid levels (consumed when closing out long positions), ordered best-to-worst.
    pub bid_levels: Vec<LiquidityLevel>,
    /// Ask levels (consumed when closing out short positions), ordered best-to-worst.
    pub ask_levels: Vec<LiquidityLevel>,
    /// Quote currency units per price tick (`> 0.0`).
    pub tick_scale: f64,
    /// Base asset units per lot (`> 0.0`).
    pub lot_scale: f64,
    /// Fraction `rho` in `[0.0, 1.0]` of depleted book depth restored each round.
    pub replenishment_rate: f64,
}

impl BookDepthModel {
    fn validate(&self) -> Result<(), AnalyticsError> {
        if !self.tick_scale.is_finite() || self.tick_scale <= 0.0 {
            return Err(AnalyticsError::InvalidDepthInput(
                "tick_scale must be finite and strictly positive",
            ));
        }
        if !self.lot_scale.is_finite() || self.lot_scale <= 0.0 {
            return Err(AnalyticsError::InvalidDepthInput(
                "lot_scale must be finite and strictly positive",
            ));
        }
        if !self.replenishment_rate.is_finite()
            || self.replenishment_rate < 0.0
            || self.replenishment_rate > 1.0
        {
            return Err(AnalyticsError::InvalidDepthInput(
                "replenishment_rate must lie in [0.0, 1.0]",
            ));
        }
        Ok(())
    }
}

/// Stress-test parameters for [`simulate_cascade`].
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CascadeConfig {
    /// Initial pre-shock mark price `P_0 > 0.0`.
    pub initial_mark_price: f64,
    /// Exogenous fractional shock at round 0 (e.g. `-0.20` for `-20%`; must exceed `-1.0`).
    pub initial_shock_pct: f64,
    /// Permanent price impact coefficient `gamma >= 0.0` per signed base unit closed.
    pub permanent_impact_gamma: f64,
    /// Fallback fractional slippage `[0.0, 1.0)` applied to forced volume beyond book depth.
    pub max_unfilled_slippage_pct: f64,
    /// Proportional closeout fee rate `>= 0.0` on closed notional.
    pub closeout_fee_rate: f64,
    /// Starting insurance fund balance `>= 0.0` available to absorb negative-equity deficits.
    pub initial_insurance_fund: f64,
    /// Maximum discrete cascade iterations `>= 1`.
    pub max_rounds: usize,
}

impl CascadeConfig {
    fn validate(&self) -> Result<(), AnalyticsError> {
        if !self.initial_mark_price.is_finite() || self.initial_mark_price <= 0.0 {
            return Err(AnalyticsError::InvalidCascadeConfig(
                "initial_mark_price must be finite and strictly positive",
            ));
        }
        if !self.initial_shock_pct.is_finite() || self.initial_shock_pct <= -1.0 {
            return Err(AnalyticsError::InvalidCascadeConfig(
                "initial_shock_pct must be finite and strictly greater than -1.0",
            ));
        }
        if !self.permanent_impact_gamma.is_finite() || self.permanent_impact_gamma < 0.0 {
            return Err(AnalyticsError::InvalidCascadeConfig(
                "permanent_impact_gamma must be finite and non-negative",
            ));
        }
        if !self.max_unfilled_slippage_pct.is_finite()
            || self.max_unfilled_slippage_pct < 0.0
            || self.max_unfilled_slippage_pct >= 1.0
        {
            return Err(AnalyticsError::InvalidCascadeConfig(
                "max_unfilled_slippage_pct must lie in [0.0, 1.0)",
            ));
        }
        if !self.closeout_fee_rate.is_finite() || self.closeout_fee_rate < 0.0 {
            return Err(AnalyticsError::InvalidCascadeConfig(
                "closeout_fee_rate must be finite and non-negative",
            ));
        }
        if !self.initial_insurance_fund.is_finite() || self.initial_insurance_fund < 0.0 {
            return Err(AnalyticsError::InvalidCascadeConfig(
                "initial_insurance_fund must be finite and non-negative",
            ));
        }
        if self.max_rounds == 0 {
            return Err(AnalyticsError::InvalidCascadeConfig(
                "max_rounds must be at least 1",
            ));
        }
        Ok(())
    }
}

/// Telemetry for one discrete round of liquidation contagion.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CascadeRoundSummary {
    /// Zero-based round index.
    pub round: usize,
    /// Mark price evaluated at the start of this round.
    pub mark_price: f64,
    /// Number of accounts breaching margin and closed out during this round.
    pub newly_liquidated: usize,
    /// Gross notional liquidated during this round at realized fill prices.
    pub closeout_notional: f64,
    /// Net signed base flow executed during this round (`< 0` selling longs, `> 0` buying shorts).
    pub signed_net_flow: f64,
    /// Insurance fund drawn in this round.
    pub insurance_draw: f64,
    /// Deficit exceeding remaining insurance fund that spilled into ADL this round.
    pub adl_shortfall: f64,
    /// Endogenous mark-price change applied before the next round.
    pub endogenous_price_delta: f64,
}

/// Summary report returned by [`simulate_cascade`].
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CascadeReport {
    /// Terminal mark price after all rounds settle.
    pub terminal_price: f64,
    /// Magnitude of endogenous mark move `(terminal_price - shocked_mark).abs() / shocked_mark`.
    pub total_endogenous_slippage_pct: f64,
    /// Total count of liquidated accounts across all rounds.
    pub accounts_liquidated: usize,
    /// Total closeout notional executed across all rounds.
    pub total_closeout_notional: f64,
    /// Cumulative drawdown from the starting insurance fund balance.
    pub peak_insurance_draw: f64,
    /// Remaining insurance fund balance at simulation end.
    pub remaining_insurance_fund: f64,
    /// Whether the insurance fund reached zero during the cascade.
    pub insurance_exhausted: bool,
    /// Cumulative unabsorbed deficit spilled into ADL / socialized loss.
    pub total_adl_shortfall: f64,
    /// Number of rounds executed before reaching equilibrium (or `max_rounds`).
    pub rounds_to_converge: usize,
    /// Round-by-round contagion trace in execution order.
    pub per_round_trace: Vec<CascadeRoundSummary>,
}

fn to_scaled_i128(val: f64) -> Result<i128, AnalyticsError> {
    if !val.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "account snapshot quantity became non-finite",
        ));
    }
    let scaled = libm::round(val * SNAPSHOT_SCALE);
    let clamped = scaled.clamp(-SNAPSHOT_CLAMP, SNAPSHOT_CLAMP);
    Ok(clamped as i128)
}

#[derive(Debug, Clone, Copy)]
struct DepthCursor {
    price: f64,
    initial_qty: f64,
    remaining_qty: f64,
}

#[derive(Debug, Clone, Copy)]
struct TriggerEntry {
    threshold: f64,
    idx: usize,
}

enum TriggerClass {
    /// Breaches only when `mark <= threshold` (standard long with `mm_rate < 1`).
    Downward(f64),
    /// Breaches only when `mark >= threshold` (short, or long with `mm_rate > 1`).
    Upward(f64),
    /// Degenerate or non-finite threshold (`mm_rate ~ 1` or huge values); check each round.
    AlwaysWatch,
}

#[inline]
fn classify_trigger(acct: &SimulatedAccount) -> TriggerClass {
    const EPS_SCALE: f64 = 1.0e-13;
    const MM_ONE_TOL: f64 = 1.0e-9;
    let u = 0.5 * f64::EPSILON;

    let q = acct.position_qty;
    let mm_rate = acct.maintenance_margin_rate;

    if q > 0.0 {
        if mm_rate < 1.0 - MM_ONE_TOL {
            let q_entry = q * acct.entry_price;
            let scale = q_entry + acct.initial_cash.abs();
            let num = (q_entry - acct.initial_cash) + 8.0 * u * scale;
            let denom = q * ((1.0 - mm_rate) - 16.0 * u);
            let raw = num / denom;
            let p_upper = if raw > 0.0 {
                raw * (1.0 + EPS_SCALE) + 1.0e-300
            } else {
                raw
            };
            if p_upper.is_finite() {
                TriggerClass::Downward(p_upper)
            } else {
                TriggerClass::AlwaysWatch
            }
        } else if mm_rate > 1.0 + MM_ONE_TOL {
            let q_entry = q * acct.entry_price;
            let scale = q_entry + acct.initial_cash.abs();
            let num = (acct.initial_cash - q_entry) - 8.0 * u * scale;
            let denom = q * ((mm_rate - 1.0) + 16.0 * u * (1.0 + mm_rate));
            let raw = num / denom;
            let p_lower = if raw > 0.0 {
                raw * (1.0 - EPS_SCALE) - 1.0e-300
            } else {
                raw
            };
            if p_lower.is_finite() {
                TriggerClass::Upward(p_lower)
            } else {
                TriggerClass::AlwaysWatch
            }
        } else {
            TriggerClass::AlwaysWatch
        }
    } else {
        let abs_q = -q;
        let q_entry = abs_q * acct.entry_price;
        let scale = q_entry + acct.initial_cash.abs();
        let num = (acct.initial_cash + q_entry) - 8.0 * u * scale;
        let denom = abs_q * (1.0 + mm_rate) * (1.0 + EPS_SCALE);
        let raw = num / denom;
        let p_lower = if raw > 0.0 {
            raw * (1.0 - EPS_SCALE) - 1.0e-300
        } else {
            raw
        };
        if p_lower.is_finite() {
            TriggerClass::Upward(p_lower)
        } else {
            TriggerClass::AlwaysWatch
        }
    }
}

#[inline]
fn is_account_breached(acct: &SimulatedAccount, current_mark: f64) -> Result<bool, AnalyticsError> {
    let abs_qty = if acct.position_qty >= 0.0 {
        acct.position_qty
    } else {
        -acct.position_qty
    };
    let notional = abs_qty * current_mark;
    let equity = acct.initial_cash + acct.position_qty * (current_mark - acct.entry_price);
    let im = notional * acct.initial_margin_rate;
    let mm = notional * acct.maintenance_margin_rate;

    let eq_i = to_scaled_i128(equity)?;
    let snap = AccountSnapshot::new(eq_i, eq_i, eq_i, to_scaled_i128(im)?, to_scaled_i128(mm)?);
    Ok(assess_health(&snap, None) != AccountHealth::Healthy)
}

#[inline]
fn check_watch_list(
    watch: &mut Vec<usize>,
    accounts: &[SimulatedAccount],
    liquidated: &[bool],
    current_mark: f64,
    round_breached: &mut Vec<usize>,
) -> Result<(), AnalyticsError> {
    let mut i = 0;
    while i < watch.len() {
        let idx = watch[i];
        if liquidated[idx] {
            watch.swap_remove(i);
            continue;
        }
        if is_account_breached(&accounts[idx], current_mark)? {
            round_breached.push(idx);
            watch.swap_remove(i);
        } else {
            i += 1;
        }
    }
    Ok(())
}

fn consume_depth(
    levels: &mut [DepthCursor],
    cursor: &mut usize,
    dirty_end: &mut usize,
    qty_to_fill: f64,
    mark_price: f64,
    max_unfilled_slippage_pct: f64,
    is_sell: bool,
) -> (f64, f64) {
    let mut rem = qty_to_fill;
    let mut notional = 0.0_f64;

    while *cursor < levels.len() && rem > 0.0 {
        let next_dirty = *cursor + 1;
        if next_dirty > *dirty_end {
            *dirty_end = next_dirty;
        }
        let level = &mut levels[*cursor];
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
        let base_ref = match levels.last() {
            Some(last) => last.price,
            None => mark_price,
        };
        let fallback_px = if is_sell {
            base_ref * (1.0 - max_unfilled_slippage_pct)
        } else {
            base_ref * (1.0 + max_unfilled_slippage_pct)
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

fn replenish_levels(levels: &mut [DepthCursor], rho: f64, cursor: &mut usize, dirty_end: usize) {
    if rho == 0.0 || dirty_end == 0 {
        return;
    }
    for level in &mut levels[..dirty_end] {
        let consumed = level.initial_qty - level.remaining_qty;
        if consumed > 0.0 {
            level.remaining_qty += rho * consumed;
        }
    }
    *cursor = 0;
}

/// Runs a deterministic multi-round reflexive liquidation cascade simulation.
///
/// Uses [`assess_health`] in fixed account index order to detect newly breached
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

    let mut bid_book: Vec<DepthCursor> = book
        .bid_levels
        .iter()
        .map(|lvl| {
            let qty = (lvl.qty_lots as f64) * book.lot_scale;
            DepthCursor {
                price: (lvl.price_ticks as f64) * book.tick_scale,
                initial_qty: qty,
                remaining_qty: qty,
            }
        })
        .collect();
    let mut ask_book: Vec<DepthCursor> = book
        .ask_levels
        .iter()
        .map(|lvl| {
            let qty = (lvl.qty_lots as f64) * book.lot_scale;
            DepthCursor {
                price: (lvl.price_ticks as f64) * book.tick_scale,
                initial_qty: qty,
                remaining_qty: qty,
            }
        })
        .collect();

    let mut bid_cursor = 0_usize;
    let mut ask_cursor = 0_usize;
    let mut bid_dirty_end = 0_usize;
    let mut ask_dirty_end = 0_usize;
    let mut long_cursor = 0_usize;
    let mut short_cursor = 0_usize;
    let mut watch_longs: Vec<usize> = Vec::new();
    let mut watch_shorts: Vec<usize> = Vec::new();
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
            check_watch_list(
                &mut watch_longs,
                accounts,
                &liquidated,
                current_mark,
                &mut round_breached,
            )?;
            while long_cursor < sorted_longs.len()
                && current_mark <= sorted_longs[long_cursor].threshold
            {
                let idx = sorted_longs[long_cursor].idx;
                long_cursor += 1;
                if liquidated[idx] {
                    continue;
                }
                if is_account_breached(&accounts[idx], current_mark)? {
                    round_breached.push(idx);
                } else {
                    watch_longs.push(idx);
                }
            }

            check_watch_list(
                &mut watch_shorts,
                accounts,
                &liquidated,
                current_mark,
                &mut round_breached,
            )?;
            while short_cursor < sorted_shorts.len()
                && current_mark >= sorted_shorts[short_cursor].threshold
            {
                let idx = sorted_shorts[short_cursor].idx;
                short_cursor += 1;
                if liquidated[idx] {
                    continue;
                }
                if is_account_breached(&accounts[idx], current_mark)? {
                    round_breached.push(idx);
                } else {
                    watch_shorts.push(idx);
                }
            }

            check_watch_list(
                &mut always_watch,
                accounts,
                &liquidated,
                current_mark,
                &mut round_breached,
            )?;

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
            let (fill_notional, fill_vwap) = if is_sell {
                consume_depth(
                    &mut bid_book,
                    &mut bid_cursor,
                    &mut bid_dirty_end,
                    abs_qty,
                    current_mark,
                    config.max_unfilled_slippage_pct,
                    true,
                )
            } else {
                consume_depth(
                    &mut ask_book,
                    &mut ask_cursor,
                    &mut ask_dirty_end,
                    abs_qty,
                    current_mark,
                    config.max_unfilled_slippage_pct,
                    false,
                )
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
        replenish_levels(
            &mut bid_book,
            book.replenishment_rate,
            &mut bid_cursor,
            bid_dirty_end,
        );
        replenish_levels(
            &mut ask_book,
            book.replenishment_rate,
            &mut ask_cursor,
            ask_dirty_end,
        );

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
