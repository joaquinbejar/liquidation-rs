use crate::types::LiquidationError;

use super::RoundingMode;

/// Unsigned 256-bit integer represented as two little-endian `u128` limbs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct U256 {
    /// Low 128 bits.
    pub lo: u128,
    /// High 128 bits.
    pub hi: u128,
}

impl Ord for U256 {
    #[inline]
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        match self.hi.cmp(&other.hi) {
            core::cmp::Ordering::Equal => self.lo.cmp(&other.lo),
            ord => ord,
        }
    }
}

impl PartialOrd for U256 {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl U256 {
    /// Constant `0`.
    pub const ZERO: Self = Self { lo: 0, hi: 0 };
    /// Constant `1`.
    pub const ONE: Self = Self { lo: 1, hi: 0 };

    /// Wraps a `u128` into a [`U256`].
    #[inline]
    #[must_use]
    pub const fn from_u128(v: u128) -> Self {
        Self { lo: v, hi: 0 }
    }

    /// True if zero.
    #[inline]
    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.lo == 0 && self.hi == 0
    }

    /// Checked 256-bit addition.
    #[inline]
    pub const fn checked_add(self, rhs: Self) -> Option<Self> {
        let (lo, carry) = self.lo.overflowing_add(rhs.lo);
        let Some(hi) = self.hi.checked_add(rhs.hi) else {
            return None;
        };
        let Some(hi) = hi.checked_add(carry as u128) else {
            return None;
        };
        Some(Self { lo, hi })
    }

