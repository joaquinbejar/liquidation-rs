//! Regression tests for Round 2 cascade performance fix (#33):
//! - Replaces the `O(accounts * rounds)` full-account scan in `simulate_cascade` with
//!   pre-sorted trigger-price cursors per direction (`Downward` vs `Upward`) plus
//!   borderline watch lists, plus dirty-slice replenishment in `replenish_levels`.
//! - Verifies 100% bit-identical parity against the naive `O(accounts * rounds)`
//!   reference oracle across mixed longs/shorts, oscillating cascades, `1e-6`
//!   quantization boundary cases, catastrophic cancellation, degenerate `mm_rate`
//!   (`0.0`, `1.0`, `> 1.0`), `1e28` snapshot clamping, and 500+ randomized cases.
//! - Reproduces Issue #33's `A = 20,000` single-tip-per-round chain (`max_rounds =
//!   usize::MAX`) and verifies sub-quadratic scaling (`O(A log A + A)`).

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use std::hint::black_box;
use std::time::Instant;

use liquidation_rs::analytics::{
    AnalyticsError, BookDepthModel, CascadeConfig, CascadeReport, CascadeRoundSummary,
    SimulatedAccount, simulate_cascade,
};
use liquidation_rs::{AccountHealth, AccountSnapshot, LiquidityLevel, assess_health};

const SNAPSHOT_SCALE: f64 = 1_000_000.0;
const SNAPSHOT_CLAMP: f64 = 1.0e28;

fn to_scaled_i128(val: f64) -> Result<i128, AnalyticsError> {
    if !val.is_finite() {
        return Err(AnalyticsError::NonFiniteResult(
            "account snapshot quantity became non-finite",
        ));
    }
    let scaled = libm::round(val * SNAPSHOT_SCALE);
    let clamped = scaled.clamp(-SNAPSHOT_CLAMP, SNAPSHOT_CLAMP);
    Ok(clamped as i128)
}

#[derive(Clone, Copy)]
struct RefDepth {
    price: f64,
    initial_qty: f64,
    remaining_qty: f64,
}

fn ref_consume(
    levels: &mut [RefDepth],
    cursor: &mut usize,
    qty_to_fill: f64,
    mark_price: f64,
    max_unfilled_slippage_pct: f64,
    is_sell: bool,
) -> (f64, f64) {
    let mut rem = qty_to_fill;
    let mut notional = 0.0_f64;

    while *cursor < levels.len() && rem > 0.0 {
        let level = &mut levels[*cursor];
        if level.remaining_qty <= 0.0 {
            *cursor += 1;
            continue;
        }
        let fill = if rem < level.remaining_qty {
            rem
        } else {
            level.remaining_qty
        };
        level.remaining_qty -= fill;
        rem -= fill;
        notional += fill * level.price;
        if level.remaining_qty <= 0.0 {
            *cursor += 1;
        }
    }

    if rem > 0.0 {
        let base_ref = match levels.last() {
            Some(last) => last.price,
            None => mark_price,
        };
        let fallback_px = if is_sell {
            base_ref * (1.0 - max_unfilled_slippage_pct)
        } else {
            base_ref * (1.0 + max_unfilled_slippage_pct)
        };
        let safe_px = if fallback_px > 0.0 {
            fallback_px
        } else {
            1.0e-12
        };
        notional += rem * safe_px;
    }

    (notional, notional / qty_to_fill)
}

fn ref_replenish(levels: &mut [RefDepth], rho: f64, cursor: &mut usize) {
    if rho == 0.0 {
        return;
    }
    for level in levels {
        let consumed = level.initial_qty - level.remaining_qty;
        if consumed > 0.0 {
            level.remaining_qty += rho * consumed;
        }
    }
    *cursor = 0;
}

