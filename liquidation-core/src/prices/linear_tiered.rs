use crate::math::{U256, ceil_to_tick};
use crate::types::LiquidationError;

use super::linear::{PositionTerms, position_terms, validate_linear_params};
use super::{LinearPositionParams, LiquidationPriceResult, short_price_to_tick};

const OVERFLOW: LiquidationError = LiquidationError::ArithmeticOverflow;

/// One bracket of a progressive maintenance margin schedule.
///
/// The rate applies only to the part of the notional above `notional_floor` and up to the floor of
/// the next tier, so maintenance margin is continuous at every boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MaintenanceMarginTier {
    /// Position notional in quote quanta at which this tier starts (`0` for the first tier).
    pub notional_floor: u128,
    /// Maintenance margin rate numerator (`>= 0`) over [`TieredLinearPositionParams::rate_den`].
    pub maintenance_rate_num: i128,
}

/// Parameters for a linear derivative contract whose maintenance margin follows a tier table.
///
/// All rates share `rate_den`. Choose a common multiple of the individual denominators to keep every
/// rate exact: `1/30` and `1/20` are `2` and `3` over `60`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TieredLinearPositionParams<'a> {
    /// Signed contracts in lots (`> 0` long, `< 0` short).
    pub quantity_lots: i64,
    /// Lot size (`>= 1`).
    pub lot_size: u64,
    /// Contract multiplier numerator (`>= 1`).
    pub contract_num: i128,
    /// Contract multiplier denominator (`>= 1`).
    pub contract_den: i128,
    /// Entry price in integer ticks (`>= 1`).
    pub entry_price_ticks: u128,
    /// Allocated collateral / cross buffer in quote quanta (signed).
    pub allocated_collateral: i128,
    /// Maintenance tiers: first floor `0`, floors strictly increasing, rates non-decreasing.
    pub tiers: &'a [MaintenanceMarginTier],
    /// Taker liquidation fee rate numerator (`>= 0`).
    pub fee_rate_num: i128,
    /// Denominator shared by the fee and every tier rate (`>= 1`).
    pub rate_den: i128,
    /// Price tick size (`>= 1`).
    pub tick_size: u128,
}

impl TieredLinearPositionParams<'_> {
    const fn with_flat_rate(&self, maintenance_rate_num: i128) -> LinearPositionParams {
        LinearPositionParams {
            quantity_lots: self.quantity_lots,
            lot_size: self.lot_size,
            contract_num: self.contract_num,
            contract_den: self.contract_den,
            entry_price_ticks: self.entry_price_ticks,
            allocated_collateral: self.allocated_collateral,
            maintenance_rate_num,
            fee_rate_num: self.fee_rate_num,
            rate_den: self.rate_den,
            tick_size: self.tick_size,
        }
    }
}

/// Checks the table shape and returns its highest (last) rate.
fn validate_tiers(tiers: &[MaintenanceMarginTier]) -> Result<i128, &'static str> {
    let (Some(first), Some(last)) = (tiers.first(), tiers.last()) else {
        return Err("tiers must not be empty");
    };
    if first.notional_floor != 0 {
        return Err("first tier must start at zero notional");
    }
    if first.maintenance_rate_num < 0 {
        return Err("tier rates must be non-negative");
    }
    for pair in tiers.windows(2) {
        if pair[1].notional_floor <= pair[0].notional_floor {
            return Err("tier floors must be strictly increasing");
        }
        if pair[1].maintenance_rate_num < pair[0].maintenance_rate_num {
            return Err("tier rates must be non-decreasing");
        }
    }
    Ok(last.maintenance_rate_num)
}

/// Returns `(rate_num, deduction)` of the tier containing the long liquidation notional, where
/// maintenance inside the tier is `rate * notional - deduction`.
///
/// The liquidation notional is at or above boundary `b` iff
/// `b * (1 - m - f) + deduction <= target`. Every term is non-negative, so an overflow on the left
/// proves that the boundary lies above `target`, which fits in 256 bits.
fn select_long_tier(p: &TieredLinearPositionParams<'_>, target: U256) -> (i128, U256) {
    let mut rate = p.tiers[0].maintenance_rate_num;
    let mut deduction = U256::ZERO;
    for tier in &p.tiers[1..] {
        let boundary = U256::mul_u128(tier.notional_floor, p.contract_den as u128);
        let step = (tier.maintenance_rate_num - rate) as u128;
        let factor = (p.rate_den - tier.maintenance_rate_num - p.fee_rate_num) as u128;
        let Some(next_deduction) = boundary
            .mul_u256_u128(step)
            .and_then(|v| deduction.checked_add(v))
        else {
            break;
        };
        let reached = boundary
            .mul_u256_u128(factor)
            .and_then(|v| v.checked_add(next_deduction))
            .is_some_and(|needed| needed <= target);
        if !reached {
            break;
        }
        rate = tier.maintenance_rate_num;
        deduction = next_deduction;
    }
    (rate, deduction)
}

