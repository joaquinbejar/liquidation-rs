use crate::math::{U256, ceil_to_tick};
use crate::types::LiquidationError;

use super::{LiquidationPriceResult, short_price_to_tick, validate_effective_rate_sum};

/// Parameters for an inverse derivative contract (`coin`-margined).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InversePositionParams {
    /// Absolute quote notional `N = |Q_c| * M` (`>= 1`).
    pub notional_units: u128,
    /// Entry price in integer ticks (`>= 1`).
    pub entry_price_ticks: u128,
    /// True if long, false if short.
    pub is_long: bool,
    /// Coin collateral numerator `C_coin = coin_num / coin_den` (signed).
    pub coin_collateral_num: i128,
    /// Coin collateral denominator (`>= 1`).
    pub coin_collateral_den: i128,
    /// Maintenance margin rate numerator (`>= 0`).
    pub maintenance_rate_num: i128,
    /// Taker liquidation fee rate numerator (`>= 0`).
    pub fee_rate_num: i128,
    /// Shared rate denominator (`>= 1`).
    pub rate_den: i128,
    /// Price tick size (`>= 1`).
    pub tick_size: u128,
}

const fn validate_inverse_params(
    p: &InversePositionParams,
    include_mm: bool,
) -> Result<(), &'static str> {
    if p.notional_units == 0 || p.entry_price_ticks == 0 || p.tick_size == 0 {
        return Err("notional_units, entry_price_ticks, and tick_size must be positive");
    }
    if p.coin_collateral_den <= 0 || p.rate_den <= 0 {
        return Err("coin_collateral_den and rate_den must be positive");
    }
    if p.maintenance_rate_num < 0 || p.fee_rate_num < 0 {
        return Err("maintenance and fee rates must be non-negative");
    }
    validate_effective_rate_sum(
        p.rate_den,
        p.maintenance_rate_num,
        p.fee_rate_num,
        include_mm,
    )
}

fn inverse_price_core(
    p: &InversePositionParams,
    include_mm: bool,
) -> Result<LiquidationPriceResult, LiquidationError> {
    if let Err(msg) = validate_inverse_params(p, include_mm) {
        return Ok(LiquidationPriceResult::InvalidParameters(msg));
    }
    let m_num = if include_mm {
        p.maintenance_rate_num
    } else {
        0
    };
    let n_c = U256::mul_u128(p.notional_units, p.coin_collateral_den as u128);
    let c_p0 = U256::mul_u128(p.coin_collateral_num.unsigned_abs(), p.entry_price_ticks);

    // D_scaled = N * c_den +/- C_num * P_0
    let (d_scaled, rate_factor) = if p.is_long {
        let d_scaled = if p.coin_collateral_num >= 0 {
            n_c.checked_add(c_p0)
                .ok_or(LiquidationError::ArithmeticOverflow)?
        } else {
            if n_c <= c_p0 {
                return Ok(LiquidationPriceResult::InvalidParameters(
                    "negative coin collateral exceeds entry coin value",
                ));
            }
            n_c.checked_sub(c_p0)
                .ok_or(LiquidationError::ArithmeticOverflow)?
        };
        let factor = p
            .rate_den
            .checked_add(m_num)
            .and_then(|v| v.checked_add(p.fee_rate_num))
            .ok_or(LiquidationError::ArithmeticOverflow)? as u128;
        (d_scaled, factor)
    } else {
        let d_scaled = if p.coin_collateral_num >= 0 {
            if n_c <= c_p0 {
                return Ok(LiquidationPriceResult::Unliquidatable);
            }
            n_c.checked_sub(c_p0)
                .ok_or(LiquidationError::ArithmeticOverflow)?
        } else {
            n_c.checked_add(c_p0)
                .ok_or(LiquidationError::ArithmeticOverflow)?
        };
        let factor = (p.rate_den - m_num - p.fee_rate_num) as u128;
        (d_scaled, factor)
    };

    // Numerator = N * factor * P_0 * c_den
    let n_factor = U256::mul_u128(p.notional_units, rate_factor);
    let num = n_factor
        .mul_u256_u128(p.entry_price_ticks)
        .and_then(|v| v.mul_u256_u128(p.coin_collateral_den as u128))
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let den = d_scaled
        .mul_u256_u128(p.rate_den as u128)
        .ok_or(LiquidationError::ArithmeticOverflow)?;

    let price = if p.is_long {
        ceil_to_tick(num, den, p.tick_size)?
    } else {
        short_price_to_tick(num, den, p.tick_size)?
    };
    Ok(LiquidationPriceResult::Found(price))
}

/// Computes exact inverse contract bankruptcy price (`m = 0`, `1 - f > 0` validated), rounded conservatively
/// (long **UP** to tick, short **DOWN** to tick). A short price is never below one tick: `tick_size`
/// is returned when the exact price is lower, and the short is already bankrupt at any positive tick.
///
/// # Errors
/// Returns [`LiquidationError::ArithmeticOverflow`] on 256-bit overflow.
pub fn inverse_bankruptcy_price(
    params: &InversePositionParams,
) -> Result<LiquidationPriceResult, LiquidationError> {
    inverse_price_core(params, false)
}

/// Computes exact inverse contract liquidation price (`1 - m - f > 0` validated), rounded conservatively
/// (long **UP** to tick, short **DOWN** to tick). Returns [`LiquidationPriceResult::Unliquidatable`]
/// for a short when coin collateral covers the full short notional. A short price is never below one
/// tick: `tick_size` is returned when the exact price is lower, and the short is already liquidatable
/// at any positive tick.
///
/// # Errors
/// Returns [`LiquidationError::ArithmeticOverflow`] on 256-bit overflow.
pub fn inverse_liquidation_price(
    params: &InversePositionParams,
) -> Result<LiquidationPriceResult, LiquidationError> {
    inverse_price_core(params, true)
}