/// Exact pre-#33 `O(accounts * rounds)` reference oracle for bit-exact parity testing.
fn naive_simulate_cascade(
    accounts: &[SimulatedAccount],
    book: &BookDepthModel,
    config: &CascadeConfig,
) -> Result<CascadeReport, AnalyticsError> {
    let mut bid_book: Vec<RefDepth> = book
        .bid_levels
        .iter()
        .map(|lvl| {
            let qty = (lvl.qty_lots as f64) * book.lot_scale;
            RefDepth {
                price: (lvl.price_ticks as f64) * book.tick_scale,
                initial_qty: qty,
                remaining_qty: qty,
            }
        })
        .collect();
    let mut ask_book: Vec<RefDepth> = book
        .ask_levels
        .iter()
        .map(|lvl| {
            let qty = (lvl.qty_lots as f64) * book.lot_scale;
            RefDepth {
                price: (lvl.price_ticks as f64) * book.tick_scale,
                initial_qty: qty,
                remaining_qty: qty,
            }
        })
        .collect();

    let mut bid_cursor = 0_usize;
    let mut ask_cursor = 0_usize;
    let mut liquidated = vec![false; accounts.len()];
    let shocked_mark = config.initial_mark_price * (1.0 + config.initial_shock_pct);
    let min_mark_floor = config.initial_mark_price * 1.0e-6;
    let mut current_mark = if shocked_mark > min_mark_floor {
        shocked_mark
    } else {
        min_mark_floor
    };

    let mut remaining_insurance = config.initial_insurance_fund;
    let mut accounts_liquidated = 0_usize;
    let mut total_closeout_notional = 0.0_f64;
    let mut peak_insurance_draw = 0.0_f64;
    let mut total_adl_shortfall = 0.0_f64;
    let mut insurance_exhausted = false;
    let mut per_round_trace = Vec::new();

    for round in 0..config.max_rounds {
        let mut newly_liquidated = 0_usize;
        let mut round_notional = 0.0_f64;
        let mut round_signed_flow = 0.0_f64;
        let mut round_ins_draw = 0.0_f64;
        let mut round_adl = 0.0_f64;

        for (idx, acct) in accounts.iter().enumerate() {
            if liquidated[idx] || acct.position_qty == 0.0 {
                continue;
            }
            let abs_qty = if acct.position_qty >= 0.0 {
                acct.position_qty
            } else {
                -acct.position_qty
            };
            let notional = abs_qty * current_mark;
            let equity = acct.initial_cash + acct.position_qty * (current_mark - acct.entry_price);
            let im = notional * acct.initial_margin_rate;
            let mm = notional * acct.maintenance_margin_rate;

            let eq_i = to_scaled_i128(equity)?;
            let snap =
                AccountSnapshot::new(eq_i, eq_i, eq_i, to_scaled_i128(im)?, to_scaled_i128(mm)?);
            if assess_health(&snap, None) == AccountHealth::Healthy {
                continue;
            }

            liquidated[idx] = true;
            newly_liquidated += 1;

            let is_sell = acct.position_qty > 0.0;
            let (fill_notional, fill_vwap) = if is_sell {
                ref_consume(
                    &mut bid_book,
                    &mut bid_cursor,
                    abs_qty,
                    current_mark,
                    config.max_unfilled_slippage_pct,
                    true,
                )
            } else {
                ref_consume(
                    &mut ask_book,
                    &mut ask_cursor,
                    abs_qty,
                    current_mark,
                    config.max_unfilled_slippage_pct,
                    false,
                )
            };

            let fee = fill_notional * config.closeout_fee_rate;
            let realized_equity =
                acct.initial_cash + acct.position_qty * (fill_vwap - acct.entry_price) - fee;
            let shortfall = if realized_equity < 0.0 {
                -realized_equity
            } else {
                0.0
            };

            if shortfall > 0.0 {
                let draw = if shortfall <= remaining_insurance {
                    shortfall
                } else {
                    remaining_insurance
                };
                remaining_insurance -= draw;
                round_ins_draw += draw;
                let spillover = shortfall - draw;
                if spillover > 0.0 {
                    round_adl += spillover;
                    insurance_exhausted = true;
                }
                if remaining_insurance <= 0.0 {
                    insurance_exhausted = true;
                }
            }

            round_notional += fill_notional;
            round_signed_flow -= acct.position_qty;
        }

        if newly_liquidated == 0 {
            per_round_trace.push(CascadeRoundSummary {
                round,
                mark_price: current_mark,
                newly_liquidated: 0,
                closeout_notional: 0.0,
                signed_net_flow: 0.0,
                insurance_draw: 0.0,
                adl_shortfall: 0.0,
                endogenous_price_delta: 0.0,
            });
            break;
        }

        let raw_next_mark = current_mark + config.permanent_impact_gamma * round_signed_flow;
        let next_mark = if raw_next_mark > min_mark_floor {
            raw_next_mark
        } else {
            min_mark_floor
        };
        let endogenous_price_delta = next_mark - current_mark;

        accounts_liquidated += newly_liquidated;
        total_closeout_notional += round_notional;
        peak_insurance_draw += round_ins_draw;
        total_adl_shortfall += round_adl;

        per_round_trace.push(CascadeRoundSummary {
            round,
            mark_price: current_mark,
            newly_liquidated,
            closeout_notional: round_notional,
            signed_net_flow: round_signed_flow,
            insurance_draw: round_ins_draw,
            adl_shortfall: round_adl,
            endogenous_price_delta,
        });

        current_mark = next_mark;
        ref_replenish(&mut bid_book, book.replenishment_rate, &mut bid_cursor);
        ref_replenish(&mut ask_book, book.replenishment_rate, &mut ask_cursor);

        if !current_mark.is_finite() {
            return Err(AnalyticsError::NonFiniteResult(
                "cascade mark price became non-finite",
            ));
        }
    }

    let total_endogenous_slippage_pct = if shocked_mark > 0.0 {
        let diff = current_mark - shocked_mark;
        (if diff >= 0.0 { diff } else { -diff }) / shocked_mark
    } else {
        0.0
    };

    Ok(CascadeReport {
        terminal_price: current_mark,
        total_endogenous_slippage_pct,
        accounts_liquidated,
        total_closeout_notional,
        peak_insurance_draw,
        remaining_insurance_fund: remaining_insurance,
        insurance_exhausted,
        total_adl_shortfall,
        rounds_to_converge: per_round_trace.len(),
        per_round_trace,
    })
}

