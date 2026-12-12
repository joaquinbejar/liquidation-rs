use crate::types::LiquidationError;

use super::{I256, U256};

/// Explicit rounding mode for exact `U256`/`I256` division.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoundingMode {
    /// Round toward negative infinity (`floor`).
    Floor,
    /// Round toward positive infinity (`ceil`).
    Up,
    /// Alias for [`RoundingMode::Floor`] (round toward negative infinity).
    Down,
    /// Truncate fractional remainder toward zero.
    TowardZero,
    /// Round to nearest integer; ties round to an even quotient.
    HalfToEven,
}

/// Converts `(neg, mag)` safely to `i128`, preserving `i128::MIN`.
#[inline]
pub(crate) fn signed_from_parts(neg: bool, mag: u128) -> Result<i128, LiquidationError> {
    if mag == 0 {
        return Ok(0);
    }
    if neg {
        let min_mag = i128::MIN.unsigned_abs();
        if mag == min_mag {
            Ok(i128::MIN)
        } else if mag < min_mag {
            Ok(-(mag as i128))
        } else {
            Err(LiquidationError::ArithmeticOverflow)
        }
    } else if mag <= i128::MAX as u128 {
        Ok(mag as i128)
    } else {
        Err(LiquidationError::ArithmeticOverflow)
    }
}

/// Computes `(a * b) / d` with explicit [`RoundingMode`].
///
/// Uses a native `i128::checked_mul` fast path and falls back to exact wide [`I256`] when `a * b` exceeds `i128`.
///
/// # Errors
/// Returns [`LiquidationError::DivisionByZero`] if `d == 0` or
/// [`LiquidationError::ArithmeticOverflow`] if the final quotient exceeds `i128`.
#[inline]
pub fn mul_div_i128(
    a: i128,
    b: i128,
    d: i128,
    mode: RoundingMode,
) -> Result<i128, LiquidationError> {
    if d == 0 {
        return Err(LiquidationError::DivisionByZero);
    }
    if d == 1 {
        return a.checked_mul(b).ok_or(LiquidationError::ArithmeticOverflow);
    }
    if let Some(prod) = a.checked_mul(b)
        && prod != i128::MIN
    {
        let abs_d = d.unsigned_abs();
        let abs_prod = prod.unsigned_abs();
        let (q, r) = if abs_d == 1 {
            (abs_prod, 0)
        } else if abs_prod <= u64::MAX as u128 && abs_d <= u64::MAX as u128 {
            let p64 = abs_prod as u64;
            let d64 = abs_d as u64;
            let q64 = p64 / d64;
            (u128::from(q64), u128::from(p64 - q64 * d64))
        } else {
            let q = abs_prod / abs_d;
            (q, abs_prod - q * abs_d)
        };
        let result_neg = (prod < 0) ^ (d < 0);
        let bump = if r == 0 {
            false
        } else {
            match mode {
                RoundingMode::TowardZero => false,
                RoundingMode::Floor | RoundingMode::Down => result_neg,
                RoundingMode::Up => !result_neg,
                RoundingMode::HalfToEven => {
                    let half = abs_d / 2;
                    let odd_d = (abs_d & 1) == 1;
                    r > half || (r == half && !odd_d && (q & 1) == 1)
                }
            }
        };
        let mag = if bump {
            q.checked_add(1)
                .ok_or(LiquidationError::ArithmeticOverflow)?
        } else {
            q
        };
        return signed_from_parts(result_neg, mag);
    }
    I256::mul_i128(a, b).div_round_i128(d, mode)
}

/// Rounds ratio `num / den` **UP** (`ceil`) to the tick grid `tick_size`.
///
/// # Errors
/// Returns [`LiquidationError::DivisionByZero`] if `den == 0` or [`LiquidationError::InvalidParameters`]
/// if `tick_size == 0`, or [`LiquidationError::ArithmeticOverflow`] if the rounded tick exceeds `u128::MAX`.
pub fn ceil_to_tick(num: U256, den: U256, tick_size: u128) -> Result<u128, LiquidationError> {
    if tick_size == 0 {
        return Err(LiquidationError::InvalidParameters(
            "tick_size must be positive",
        ));
    }
    if den.is_zero() {
        return Err(LiquidationError::DivisionByZero);
    }
    if num.is_zero() {
        return Ok(0);
    }
    let step = den
        .mul_u256_u128(tick_size)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let ticks = num.div_round_u256(step, RoundingMode::Up)?;
    if ticks.hi != 0 {
        return Err(LiquidationError::ArithmeticOverflow);
    }
    ticks
        .lo
        .checked_mul(tick_size)
        .ok_or(LiquidationError::ArithmeticOverflow)
}

/// Rounds ratio `num / den` **DOWN** (`floor`) to the tick grid `tick_size`.
///
/// # Errors
/// Returns [`LiquidationError::DivisionByZero`] if `den == 0` or [`LiquidationError::InvalidParameters`]
/// if `tick_size == 0`, or [`LiquidationError::ArithmeticOverflow`] if the rounded tick exceeds `u128::MAX`.
pub fn floor_to_tick(num: U256, den: U256, tick_size: u128) -> Result<u128, LiquidationError> {
    if tick_size == 0 {
        return Err(LiquidationError::InvalidParameters(
            "tick_size must be positive",
        ));
    }
    if den.is_zero() {
        return Err(LiquidationError::DivisionByZero);
    }
    if num.is_zero() {
        return Ok(0);
    }
    let step = den
        .mul_u256_u128(tick_size)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let ticks = num.div_round_u256(step, RoundingMode::Floor)?;
    if ticks.hi != 0 {
        return Err(LiquidationError::ArithmeticOverflow);
    }
    ticks
        .lo
        .checked_mul(tick_size)
        .ok_or(LiquidationError::ArithmeticOverflow)
}
