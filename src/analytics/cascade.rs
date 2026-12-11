//! Multi-round deterministic liquidation cascade and reflexivity simulator.
//!
//! Models exogenous price shocks triggering sequential maintenance-margin
//! breaches, forced closeouts against simulated opposite-side order-book depth
//! with configurable per-round replenishment `rho`, permanent impact reflexivity,
//! and insurance-fund exhaustion spilling into ADL shortfall.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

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
    last_round: u32,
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

#[derive(Debug, Clone, Copy)]
struct DownWatchEntry {
    threshold: f64,
    lower_limit: f64,
    upper_limit: f64,
    idx: usize,
    generation: u64,
}

impl PartialEq for DownWatchEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for DownWatchEntry {}

impl Ord for DownWatchEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.threshold
            .total_cmp(&other.threshold)
            .then_with(|| other.idx.cmp(&self.idx))
            .then_with(|| self.generation.cmp(&other.generation))
            .then_with(|| self.lower_limit.total_cmp(&other.lower_limit))
            .then_with(|| self.upper_limit.total_cmp(&other.upper_limit))
    }
}

impl PartialOrd for DownWatchEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, Copy)]
struct UpWatchEntry {
    threshold: f64,
    lower_limit: f64,
    upper_limit: f64,
    idx: usize,
    generation: u64,
}

impl PartialEq for UpWatchEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for UpWatchEntry {}

impl Ord for UpWatchEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .threshold
            .total_cmp(&self.threshold)
            .then_with(|| other.idx.cmp(&self.idx))
            .then_with(|| self.generation.cmp(&other.generation))
            .then_with(|| self.lower_limit.total_cmp(&other.lower_limit))
            .then_with(|| self.upper_limit.total_cmp(&other.upper_limit))
    }
}

impl PartialOrd for UpWatchEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[inline]
fn scaled_health_components(
    acct: &SimulatedAccount,
    current_mark: f64,
) -> Result<(i128, i128, bool), AnalyticsError> {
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
    let breached = assess_health(&snap, None) != AccountHealth::Healthy;
    Ok((eq_i, snap.maintenance_margin, breached))
}

#[inline]
fn is_account_breached(acct: &SimulatedAccount, current_mark: f64) -> Result<bool, AnalyticsError> {
    Ok(scaled_health_components(acct, current_mark)?.2)
}

#[inline]
fn overflow_safe_cap(abs_q: f64, rate: f64) -> f64 {
    if rate > 0.0 {
        let cap = ((f64::MAX / abs_q) / rate / SNAPSHOT_SCALE) * 0.5;
        if cap.is_finite() { cap } else { f64::INFINITY }
    } else {
        f64::INFINITY
    }
}

#[derive(Debug, Clone, Copy)]
struct WatchBounds {
    current_mark: f64,
    min_mark_floor: f64,
    lower_limit: f64,
    upper_limit: f64,
}

struct WatchQueues {
    band_down: BinaryHeap<DownWatchEntry>,
    band_up: BinaryHeap<UpWatchEntry>,
    always_watch: Vec<usize>,
    watch_gen: Vec<u64>,
}

impl WatchQueues {
    fn new(always_watch: Vec<usize>, num_accounts: usize) -> Self {
        Self {
            band_down: BinaryHeap::new(),
            band_up: BinaryHeap::new(),
            always_watch,
            watch_gen: vec![0_u64; num_accounts],
        }
    }
}