fn assert_reports_bit_identical(actual: &CascadeReport, expected: &CascadeReport) {
    assert_eq!(
        actual.terminal_price.to_bits(),
        expected.terminal_price.to_bits()
    );
    assert_eq!(
        actual.total_endogenous_slippage_pct.to_bits(),
        expected.total_endogenous_slippage_pct.to_bits()
    );
    assert_eq!(actual.accounts_liquidated, expected.accounts_liquidated);
    assert_eq!(
        actual.total_closeout_notional.to_bits(),
        expected.total_closeout_notional.to_bits()
    );
    assert_eq!(
        actual.peak_insurance_draw.to_bits(),
        expected.peak_insurance_draw.to_bits()
    );
    assert_eq!(
        actual.remaining_insurance_fund.to_bits(),
        expected.remaining_insurance_fund.to_bits()
    );
    assert_eq!(actual.insurance_exhausted, expected.insurance_exhausted);
    assert_eq!(
        actual.total_adl_shortfall.to_bits(),
        expected.total_adl_shortfall.to_bits()
    );
    assert_eq!(actual.rounds_to_converge, expected.rounds_to_converge);
    assert_eq!(actual.per_round_trace.len(), expected.per_round_trace.len());
    for (a, e) in actual
        .per_round_trace
        .iter()
        .zip(expected.per_round_trace.iter())
    {
        assert_eq!(a.round, e.round);
        assert_eq!(a.mark_price.to_bits(), e.mark_price.to_bits());
        assert_eq!(a.newly_liquidated, e.newly_liquidated);
        assert_eq!(a.closeout_notional.to_bits(), e.closeout_notional.to_bits());
        assert_eq!(a.signed_net_flow.to_bits(), e.signed_net_flow.to_bits());
        assert_eq!(a.insurance_draw.to_bits(), e.insurance_draw.to_bits());
        assert_eq!(a.adl_shortfall.to_bits(), e.adl_shortfall.to_bits());
        assert_eq!(
            a.endogenous_price_delta.to_bits(),
            e.endogenous_price_delta.to_bits()
        );
    }
}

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

    fn unit(&mut self) -> f64 {
        ((self.next() >> 11) as f64) / ((1_u64 << 53) as f64)
    }

    fn range_f64(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }
}

