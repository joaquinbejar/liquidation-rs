//! Regression tests for Round 2 math fix (#21):
//! - Normalized Knuth Algorithm D over 64-bit limbs in `U256::div_rem_u256` when `d.hi != 0`
//!   (3-limb and 4-limb divisors, where the quotient has at most 2 `u64` limbs).
//! - Bit-exact parity against a naive bit-serial reference oracle across 200k+ randomized cases
//!   plus adversarial edge cases (`qhat >= 2^64`, `qhat * v > u` add-back step, leading zeros,
//!   `U256::MAX`, and wide `ceil_to_tick`/`floor_to_tick` reachability).
//! - Performance verification confirming `d.hi != 0` Knuth D beats bit-serial division.

use std::hint::black_box;
use std::time::Instant;

use liquidation_rs::{I256, LiquidationError, RoundingMode, U256, ceil_to_tick, floor_to_tick};

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }

    fn u128(&mut self) -> u128 {
        (u128::from(self.next()) << 64) | u128::from(self.next())
    }
}

/// Naive 256-iteration bit-serial reference `U256` division (`n = q * d + r`, `r < d`).
fn naive_div_rem_u256(n: U256, d: U256) -> (U256, U256) {
    assert!(!d.is_zero());
    let mut q = U256::ZERO;
    let mut r = U256::ZERO;
    let mut bit_idx = 256_u32;
    while bit_idx > 0 {
        bit_idx -= 1;
        let carry = (r.hi >> 127) != 0;
        r = U256 {
            lo: r.lo << 1,
            hi: (r.hi << 1) | (r.lo >> 127),
        };
        let n_bit = if bit_idx < 128 {
            ((n.lo >> bit_idx) & 1) != 0
        } else {
            ((n.hi >> (bit_idx - 128)) & 1) != 0
        };
        if n_bit {
            r.lo |= 1;
        }
        q = U256 {
            lo: q.lo << 1,
            hi: (q.hi << 1) | (q.lo >> 127),
        };
        if carry || r >= d {
            r = U256 {
                lo: r.lo.wrapping_sub(d.lo),
                hi: r
                    .hi
                    .wrapping_sub(d.hi)
                    .wrapping_sub(u128::from(r.lo < d.lo)),
            };
            q.lo |= 1;
        }
    }
    (q, r)
}

fn u256_from_limbs(limbs: [u64; 4]) -> U256 {
    U256 {
        lo: (u128::from(limbs[1]) << 64) | u128::from(limbs[0]),
        hi: (u128::from(limbs[3]) << 64) | u128::from(limbs[2]),
    }
}

fn check_div_rem_case(n: U256, d: U256, label: &str) {
    let (ref_q, ref_r) = naive_div_rem_u256(n, d);
    let (q, r) = n.div_rem_u256(d).unwrap();
    assert_eq!(q, ref_q, "{label}: q mismatch n={n:?} d={d:?}");
    assert_eq!(r, ref_r, "{label}: r mismatch n={n:?} d={d:?}");
    assert!(r < d, "{label}: remainder not < d: n={n:?} d={d:?} r={r:?}");

    // Algebraic identity: q * d + r == n (verified via 256-bit multiplication when d.hi != 0 -> q.hi == 0).
    if d.hi != 0 {
        assert_eq!(q.hi, 0, "{label}: quotient hi must be 0 when d.hi != 0");
        let prod = d.mul_u256_u128(q.lo).expect("q * d must not overflow U256");
        let recomposed = prod
            .checked_add(r)
            .expect("q * d + r must not overflow U256");
        assert_eq!(recomposed, n, "{label}: q*d + r != n");
    }
}

