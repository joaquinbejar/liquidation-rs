use std::cmp::Ordering;

use liquidation_core::traits::LiquidityLevel;

use crate::error::AnalyticsError;

pub(super) const SNAPSHOT_SCALE: f64 = 1_000_000.0;
pub(super) const SNAPSHOT_CLAMP: f64 = 1.0e28;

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
    pub(super) fn validate(&self) -> Result<(), AnalyticsError> {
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

/// Stress-test parameters for [`super::simulate_cascade`].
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
    pub(super) fn validate(&self) -> Result<(), AnalyticsError> {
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

/// Summary report returned by [`super::simulate_cascade`].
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

pub(super) fn to_scaled_i128(val: f64) -> Result<i128, AnalyticsError> {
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
pub(super) struct DepthCursor {
    pub(super) price: f64,
    pub(super) initial_qty: f64,
    pub(super) remaining_qty: f64,
    pub(super) last_round: u32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TriggerEntry {
    pub(super) threshold: f64,
    pub(super) idx: usize,
}

pub(super) enum TriggerClass {
    /// Breaches only when `mark <= threshold` (standard long with `mm_rate < 1`).
    Downward(f64),
    /// Breaches only when `mark >= threshold` (short, or long with `mm_rate > 1`).
    Upward(f64),
    /// Degenerate or non-finite threshold (`mm_rate ~ 1` or huge values); check each round.
    AlwaysWatch,
}

#[inline]
pub(super) fn classify_trigger(acct: &SimulatedAccount) -> TriggerClass {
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
pub(super) struct DownWatchEntry {
    pub(super) threshold: f64,
    pub(super) lower_limit: f64,
    pub(super) upper_limit: f64,
    pub(super) idx: usize,
    pub(super) generation: u64,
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
pub(super) struct UpWatchEntry {
    pub(super) threshold: f64,
    pub(super) lower_limit: f64,
    pub(super) upper_limit: f64,
    pub(super) idx: usize,
    pub(super) generation: u64,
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