fn build_issue_33_chain(
    num_accounts: usize,
) -> (Vec<SimulatedAccount>, BookDepthModel, CascadeConfig) {
    // Reproduces Issue #33 exact scenario:
    // `A` long accounts of 1 unit (`mm_rate = 0.05`, `entry_price = 100.0`) spaced so each
    // round's impact (`gamma = 0.001`) tips exactly one more account, with `max_rounds = usize::MAX`.
    // Round 0 mark = 90.0:
    //   equity(p) < mm(p) <=> initial_cash + (p - 100) < 0.05 * p
    //   At p_k = 90.0 - 0.001 * k, threshold cash is C_k = 100.0 - 0.95 * p_k.
    //   Setting initial_cash_k = 100.0 - 0.95 * (90.0 - 0.001 * k) - 0.0002 ensures
    //   round k tips ONLY account k (leaving account k+1 healthy until mark drops by 0.001).
    let gamma = 0.001_f64;
    let accounts: Vec<SimulatedAccount> = (0..num_accounts)
        .map(|k| {
            let p_k = 90.0 - gamma * (k as f64);
            let threshold_cash = 100.0 - 0.95 * p_k;
            SimulatedAccount {
                account_id: (k as u64) + 1,
                initial_cash: threshold_cash - 0.0002,
                position_qty: 1.0,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            }
        })
        .collect();

    let book = BookDepthModel {
        bid_levels: vec![LiquidityLevel {
            price_ticks: 80,
            qty_lots: (num_accounts as u64) + 100,
        }],
        ask_levels: vec![],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate: 0.0,
    };

    let cfg = CascadeConfig {
        initial_mark_price: 100.0,
        initial_shock_pct: -0.10,
        permanent_impact_gamma: gamma,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 1_000_000.0,
        max_rounds: usize::MAX,
    };

    (accounts, book, cfg)
}

#[test]
fn issue_33_single_tip_per_round_20k_chain_converges_fast_and_matches_oracle() {
    // First check exact bit-parity against naive oracle at A = 1,000.
    let (accts_1k, book_1k, cfg_1k) = build_issue_33_chain(1_000);
    let fast_1k = simulate_cascade(&accts_1k, &book_1k, &cfg_1k).unwrap();
    let naive_1k = naive_simulate_cascade(&accts_1k, &book_1k, &cfg_1k).unwrap();
    assert_reports_bit_identical(&fast_1k, &naive_1k);
    assert_eq!(fast_1k.accounts_liquidated, 1_000);
    assert_eq!(fast_1k.rounds_to_converge, 1_001);

    // Full Issue #33 reproduction: A = 20,000, max_rounds = usize::MAX, 20,001 rounds.
    let (accts_20k, book_20k, cfg_20k) = build_issue_33_chain(20_000);
    let t0 = Instant::now();
    let rep_20k = simulate_cascade(
        black_box(&accts_20k),
        black_box(&book_20k),
        black_box(&cfg_20k),
    )
    .unwrap();
    let elapsed = t0.elapsed();

    assert_eq!(rep_20k.accounts_liquidated, 20_000);
    assert_eq!(rep_20k.rounds_to_converge, 20_001);
    assert!((rep_20k.terminal_price - 70.0).abs() <= 1e-9);
    eprintln!(
        "issue_33_20k_chain_elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1_000.0
    );
    // Even in unoptimized debug builds this completes in tens of milliseconds
    // (previously ~1.49s in release and ~15s+ in debug).
    assert!(
        elapsed.as_secs_f64() < 1.0,
        "20k single-tip chain took too long: {elapsed:?}"
    );
}