#[test]
fn issue_21_r4_adversarial_3_and_4_limb_divisors() {
    let u256_max = U256 {
        lo: u128::MAX,
        hi: u128::MAX,
    };

    // Division by zero and ordering boundaries.
    assert_eq!(
        u256_max.div_rem_u256(U256::ZERO),
        Err(LiquidationError::DivisionByZero)
    );
    let d_3limb = u256_from_limbs([1, 2, 3, 0]);
    assert_eq!(
        U256::ZERO.div_rem_u256(d_3limb).unwrap(),
        (U256::ZERO, U256::ZERO)
    );
    assert_eq!(
        u256_from_limbs([0, 2, 3, 0]).div_rem_u256(d_3limb).unwrap(),
        (U256::ZERO, u256_from_limbs([0, 2, 3, 0]))
    );
    assert_eq!(
        d_3limb.div_rem_u256(d_3limb).unwrap(),
        (U256::ONE, U256::ZERO)
    );

    // Witness 1: 3-limb divisor triggering qhat >= 2^64 (specifically qhat == 2^64 + 1) at j = 0.
    let qhat_overflow_d = u256_from_limbs([1, u64::MAX, 1_u64 << 63, 0]);
    let qhat_overflow_n = u256_from_limbs([0, 0, 1_u64 << 63, 1_u64 << 63]);
    check_div_rem_case(qhat_overflow_n, qhat_overflow_d, "3-limb qhat == 2^64 + 1");

    // Variant with qhat == 2^64 at j = 0.
    let qhat_exact_2_64_d = u256_from_limbs([u64::MAX, u64::MAX, 1_u64 << 63, 0]);
    let qhat_exact_2_64_n = u256_from_limbs([0, u64::MAX, (1_u64 << 63) - 1, 1_u64 << 63]);
    check_div_rem_case(qhat_exact_2_64_n, qhat_exact_2_64_d, "3-limb qhat == 2^64");

    // Witness 2: 3-limb divisor triggering Step D6 add-back (qhat * v > u, borrow == true).
    // v = [u64::MAX, 1, 1 << 63], n = (2^64 - 1) * v - 2.
    let addback_3_d = u256_from_limbs([u64::MAX, 1, 1_u64 << 63, 0]);
    let addback_3_n =
        u256_from_limbs([u64::MAX, u64::MAX - 3, (1_u64 << 63) + 1, (1_u64 << 63) - 1]);
    check_div_rem_case(addback_3_n, addback_3_d, "3-limb add-back borrow");

    // Witness 3: 4-limb divisor with s = 63 triggering Step D6 add-back (qhat * v > u).
    // d = [u64::MAX, 0, 0, 1], n = (2^64 - 1) * d - 1.
    let addback_4_d = u256_from_limbs([u64::MAX, 0, 0, 1]);
    let addback_4_n = u256_from_limbs([0, u64::MAX - 1, 0, u64::MAX]);
    check_div_rem_case(addback_4_n, addback_4_d, "4-limb add-back borrow");

    // Leading-zero sweep across all s in 0..=63 for both 3-limb and 4-limb divisors,
    // including U256::MAX and boundary dividends.
    let mut edge_dividends = vec![
        u256_max,
        U256 {
            lo: 0,
            hi: u128::MAX,
        },
        U256 {
            lo: u128::MAX,
            hi: 1_u128 << 64,
        },
    ];
    for s in 0_u32..64 {
        let top_bit = 1_u64 << (63 - s);
        let d3_lo_top = u256_from_limbs([0, 0, top_bit, 0]);
        let d3_full_low = u256_from_limbs([u64::MAX, u64::MAX, top_bit | (top_bit - 1), 0]);
        let d4_lo_top = u256_from_limbs([0, 0, 0, top_bit]);
        let d4_full_low = u256_from_limbs([u64::MAX, u64::MAX, u64::MAX, top_bit | (top_bit - 1)]);

        edge_dividends.push(u256_from_limbs([0, 0, top_bit, 1]));
        edge_dividends.push(u256_from_limbs([u64::MAX - 1, 0, u64::MAX, top_bit]));

        for &d in &[d3_lo_top, d3_full_low, d4_lo_top, d4_full_low] {
            for &n in &edge_dividends {
                check_div_rem_case(n, d, "leading-zero edge");
            }
            // Also test n = k * d - 1 and n = k * d for k = 1, 2, u64::MAX.
            for k in [1_u128, 2, u64::MAX as u128] {
                if let Some(kd) = d.mul_u256_u128(k) {
                    check_div_rem_case(kd, d, "exact multiple");
                    if let Some(kd_minus_1) = kd.checked_sub(U256::ONE) {
                        check_div_rem_case(kd_minus_1, d, "multiple minus 1");
                    }
                }
            }
        }
    }
}