    /// Checked 256-bit subtraction.
    #[inline]
    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        let (lo, borrow) = self.lo.overflowing_sub(rhs.lo);
        let Some(hi) = self.hi.checked_sub(rhs.hi) else {
            return None;
        };
        let Some(hi) = hi.checked_sub(borrow as u128) else {
            return None;
        };
        Some(Self { lo, hi })
    }

    /// Exact widening product `a * b` in `U256` (infallible for any two `u128` inputs).
    #[inline]
    #[must_use]
    pub const fn mul_u128(a: u128, b: u128) -> Self {
        const MASK64: u128 = u64::MAX as u128;
        let a0 = a & MASK64;
        let a1 = a >> 64;
        let b0 = b & MASK64;
        let b1 = b >> 64;

        let p00 = a0 * b0;
        let p01 = a0 * b1;
        let p10 = a1 * b0;
        let p11 = a1 * b1;

        let (mid_sum, mid_carry) = p01.overflowing_add(p10);

        let (lo, c1) = p00.overflowing_add(mid_sum << 64);
        let hi = p11 + (mid_sum >> 64) + ((mid_carry as u128) << 64) + (c1 as u128);
        Self { lo, hi }
    }

    /// Multiplies `self` by `rhs`, returning `None` on 256-bit overflow.
    #[inline]
    pub const fn mul_u256_u128(self, rhs: u128) -> Option<Self> {
        let low = Self::mul_u128(self.lo, rhs);
        let high = Self::mul_u128(self.hi, rhs);
        if high.hi != 0 {
            return None;
        }
        let Some(hi) = low.hi.checked_add(high.lo) else {
            return None;
        };
        Some(Self { lo: low.lo, hi })
    }

    /// Normalized Knuth Algorithm D for 3-limb (`N = 3`) and 4-limb (`N = 4`) divisors
    /// over 64-bit limbs. Caller must guarantee `self >= d` and `d[N - 1] != 0`
    /// (and `d[3] == 0` when `N = 3`).
    #[inline]
    fn div_rem_knuth_wide<const N: usize>(n: [u64; 4], d: [u64; 4]) -> (Self, Self) {
        const BASE64: u128 = 1_u128 << 64;

        let s = d[N - 1].leading_zeros();
        let mut vn = [0_u64; 4];
        let mut u = [0_u64; 5];
        if s == 0 {
            vn = d;
            u[0] = n[0];
            u[1] = n[1];
            u[2] = n[2];
            u[3] = n[3];
        } else {
            let rs = 64 - s;
            vn[0] = d[0] << s;
            vn[1] = (d[1] << s) | (d[0] >> rs);
            vn[2] = (d[2] << s) | (d[1] >> rs);
            if N == 4 {
                vn[3] = (d[3] << s) | (d[2] >> rs);
            }
            u[0] = n[0] << s;
            u[1] = (n[1] << s) | (n[0] >> rs);
            u[2] = (n[2] << s) | (n[1] >> rs);
            u[3] = (n[3] << s) | (n[2] >> rs);
            u[4] = n[3] >> rs;
        }

        let v1 = u128::from(vn[N - 1]);
        let v2 = u128::from(vn[N - 2]);
        let m = usize::from(N == 3 && n[3] != 0);
        let mut q = [0_u64; 2];

        for j in (0..=m).rev() {
            let dividend_hi = (u128::from(u[j + N]) << 64) | u128::from(u[j + N - 1]);
            let u_next = u128::from(u[j + N - 2]);
            let mut qhat = dividend_hi / v1;
            let mut rhat = dividend_hi - qhat * v1;
            if qhat >= BASE64 {
                qhat = BASE64 - 1;
                rhat = dividend_hi - qhat * v1;
            }
            while rhat < BASE64 && qhat * v2 > ((rhat << 64) | u_next) {
                qhat -= 1;
                rhat += v1;
            }

            let mut mul_carry = 0_u128;
            let mut sub_borrow = 0_u64;
            for i in 0..N {
                let prod = qhat * u128::from(vn[i]) + mul_carry;
                let p_lo = prod as u64;
                mul_carry = prod >> 64;

                let (d1, b1) = u[j + i].overflowing_sub(p_lo);
                let (d2, b2) = d1.overflowing_sub(sub_borrow);
                u[j + i] = d2;
                sub_borrow = u64::from(b1 || b2);
            }
            let (d1, b1) = u[j + N].overflowing_sub(mul_carry as u64);
            let (d2, b2) = d1.overflowing_sub(sub_borrow);
            u[j + N] = d2;

            if b1 || b2 {
                qhat -= 1;
                let mut carry = 0_u64;
                for i in 0..N {
                    let (s1, c1) = u[j + i].overflowing_add(vn[i]);
                    let (s2, c2) = s1.overflowing_add(carry);
                    u[j + i] = s2;
                    carry = u64::from(c1 || c2);
                }
                u[j + N] = u[j + N].wrapping_add(carry);
            }
            q[j] = qhat as u64;
        }

        let mut r = [0_u64; 4];
        if s == 0 {
            r[..N].copy_from_slice(&u[..N]);
        } else {
            let ls = 64 - s;
            for i in 0..(N - 1) {
                r[i] = (u[i] >> s) | (u[i + 1] << ls);
            }
            r[N - 1] = u[N - 1] >> s;
        }

        let quo = Self {
            lo: (u128::from(q[1]) << 64) | u128::from(q[0]),
            hi: 0,
        };
        let rem = Self {
            lo: (u128::from(r[1]) << 64) | u128::from(r[0]),
            hi: (u128::from(r[3]) << 64) | u128::from(r[2]),
        };
        (quo, rem)
    }

    /// Exact 256-by-256 unsigned division with remainder (`n = q * d + r`, `0 <= r < d`).
    ///
    /// Delegates `d.hi == 0` to [`Self::div_rem_u128`], and uses normalized Knuth
    /// Algorithm D over 64-bit limbs for 3-limb and 4-limb divisors (`d.hi != 0`).
    ///
    /// # Errors
    /// Returns [`LiquidationError::DivisionByZero`] if `d == 0`.
    #[inline]
    pub fn div_rem_u256(self, d: Self) -> Result<(Self, Self), LiquidationError> {
        if d.is_zero() {
            return Err(LiquidationError::DivisionByZero);
        }
        match self.cmp(&d) {
            core::cmp::Ordering::Less => return Ok((Self::ZERO, self)),
            core::cmp::Ordering::Equal => return Ok((Self::ONE, Self::ZERO)),
            core::cmp::Ordering::Greater => {}
        }
        if d.hi == 0 {
            let (q, r) = self.div_rem_u128(d.lo)?;
            return Ok((q, Self::from_u128(r)));
        }

        let n = [
            self.lo as u64,
            (self.lo >> 64) as u64,
            self.hi as u64,
            (self.hi >> 64) as u64,
        ];
        let d_limbs = [
            d.lo as u64,
            (d.lo >> 64) as u64,
            d.hi as u64,
            (d.hi >> 64) as u64,
        ];
        let (q, r) = if d_limbs[3] != 0 {
            Self::div_rem_knuth_wide::<4>(n, d_limbs)
        } else {
            Self::div_rem_knuth_wide::<3>(n, d_limbs)
        };
        Ok((q, r))
    }

    /// Exact `U256 / u128` quotient and remainder (`n = q * d + r`, `0 <= r < d`).
    ///
    /// Uses native `u64`/`u128` fast paths when `self.hi == 0`, 4-by-1 limb division
    /// when `d <= u64::MAX`, and normalized Knuth Algorithm D over 64-bit limbs
    /// when `d > u64::MAX`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::DivisionByZero`] if `d == 0`.
    #[inline]
    pub fn div_rem_u128(self, d: u128) -> Result<(Self, u128), LiquidationError> {
        if d == 0 {
            return Err(LiquidationError::DivisionByZero);
        }
        if self.hi == 0 {
            if self.lo < d {
                return Ok((Self::ZERO, self.lo));
            }
            if self.lo <= u64::MAX as u128 && d <= u64::MAX as u128 {
                let n64 = self.lo as u64;
                let d64 = d as u64;
                let q64 = n64 / d64;
                let r64 = n64 - q64 * d64;
                return Ok((Self::from_u128(u128::from(q64)), u128::from(r64)));
            }
            let q = self.lo / d;
            let r = self.lo - q * d;
            return Ok((Self::from_u128(q), r));
        }

        if d <= u64::MAX as u128 {
            let n3 = u128::from((self.hi >> 64) as u64);
            let n2 = u128::from(self.hi as u64);
            let n1 = u128::from((self.lo >> 64) as u64);
            let n0 = u128::from(self.lo as u64);

            let q3 = n3 / d;
            let mut rem = n3 - q3 * d;

            let cur2 = (rem << 64) | n2;
            let q2 = cur2 / d;
            rem = cur2 - q2 * d;

            let cur1 = (rem << 64) | n1;
            let q1 = cur1 / d;
            rem = cur1 - q1 * d;

            let cur0 = (rem << 64) | n0;
            let q0 = cur0 / d;
            rem = cur0 - q0 * d;

            return Ok((
                Self {
                    hi: (q3 << 64) | q2,
                    lo: (q1 << 64) | q0,
                },
                rem,
            ));
        }

        // Normalized Knuth Algorithm D: 4-limb dividend by 2-limb divisor in base 2^64.
        const BASE64: u128 = 1_u128 << 64;
        const MASK64: u128 = u64::MAX as u128;

        let s = ((d >> 64) as u64).leading_zeros();
        let vn = d << s;
        let vn1 = (vn >> 64) as u64;
        let vn0 = vn as u64;
        let vn1_128 = u128::from(vn1);
        let vn0_128 = u128::from(vn0);

        let lo_shifted = self.lo << s;
        let mut u = [0_u64; 5];
        u[0] = lo_shifted as u64;
        u[1] = (lo_shifted >> 64) as u64;
        if s == 0 {
            u[2] = self.hi as u64;
            u[3] = (self.hi >> 64) as u64;
        } else {
            let hi_shifted = (self.hi << s) | (self.lo >> (128 - s));
            u[2] = hi_shifted as u64;
            u[3] = (hi_shifted >> 64) as u64;
            u[4] = (self.hi >> (128 - s)) as u64;
        }

        let mut q = [0_u64; 3];
        for j in (0..=2_usize).rev() {
            let dividend_hi = (u128::from(u[j + 2]) << 64) | u128::from(u[j + 1]);
            let mut qhat = dividend_hi / vn1_128;
            let mut rhat = dividend_hi - qhat * vn1_128;
            if qhat >= BASE64 {
                qhat = BASE64 - 1;
                rhat = dividend_hi - qhat * vn1_128;
            }
            while rhat < BASE64 && qhat * vn0_128 > ((rhat << 64) | u128::from(u[j])) {
                qhat -= 1;
                rhat += vn1_128;
            }

            let p0 = qhat * vn0_128;
            let p1 = qhat * vn1_128;
            let sub0 = p0 & MASK64;
            let mid = (p0 >> 64) + (p1 & MASK64);
            let sub1 = mid & MASK64;
            let sub2 = ((p1 >> 64) + (mid >> 64)) as u64;

            let sub_lo = (sub1 << 64) | sub0;
            let cur_lo = (u128::from(u[j + 1]) << 64) | u128::from(u[j]);
            let cur_hi = u[j + 2];

            let (new_lo, borrow_lo) = cur_lo.overflowing_sub(sub_lo);
            let (h1, b1) = cur_hi.overflowing_sub(sub2);
            let (new_hi, b2) = h1.overflowing_sub(u64::from(borrow_lo));

            if b1 || b2 {
                qhat -= 1;
                let (added_lo, c_lo) = new_lo.overflowing_add(vn);
                let added_hi = new_hi.wrapping_add(u64::from(c_lo));
                u[j] = added_lo as u64;
                u[j + 1] = (added_lo >> 64) as u64;
                u[j + 2] = added_hi;
            } else {
                u[j] = new_lo as u64;
                u[j + 1] = (new_lo >> 64) as u64;
                u[j + 2] = new_hi;
            }
            q[j] = qhat as u64;
        }

        let rem = ((u128::from(u[1]) << 64) | u128::from(u[0])) >> s;
        Ok((
            Self {
                hi: u128::from(q[2]),
                lo: (u128::from(q[1]) << 64) | u128::from(q[0]),
            },
            rem,
        ))
    }

    /// Divides `self` by positive `d` using `mode`, returning a `u128` quotient.
    ///
    /// # Errors
    /// Returns [`LiquidationError::DivisionByZero`] if `d == 0` or
    /// [`LiquidationError::ArithmeticOverflow`] if the rounded quotient exceeds `u128::MAX`.
    pub fn div_round_u128(self, d: u128, mode: RoundingMode) -> Result<u128, LiquidationError> {
        let (q, r) = self.div_rem_u128(d)?;
        if q.hi != 0 {
            return Err(LiquidationError::ArithmeticOverflow);
        }
        let mut quo = q.lo;
        let round_up = match mode {
            RoundingMode::Floor | RoundingMode::Down | RoundingMode::TowardZero => false,
            RoundingMode::Up => r != 0,
            RoundingMode::HalfToEven => {
                let half = d / 2;
                let odd_d = (d & 1) == 1;
                if r > half {
                    true
                } else if r < half || odd_d {
                    false
                } else {
                    (quo & 1) == 1
                }
            }
        };
        if round_up {
            quo = quo
                .checked_add(1)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
        }
        Ok(quo)
    }

    /// Exact `U256` division returning rounded `U256`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::DivisionByZero`] if `d == 0` or
    /// [`LiquidationError::ArithmeticOverflow`] on increment overflow.
    pub fn div_round_u256(self, d: Self, mode: RoundingMode) -> Result<Self, LiquidationError> {
        let (mut q, r) = self.div_rem_u256(d)?;
        let round_up = match mode {
            RoundingMode::Floor | RoundingMode::Down | RoundingMode::TowardZero => false,
            RoundingMode::Up => !r.is_zero(),
            RoundingMode::HalfToEven => {
                // Compare 2 * r against d using shift/LSB parity without overflow.
                let half = Self {
                    lo: (d.lo >> 1) | (d.hi << 127),
                    hi: d.hi >> 1,
                };
                let odd_d = (d.lo & 1) == 1;
                match r.cmp(&half) {
                    core::cmp::Ordering::Greater => true,
                    core::cmp::Ordering::Less => false,
                    core::cmp::Ordering::Equal => !odd_d && ((q.lo & 1) == 1),
                }
            }
        };
        if round_up {
            q = q
                .checked_add(Self::ONE)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
        }
        Ok(q)
    }
}
