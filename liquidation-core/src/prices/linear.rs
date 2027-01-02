use crate::math::{U256, ceil_to_tick};
use crate::types::LiquidationError;

use super::{LiquidationPriceResult, short_price_to_tick, validate_effective_rate_sum};

/// Parameters for a linear derivative contract (`Isolated` or buffer-allocated).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LinearPositionParams {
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
    /// Maintenance margin rate numerator (`>= 0`).
    pub maintenance_rate_num: i128,
    /// Taker liquidation fee rate numerator (`>= 0`).
    pub fee_rate_num: i128,
    /// Shared rate denominator (`>= 1`).
    pub rate_den: i128,
    /// Price tick size (`>= 1`).
    pub tick_size: u128,
}

pub(super) const fn validate_linear_params(
    p: &LinearPositionParams,
    include_mm: bool,
) -> Result<(), &'static str> {
    if p.quantity_lots == 0 {
        return Err("quantity_lots must be non-zero");
    }
    if p.lot_size == 0 || p.tick_size == 0 || p.entry_price_ticks == 0 {
        return Err("lot_size, tick_size, and entry_price_ticks must be positive");
    }
    if p.contract_num <= 0 || p.contract_den <= 0 {
        return Err("contract multiplier must be positive");
    }
    if p.rate_den <= 0 || p.maintenance_rate_num < 0 || p.fee_rate_num < 0 {
        return Err("rates must be non-negative with positive rate_den");
    }
    validate_effective_rate_sum(
        p.rate_den,
        p.maintenance_rate_num,
        p.fee_rate_num,
        include_mm,
    )
}

/// Rate-independent part of the liquidation equation, shared by the flat and tiered solvers.
pub(super) enum PositionTerms {
    /// Collateral alone decides the result.
    Resolved(LiquidationPriceResult),
    /// Solve `qm * price * (1 -/+ rates) = scaled_num / rate_den`.
    Solve {
        /// Notional per price tick, scaled by `contract_den`.
        qm: U256,
        /// Entry notional net of collateral, scaled by `contract_den * rate_den`.
        scaled_num: U256,
    },
}

/// Computes [`PositionTerms`] for already validated parameters.
#[inline]
pub(super) fn position_terms(p: &LinearPositionParams) -> Result<PositionTerms, LiquidationError> {
    let abs_qty = u128::from(p.quantity_lots.unsigned_abs());
    let units = abs_qty
        .checked_mul(u128::from(p.lot_size))
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    // Scaled position notional = units * contract_num * entry_price_ticks / contract_den
    let qm = U256::mul_u128(units, p.contract_num as u128);
    let qm_p0 = qm
        .mul_u256_u128(p.entry_price_ticks)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let col_mag = U256::mul_u128(
        p.allocated_collateral.unsigned_abs(),
        p.contract_den as u128,
    );

    let is_long = p.quantity_lots > 0;
    let num = if is_long {
        if p.allocated_collateral >= 0 {
            if qm_p0 <= col_mag {
                return Ok(PositionTerms::Resolved(
                    LiquidationPriceResult::Unliquidatable,
                ));
            }
            qm_p0
                .checked_sub(col_mag)
                .ok_or(LiquidationError::ArithmeticOverflow)?
        } else {
            qm_p0
                .checked_add(col_mag)
                .ok_or(LiquidationError::ArithmeticOverflow)?
        }
    } else if p.allocated_collateral >= 0 {
        qm_p0
            .checked_add(col_mag)
            .ok_or(LiquidationError::ArithmeticOverflow)?
    } else {
        // Negative allocated collateral reduces short proceeds cushion. Once it uses up the entry
        // notional, the short is already liquidatable at any positive tick.
        if qm_p0 <= col_mag {
            return Ok(PositionTerms::Resolved(LiquidationPriceResult::Found(
                p.tick_size,
            )));
        }
        qm_p0
            .checked_sub(col_mag)
            .ok_or(LiquidationError::ArithmeticOverflow)?
    };

    let scaled_num = num
        .mul_u256_u128(p.rate_den as u128)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    Ok(PositionTerms::Solve { qm, scaled_num })
}