/// Schedules a healthy watch-band account into tight sorted threshold queues or drops it
/// permanently when it is provably healthy across all reachable marks for its side.
///
/// Returns `true` if handled (either dropped permanently or queued in `band_down`/`band_up`),
/// or `false` if non-finite intermediate bounds require keeping it in `always_watch`.
fn schedule_watch_account(
    idx: usize,
    acct: &SimulatedAccount,
    bounds: WatchBounds,
    eq_i: i128,
    mm_i: i128,
    queues: &mut WatchQueues,
) -> bool {
    let WatchBounds {
        current_mark,
        min_mark_floor,
        lower_limit,
        upper_limit,
    } = bounds;
    const TWO_POW_52: i128 = 1_i128 << 52;
    const CLAMP_I128: i128 = SNAPSHOT_CLAMP as i128;
    let u = 0.5 * f64::EPSILON;

    let q = acct.position_qty;
    if q > 0.0 {
        // For Downward accounts (finite upper_limit), test the extreme reachable range
        // [min_mark_floor, upper_limit]: since eq_i(M) and mm_i(M) are non-decreasing in M,
        // eq_i(min_mark_floor) >= max(0, mm_i(upper_limit)) proves Healthy for all M in
        // [min_mark_floor, upper_limit], and M > upper_limit is healthy by trigger construction.
        if upper_limit.is_finite() {
            let eq_min = acct.initial_cash + q * (min_mark_floor - acct.entry_price);
            let eq_max = acct.initial_cash + q * (upper_limit - acct.entry_price);
            let im_max = q * upper_limit * acct.initial_margin_rate;
            let mm_max = q * upper_limit * acct.maintenance_margin_rate;
            if let (Ok(eq_min_i), Ok(_), Ok(_), Ok(mm_max_i)) = (
                to_scaled_i128(eq_min),
                to_scaled_i128(eq_max),
                to_scaled_i128(im_max),
                to_scaled_i128(mm_max),
            ) && eq_min_i >= 0
                && eq_min_i >= mm_max_i
            {
                return true;
            }
        }

        // If mark drifted outside the trigger region (possible on an oscillating reversal),
        // re-arm strictly at the trigger boundary instead of computing band thresholds outside it.
        if current_mark < lower_limit {
            queues.watch_gen[idx] += 1;
            let generation = queues.watch_gen[idx];
            queues.band_up.push(UpWatchEntry {
                threshold: lower_limit,
                lower_limit,
                upper_limit,
                idx,
                generation,
            });
            return true;
        }
        if current_mark > upper_limit {
            queues.watch_gen[idx] += 1;
            let generation = queues.watch_gen[idx];
            queues.band_down.push(DownWatchEntry {
                threshold: upper_limit,
                lower_limit,
                upper_limit,
                idx,
                generation,
            });
            return true;
        }

        // Downward move (M < current_mark): mm_i(M) <= mm_i(current_mark) = m, so health holds
        // until eq_i(M) <= m - 1.
        let target_val_down = if mm_i >= CLAMP_I128 {
            SNAPSHOT_CLAMP
        } else if mm_i < TWO_POW_52 {
            (mm_i as f64) - 0.5
        } else {
            mm_i as f64
        };
        let target_eq_down = target_val_down / SNAPSHOT_SCALE;
        let q_entry = q * acct.entry_price;
        let raw_down = (q_entry - acct.initial_cash + target_eq_down) / q;
        let scale_down = q_entry + acct.initial_cash.abs() + target_eq_down.abs();
        let margin_down = 32.0 * u * (scale_down / q + raw_down.abs()) + 1.0e-300;
        let mut p_down = raw_down + margin_down;
        if p_down.is_nan() {
            return false;
        }
        if p_down >= current_mark {
            p_down = libm::nextafter(current_mark, f64::NEG_INFINITY);
        }

        // Upward move (M > current_mark): eq_i(M) >= eq_i(current_mark) = k, so health holds
        // until mm_i(M) >= k + 1 (or scaled im/mm approaches overflow).
        let mut p_up = if eq_i >= CLAMP_I128 || acct.maintenance_margin_rate == 0.0 {
            f64::INFINITY
        } else {
            let target_val_up = if eq_i < TWO_POW_52 {
                (eq_i as f64) + 0.5
            } else {
                eq_i as f64
            };
            let denom = q * acct.maintenance_margin_rate * SNAPSHOT_SCALE;
            let raw_up = target_val_up / denom;
            raw_up * (1.0 - 32.0 * u) - 1.0e-300
        };
        if p_up.is_nan() {
            return false;
        }
        if !p_up.is_finite() {
            p_up = overflow_safe_cap(q, acct.initial_margin_rate)
                .min(overflow_safe_cap(q, acct.maintenance_margin_rate))
                .min(overflow_safe_cap(q, 1.0));
        }
        if p_up <= current_mark {
            p_up = libm::nextafter(current_mark, f64::INFINITY);
        }

        queues.watch_gen[idx] += 1;
        let generation = queues.watch_gen[idx];
        if p_down >= lower_limit {
            queues.band_down.push(DownWatchEntry {
                threshold: p_down,
                lower_limit,
                upper_limit,
                idx,
                generation,
            });
        }
        if p_up <= upper_limit && p_up.is_finite() {
            queues.band_up.push(UpWatchEntry {
                threshold: p_up,
                lower_limit,
                upper_limit,
                idx,
                generation,
            });
        }
        true
    } else {
        // Short (q < 0): eq_i(M) is non-increasing and mm_i(M) is non-decreasing, so
        // is_account_breached is strictly monotone in M and can never breach for M <= current_mark.
        let abs_q = -q;
        let mid = mm_i + (eq_i - mm_i) / 2;

        let target_val_eq = if mid >= CLAMP_I128 {
            SNAPSHOT_CLAMP
        } else if mid < TWO_POW_52 {
            (mid as f64) - 0.5
        } else {
            mid as f64
        };
        let target_eq = target_val_eq / SNAPSHOT_SCALE;
        let q_entry = abs_q * acct.entry_price;
        let raw_eq = (acct.initial_cash + q_entry - target_eq) / abs_q;
        let scale_eq = acct.initial_cash.abs() + q_entry + target_eq.abs();
        let margin_eq = 32.0 * u * (scale_eq / abs_q + raw_eq.abs()) + 1.0e-300;
        let p_up_eq = raw_eq - margin_eq;

        let p_up_mm = if mid >= CLAMP_I128 || acct.maintenance_margin_rate == 0.0 {
            f64::INFINITY
        } else {
            let target_val_mm = if mid < TWO_POW_52 {
                (mid as f64) + 0.5
            } else {
                mid as f64
            };
            let raw_mm = target_val_mm / (abs_q * acct.maintenance_margin_rate * SNAPSHOT_SCALE);
            raw_mm * (1.0 - 32.0 * u) - 1.0e-300
        };

        if p_up_eq.is_nan() || p_up_mm.is_nan() {
            return false;
        }
        let mut p_up = p_up_eq.min(p_up_mm);

        if eq_i > mm_i {
            let denom = abs_q * (1.0 + acct.maintenance_margin_rate);
            let raw_ex = (acct.initial_cash + q_entry) / denom;
            let scale_ex = acct.initial_cash.abs() + q_entry;
            let margin_ex = 32.0 * u * (scale_ex / denom + raw_ex.abs()) + 1.0e-300;
            let p_exact_lower = raw_ex - margin_ex;
            if p_exact_lower.is_finite() && p_exact_lower > p_up {
                p_up = p_exact_lower;
            }
        }

        if !p_up.is_finite() {
            p_up = overflow_safe_cap(abs_q, acct.initial_margin_rate)
                .min(overflow_safe_cap(abs_q, acct.maintenance_margin_rate))
                .min(overflow_safe_cap(abs_q, 1.0));
        }
        if p_up <= current_mark {
            p_up = libm::nextafter(current_mark, f64::INFINITY);
        }

        if p_up.is_finite() {
            queues.watch_gen[idx] += 1;
            let generation = queues.watch_gen[idx];
            queues.band_up.push(UpWatchEntry {
                threshold: p_up,
                lower_limit,
                upper_limit,
                idx,
                generation,
            });
        }
        true
    }
}