/// Short counterpart of [`select_long_tier`].
///
/// The liquidation notional is at or above boundary `b` iff `b * (1 + f) + mm(b) <= target`, with
/// `mm(b)` the maintenance accumulated over the tiers below `b`. Overflow on the left again proves
/// that the boundary is not reached.
fn select_short_tier(
    p: &TieredLinearPositionParams<'_>,
    target: U256,
) -> Result<(i128, U256), LiquidationError> {
    let fee_factor = p.rate_den.checked_add(p.fee_rate_num).ok_or(OVERFLOW)? as u128;
    let mut current = p.tiers[0];
    let mut margin_at_floor = U256::ZERO;
    for tier in &p.tiers[1..] {
        let width = tier.notional_floor - current.notional_floor;
        let Some(next_margin) = U256::mul_u128(width, p.contract_den as u128)
            .mul_u256_u128(current.maintenance_rate_num as u128)
            .and_then(|v| margin_at_floor.checked_add(v))
        else {
            break;
        };
        let reached = U256::mul_u128(tier.notional_floor, p.contract_den as u128)
            .mul_u256_u128(fee_factor)
            .and_then(|v| v.checked_add(next_margin))
            .is_some_and(|needed| needed <= target);
        if !reached {
            break;
        }
        current = *tier;
        margin_at_floor = next_margin;
    }
    let deduction = U256::mul_u128(current.notional_floor, p.contract_den as u128)
        .mul_u256_u128(current.maintenance_rate_num as u128)
        .and_then(|v| v.checked_sub(margin_at_floor))
        .ok_or(OVERFLOW)?;
    Ok((current.maintenance_rate_num, deduction))
}

/// Computes the exact linear liquidation price under a progressive maintenance tier table, using the
/// tier that corresponds to the position notional **at the liquidation price**.
///
/// Rounding is conservative, as in [`linear_liquidation_price`](super::linear_liquidation_price)
/// (long **UP** to tick, short **DOWN** to tick): the returned price is the last grid price, moving
/// away from entry, at which collateral still covers maintenance plus fee. The exception is a short
/// whose exact price is below one tick: it is already liquidatable at any positive tick, and the
/// result is `tick_size`. With a single tier the result is identical to that function. Runs in
/// `O(tiers)` without allocating.
///
/// An invalid table, or a top tier with `1 - m - f <= 0`, gives
/// [`LiquidationPriceResult::InvalidParameters`].
///
/// # Errors
/// Returns [`LiquidationError::ArithmeticOverflow`] on overflow outside representable ticks.
pub fn linear_liquidation_price_tiered(
    params: &TieredLinearPositionParams<'_>,
) -> Result<LiquidationPriceResult, LiquidationError> {
    let top_rate = match validate_tiers(params.tiers) {
        Ok(rate) => rate,
        Err(msg) => return Ok(LiquidationPriceResult::InvalidParameters(msg)),
    };
    let flat = params.with_flat_rate(top_rate);
    if let Err(msg) = validate_linear_params(&flat, true) {
        return Ok(LiquidationPriceResult::InvalidParameters(msg));
    }
    let (qm, target) = match position_terms(&flat)? {
        PositionTerms::Resolved(result) => return Ok(result),
        PositionTerms::Solve { qm, scaled_num } => (qm, scaled_num),
    };

    let price = if params.quantity_lots > 0 {
        let (rate, deduction) = select_long_tier(params, target);
        let num = target.checked_sub(deduction).ok_or(OVERFLOW)?;
        let factor = (params.rate_den - rate - params.fee_rate_num) as u128;
        let den = qm.mul_u256_u128(factor).ok_or(OVERFLOW)?;
        ceil_to_tick(num, den, params.tick_size)?
    } else {
        let (rate, deduction) = select_short_tier(params, target)?;
        let num = target.checked_add(deduction).ok_or(OVERFLOW)?;
        let factor = params
            .rate_den
            .checked_add(rate)
            .and_then(|v| v.checked_add(params.fee_rate_num))
            .ok_or(OVERFLOW)? as u128;
        let den = qm.mul_u256_u128(factor).ok_or(OVERFLOW)?;
        short_price_to_tick(num, den, params.tick_size)?
    };
    Ok(LiquidationPriceResult::Found(price))
}

/// Computes the single-instrument `Cross` liquidation price under a tier table, holding other
/// positions fixed (`available_cross_buffer = account_collateral - other_positions_mm`).
/// `params.allocated_collateral` is replaced by that buffer.
///
/// # Errors
/// Returns [`LiquidationError::ArithmeticOverflow`] if the buffer overflows, and propagates overflow
/// from [`linear_liquidation_price_tiered`].
#[inline]
pub fn linear_liquidation_price_tiered_cross_ceteris_paribus(
    mut params: TieredLinearPositionParams<'_>,
    account_collateral: i128,
    other_positions_mm: i128,
) -> Result<LiquidationPriceResult, LiquidationError> {
    params.allocated_collateral = account_collateral
        .checked_sub(other_positions_mm)
        .ok_or(OVERFLOW)?;
    linear_liquidation_price_tiered(&params)
}
