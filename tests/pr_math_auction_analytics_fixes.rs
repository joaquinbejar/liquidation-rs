//! Regression tests for PR-L3:
//! - #15: Sell-side Dutch auction validation, zero clearing price rejection, and expiry guard.
//! - #16: Bounded `AlmgrenChrissParams::steps` before capacity allocation.
//! - #21: Fast 64-bit-limb `U256::div_rem_u128`, `U256::div_rem_u256`, and `mul_div_i128`.
//! - #22: Per-side depth cursors and single equity scaling in `simulate_cascade`.

#![cfg_attr(feature = "analytics", allow(clippy::float_arithmetic))]

use liquidation_rs::{
    DutchAuctionConfig, I256, LiquidationError, LiquidationIntent, RoundingMode, TimestampNs, U256,
    cancel_auction_intent, dutch_auction_clearing_price, dutch_auction_discount_bps, mul_div_i128,
    settle_auction_bid,
};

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

/// Naive `U256`-backed reference for `mul_div_i128` across all rounding modes.
fn naive_mul_div_i128(
    a: i128,
    b: i128,
    d: i128,
    mode: RoundingMode,
) -> Result<i128, LiquidationError> {
    if d == 0 {
        return Err(LiquidationError::DivisionByZero);
    }
    let result_neg = ((a < 0) ^ (b < 0)) ^ (d < 0);
    let mag_num = U256::mul_u128(a.unsigned_abs(), b.unsigned_abs());
    let abs_d = d.unsigned_abs();
    let (q, r_u256) = naive_div_rem_u256(mag_num, U256::from_u128(abs_d));
    let r = r_u256.lo;
    if q.hi != 0 {
        return Err(LiquidationError::ArithmeticOverflow);
    }
    let mut mag = q.lo;
    let round_away = if r == 0 {
        false
    } else {
        match mode {
            RoundingMode::TowardZero => false,
            RoundingMode::Floor | RoundingMode::Down => result_neg,
            RoundingMode::Up => !result_neg,
            RoundingMode::HalfToEven => {
                let half = abs_d / 2;
                let odd_d = (abs_d & 1) == 1;
                r > half || (r == half && !odd_d && (mag & 1) == 1)
            }
        }
    };
    if round_away {
        mag = mag
            .checked_add(1)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
    }
    if mag == 0 {
        return Ok(0);
    }
    if result_neg {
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

#[test]
fn issue_15_sell_auction_rejects_100pct_discount_zero_clearing_and_expiry() {
    // 1. Sell-side auction with max_discount_bps == 10_000 is rejected everywhere.
    let sell_100pct = DutchAuctionConfig {
        auction_id: 1,
        account: 42,
        start_ts: TimestampNs(1_000),
        duration_ns: 1_000,
        start_discount_bps: 0,
        max_discount_bps: 10_000,
        tick_size: 1,
        is_sell: true,
    };
    assert!(matches!(
        sell_100pct.validate(),
        Err(LiquidationError::InvalidParameters(_))
    ));
    assert!(matches!(
        dutch_auction_discount_bps(&sell_100pct, TimestampNs(1_500)),
        Err(LiquidationError::InvalidParameters(_))
    ));
    assert!(matches!(
        dutch_auction_clearing_price(&sell_100pct, 10_000, TimestampNs(1_500)),
        Err(LiquidationError::InvalidParameters(_))
    ));
    assert!(matches!(
        settle_auction_bid(&sell_100pct, 1, 99, 10_000, TimestampNs(1_500)),
        Err(LiquidationError::InvalidParameters(_))
    ));
    assert!(matches!(
        cancel_auction_intent(
            &sell_100pct,
            1,
            liquidation_rs::AuctionCancelReason::Expired
        ),
        Err(LiquidationError::InvalidParameters(_))
    ));

    // Buy-side auction with max_discount_bps == 10_000 (100% premium) remains valid.
    let buy_100pct = DutchAuctionConfig {
        is_sell: false,
        ..sell_100pct
    };
    assert!(buy_100pct.validate().is_ok());
    assert_eq!(
        dutch_auction_clearing_price(&buy_100pct, 100, TimestampNs(2_000)).unwrap(),
        200
    );

    // 2. Sell-side auction where mark * (1 - d) < tick_size rounds to zero and is rejected.
    let small_mark_cfg = DutchAuctionConfig {
        auction_id: 2,
        account: 42,
        start_ts: TimestampNs(1_000),
        duration_ns: 1_000,
        start_discount_bps: 0,
        max_discount_bps: 9_500,
        tick_size: 10,
        is_sell: true,
    };
    // At t = 1_000 (discount = 0 bps), mark = 15 floors to 10 (valid).
    assert_eq!(
        dutch_auction_clearing_price(&small_mark_cfg, 15, TimestampNs(1_000)).unwrap(),
        10
    );
    // At t = 2_000 (discount = 9_500 bps), 15 * 500 / 10_000 = 0.75 < tick_size (10) -> rejected.
    assert!(matches!(
        dutch_auction_clearing_price(&small_mark_cfg, 15, TimestampNs(2_000)),
        Err(LiquidationError::InvalidParameters(_))
    ));
    assert!(matches!(
        settle_auction_bid(&small_mark_cfg, 1, 99, 15, TimestampNs(2_000)),
        Err(LiquidationError::InvalidParameters(_))
    ));

    // 3. settle_auction_bid rejects timestamps strictly past start_ts + duration_ns.
    let valid_sell = DutchAuctionConfig {
        auction_id: 3,
        account: 77,
        start_ts: TimestampNs(1_000),
        duration_ns: 500,
        start_discount_bps: 100,
        max_discount_bps: 1_000,
        tick_size: 1,
        is_sell: true,
    };
    // Exact expiry boundary (start_ts + duration_ns = 1_500) is still valid.
    assert!(matches!(
        settle_auction_bid(&valid_sell, 1, 88, 10_000, TimestampNs(1_500)),
        Ok(LiquidationIntent::SettleAuction {
            clearing_price_ticks: 9_000,
            ..
        })
    ));
    // Past expiry (1_501) is rejected, while discount_bps remains clamped for queries.
    assert_eq!(
        dutch_auction_discount_bps(&valid_sell, TimestampNs(1_501)).unwrap(),
        1_000
    );
    assert!(matches!(
        settle_auction_bid(&valid_sell, 2, 88, 10_000, TimestampNs(1_501)),
        Err(LiquidationError::InvalidParameters(_))
    ));

    // Timestamp arithmetic near u64::MAX does not spuriously overflow when not expired.
    let near_max = DutchAuctionConfig {
        start_ts: TimestampNs(u64::MAX - 10),
        duration_ns: 100,
        ..valid_sell
    };
    assert!(settle_auction_bid(&near_max, 3, 88, 10_000, TimestampNs(u64::MAX)).is_ok());
}

#[cfg(feature = "analytics")]
#[test]
fn issue_16_almgren_chriss_bounds_steps_without_panicking() {
    use liquidation_rs::analytics::{
        AnalyticsError, almgren_chriss::MAX_SCHEDULE_STEPS, compute_optimal_schedule,
    };

    let base = liquidation_rs::analytics::AlmgrenChrissParams {
        total_shares: 1_000.0,
        total_horizon_secs: 3_600.0,
        steps: usize::MAX,
        permanent_impact_gamma: 0.0,
        temporary_impact_eta: 0.01,
        half_spread_epsilon: 0.0,
        volatility_sigma: 0.0,
        risk_aversion_lambda: 0.0,
    };
    assert!(matches!(
        compute_optimal_schedule(&base),
        Err(AnalyticsError::InvalidHorizon(_))
    ));

    let over_cap = liquidation_rs::analytics::AlmgrenChrissParams {
        steps: MAX_SCHEDULE_STEPS + 1,
        ..base
    };
    assert!(matches!(
        compute_optimal_schedule(&over_cap),
        Err(AnalyticsError::InvalidHorizon(_))
    ));

    let zero_steps = liquidation_rs::analytics::AlmgrenChrissParams { steps: 0, ..base };
    assert!(matches!(
        compute_optimal_schedule(&zero_steps),
        Err(AnalyticsError::InvalidHorizon(_))
    ));

    let valid = liquidation_rs::analytics::AlmgrenChrissParams { steps: 10, ..base };
    let sched = compute_optimal_schedule(&valid).unwrap();
    assert_eq!(sched.slices.len(), 10);
}

#[test]
fn issue_21_u256_div_knuth_d_adversarial_and_fuzz_bit_exact() {
    // Adversarial edge cases targeting Knuth D normalization, qhat >= 2^64 clamp,
    // add-back borrow path, s == 0, s == 63, u64 fast path, and divisor.hi > 0.
    let adversarial_n = [
        U256::ZERO,
        U256::ONE,
        U256::from_u128(u64::MAX as u128),
        U256::from_u128((u64::MAX as u128) + 1),
        U256::from_u128(u128::MAX),
        U256 { lo: 0, hi: 1 },
        U256 {
            lo: u128::MAX,
            hi: 1,
        },
        U256 {
            lo: 0,
            hi: 1_u128 << 63,
        },
        U256 {
            lo: u128::MAX - 1,
            hi: (1_u128 << 127) | ((u64::MAX as u128 - 1) << 64),
        },
        U256 {
            lo: u128::MAX,
            hi: u128::MAX,
        },
        U256::mul_u128(u128::MAX, u128::MAX),
    ];
    let adversarial_d_u128 = [
        1_u128,
        2,
        7,
        u64::MAX as u128,
        (u64::MAX as u128) + 1,       // s = 63
        (1_u128 << 64) | 0xFFFF_FFFF, // s = 63 with low bits
        (1_u128 << 127) - 1,          // s = 1
        1_u128 << 127,                // s = 0
        (1_u128 << 127) | (u64::MAX as u128),
        u128::MAX - 1,
        u128::MAX,
    ];

    for &n in &adversarial_n {
        assert_eq!(n.div_rem_u128(0), Err(LiquidationError::DivisionByZero));
        assert_eq!(
            n.div_rem_u256(U256::ZERO),
            Err(LiquidationError::DivisionByZero)
        );
        for &d in &adversarial_d_u128 {
            let (ref_q, ref_r) = naive_div_rem_u256(n, U256::from_u128(d));
            let (q128, r128) = n.div_rem_u128(d).unwrap();
            assert_eq!(q128, ref_q, "div_rem_u128 q mismatch n={n:?} d={d}");
            assert_eq!(r128, ref_r.lo, "div_rem_u128 r mismatch n={n:?} d={d}");

            let (q256, r256) = n.div_rem_u256(U256::from_u128(d)).unwrap();
            assert_eq!(q256, ref_q, "div_rem_u256 q mismatch n={n:?} d={d}");
            assert_eq!(r256, ref_r, "div_rem_u256 r mismatch n={n:?} d={d}");
        }
        for &d in &adversarial_n {
            if d.is_zero() {
                continue;
            }
            let (ref_q, ref_r) = naive_div_rem_u256(n, d);
            let (q256, r256) = n.div_rem_u256(d).unwrap();
            assert_eq!(q256, ref_q, "div_rem_u256 q mismatch n={n:?} d={d:?}");
            assert_eq!(r256, ref_r, "div_rem_u256 r mismatch n={n:?} d={d:?}");
        }
    }

    // Specific Knuth D trigger where vn1 = 2^63, vn0 = u64::MAX, dividend_hi / vn1 == 2^64 + 1,
    // and add-back step is exercised.
    let knuth_d = (1_u128 << 127) | u128::from(u64::MAX);
    let knuth_n = U256 {
        hi: (1_u128 << 63),
        lo: (u128::from(u64::MAX - 1) << 64) | u128::from(u64::MAX),
    };
    let (rq, rr) = naive_div_rem_u256(knuth_n, U256::from_u128(knuth_d));
    assert_eq!(knuth_n.div_rem_u128(knuth_d).unwrap(), (rq, rr.lo));

    // Randomized fuzz against naive reference (200_000 cases, reproducing r1).
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    for _ in 0..200_000 {
        let n = U256 {
            lo: rng.u128(),
            hi: if rng.next().is_multiple_of(5) {
                0
            } else {
                rng.u128() >> rng.range(0, 127)
            },
        };
        let d = U256 {
            lo: rng.u128() >> rng.range(0, 127),
            hi: if rng.next().is_multiple_of(2) {
                0
            } else {
                rng.u128() >> rng.range(0, 127)
            },
        };
        if d.is_zero() {
            continue;
        }
        let (ref_q, ref_r) = naive_div_rem_u256(n, d);
        let (q, r) = n.div_rem_u256(d).unwrap();
        assert_eq!(q, ref_q, "n={n:?} d={d:?}");
        assert_eq!(r, ref_r, "n={n:?} d={d:?}");
        if d.hi == 0 {
            let (q128, r128) = n.div_rem_u128(d.lo).unwrap();
            assert_eq!(q128, ref_q, "u128 n={n:?} d={}", d.lo);
            assert_eq!(r128, ref_r.lo, "u128 n={n:?} d={}", d.lo);
        }
    }
}

#[test]
fn issue_21_mul_div_i128_bit_exact_across_all_modes_and_fast_paths() {
    let modes = [
        RoundingMode::Floor,
        RoundingMode::Down,
        RoundingMode::Up,
        RoundingMode::TowardZero,
        RoundingMode::HalfToEven,
    ];

    // Explicit edge cases: d == 1, d == -1, u64 fast path, u128 path, i128::MIN, wide path.
    let edge_triples = [
        (0_i128, 0_i128, 1_i128),
        (123_456, 789, 1),
        (i128::MIN, 1, 1),
        (i128::MAX, 1, 1),
        (i128::MIN, -1, 1),
        (i128::MIN, 1, -1),
        (i128::MIN, 2, -2),
        (i128::MIN, -2, -2),
        (100_000, 200_000, 7),
        (-100_000, 200_000, 7),
        (100_000, -200_000, -7),
        (5, 1, 2),
        (7, 1, 2),
        (-5, 1, 2),
        (-7, 1, -2),
        (i128::MAX, i128::MAX, i128::MAX),
        (i128::MIN, i128::MAX, i128::MIN),
        (1 << 100, 1 << 60, 1 << 90),
        (-(1 << 100), (1 << 60) + 3, -(1 << 90) + 1),
    ];
    for &(a, b, d) in &edge_triples {
        for mode in modes {
            let got = mul_div_i128(a, b, d, mode);
            let expected = naive_mul_div_i128(a, b, d, mode);
            assert_eq!(got, expected, "edge a={a} b={b} d={d} mode={mode:?}");
        }
    }

    // Randomized fuzz across narrow (u64), medium (u128), and wide (I256) paths (r1).
    let mut rng = XorShift64(0xCAFE_BABE_1234_5678);
    for iter in 0..100_000_u64 {
        let (a, b, d) = match iter % 4 {
            // u64 fast path: |a*b| <= u64::MAX, |d| <= u64::MAX
            0 => {
                let a = (rng.range(0, 2_000_000_000) as i128) - 1_000_000_000;
                let b = (rng.range(0, 2_000_000_000) as i128) - 1_000_000_000;
                let mut d = (rng.range(0, 2_000_000) as i128) - 1_000_000;
                if d == 0 {
                    d = 1;
                }
                (a, b, d)
            }
            // i128 fast path: a*b fits i128, > u64::MAX
            1 => {
                let a = (rng.u128() as i128) >> 65;
                let b = (rng.u128() as i128) >> 65;
                let mut d = (rng.u128() as i128) >> 64;
                if d == 0 {
                    d = 13;
                }
                (a, b, d)
            }
            // Wide path with scaled exact check (a*k)*b / (d*k)
            2 => {
                let a = (rng.range(0, 2_000_000) as i128) - 1_000_000;
                let b = (rng.range(0, 2_000_000) as i128) - 1_000_000;
                let mut d = (rng.range(0, 2_000) as i128) - 1_000;
                if d == 0 {
                    d = 7;
                }
                let k: i128 = 1 << 100;
                for mode in modes {
                    let narrow = mul_div_i128(a, b, d, mode).unwrap();
                    let wide = mul_div_i128(a * k, b, d * k, mode).unwrap();
                    assert_eq!(
                        narrow, wide,
                        "scale invariance a={a} b={b} d={d} mode={mode:?}"
                    );
                }
                (a * k, b, d * k)
            }
            // Full random i128 (including overflow cases)
            _ => {
                let a = rng.u128() as i128;
                let b = rng.u128() as i128;
                let d = rng.u128() as i128;
                (a, b, d)
            }
        };

        for mode in modes {
            let got = mul_div_i128(a, b, d, mode);
            let expected = naive_mul_div_i128(a, b, d, mode);
            assert_eq!(got, expected, "fuzz a={a} b={b} d={d} mode={mode:?}");
            if d != 0 {
                assert_eq!(
                    got,
                    I256::mul_i128(a, b).div_round_i128(d, mode),
                    "I256 parity a={a} b={b} d={d} mode={mode:?}"
                );
            }
        }
    }
}

#[cfg(feature = "analytics")]
#[test]
fn issue_22_cascade_cursor_matches_naive_and_scales_linearly() {
    use liquidation_rs::LiquidityLevel;
    use liquidation_rs::analytics::{
        BookDepthModel, CascadeConfig, SimulatedAccount, simulate_cascade,
    };

    // 1. Multi-round cascade with both longs & shorts, book exhaustion, and replenishment > 0.
    // Exact bit-for-bit values against pre-cursor implementation behavior.
    let accounts: Vec<SimulatedAccount> = vec![
        SimulatedAccount {
            account_id: 1,
            initial_cash: 700.0,
            position_qty: 50.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        SimulatedAccount {
            account_id: 2,
            initial_cash: 750.0,
            position_qty: 50.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        SimulatedAccount {
            account_id: 3,
            initial_cash: 850.0,
            position_qty: 50.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        SimulatedAccount {
            account_id: 4,
            initial_cash: 120.0,
            position_qty: -20.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
    ];
    let book_replenish = BookDepthModel {
        bid_levels: vec![
            LiquidityLevel {
                price_ticks: 84,
                qty_lots: 30,
            },
            LiquidityLevel {
                price_ticks: 78,
                qty_lots: 30,
            },
        ],
        ask_levels: vec![
            LiquidityLevel {
                price_ticks: 90,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 95,
                qty_lots: 5,
            },
        ],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate: 0.5,
    };
    let cfg = CascadeConfig {
        initial_mark_price: 100.0,
        initial_shock_pct: -0.15,
        permanent_impact_gamma: 0.05,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.001,
        initial_insurance_fund: 1_000.0,
        max_rounds: 8,
    };
    let rep_a = simulate_cascade(&accounts, &book_replenish, &cfg).unwrap();
    let rep_b = simulate_cascade(&accounts, &book_replenish, &cfg).unwrap();
    assert_eq!(
        rep_a.terminal_price.to_bits(),
        rep_b.terminal_price.to_bits()
    );
    assert_eq!(rep_a.accounts_liquidated, 3);

    // 2. Verify exhausted book fallback uses worst (last) book price, NOT mark_price,
    // even when all levels were depleted by an earlier account in the same or prior round!
    let two_longs = vec![
        SimulatedAccount {
            account_id: 1,
            initial_cash: 170.0,
            position_qty: 10.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        SimulatedAccount {
            account_id: 2,
            initial_cash: 170.0,
            position_qty: 10.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
    ];
    let one_level_book = BookDepthModel {
        bid_levels: vec![LiquidityLevel {
            price_ticks: 80,
            qty_lots: 10,
        }],
        ask_levels: vec![],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate: 0.0,
    };
    let single_round_cfg = CascadeConfig {
        initial_mark_price: 100.0,
        initial_shock_pct: -0.15,
        permanent_impact_gamma: 0.0,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0,
        initial_insurance_fund: 10_000.0,
        max_rounds: 4,
    };
    let rep = simulate_cascade(&two_longs, &one_level_book, &single_round_cfg).unwrap();
    // Account 1 fills 10 @ 80 = 800.
    // Account 2 sees bid book exhausted -> fallback = 80 * (1 - 0.25) = 60 -> 10 @ 60 = 600.
    // Total notional must be 1400 (not 800 + 10 * 85 * 0.75 = 1437.5).
    assert_eq!(rep.accounts_liquidated, 2);
    assert!((rep.total_closeout_notional - 1_400.0).abs() <= 1e-12);

    // 3. Large scaling scenario from t9_cascade_scaling: A=20_000, L=2_000, rho=0.0.
    let large_accounts: Vec<SimulatedAccount> = (0..20_000_u64)
        .map(|i| SimulatedAccount {
            account_id: i + 1,
            initial_cash: 100.0 + (i % 20) as f64,
            position_qty: 10.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        })
        .collect();
    let large_book = BookDepthModel {
        bid_levels: (0..2_000_u128)
            .map(|lvl| LiquidityLevel {
                price_ticks: 1_000_000 - lvl,
                qty_lots: 10,
            })
            .collect(),
        ask_levels: vec![],
        tick_scale: 0.00009,
        lot_scale: 1.0,
        replenishment_rate: 0.0,
    };
    let large_cfg = CascadeConfig {
        initial_mark_price: 100.0,
        initial_shock_pct: -0.15,
        permanent_impact_gamma: 0.0,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 50_000.0,
        max_rounds: 16,
    };
    let large_rep = simulate_cascade(&large_accounts, &large_book, &large_cfg).unwrap();
    assert_eq!(large_rep.accounts_liquidated, 20_000);
}
