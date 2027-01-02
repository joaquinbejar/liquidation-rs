//! Discrete-time Almgren-Chriss optimal liquidation schedule and book
//! temporary-impact calibration.

use crate::error::AnalyticsError;
use liquidation_core::traits::LiquidityLevel;

/// Maximum number of discrete execution slices permitted in
/// [`AlmgrenChrissParams::steps`] to prevent capacity overflow or unbounded allocation.
pub const MAX_SCHEDULE_STEPS: usize = 1_000_000;

/// Inputs for discrete-time Almgren-Chriss optimal execution over horizon `T`
/// split into `N = steps` equal intervals `tau = T / N`.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AlmgrenChrissParams {
    /// Positive initial share/contract quantity `X_0 > 0.0` to liquidate.
    pub total_shares: f64,
    /// Total execution horizon `T > 0.0` in seconds.
    pub total_horizon_secs: f64,
    /// Number of discrete uniform execution slices `N >= 1`.
    pub steps: usize,
    /// Linear permanent market-impact coefficient `gamma >= 0.0`.
    pub permanent_impact_gamma: f64,
    /// Linear temporary execution-impact coefficient `eta > 0.0`.
    pub temporary_impact_eta: f64,
    /// Fixed bid-ask half-spread cost `epsilon >= 0.0` per share traded.
    pub half_spread_epsilon: f64,
    /// Asset volatility `sigma >= 0.0` (price units per `sqrt(second)`).
    pub volatility_sigma: f64,
    /// Variance aversion weight `lambda >= 0.0` in `min E[IS] + lambda * Var[IS]`.
    pub risk_aversion_lambda: f64,
}

/// One scheduled execution slice of an Almgren-Chriss trajectory.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TradeSlice {
    /// Zero-based discrete step index `0..steps`.
    pub step_index: usize,
    /// Cumulative elapsed offset from liquidation start `(step_index + 1) * tau`.
    pub t_offset: f64,
    /// Quantity to liquidate during this interval.
    pub qty: f64,
    /// Post-trade remaining inventory `x_j` at `t_offset`.
    pub remaining_qty: f64,
    /// Expected implementation-shortfall impact cost incurred during this interval.
    pub expected_impact_cost: f64,
}

/// Complete deterministic Almgren-Chriss execution schedule.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OptimalSchedule {
    /// Ordered execution slices from `t = tau` through `t = T`.
    pub slices: Vec<TradeSlice>,
    /// Discrete time step length `tau = total_horizon_secs / steps`.
    pub tau_secs: f64,
    /// Adjusted temporary impact `eta_tilde = eta - 0.5 * gamma * tau`.
    pub eta_tilde: f64,
    /// Decay rate `kappa` (`0.0` for degenerate TWAP schedules).
    pub kappa: f64,
    /// Exponential half-life `ln(2) / kappa` in seconds (`None` when `kappa == 0.0`).
    pub half_life: Option<f64>,
    /// Expected implementation shortfall `E[IS]`.
    pub expected_shortfall: f64,
    /// Implementation shortfall variance `Var[IS]`.
    pub shortfall_variance: f64,
}