#[test]
fn issue_33_shuffled_accounts_and_multi_tip_rounds_match_oracle() {
    let (mut accts, book, cfg) = build_issue_33_chain(500);
    // Reverse and deterministically permute account slice order so trigger order != index order,
    // plus insert extra accounts that breach simultaneously in the same round.
    let mut rng = XorShift64(0x1234_5678_9ABC_DEF0);
    for i in (1..accts.len()).rev() {
        let j = (rng.next() as usize) % (i + 1);
        accts.swap(i, j);
    }
    for k in 0..50 {
        accts.push(SimulatedAccount {
            account_id: 10_000 + k as u64,
            initial_cash: 14.0 + (k % 5) as f64 * 0.05,
            position_qty: if k % 3 == 0 { -1.5 } else { 1.5 },
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }
    let actual = simulate_cascade(&accts, &book, &cfg).unwrap();
    let expected = naive_simulate_cascade(&accts, &book, &cfg).unwrap();
    assert_reports_bit_identical(&actual, &expected);
}

#[test]
fn issue_33_oscillating_mixed_book_and_quantization_boundary_bit_identical() {
    // Deliberately tests:
    // - Mixed longs (mm < 1, mm == 1, mm > 1), shorts, and zero-qty accounts
    // - Oscillating mark price: down (longs liquidate) -> up (huge short liquidates) ->
    //   up further (more shorts + high-MM long liquidate) -> down again (longs liquidate)
    // - 1e-6 quantization borderline accounts: equity < mm in f64, yet
    //   round(equity * 1e6) == round(mm * 1e6) in round 0, tipping only in round 1+
    // - Catastrophic cancellation in (q * entry_price - initial_cash)
    let accounts = vec![
        // Account 0: zero position (never checked, never liquidated)
        SimulatedAccount {
            account_id: 100,
            initial_cash: -10.0,
            position_qty: 0.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        // Account 1: long that tips in round 0 at mark = 85.0
        SimulatedAccount {
            account_id: 101,
            initial_cash: 19.0,
            position_qty: 1.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        // Account 2: borderline quantization long at mark = 85.0:
        // equity = 19.24999962 + (85 - 100) = 4.24999962 -> round(4_249_999.62) = 4_250_000
        // mm = 85 * 0.05 = 4.25 -> round(4_250_000.0) = 4_250_000 -> Healthy at 85.0!
        // Tips only if mark drops below 85.0 (e.g. 84.9).
        SimulatedAccount {
            account_id: 102,
            initial_cash: 19.249_999_62,
            position_qty: 1.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        // Account 3: small short that tips when price drops? No, tips at 85.0 because cash is tiny!
        // Wait: equity(85) = 2.0 - 20*(85 - 100) = 302.0 (healthy). Let's make a short that tips at 85:
        // entry = 80, initial_cash = -2.0, qty = -10: equity(85) = -2 - 10*(5) = -52 < mm -> tips!
        // Closing -10 pushes price UP!
        SimulatedAccount {
            account_id: 103,
            initial_cash: -2.0,
            position_qty: -10.0,
            entry_price: 80.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        // Account 4: short that was healthy at 85.0, tips once price spikes above 89.0!
        // entry = 85.0, qty = -5.0, initial_cash = 40.0:
        // equity(85) = 40, mm = 21.25 (healthy)
        // equity(94) = 40 - 45 = -5 < mm -> tips!
        SimulatedAccount {
            account_id: 104,
            initial_cash: 40.0,
            position_qty: -5.0,
            entry_price: 85.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        // Account 5: degenerate mm_rate == 1.0 long (constant equity - mm)
        SimulatedAccount {
            account_id: 105,
            initial_cash: 99.0,
            position_qty: 1.0,
            entry_price: 100.0,
            initial_margin_rate: 1.0,
            maintenance_margin_rate: 1.0,
        },
        // Account 6: degenerate mm_rate > 1.0 long (breaches as price goes UP, pushes price DOWN!)
        // equity(p) - mm(p) = (110 - 80) - 0.5*p = 30 - 0.5*p -> breaches when p > 60 (round 0)
        // or let cash = 126 -> 46 - 0.5*p -> breaches when p > 92!
        SimulatedAccount {
            account_id: 106,
            initial_cash: 126.0,
            position_qty: 1.0,
            entry_price: 80.0,
            initial_margin_rate: 1.6,
            maintenance_margin_rate: 1.5,
        },
        // Account 7: long with catastrophic cancellation near boundary (1e9 scale)
        SimulatedAccount {
            account_id: 107,
            initial_cash: 1.0e9 - 15.0 + 4.25,
            position_qty: 1.0e7,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        // Account 8: borderline short at mark = 85.0
        SimulatedAccount {
            account_id: 108,
            initial_cash: 10.0 - 0.000_000_3,
            position_qty: -1.0,
            entry_price: 90.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
    ];

    let book = BookDepthModel {
        bid_levels: vec![
            LiquidityLevel {
                price_ticks: 84,
                qty_lots: 2,
            },
            LiquidityLevel {
                price_ticks: 80,
                qty_lots: 5,
            },
        ],
        ask_levels: vec![
            LiquidityLevel {
                price_ticks: 86,
                qty_lots: 6,
            },
            LiquidityLevel {
                price_ticks: 91,
                qty_lots: 8,
            },
        ],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate: 0.35,
    };

    for &gamma in &[0.5, 1.0, 2.5] {
        let cfg = CascadeConfig {
            initial_mark_price: 100.0,
            initial_shock_pct: -0.15,
            permanent_impact_gamma: gamma,
            max_unfilled_slippage_pct: 0.25,
            closeout_fee_rate: 0.001,
            initial_insurance_fund: 1_000.0,
            max_rounds: 32,
        };
        let actual = simulate_cascade(&accounts, &book, &cfg).unwrap();
        let expected = naive_simulate_cascade(&accounts, &book, &cfg).unwrap();
        assert_reports_bit_identical(&actual, &expected);
    }
}

#[test]
fn issue_33_extreme_overflow_and_clamp_boundaries_match_oracle() {
    // 1. Huge values clamping to SNAPSHOT_CLAMP (1e28) while finite.
    let clamped_accounts = vec![
        SimulatedAccount {
            account_id: 1,
            initial_cash: 1.0e23,
            position_qty: 1.0e20,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        SimulatedAccount {
            account_id: 2,
            initial_cash: 1.0,
            position_qty: 1.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
    ];
    let book = BookDepthModel {
        bid_levels: vec![LiquidityLevel {
            price_ticks: 80,
            qty_lots: 100,
        }],
        ask_levels: vec![],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate: 0.0,
    };
    let cfg = CascadeConfig {
        initial_mark_price: 100.0,
        initial_shock_pct: -0.15,
        permanent_impact_gamma: 0.01,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.001,
        initial_insurance_fund: 10_000.0,
        max_rounds: 16,
    };
    let actual = simulate_cascade(&clamped_accounts, &book, &cfg).unwrap();
    let expected = naive_simulate_cascade(&clamped_accounts, &book, &cfg).unwrap();
    assert_reports_bit_identical(&actual, &expected);

    // 2. Non-finite intermediate overflow triggers identical Err(NonFiniteResult).
    let overflow_accounts = vec![SimulatedAccount {
        account_id: 1,
        initial_cash: 1.0e305,
        position_qty: 1.0e300,
        entry_price: 1.0e20,
        initial_margin_rate: 0.10,
        maintenance_margin_rate: 0.05,
    }];
    let actual_err = simulate_cascade(&overflow_accounts, &book, &cfg);
    let expected_err = naive_simulate_cascade(&overflow_accounts, &book, &cfg);
    assert_eq!(actual_err, expected_err);
    assert!(matches!(
        actual_err,
        Err(AnalyticsError::NonFiniteResult(_))
    ));
}

#[test]
fn issue_33_randomized_differential_500_cases_bit_identical() {
    let mut rng = XorShift64(0xDEAD_BEEF_CAFE_BABE);

    for case_idx in 0..500 {
        let n_accts = ((rng.next() % 80) + 1) as usize;
        let p0 = rng.range_f64(10.0, 500.0);
        let shock = rng.range_f64(-0.45, 0.45);
        let gamma = if rng.next().is_multiple_of(5) {
            0.0
        } else {
            rng.range_f64(0.0001, 0.05)
        };
        let max_rounds = ((rng.next() % 25) + 1) as usize;

        let accounts: Vec<SimulatedAccount> = (0..n_accts)
            .map(|i| {
                let kind = rng.next() % 12;
                let qty = if kind == 0 {
                    0.0
                } else if kind < 7 {
                    rng.range_f64(0.1, 25.0)
                } else {
                    -rng.range_f64(0.1, 25.0)
                };
                let entry = p0 * rng.range_f64(0.7, 1.3);
                let mm_rate = match rng.next() % 20 {
                    0 => 0.0,
                    1 => 1.0,
                    2 => rng.range_f64(1.01, 1.5),
                    _ => rng.range_f64(0.02, 0.25),
                };
                let im_rate = mm_rate + rng.range_f64(0.01, 0.20);
                // Mix deeply underwater, borderline (1e-7 around trigger), and healthy accounts.
                let abs_q = qty.abs();
                let cash = if rng.next().is_multiple_of(4) && abs_q > 0.0 {
                    let shocked = p0 * (1.0 + shock);
                    let jitter = rng.range_f64(-2.0e-6, 2.0e-6);
                    abs_q * shocked * mm_rate - qty * (shocked - entry) + jitter
                } else {
                    abs_q * entry * rng.range_f64(-0.1, 0.6)
                };

                SimulatedAccount {
                    account_id: (i as u64) + 1,
                    initial_cash: cash,
                    position_qty: qty,
                    entry_price: entry,
                    initial_margin_rate: im_rate,
                    maintenance_margin_rate: mm_rate,
                }
            })
            .collect();

        let n_bids = (rng.next() % 10) as usize;
        let n_asks = (rng.next() % 10) as usize;
        let bid_levels = (0..n_bids)
            .map(|l| LiquidityLevel {
                price_ticks: (1000_usize.saturating_sub(l * 5)) as u128,
                qty_lots: rng.next() % 50,
            })
            .collect();
        let ask_levels = (0..n_asks)
            .map(|l| LiquidityLevel {
                price_ticks: (1005 + l * 5) as u128,
                qty_lots: rng.next() % 50,
            })
            .collect();

        let book = BookDepthModel {
            bid_levels,
            ask_levels,
            tick_scale: p0 / 1000.0,
            lot_scale: rng.range_f64(0.5, 2.0),
            replenishment_rate: if rng.next().is_multiple_of(3) {
                0.0
            } else {
                rng.range_f64(0.05, 1.0)
            },
        };

        let cfg = CascadeConfig {
            initial_mark_price: p0,
            initial_shock_pct: shock,
            permanent_impact_gamma: gamma,
            max_unfilled_slippage_pct: rng.range_f64(0.0, 0.5),
            closeout_fee_rate: rng.range_f64(0.0, 0.01),
            initial_insurance_fund: rng.range_f64(0.0, 2000.0),
            max_rounds,
        };

        let actual = simulate_cascade(&accounts, &book, &cfg)
            .unwrap_or_else(|e| panic!("case {case_idx} failed unexpectedly: {e:?}"));
        let expected = naive_simulate_cascade(&accounts, &book, &cfg).unwrap();
        assert_reports_bit_identical(&actual, &expected);
    }
}