#[test]
fn issue_21_r4_randomized_parity_200k_wide_divisors() {
    let mut rng = XorShift64(0x517C_C1B7_2722_0A95);

    // 100,000 randomized 3-limb divisors (d3 == 0, d2 != 0), covering both 3-limb and 4-limb dividends.
    for i in 0..100_000_u32 {
        let shift = rng.range(0, 63) as u32;
        let d2 = (rng.next() | 1) >> shift;
        let d2 = if d2 == 0 { 1 } else { d2 };
        let d = u256_from_limbs([rng.next(), rng.next(), d2, 0]);

        let n = match i % 4 {
            // 3-limb dividend (n3 == 0).
            0 => u256_from_limbs([rng.next(), rng.next(), rng.next(), 0]),
            // 4-limb dividend with arbitrary top limb.
            1 => U256 {
                lo: rng.u128(),
                hi: rng.u128(),
            },
            // Near-maximum dividend with high-bit bias to exercise qhat >= 2^64.
            2 => u256_from_limbs([
                rng.next(),
                rng.next(),
                rng.next(),
                d2.wrapping_sub(rng.range(0, 3)),
            ]),
            // Near exact multiple (k * d +/- small) to stress add-back.
            _ => {
                let k = u128::from(rng.next()) | 1;
                let base = d.mul_u256_u128(k).unwrap_or(U256 {
                    lo: u128::MAX,
                    hi: u128::MAX,
                });
                base.checked_sub(U256::from_u128(u128::from(rng.range(0, 8))))
                    .unwrap_or(base)
            }
        };

        check_div_rem_case(n, d, "fuzz 3-limb");
    }

    // 100,000 randomized 4-limb divisors (d3 != 0) across all leading-zero shifts.
    for i in 0..100_000_u32 {
        let shift = rng.range(0, 63) as u32;
        let d3 = (rng.next() | 1) >> shift;
        let d3 = if d3 == 0 { 1 } else { d3 };
        let d = u256_from_limbs([rng.next(), rng.next(), rng.next(), d3]);

        let n = match i % 3 {
            0 => U256 {
                lo: rng.u128(),
                hi: rng.u128(),
            },
            1 => u256_from_limbs([
                rng.next(),
                rng.next(),
                rng.next(),
                u64::MAX - (rng.next() % 16),
            ]),
            _ => {
                let max_k = u64::MAX / d3.max(1);
                let k = u128::from(rng.range(1, max_k.max(1)));
                let base = d.mul_u256_u128(k).unwrap_or(U256 {
                    lo: u128::MAX,
                    hi: u128::MAX,
                });
                base.checked_sub(U256::from_u128(u128::from(rng.range(0, 8))))
                    .unwrap_or(base)
            }
        };

        check_div_rem_case(n, d, "fuzz 4-limb");
    }
}