fn validate_params(params: &AlmgrenChrissParams) -> Result<(f64, f64), AnalyticsError> {
    if !params.total_shares.is_finite() || params.total_shares <= 0.0 {
        return Err(AnalyticsError::InvalidHorizon(
            "total_shares must be finite and strictly positive",
        ));
    }
    if !params.total_horizon_secs.is_finite() || params.total_horizon_secs <= 0.0 {
        return Err(AnalyticsError::InvalidHorizon(
            "total_horizon_secs must be finite and strictly positive",
        ));
    }
    if params.steps == 0 || params.steps > MAX_SCHEDULE_STEPS {
        return Err(AnalyticsError::InvalidHorizon(
            "steps must be in 1..=MAX_SCHEDULE_STEPS",
        ));
    }
    if !params.permanent_impact_gamma.is_finite() || params.permanent_impact_gamma < 0.0 {
        return Err(AnalyticsError::InvalidImpactParams(
            "permanent_impact_gamma must be finite and non-negative",
        ));
    }
    if !params.temporary_impact_eta.is_finite() || params.temporary_impact_eta <= 0.0 {
        return Err(AnalyticsError::InvalidImpactParams(
            "temporary_impact_eta must be finite and strictly positive",
        ));
    }
    if !params.half_spread_epsilon.is_finite() || params.half_spread_epsilon < 0.0 {
        return Err(AnalyticsError::InvalidImpactParams(
            "half_spread_epsilon must be finite and non-negative",
        ));
    }
    if !params.volatility_sigma.is_finite() || params.volatility_sigma < 0.0 {
        return Err(AnalyticsError::InvalidImpactParams(
            "volatility_sigma must be finite and non-negative",
        ));
    }
    if !params.risk_aversion_lambda.is_finite() || params.risk_aversion_lambda < 0.0 {
        return Err(AnalyticsError::InvalidImpactParams(
            "risk_aversion_lambda must be finite and non-negative",
        ));
    }

    let tau = params.total_horizon_secs / (params.steps as f64);
    let eta_tilde = params.temporary_impact_eta - 0.5 * params.permanent_impact_gamma * tau;
    if !eta_tilde.is_finite() || eta_tilde <= 0.0 {
        return Err(AnalyticsError::InvalidImpactParams(
            "eta_tilde = eta - 0.5 * gamma * tau must be strictly positive",
        ));
    }
    Ok((tau, eta_tilde))
}

#[inline]
fn sinh_ratio(u: f64, rem_steps: usize, total_steps: usize) -> f64 {
    if rem_steps == 0 {
        return 0.0;
    }
    if rem_steps == total_steps {
        return 1.0;
    }
    let kappa_t = u * (total_steps as f64);
    let kappa_rem = u * (rem_steps as f64);
    // Avoid sinh overflow while preserving smooth exponential asymptotics.
    if kappa_t > 500.0 {
        let elapsed_steps = (total_steps - rem_steps) as f64;
        let front = libm::exp(-u * elapsed_steps);
        let num_corr = 1.0 - libm::exp(-2.0 * kappa_rem);
        let den_corr = 1.0 - libm::exp(-2.0 * kappa_t);
        if den_corr == 0.0 {
            0.0
        } else {
            front * (num_corr / den_corr)
        }
    } else {
        let den = libm::sinh(kappa_t);
        if den == 0.0 {
            (rem_steps as f64) / (total_steps as f64)
        } else {
            libm::sinh(kappa_rem) / den
        }
    }
}