fn linear_price_core(
    p: &LinearPositionParams,
    include_mm: bool,
) -> Result<LiquidationPriceResult, LiquidationError> {
    if let Err(msg) = validate_linear_params(p, include_mm) {
        return Ok(LiquidationPriceResult::InvalidParameters(msg));
    }
    let m_num = if include_mm {
        p.maintenance_rate_num
    } else {
        0
    };
    let (qm, scaled_num) = match position_terms(p)? {
        PositionTerms::Resolved(result) => return Ok(result),
        PositionTerms::Solve { qm, scaled_num } => (qm, scaled_num),
    };
    let is_long = p.quantity_lots > 0;
    let factor = if is_long {
        (p.rate_den - m_num - p.fee_rate_num) as u128
    } else {
        p.rate_den
            .checked_add(m_num)
            .and_then(|v| v.checked_add(p.fee_rate_num))
            .ok_or(LiquidationError::ArithmeticOverflow)? as u128
    };
    let den = qm
        .mul_u256_u128(factor)
        .ok_or(LiquidationError::ArithmeticOverflow)?;

    let price = if is_long {
        ceil_to_tick(scaled_num, den, p.tick_size)?
    } else {
        short_price_to_tick(scaled_num, den, p.tick_size)?
    };
    Ok(LiquidationPriceResult::Found(price))
}

/// Computes exact linear bankruptcy price (`m = 0`, `1 - f > 0` validated), rounded conservatively
/// (long **UP** to tick, short **DOWN** to tick). A short price is never below one tick: `tick_size`
/// is returned when the exact price is lower, and the short is already bankrupt at any positive tick.
///
/// # Errors
/// Returns [`LiquidationError::ArithmeticOverflow`] only if intermediate 256-bit math overflows `u128` ticks.
pub fn linear_bankruptcy_price(
    params: &LinearPositionParams,
) -> Result<LiquidationPriceResult, LiquidationError> {
    linear_price_core(params, false)
}

/// Computes exact linear liquidation price (`1 - m - f > 0` validated), rounded conservatively
/// (long **UP** to tick, short **DOWN** to tick). Returns [`LiquidationPriceResult::Unliquidatable`]
/// instead of clamping to `0` when a long cannot reach liquidation. A short price is never below one
/// tick: `tick_size` is returned when the exact price is lower, and the short is already liquidatable
/// at any positive tick.
///
/// # Errors
/// Returns [`LiquidationError::ArithmeticOverflow`] on overflow outside representable ticks.
pub fn linear_liquidation_price(
    params: &LinearPositionParams,
) -> Result<LiquidationPriceResult, LiquidationError> {
    linear_price_core(params, true)
}

/// Computes single-instrument `Cross` linear liquidation price using an explicit `available_cross_buffer`
/// (ADR 0003 §3.C Option B).
///
/// # Errors
/// Propagates overflow from [`linear_liquidation_price`].
#[inline]
pub fn linear_liquidation_price_cross(
    mut params: LinearPositionParams,
    available_cross_buffer: i128,
) -> Result<LiquidationPriceResult, LiquidationError> {
    params.allocated_collateral = available_cross_buffer;
    linear_liquidation_price(&params)
}

/// Computes single-instrument `Cross` linear liquidation price holding other positions fixed
/// (`available_cross_buffer = account_collateral - other_positions_mm`, ADR 0003 §3.C).
///
/// # Errors
/// Returns [`LiquidationError::ArithmeticOverflow`] if `account_collateral - other_positions_mm` overflows.
#[inline]
pub fn linear_liquidation_price_cross_ceteris_paribus(
    params: LinearPositionParams,
    account_collateral: i128,
    other_positions_mm: i128,
) -> Result<LiquidationPriceResult, LiquidationError> {
    let buffer = account_collateral
        .checked_sub(other_positions_mm)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    linear_liquidation_price_cross(params, buffer)
}
