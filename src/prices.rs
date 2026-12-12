//! Exact fixed-point analytical liquidation and bankruptcy prices (ADR 0003 §3).
//!
//! Supports linear contracts, inverse contracts, `Cross` buffer / ceteris-paribus helpers,
//! and strictly guarded single-leg short option bisection.

use crate::math::{U256, ceil_to_tick, floor_to_tick};
use crate::traits::{MarginModel, MonotonicityGuarantee, MonotonicityQuery, PredicateContext};
use crate::types::{AccountSnapshot, CloseoutTarget, LiquidationError, PositionSnapshot};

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

/// Parameters for restricted single-leg short option liquidation price bisection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OptionLiqParams {
    /// Option instrument identifier.
    pub instrument_id: u64,
    /// True for a short call (monotonically worse upward), false for a short put (worse downward).
    pub is_call: bool,
    /// Lower search index bound in ticks.
    pub index_lo_ticks: u128,
    /// Upper search index bound in ticks.
    pub index_hi_ticks: u128,
    /// Underlying index tick step (`>= 1`).
    pub tick_size: u128,
    /// Taker fee numerator (`>= 0`).
    pub taker_fee_num: i128,
    /// Taker fee denominator (`>= 1`).
    pub taker_fee_den: i128,
    /// Maximum bisection evaluations before returning [`LiquidationPriceResult::BudgetExhausted`].
    pub max_search_evals: u32,
}

const fn validate_effective_rate_sum(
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

const fn validate_linear_params(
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
                return Ok(LiquidationPriceResult::Unliquidatable);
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
        // Negative allocated collateral reduces short proceeds cushion.
        if qm_p0 <= col_mag {
            return Ok(LiquidationPriceResult::Found(p.tick_size));
        }
        qm_p0
            .checked_sub(col_mag)
            .ok_or(LiquidationError::ArithmeticOverflow)?
    };

    let scaled_num = num
        .mul_u256_u128(p.rate_den as u128)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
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
        floor_to_tick(scaled_num, den, p.tick_size)?
    };
    Ok(LiquidationPriceResult::Found(price))
}

/// Computes exact linear bankruptcy price (`m = 0`, `1 - f > 0` validated), rounded conservatively
/// (long **UP** to tick, short **DOWN** to tick).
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
/// instead of clamping to `0` when a long cannot reach liquidation.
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
        floor_to_tick(num, den, p.tick_size)?
    };
    Ok(LiquidationPriceResult::Found(price))
}

/// Computes exact inverse contract bankruptcy price (`m = 0`, `1 - f > 0` validated), rounded conservatively
/// (long **UP** to tick, short **DOWN** to tick).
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
/// for a short when coin collateral covers the full short notional.
///
/// # Errors
/// Returns [`LiquidationError::ArithmeticOverflow`] on 256-bit overflow.
pub fn inverse_liquidation_price(
    params: &InversePositionParams,
) -> Result<LiquidationPriceResult, LiquidationError> {
    inverse_price_core(params, true)
}