/// Computes the deterministic discrete-time Almgren-Chriss optimal execution
/// trajectory.
///
/// Enforces `eta_tilde = eta - 0.5 * gamma * tau > 0.0` and handles
/// `risk_aversion_lambda == 0.0` or `volatility_sigma == 0.0` directly as
/// exact uniform TWAP to avoid the `0 / sinh(0)` singularity.
///
/// # Errors
/// Returns [`AnalyticsError`] when parameters are outside valid domains or
/// arithmetic yields non-finite numbers.
pub fn compute_optimal_schedule(
    params: &AlmgrenChrissParams,
) -> Result<OptimalSchedule, AnalyticsError> {
    let (tau, eta_tilde) = validate_params(params)?;
    let n = params.steps;
    let x0 = params.total_shares;
    let gamma = params.permanent_impact_gamma;
    let eta = params.temporary_impact_eta;
    let epsilon = params.half_spread_epsilon;
    let sigma = params.volatility_sigma;
    let lambda = params.risk_aversion_lambda;

    // `cosh(u) = 1 + x / 2`, with `u = kappa * tau`.
    let x = ((lambda * sigma * sigma) / eta_tilde) * (tau * tau);
    if !x.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "invalid cosh(kappa * tau) argument",
        ));
    }

    let u = if n == 1 || lambda == 0.0 || sigma == 0.0 {
        0.0
    } else {
        // Same as `acosh(1 + x / 2)`, but the sum would drop the digits of a small `x`.
        2.0 * libm::asinh(0.5 * libm::sqrt(x))
    };
    let is_twap = u == 0.0 || !u.is_finite();
    let kappa = if is_twap { 0.0 } else { u / tau };
    let half_life = if kappa > 0.0 {
        Some(libm::log(2.0) / kappa)
    } else {
        None
    };

    let mut slices = Vec::with_capacity(n);
    let mut prev_x = x0;
    let mut sum_qty_sq = 0.0_f64;
    let mut sum_rem_sq = 0.0_f64;
    let uniform_qty = x0 / (n as f64);

    for step_index in 0..n {
        let j1 = step_index + 1;
        let rem_steps = n - j1;
        let remaining_qty = if rem_steps == 0 {
            0.0
        } else if is_twap {
            let linear = x0 - uniform_qty * (j1 as f64);
            if linear > 0.0 { linear } else { 0.0 }
        } else {
            let ratio = sinh_ratio(u, rem_steps, n);
            let next_x = x0 * ratio;
            if next_x > prev_x {
                prev_x
            } else if next_x > 0.0 {
                next_x
            } else {
                0.0
            }
        };

        let qty = if prev_x > remaining_qty {
            prev_x - remaining_qty
        } else {
            0.0
        };
        let t_offset = tau * (j1 as f64);
        let expected_impact_cost =
            epsilon * qty + (eta / tau) * (qty * qty) + gamma * remaining_qty * qty;

        sum_qty_sq += qty * qty;
        sum_rem_sq += remaining_qty * remaining_qty;

        slices.push(TradeSlice {
            step_index,
            t_offset,
            qty,
            remaining_qty,
            expected_impact_cost,
        });
        prev_x = remaining_qty;
    }

    let expected_shortfall =
        0.5 * gamma * (x0 * x0) + epsilon * x0 + (eta_tilde / tau) * sum_qty_sq;
    let shortfall_variance = sigma * sigma * tau * sum_rem_sq;

    if !expected_shortfall.is_finite() || !shortfall_variance.is_finite() || !kappa.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "optimal schedule produced non-finite cost or variance",
        ));
    }

    Ok(OptimalSchedule {
        slices,
        tau_secs: tau,
        eta_tilde,
        kappa,
        half_life,
        expected_shortfall,
        shortfall_variance,
    })
}

/// Calibrates linear temporary market impact `eta` from order-book depth
/// `levels` using fixed-order sequential least-squares regression through the
/// origin (`VWAP_slippage(Q) = eta * Q`).
///
/// Caller should supply `levels` ordered from best to worst price on the
/// target liquidity side (bids when `is_sell == true`, asks when `false`).
///
/// # Errors
/// Returns [`AnalyticsError::InvalidDepthInput`] when `reference_price` is
/// non-positive or non-finite, `levels` is empty, or total positive depth is zero.
pub fn calibrate_temporary_impact_eta(
    levels: &[LiquidityLevel],
    reference_price: f64,
    is_sell: bool,
) -> Result<f64, AnalyticsError> {
    if !reference_price.is_finite() || reference_price <= 0.0 {
        return Err(AnalyticsError::InvalidDepthInput(
            "reference_price must be finite and strictly positive",
        ));
    }
    if levels.is_empty() {
        return Err(AnalyticsError::InvalidDepthInput(
            "order book depth levels must not be empty",
        ));
    }

    let mut cum_qty = 0.0_f64;
    let mut cum_notional = 0.0_f64;
    let mut sum_q_slip = 0.0_f64;
    let mut sum_q_sq = 0.0_f64;

    for level in levels {
        if level.qty_lots == 0 {
            continue;
        }
        let q = level.qty_lots as f64;
        let px = level.price_ticks as f64;
        cum_qty += q;
        cum_notional += q * px;
        let vwap = cum_notional / cum_qty;
        let raw_slip = if is_sell {
            reference_price - vwap
        } else {
            vwap - reference_price
        };
        let slip = if raw_slip > 0.0 { raw_slip } else { 0.0 };
        sum_q_slip += cum_qty * slip;
        sum_q_sq += cum_qty * cum_qty;
    }

    if cum_qty <= 0.0 || sum_q_sq <= 0.0 {
        return Err(AnalyticsError::InvalidDepthInput(
            "order book contains zero cumulative quantity",
        ));
    }

    let eta = sum_q_slip / sum_q_sq;
    if !eta.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "calibrated temporary impact eta is non-finite",
        ));
    }
    Ok(eta)
}