#[inline]
fn check_always_watch(
    accounts: &[SimulatedAccount],
    liquidated: &[bool],
    current_mark: f64,
    min_mark_floor: f64,
    queues: &mut WatchQueues,
    round_breached: &mut Vec<usize>,
) -> Result<(), AnalyticsError> {
    let mut i = 0;
    while i < queues.always_watch.len() {
        let idx = queues.always_watch[i];
        if liquidated[idx] {
            queues.always_watch.swap_remove(i);
            continue;
        }
        let (eq_i, mm_i, breached) = scaled_health_components(&accounts[idx], current_mark)?;
        if breached {
            round_breached.push(idx);
            queues.always_watch.swap_remove(i);
        } else if schedule_watch_account(
            idx,
            &accounts[idx],
            WatchBounds {
                current_mark,
                min_mark_floor,
                lower_limit: min_mark_floor,
                upper_limit: f64::INFINITY,
            },
            eq_i,
            mm_i,
            queues,
        ) {
            queues.always_watch.swap_remove(i);
        } else {
            i += 1;
        }
    }
    Ok(())
}

#[inline]
fn replenish_level(level: &mut DepthCursor, rho: f64, current_round: u32) {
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
struct ConsumeDepthContext {
    rho: f64,
    current_round: u32,
    mark_price: f64,
    fallback_price: Option<f64>,
    max_unfilled_slippage_pct: f64,
    is_sell: bool,
}

fn consume_depth(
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

#[cfg(test)]
mod tests {
    use super::*;

    fn eager_step(initial_qty: f64, mut remaining_qty: f64, rho: f64, steps: u32) -> f64 {
        if rho == 0.0 {
            return remaining_qty;
        }
        for _ in 0..steps {
            let consumed = initial_qty - remaining_qty;
            if consumed > 0.0 {
                remaining_qty += rho * consumed;
            }
        }
        remaining_qty
    }

    #[test]
    fn lazy_replenish_level_handles_rho_zero_partial_full_and_ulp_ties() {
        // 1. rho = 0.0 leaves remaining_qty and last_round untouched.
        let mut lvl_zero = DepthCursor {
            price: 100.0,
            initial_qty: 100.0,
            remaining_qty: 25.0,
            last_round: 0,
        };
        replenish_level(&mut lvl_zero, 0.0, 10);
        assert_eq!(lvl_zero.remaining_qty.to_bits(), 25.0_f64.to_bits());
        assert_eq!(lvl_zero.last_round, 0);

        // 2. Partial rho (0.25, 0.5) across delta = 1, 2, 1000.
        for rho in [0.25_f64, 0.5_f64] {
            for delta in [1_u32, 2_u32] {
                let mut lvl = DepthCursor {
                    price: 100.0,
                    initial_qty: 100.0,
                    remaining_qty: 20.0,
                    last_round: 5,
                };
                replenish_level(&mut lvl, rho, 5 + delta);
                let expected = eager_step(100.0, 20.0, rho, delta);
                assert_eq!(
                    lvl.remaining_qty.to_bits(),
                    expected.to_bits(),
                    "rho={rho} delta={delta} must be bit-identical to eager steps"
                );
                assert_eq!(lvl.last_round, 5 + delta);

                // Calling again in the same round is idempotent.
                replenish_level(&mut lvl, rho, 5 + delta);
                assert_eq!(lvl.remaining_qty.to_bits(), expected.to_bits());
            }

            // delta = 1000 (> 32) uses closed-form libm::pow decay and stays within 1e-12 relative error.
            let mut lvl_far = DepthCursor {
                price: 100.0,
                initial_qty: 100.0,
                remaining_qty: 12.5,
                last_round: 3,
            };
            replenish_level(&mut lvl_far, rho, 1003);
            let eager_far = eager_step(100.0, 12.5, rho, 1000);
            let rel_err = (lvl_far.remaining_qty - eager_far).abs() / eager_far.abs().max(1.0);
            assert!(
                rel_err <= 1.0e-12,
                "rho={rho} delta=1000 rel_err={rel_err} exceeded 1e-12"
            );
            assert!(lvl_far.remaining_qty >= 0.0 && lvl_far.remaining_qty <= lvl_far.initial_qty);
            assert_eq!(lvl_far.last_round, 1003);
        }

        // 3. rho = 1.0 across delta = 1, 2, 1000.
        let mut full_one = DepthCursor {
            price: 100.0,
            initial_qty: 10.0,
            remaining_qty: 2.5,
            last_round: 0,
        };
        replenish_level(&mut full_one, 1.0, 1);
        assert_eq!(full_one.remaining_qty.to_bits(), 10.0_f64.to_bits());
        assert_eq!(full_one.last_round, 1);

        for delta in [2_u32, 1000_u32] {
            let mut full_multi = DepthCursor {
                price: 100.0,
                initial_qty: 10.0,
                remaining_qty: 0.0,
                last_round: 4,
            };
            replenish_level(&mut full_multi, 1.0, 4 + delta);
            assert_eq!(
                full_multi.remaining_qty.to_bits(),
                full_multi.initial_qty.to_bits()
            );
            assert_eq!(full_multi.last_round, 4 + delta);
        }

        // 4. IEEE-754 1-ULP tie cases at rho = 1.0:
        // Case A: initial_qty = 1.0 + EPSILON, remaining_qty = EPSILON / 2.0
        // delta = 1: consumed = 1.0 (tie to even), remaining_qty = 1.0 (< initial_qty by 1 ULP).
        // Next delta = 1: remaining_qty = initial_qty.
        let mut tie_plus = DepthCursor {
            price: 100.0,
            initial_qty: 1.0 + f64::EPSILON,
            remaining_qty: f64::EPSILON / 2.0,
            last_round: 0,
        };
        replenish_level(&mut tie_plus, 1.0, 1);
        assert!(tie_plus.remaining_qty < tie_plus.initial_qty);
        assert_eq!(
            tie_plus.remaining_qty.to_bits(),
            eager_step(1.0 + f64::EPSILON, f64::EPSILON / 2.0, 1.0, 1).to_bits()
        );
        assert_eq!(tie_plus.last_round, 1);
        replenish_level(&mut tie_plus, 1.0, 2);
        assert_eq!(
            tie_plus.remaining_qty.to_bits(),
            tie_plus.initial_qty.to_bits()
        );
        assert_eq!(tie_plus.last_round, 2);

        // With delta = 2 or 1000 directly, rho = 1.0 restores initial_qty exactly.
        for delta in [2_u32, 1000_u32] {
            let mut tie_jump = DepthCursor {
                price: 100.0,
                initial_qty: 1.0 + f64::EPSILON,
                remaining_qty: f64::EPSILON / 2.0,
                last_round: 0,
            };
            replenish_level(&mut tie_jump, 1.0, delta);
            assert_eq!(
                tie_jump.remaining_qty.to_bits(),
                tie_jump.initial_qty.to_bits()
            );
            assert_eq!(tie_jump.last_round, delta);
        }

        // Case B: initial_qty = 1.0 - EPSILON / 2.0, remaining_qty = EPSILON / 4.0
        let mut tie_half = DepthCursor {
            price: 100.0,
            initial_qty: 1.0 - f64::EPSILON / 2.0,
            remaining_qty: f64::EPSILON / 4.0,
            last_round: 0,
        };
        replenish_level(&mut tie_half, 1.0, 1);
        assert!(tie_half.remaining_qty < tie_half.initial_qty);
        assert_eq!(
            tie_half.remaining_qty.to_bits(),
            eager_step(1.0 - f64::EPSILON / 2.0, f64::EPSILON / 4.0, 1.0, 1).to_bits()
        );
        replenish_level(&mut tie_half, 1.0, 2);
        assert_eq!(
            tie_half.remaining_qty.to_bits(),
            tie_half.initial_qty.to_bits()
        );

        // Case C: initial_qty = 1.0 - EPSILON, remaining_qty = EPSILON / 2.0
        let mut tie_minus = DepthCursor {
            price: 100.0,
            initial_qty: 1.0 - f64::EPSILON,
            remaining_qty: f64::EPSILON / 2.0,
            last_round: 0,
        };
        replenish_level(&mut tie_minus, 1.0, 1);
        assert_eq!(
            tie_minus.remaining_qty.to_bits(),
            tie_minus.initial_qty.to_bits()
        );
    }

    #[test]
    fn consume_depth_lazy_replenish_only_touches_visited_prefix() {
        let mut levels = vec![
            DepthCursor {
                price: 100.0,
                initial_qty: 10.0,
                remaining_qty: 0.0,
                last_round: 0,
            },
            DepthCursor {
                price: 99.0,
                initial_qty: 10.0,
                remaining_qty: 2.0,
                last_round: 0,
            },
            DepthCursor {
                price: 98.0,
                initial_qty: 10.0,
                remaining_qty: 0.0,
                last_round: 0,
            },
        ];

        // Round 1: consume 1 unit -> only level 0 is visited & replenished (last_round=1).
        let mut cursor = 0_usize;
        let fallback_price = levels.last().map(|l| l.price);
        let ctx_r1 = ConsumeDepthContext {
            rho: 0.5,
            current_round: 1,
            mark_price: 100.0,
            fallback_price,
            max_unfilled_slippage_pct: 0.1,
            is_sell: true,
        };
        let (notional_r1, vwap_r1) = consume_depth(&mut levels, &mut cursor, 1.0, ctx_r1);
        assert_eq!(notional_r1, 100.0);
        assert_eq!(vwap_r1, 100.0);
        assert_eq!(cursor, 0);
        assert_eq!(levels[0].last_round, 1);
        assert_eq!(levels[0].remaining_qty, 4.0);
        // Untouched deep levels keep last_round = 0 until visited.
        assert_eq!(levels[1].last_round, 0);
        assert_eq!(levels[2].last_round, 0);

        // Same round (round 1): second fill of 3 units must NOT replenish level 0 again.
        let (notional_r1b, _) = consume_depth(&mut levels, &mut cursor, 3.0, ctx_r1);
        assert_eq!(notional_r1b, 300.0);
        assert_eq!(levels[0].remaining_qty, 1.0);
        assert_eq!(levels[1].last_round, 0);

        // Round 50 (delta = 50 on level 2): reset cursor, sweep past all levels.
        cursor = 0;
        let ctx_r50 = ConsumeDepthContext {
            rho: 0.5,
            current_round: 50,
            mark_price: 100.0,
            fallback_price,
            max_unfilled_slippage_pct: 0.1,
            is_sell: true,
        };
        let (notional_r50, _) = consume_depth(&mut levels, &mut cursor, 20.0, ctx_r50);
        assert!(notional_r50.is_finite());
        assert_eq!(levels[0].last_round, 50);
        assert_eq!(levels[1].last_round, 50);
        assert_eq!(levels[2].last_round, 50);
    }
}