#[test]
fn issue_21_r4_wide_rounding_and_tick_reachability() {
    // Reproduces R4 reachability: den = contract_den * n_shifted > 2^128 (e.g. 1e18 * 1e21 = 1e39).
    let contract_den: u128 = 1_000_000_000_000_000_000; // 1e18
    let n_shifted: u128 = 1_000_000_000_000_000_000_000; // 1e21
    let den = U256::mul_u128(contract_den, n_shifted);
    assert!(den.hi != 0, "expected den > 2^128");

    let num = den
        .mul_u256_u128(12_345)
        .unwrap()
        .checked_add(U256::from_u128(1))
        .unwrap();

    assert_eq!(floor_to_tick(num, den, 10).unwrap(), 12_340);
    assert_eq!(ceil_to_tick(num, den, 10).unwrap(), 12_350);

    // Verify div_round_u256 and I256::div_round_u256 parity against naive reference.
    let d_wide = u256_from_limbs([0x1234_5678_9ABC_DEF0, 0, 2, 0]); // even 3-limb divisor
    let half_d = U256 {
        lo: (d_wide.lo >> 1) | (d_wide.hi << 127),
        hi: d_wide.hi >> 1,
    };
    let even_q_tie = d_wide
        .mul_u256_u128(42)
        .unwrap()
        .checked_add(half_d)
        .unwrap();
    let odd_q_tie = d_wide
        .mul_u256_u128(43)
        .unwrap()
        .checked_add(half_d)
        .unwrap();

    assert_eq!(
        even_q_tie
            .div_round_u256(d_wide, RoundingMode::HalfToEven)
            .unwrap(),
        U256::from_u128(42)
    );
    assert_eq!(
        odd_q_tie
            .div_round_u256(d_wide, RoundingMode::HalfToEven)
            .unwrap(),
        U256::from_u128(44)
    );
    assert_eq!(
        I256::from_parts(true, odd_q_tie)
            .div_round_u256(d_wide, RoundingMode::HalfToEven)
            .unwrap(),
        -44
    );
    assert_eq!(
        I256::from_parts(true, odd_q_tie)
            .div_round_u256(d_wide, RoundingMode::Floor)
            .unwrap(),
        -44
    );
    assert_eq!(
        I256::from_parts(true, odd_q_tie)
            .div_round_u256(d_wide, RoundingMode::Up)
            .unwrap(),
        -43
    );
}

#[test]
fn issue_21_r4_timing_drop_on_wide_divisors() {
    // Verify Knuth D on d.hi != 0 (3-limb and 4-limb divisors) is substantially faster
    // than the bit-serial fallback it replaced.
    let cases = [
        (
            u256_from_limbs([
                0xAAAA_BBBB_CCCC_DDDD,
                0x1111_2222_3333_4444,
                0x7777_8888,
                0x0F0F_0F0F,
            ]),
            u256_from_limbs([0x1234_5678_9ABC_DEF1, 0xFEDC_BA98_7654_3210, 0x0001_2345, 0]),
        ),
        (
            u256_from_limbs([
                0xFFFF_FFFF_0000_0001,
                0x8000_0000_0000_0001,
                0xDEAD_BEEF,
                0xCAFE_BABE,
            ]),
            u256_from_limbs([
                0x1111_2222_3333_4444,
                0x5555_6666_7777_8888,
                0x9999_AAAA,
                0x0000_0010,
            ]),
        ),
    ];

    const ITERS: u32 = 10_000;

    let t0 = Instant::now();
    let mut knuth_acc = 0_u128;
    for _ in 0..ITERS {
        for &(n, d) in &cases {
            let (q, r) = black_box(n).div_rem_u256(black_box(d)).unwrap();
            knuth_acc ^= q.lo ^ r.lo ^ r.hi;
        }
    }
    let knuth_elapsed = t0.elapsed();

    let t1 = Instant::now();
    let mut naive_acc = 0_u128;
    for _ in 0..ITERS {
        for &(n, d) in &cases {
            let (q, r) = naive_div_rem_u256(black_box(n), black_box(d));
            naive_acc ^= q.lo ^ r.lo ^ r.hi;
        }
    }
    let naive_elapsed = t1.elapsed();

    assert_eq!(knuth_acc, naive_acc);
    let ops = f64::from(ITERS) * 2.0;
    let knuth_ns = knuth_elapsed.as_secs_f64() * 1e9 / ops;
    let naive_ns = naive_elapsed.as_secs_f64() * 1e9 / ops;
    eprintln!(
        "d.hi != 0 div_rem_u256 timing: knuth={knuth_ns:.1} ns/op vs bit-serial={naive_ns:.1} ns/op ({:.1}x speedup)",
        naive_ns / knuth_ns
    );
    assert!(
        knuth_elapsed * 3 < naive_elapsed,
        "expected >= 3x speedup over bit-serial fallback, got knuth={knuth_ns:.1}ns naive={naive_ns:.1}ns"
    );
}
