use crate::types::LiquidationError;

use super::rounding::signed_from_parts;
use super::{RoundingMode, U256};

/// Signed 256-bit integer using sign-magnitude with canonical positive zero (`neg == false` when `mag == 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct I256 {
    /// Sign bit (`true` strictly negative).
    pub neg: bool,
    /// Unsigned magnitude.
    pub mag: U256,
}

impl Ord for I256 {
    #[inline]
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        match (self.neg, other.neg) {
            (true, false) => core::cmp::Ordering::Less,
            (false, true) => core::cmp::Ordering::Greater,
            (false, false) => self.mag.cmp(&other.mag),
            (true, true) => other.mag.cmp(&self.mag),
        }
    }
}

impl PartialOrd for I256 {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl I256 {
    /// Constant `0`.
    pub const ZERO: Self = Self {
        neg: false,
        mag: U256::ZERO,
    };

    /// Constructs canonical [`I256`] from `(neg, mag)`.
    #[inline]
    #[must_use]
    pub const fn from_parts(neg: bool, mag: U256) -> Self {
        Self {
            neg: neg && !mag.is_zero(),
            mag,
        }
    }

    /// Converts an `i128` into [`I256`] (handles `i128::MIN` without overflow).
    #[inline]
    #[must_use]
    pub const fn from_i128(v: i128) -> Self {
        Self::from_parts(v < 0, U256::from_u128(v.unsigned_abs()))
    }

    /// Negates `self`.
    #[inline]
    #[must_use]
    pub const fn negated(self) -> Self {
        Self::from_parts(!self.neg, self.mag)
    }

    /// Exact widening signed product `a * b` in [`I256`].
    #[inline]
    #[must_use]
    pub const fn mul_i128(a: i128, b: i128) -> Self {
        let neg = (a < 0) ^ (b < 0);
        let mag = U256::mul_u128(a.unsigned_abs(), b.unsigned_abs());
        Self::from_parts(neg, mag)
    }

    /// Checked signed addition.
    #[inline]
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        if self.neg == rhs.neg {
            let mag = self.mag.checked_add(rhs.mag)?;
            Some(Self::from_parts(self.neg, mag))
        } else {
            match self.mag.cmp(&rhs.mag) {
                core::cmp::Ordering::Greater => {
                    Some(Self::from_parts(self.neg, self.mag.checked_sub(rhs.mag)?))
                }
                core::cmp::Ordering::Less => {
                    Some(Self::from_parts(rhs.neg, rhs.mag.checked_sub(self.mag)?))
                }
                core::cmp::Ordering::Equal => Some(Self::ZERO),
            }
        }
    }

    /// Checked signed subtraction.
    #[inline]
    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        self.checked_add(rhs.negated())
    }

    /// Divides `self` by non-zero `d` using `mode`, returning `i128`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::DivisionByZero`] if `d == 0` or
    /// [`LiquidationError::ArithmeticOverflow`] if the rounded result falls outside `[i128::MIN, i128::MAX]`.
    pub fn div_round_i128(self, d: i128, mode: RoundingMode) -> Result<i128, LiquidationError> {
        if d == 0 {
            return Err(LiquidationError::DivisionByZero);
        }
        let result_neg = self.neg ^ (d < 0);
        let abs_d = d.unsigned_abs();
        let (q, r) = self.mag.div_rem_u128(abs_d)?;
        if q.hi != 0 {
            return Err(LiquidationError::ArithmeticOverflow);
        }
        let mut mag = q.lo;
        let round_away_from_zero = if r == 0 {
            false
        } else {
            match mode {
                RoundingMode::TowardZero => false,
                RoundingMode::Floor | RoundingMode::Down => result_neg,
                RoundingMode::Up => !result_neg,
                RoundingMode::HalfToEven => {
                    let half = abs_d / 2;
                    let odd_d = (abs_d & 1) == 1;
                    if r > half {
                        true
                    } else if r < half || odd_d {
                        false
                    } else {
                        (mag & 1) == 1
                    }
                }
            }
        };
        if round_away_from_zero {
            mag = mag
                .checked_add(1)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
        }
        signed_from_parts(result_neg, mag)
    }

    /// Rounds exact `(q, r)` quotient parts with sign `neg` and positive divisor `d` to `i128` using `mode`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::ArithmeticOverflow`] if the rounded magnitude falls outside
    /// `[i128::MIN, i128::MAX]`.
    #[inline]
    pub(crate) fn round_quotient_parts(
        neg: bool,
        q: U256,
        r: U256,
        d: U256,
        mode: RoundingMode,
    ) -> Result<i128, LiquidationError> {
        if q.hi != 0 {
            return Err(LiquidationError::ArithmeticOverflow);
        }
        let mut mag = q.lo;
        let round_away_from_zero = if r.is_zero() {
            false
        } else {
            match mode {
                RoundingMode::TowardZero => false,
                RoundingMode::Floor | RoundingMode::Down => neg,
                RoundingMode::Up => !neg,
                RoundingMode::HalfToEven => {
                    let half = U256 {
                        lo: (d.lo >> 1) | (d.hi << 127),
                        hi: d.hi >> 1,
                    };
                    let odd_d = (d.lo & 1) == 1;
                    match r.cmp(&half) {
                        core::cmp::Ordering::Greater => true,
                        core::cmp::Ordering::Less => false,
                        core::cmp::Ordering::Equal => !odd_d && ((mag & 1) == 1),
                    }
                }
            }
        };
        if round_away_from_zero {
            mag = mag
                .checked_add(1)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
        }
        signed_from_parts(neg, mag)
    }

    /// Divides `self` by positive `U256` divisor `d` using `mode`, returning `i128`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::DivisionByZero`] if `d == 0` or
    /// [`LiquidationError::ArithmeticOverflow`] if the rounded result falls outside `[i128::MIN, i128::MAX]`.
    pub fn div_round_u256(self, d: U256, mode: RoundingMode) -> Result<i128, LiquidationError> {
        if d.is_zero() {
            return Err(LiquidationError::DivisionByZero);
        }
        let (q, r) = self.mag.div_rem_u256(d)?;
        Self::round_quotient_parts(self.neg, q, r, d, mode)
    }
}
