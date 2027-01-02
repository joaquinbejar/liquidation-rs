//! Exact fixed-point analytical liquidation and bankruptcy prices (ADR 0003 §3).
//!
//! Supports linear contracts, inverse contracts, `Cross` buffer / ceteris-paribus helpers,
//! and strictly guarded single-leg short option bisection.

mod inverse;
mod linear;
mod linear_tiered;
mod option;

#[cfg(test)]
mod tests;

pub use inverse::{InversePositionParams, inverse_bankruptcy_price, inverse_liquidation_price};
pub use linear::{
    LinearPositionParams, linear_bankruptcy_price, linear_liquidation_price,
    linear_liquidation_price_cross, linear_liquidation_price_cross_ceteris_paribus,
};
pub use linear_tiered::{
    MaintenanceMarginTier, TieredLinearPositionParams, linear_liquidation_price_tiered,
    linear_liquidation_price_tiered_cross_ceteris_paribus,
};
pub use option::{OptionLiqParams, option_liquidation_price};

/// Result of an analytical or bounded option liquidation/bankruptcy price calculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LiquidationPriceResult {
    /// Price in integer ticks rounded conservatively on the instrument tick grid.
    Found(u128),
    /// Position cannot be liquidated for any positive finite price (never silently clamped to `0`).
    Unliquidatable,
    /// Invalid configuration or position parameters (e.g., `1 - m - f <= 0` or zero contracts).
    InvalidParameters(&'static str),
    /// Multi-leg Cross/Portfolio option book or uncertified domain does not guarantee monotonicity.
    UnsupportedNonMonotone,
    /// Monotonically verified at the worst endpoint that no liquidation threshold crossing exists.
    NoCrossingProven,
    /// Bounded search exhausted `max_search_evals` before converging.
    BudgetExhausted,
}

pub(crate) const fn validate_effective_rate_sum(
    rate_den: i128,
    maintenance_rate_num: i128,
    fee_rate_num: i128,
    include_mm: bool,
) -> Result<(), &'static str> {
    let m_num = if include_mm { maintenance_rate_num } else { 0 };
    if let Some(sub) = rate_den.checked_sub(m_num)
        && let Some(rem) = sub.checked_sub(fee_rate_num)
        && rem > 0
    {
        Ok(())
    } else if include_mm {
        Err("1 - m - f must be strictly positive")
    } else {
        Err("1 - f must be strictly positive")
    }
}