/// Restricted bounded monotone bisection for a **single short option leg** (ADR 0003 §3.D).
///
/// Multi-leg Cross or Portfolio option books, long options, or domains where
/// [`MarginModel::monotone_domain`] returns [`MonotonicityGuarantee::NotGuaranteed`] return
/// [`LiquidationPriceResult::UnsupportedNonMonotone`] immediately without bisecting.
///
/// Aligns `[index_lo_ticks, index_hi_ticks]` **inward** to multiples of `tick_size` so only
/// executable grid points within the caller's interval are queried. If no multiple of
/// `tick_size` lies within `[index_lo_ticks, index_hi_ticks]`, returns
/// [`LiquidationPriceResult::NoCrossingProven`] immediately without invoking
/// `is_underwater_at_index`.
///
/// # Errors
/// Propagates typed [`LiquidationError`] from `is_underwater_at_index` (never masked as `BudgetExhausted`).
pub fn option_liquidation_price<M, F>(
    model: &M,
    snapshot: &AccountSnapshot,
    positions: &[PositionSnapshot],
    params: &OptionLiqParams,
    mut is_underwater_at_index: F,
) -> Result<LiquidationPriceResult, LiquidationError>
where
    M: MarginModel + ?Sized,
    F: FnMut(u128) -> Result<bool, LiquidationError>,
{
    if params.tick_size == 0 || params.max_search_evals == 0 || params.taker_fee_den <= 0 {
        return Ok(LiquidationPriceResult::InvalidParameters(
            "tick_size, max_search_evals, and taker_fee_den must be positive",
        ));
    }
    if params.taker_fee_num < 0 {
        return Ok(LiquidationPriceResult::InvalidParameters(
            "taker_fee_num must be non-negative",
        ));
    }
    if params.index_lo_ticks > params.index_hi_ticks {
        return Ok(LiquidationPriceResult::InvalidParameters(
            "index_lo_ticks must be <= index_hi_ticks",
        ));
    }
    if positions.len() != 1
        || positions[0].instrument_id != params.instrument_id
        || positions[0].quantity_lots >= 0
    {
        return Ok(LiquidationPriceResult::UnsupportedNonMonotone);
    }

    let ctx = PredicateContext {
        snapshot,
        positions,
        target: CloseoutTarget::Maintenance,
        taker_fee_num: params.taker_fee_num,
        taker_fee_den: params.taker_fee_den,
        query: MonotonicityQuery::OptionLiquidationPrice {
            instrument_id: params.instrument_id,
            index_lo_ticks: params.index_lo_ticks,
            index_hi_ticks: params.index_hi_ticks,
        },
    };
    if model.monotone_domain(&ctx) != MonotonicityGuarantee::PredicateMonotone {
        return Ok(LiquidationPriceResult::UnsupportedNonMonotone);
    }

    let tick = params.tick_size;
    let rem_lo = params.index_lo_ticks % tick;
    let aligned_lo = if rem_lo == 0 {
        params.index_lo_ticks
    } else {
        let Some(v) = params.index_lo_ticks.checked_add(tick - rem_lo) else {
            return Ok(LiquidationPriceResult::NoCrossingProven);
        };
        v
    };
    let aligned_hi = params.index_hi_ticks - (params.index_hi_ticks % tick);
    if aligned_lo > aligned_hi {
        return Ok(LiquidationPriceResult::NoCrossingProven);
    }
    let lo = aligned_lo;
    let steps = (aligned_hi - aligned_lo) / tick;

    let mut evals = 0_u32;
    let mut eval = |tick_idx: u128| -> Result<Option<bool>, LiquidationError> {
        if evals >= params.max_search_evals {
            return Ok(None);
        }
        evals += 1;
        let price = lo
            .checked_add(tick_idx.saturating_mul(params.tick_size))
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        Ok(Some(is_underwater_at_index(price)?))
    };

    if params.is_call {
        // Call worsens as underlying rises: worst endpoint is upper bound `steps`.
        let Some(worst_breach) = eval(steps)? else {
            return Ok(LiquidationPriceResult::BudgetExhausted);
        };
        if !worst_breach {
            return Ok(LiquidationPriceResult::NoCrossingProven);
        }
        let mut left = 0_u128;
        let mut right = steps;
        while left < right {
            let mid = left + (right - left) / 2;
            let Some(breach) = eval(mid)? else {
                return Ok(LiquidationPriceResult::BudgetExhausted);
            };
            if breach {
                right = mid;
            } else {
                left = mid + 1;
            }
        }
        let ans = lo
            .checked_add(left.saturating_mul(params.tick_size))
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        Ok(LiquidationPriceResult::Found(ans))
    } else {
        // Put worsens as underlying falls: worst endpoint is lower bound `0`.
        let Some(worst_breach) = eval(0)? else {
            return Ok(LiquidationPriceResult::BudgetExhausted);
        };
        if !worst_breach {
            return Ok(LiquidationPriceResult::NoCrossingProven);
        }
        let mut left = 0_u128;
        let mut right = steps;
        while left < right {
            let mid = left + (right - left).div_ceil(2);
            let Some(breach) = eval(mid)? else {
                return Ok(LiquidationPriceResult::BudgetExhausted);
            };
            if breach {
                left = mid;
            } else {
                right = mid - 1;
            }
        }
        let ans = lo
            .checked_add(left.saturating_mul(params.tick_size))
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        Ok(LiquidationPriceResult::Found(ans))
    }
}
