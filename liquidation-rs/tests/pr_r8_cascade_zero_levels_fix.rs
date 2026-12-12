//! Regression and scaling tests for Issue #79 (N5-1 & R6-P3):
//! - `simulate_cascade` filters out all zero-quantity levels (`qty_lots == 0`) when
//!   constructing `bid_book` and `ask_book`, while preserving the unfiltered
//!   `last()` price for the unfilled-depth fallback reference price.
//! - Leading, interior, and trailing zero-quantity levels (`qty_lots == 0`) never
//!   fill, trade, or replenish, so dropping them keeps every round `O(1)` in the
//!   number of zero-quantity levels `Z` instead of `O(Z)` per round when
//!   `replenishment_rate > 0.0`.
//! - Verifies bit-exact parity against the naive eager oracle across `Z = 0`, `1_000`,
//!   `10_000`, `20_000`, `100_000` leading and interior zero-quantity levels, interleaved
//!   and trailing zero-quantity levels, and empty / all-zero books across
//!   `rho = 0.0, 0.25, 0.5, 1.0` on both bid and ask sides.
//! - Verifies `O(1)` per-round scaling independent of zero-level count `Z`.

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

/// Naive eager-book reference oracle (starts cursors at 0 and scans full book).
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
    let mut active_indices: Vec<usize> = accounts
        .iter()
        .enumerate()
        .filter_map(|(idx, acct)| (acct.position_qty != 0.0).then_some(idx))
        .collect();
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
    let mut round_breached = Vec::new();

    for round in 0..config.max_rounds {
        round_breached.clear();
        let mut i = 0;
        while i < active_indices.len() {
            let idx = active_indices[i];
            let acct = &accounts[idx];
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
            if assess_health(&snap, None) != AccountHealth::Healthy {
                round_breached.push(idx);
                active_indices.swap_remove(i);
            } else {
                i += 1;
            }
        }

        if round_breached.is_empty() {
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

        round_breached.sort_unstable();
        let newly_liquidated = round_breached.len();
        let mut round_notional = 0.0_f64;
        let mut round_signed_flow = 0.0_f64;
        let mut round_ins_draw = 0.0_f64;
        let mut round_adl = 0.0_f64;

        for &idx in &round_breached {
            let acct = &accounts[idx];
            let abs_qty = if acct.position_qty >= 0.0 {
                acct.position_qty
            } else {
                -acct.position_qty
            };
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

fn assert_round_bit_identical(a: &CascadeRoundSummary, b: &CascadeRoundSummary, ctx: &str) {
    assert_eq!(a.round, b.round, "{ctx}: round");
    assert_eq!(
        a.mark_price.to_bits(),
        b.mark_price.to_bits(),
        "{ctx}: mark_price"
    );
    assert_eq!(
        a.newly_liquidated, b.newly_liquidated,
        "{ctx}: newly_liquidated"
    );
    assert_eq!(
        a.closeout_notional.to_bits(),
        b.closeout_notional.to_bits(),
        "{ctx}: closeout_notional"
    );
    assert_eq!(
        a.signed_net_flow.to_bits(),
        b.signed_net_flow.to_bits(),
        "{ctx}: signed_net_flow"
    );
    assert_eq!(
        a.insurance_draw.to_bits(),
        b.insurance_draw.to_bits(),
        "{ctx}: insurance_draw"
    );
    assert_eq!(
        a.adl_shortfall.to_bits(),
        b.adl_shortfall.to_bits(),
        "{ctx}: adl_shortfall"
    );
    assert_eq!(
        a.endogenous_price_delta.to_bits(),
        b.endogenous_price_delta.to_bits(),
        "{ctx}: endogenous_price_delta"
    );
}

fn assert_reports_bit_identical(actual: &CascadeReport, expected: &CascadeReport, ctx: &str) {
    assert_eq!(
        actual.terminal_price.to_bits(),
        expected.terminal_price.to_bits(),
        "{ctx}: terminal_price"
    );
    assert_eq!(
        actual.total_endogenous_slippage_pct.to_bits(),
        expected.total_endogenous_slippage_pct.to_bits(),
        "{ctx}: total_endogenous_slippage_pct"
    );
    assert_eq!(
        actual.accounts_liquidated, expected.accounts_liquidated,
        "{ctx}: accounts_liquidated"
    );
    assert_eq!(
        actual.total_closeout_notional.to_bits(),
        expected.total_closeout_notional.to_bits(),
        "{ctx}: total_closeout_notional"
    );
    assert_eq!(
        actual.peak_insurance_draw.to_bits(),
        expected.peak_insurance_draw.to_bits(),
        "{ctx}: peak_insurance_draw"
    );
    assert_eq!(
        actual.remaining_insurance_fund.to_bits(),
        expected.remaining_insurance_fund.to_bits(),
        "{ctx}: remaining_insurance_fund"
    );
    assert_eq!(
        actual.insurance_exhausted, expected.insurance_exhausted,
        "{ctx}: insurance_exhausted"
    );
    assert_eq!(
        actual.total_adl_shortfall.to_bits(),
        expected.total_adl_shortfall.to_bits(),
        "{ctx}: total_adl_shortfall"
    );
    assert_eq!(
        actual.rounds_to_converge, expected.rounds_to_converge,
        "{ctx}: rounds_to_converge"
    );
    assert_eq!(
        actual.per_round_trace.len(),
        expected.per_round_trace.len(),
        "{ctx}: per_round_trace len"
    );
    for (i, (a, e)) in actual
        .per_round_trace
        .iter()
        .zip(expected.per_round_trace.iter())
        .enumerate()
    {
        assert_round_bit_identical(a, e, &format!("{ctx} round[{i}]"));
    }
}

/// Builds a deterministic single-liquidation-per-round long chain cascade (`R` rounds)
/// with `leading_zeros` zero-quantity bid levels before a constant-price non-zero bid level.
fn build_long_chain_with_leading_zeros(
    leading_zeros: usize,
    rounds: usize,
    replenishment_rate: f64,
) -> (Vec<SimulatedAccount>, BookDepthModel, CascadeConfig) {
    let initial_mark = 100_000.0_f64;
    let shocked_mark = 85_000.0_f64;
    let gamma = 1.0_f64;

    let mut accounts = Vec::with_capacity(rounds);
    for step in 0..rounds {
        let p_step = shocked_mark - (step as f64);
        accounts.push(SimulatedAccount {
            account_id: (step + 1) as u64,
            initial_cash: initial_mark - 0.95 * p_step - 0.1,
            position_qty: 1.0,
            entry_price: initial_mark,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }

    let mut bid_levels = Vec::with_capacity(leading_zeros + 1);
    for z in 0..leading_zeros {
        bid_levels.push(LiquidityLevel {
            price_ticks: 85_000 - (z as u128),
            qty_lots: 0,
        });
    }
    // Same non-zero level across all Z so reports are bit-identical regardless of Z.
    bid_levels.push(LiquidityLevel {
        price_ticks: 60_000,
        qty_lots: (rounds as u64) + 100,
    });

    let book = BookDepthModel {
        bid_levels,
        ask_levels: vec![LiquidityLevel {
            price_ticks: 100_001,
            qty_lots: 1_000,
        }],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate,
    };

    let config = CascadeConfig {
        initial_mark_price: initial_mark,
        initial_shock_pct: -0.15,
        permanent_impact_gamma: gamma,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 1.0e9,
        max_rounds: usize::MAX,
    };

    (accounts, book, config)
}

/// Builds a deterministic single-liquidation-per-round short chain cascade (`R` rounds)
/// with `leading_zeros` zero-quantity ask levels before a constant-price non-zero ask level.
fn build_short_chain_with_leading_zeros(
    leading_zeros: usize,
    rounds: usize,
    replenishment_rate: f64,
) -> (Vec<SimulatedAccount>, BookDepthModel, CascadeConfig) {
    let initial_mark = 100_000.0_f64;
    let shocked_mark = 115_000.0_f64;
    let gamma = 1.0_f64;

    let mut accounts = Vec::with_capacity(rounds);
    for step in 0..rounds {
        let p_step = shocked_mark + (step as f64);
        accounts.push(SimulatedAccount {
            account_id: (step + 1) as u64,
            initial_cash: 1.05 * p_step - initial_mark - 0.1,
            position_qty: -1.0,
            entry_price: initial_mark,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }

    let mut ask_levels = Vec::with_capacity(leading_zeros + 1);
    for z in 0..leading_zeros {
        ask_levels.push(LiquidityLevel {
            price_ticks: 115_000 + (z as u128),
            qty_lots: 0,
        });
    }
    // Same non-zero level across all Z so reports are bit-identical regardless of Z.
    ask_levels.push(LiquidityLevel {
        price_ticks: 140_000,
        qty_lots: (rounds as u64) + 100,
    });

    let book = BookDepthModel {
        bid_levels: vec![LiquidityLevel {
            price_ticks: 99_999,
            qty_lots: 1_000,
        }],
        ask_levels,
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate,
    };

    let config = CascadeConfig {
        initial_mark_price: initial_mark,
        initial_shock_pct: 0.15,
        permanent_impact_gamma: gamma,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 1.0e9,
        max_rounds: usize::MAX,
    };

    (accounts, book, config)
}

#[test]
fn leading_zero_levels_bit_exact_vs_naive_oracle_long_and_short() {
    let rounds = 150_usize;
    for rho in [0.0_f64, 0.25_f64, 1.0_f64] {
        let mut baseline_long: Option<CascadeReport> = None;
        let mut baseline_short: Option<CascadeReport> = None;

        for z in [0_usize, 1_000_usize, 20_000_usize] {
            let (accounts_l, book_l, cfg_l) = build_long_chain_with_leading_zeros(z, rounds, rho);
            let actual_l = simulate_cascade(&accounts_l, &book_l, &cfg_l).unwrap();
            let expected_l = naive_simulate_cascade(&accounts_l, &book_l, &cfg_l).unwrap();

            assert_eq!(actual_l.accounts_liquidated, rounds);
            assert_eq!(actual_l.rounds_to_converge, rounds + 1);
            assert_reports_bit_identical(&actual_l, &expected_l, &format!("long z={z} rho={rho}"));
            if let Some(ref base) = baseline_long {
                assert_reports_bit_identical(
                    &actual_l,
                    base,
                    &format!("long z={z} vs z=0 rho={rho}"),
                );
            } else {
                baseline_long = Some(actual_l);
            }

            let (accounts_s, book_s, cfg_s) = build_short_chain_with_leading_zeros(z, rounds, rho);
            let actual_s = simulate_cascade(&accounts_s, &book_s, &cfg_s).unwrap();
            let expected_s = naive_simulate_cascade(&accounts_s, &book_s, &cfg_s).unwrap();

            assert_eq!(actual_s.accounts_liquidated, rounds);
            assert_eq!(actual_s.rounds_to_converge, rounds + 1);
            assert_reports_bit_identical(&actual_s, &expected_s, &format!("short z={z} rho={rho}"));
            if let Some(ref base) = baseline_short {
                assert_reports_bit_identical(
                    &actual_s,
                    base,
                    &format!("short z={z} vs z=0 rho={rho}"),
                );
            } else {
                baseline_short = Some(actual_s);
            }
        }
    }
}

#[test]
fn interleaved_and_trailing_zero_levels_bit_exact_vs_naive_oracle() {
    let initial_mark = 100.0_f64;
    let accounts = vec![
        // Round 0: breached immediately at mark = 80.0, sells 4.0 units.
        SimulatedAccount {
            account_id: 1,
            initial_cash: 20.0,
            position_qty: 4.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        // Round 1: breached at mark = 76.0, sells 6.0 units (sweeps past interleaved & trailing zeros).
        SimulatedAccount {
            account_id: 2,
            initial_cash: 26.0,
            position_qty: 6.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        // Round 2: breached at mark = 70.0, sells 5.0 units (hits fallback priced off trailing zero level).
        SimulatedAccount {
            account_id: 3,
            initial_cash: 32.0,
            position_qty: 5.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
    ];

    for z_lead in [0_usize, 1_000_usize, 20_000_usize] {
        let mut bid_levels = Vec::with_capacity(z_lead + 8);
        for i in 0..z_lead {
            bid_levels.push(LiquidityLevel {
                price_ticks: 8_000 + (i as u128),
                qty_lots: 0,
            });
        }
        // Interleaved zero-quantity levels between non-zero levels, plus trailing zero-quantity levels.
        bid_levels.extend([
            LiquidityLevel {
                price_ticks: 7_900,
                qty_lots: 3,
            },
            LiquidityLevel {
                price_ticks: 7_800,
                qty_lots: 0,
            },
            LiquidityLevel {
                price_ticks: 7_700,
                qty_lots: 0,
            },
            LiquidityLevel {
                price_ticks: 7_600,
                qty_lots: 4,
            },
            LiquidityLevel {
                price_ticks: 7_500,
                qty_lots: 0,
            },
            LiquidityLevel {
                price_ticks: 7_400,
                qty_lots: 2,
            },
            LiquidityLevel {
                price_ticks: 7_300,
                qty_lots: 0,
            },
            LiquidityLevel {
                price_ticks: 7_200,
                qty_lots: 0,
            },
        ]);

        let ask_levels = vec![
            LiquidityLevel {
                price_ticks: 10_100,
                qty_lots: 0,
            },
            LiquidityLevel {
                price_ticks: 10_200,
                qty_lots: 5,
            },
            LiquidityLevel {
                price_ticks: 10_300,
                qty_lots: 0,
            },
        ];

        for rho in [0.0_f64, 0.25_f64, 1.0_f64] {
            let book = BookDepthModel {
                bid_levels: bid_levels.clone(),
                ask_levels: ask_levels.clone(),
                tick_scale: 0.01,
                lot_scale: 1.0,
                replenishment_rate: rho,
            };
            let config = CascadeConfig {
                initial_mark_price: initial_mark,
                initial_shock_pct: -0.20,
                permanent_impact_gamma: 1.0,
                max_unfilled_slippage_pct: 0.15,
                closeout_fee_rate: 0.001,
                initial_insurance_fund: 500.0,
                max_rounds: 64,
            };

            let actual = simulate_cascade(&accounts, &book, &config).unwrap();
            let expected = naive_simulate_cascade(&accounts, &book, &config).unwrap();
            assert_eq!(actual.accounts_liquidated, 3);
            assert_reports_bit_identical(
                &actual,
                &expected,
                &format!("interleaved_trailing z_lead={z_lead} rho={rho}"),
            );
        }
    }
}

#[test]
fn empty_and_all_zero_books_bit_exact_vs_naive_oracle() {
    let accounts = vec![
        SimulatedAccount {
            account_id: 1,
            initial_cash: 20.0,
            position_qty: 2.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        SimulatedAccount {
            account_id: 2,
            initial_cash: 22.0,
            position_qty: 2.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        SimulatedAccount {
            account_id: 3,
            initial_cash: 15.0,
            position_qty: -2.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
    ];

    let all_zero_1k: Vec<LiquidityLevel> = (0..1_000)
        .map(|i| LiquidityLevel {
            price_ticks: 8_000 - (i as u128),
            qty_lots: 0,
        })
        .collect();

    let all_zero_asks: Vec<LiquidityLevel> = (0..1_000)
        .map(|i| LiquidityLevel {
            price_ticks: 11_000 + (i as u128),
            qty_lots: 0,
        })
        .collect();

    let cases = [
        ("empty_both", Vec::new(), Vec::new()),
        (
            "all_zero_1",
            vec![LiquidityLevel {
                price_ticks: 7_500,
                qty_lots: 0,
            }],
            vec![LiquidityLevel {
                price_ticks: 12_500,
                qty_lots: 0,
            }],
        ),
        ("all_zero_1k", all_zero_1k, all_zero_asks),
    ];

    for (label, bid_levels, ask_levels) in cases {
        for rho in [0.0_f64, 0.25_f64, 1.0_f64] {
            let book = BookDepthModel {
                bid_levels: bid_levels.clone(),
                ask_levels: ask_levels.clone(),
                tick_scale: 0.01,
                lot_scale: 1.0,
                replenishment_rate: rho,
            };
            let config = CascadeConfig {
                initial_mark_price: 100.0,
                initial_shock_pct: -0.20,
                permanent_impact_gamma: 1.0,
                max_unfilled_slippage_pct: 0.10,
                closeout_fee_rate: 0.001,
                initial_insurance_fund: 1_000.0,
                max_rounds: 32,
            };

            let actual = simulate_cascade(&accounts, &book, &config).unwrap();
            let expected = naive_simulate_cascade(&accounts, &book, &config).unwrap();
            assert_reports_bit_identical(&actual, &expected, &format!("{label} rho={rho}"));
        }
    }
}

#[test]
fn leading_zero_levels_scaling_is_o1_independent_of_z() {
    let rounds = 20_000_usize;

    for rho in [0.0_f64, 0.25_f64, 1.0_f64] {
        let (acc_0, book_0, cfg_0) = build_long_chain_with_leading_zeros(0, rounds, rho);
        let (acc_1k, book_1k, cfg_1k) = build_long_chain_with_leading_zeros(1_000, rounds, rho);
        let (acc_20k, book_20k, cfg_20k) = build_long_chain_with_leading_zeros(20_000, rounds, rho);

        // Warmup run to stabilize allocator/branch predictor state.
        let warm =
            simulate_cascade(black_box(&acc_0), black_box(&book_0), black_box(&cfg_0)).unwrap();
        assert_eq!(warm.accounts_liquidated, rounds);

        let t_0 = Instant::now();
        let rep_0 =
            simulate_cascade(black_box(&acc_0), black_box(&book_0), black_box(&cfg_0)).unwrap();
        let dt_0 = t_0.elapsed();

        let t_1k = Instant::now();
        let rep_1k =
            simulate_cascade(black_box(&acc_1k), black_box(&book_1k), black_box(&cfg_1k)).unwrap();
        let dt_1k = t_1k.elapsed();

        let t_20k = Instant::now();
        let rep_20k = simulate_cascade(
            black_box(&acc_20k),
            black_box(&book_20k),
            black_box(&cfg_20k),
        )
        .unwrap();
        let dt_20k = t_20k.elapsed();

        assert_reports_bit_identical(&rep_1k, &rep_0, &format!("scaling Z=1k vs Z=0 rho={rho}"));
        assert_reports_bit_identical(&rep_20k, &rep_0, &format!("scaling Z=20k vs Z=0 rho={rho}"));

        let ns_0 = (dt_0.as_secs_f64() * 1.0e9) / (rounds as f64);
        let ns_1k = (dt_1k.as_secs_f64() * 1.0e9) / (rounds as f64);
        let ns_20k = (dt_20k.as_secs_f64() * 1.0e9) / (rounds as f64);
        let ratio_20k_vs_0 = ns_20k / ns_0.max(1.0);

        eprintln!(
            "n5_1_long_scaling rho={rho}: Z=0 ({:.2} ms, {ns_0:.1} ns/round), Z=1k ({:.2} ms, {ns_1k:.1} ns/round), Z=20k ({:.2} ms, {ns_20k:.1} ns/round), ratio_20k_vs_0={ratio_20k_vs_0:.2}x",
            dt_0.as_secs_f64() * 1_000.0,
            dt_1k.as_secs_f64() * 1_000.0,
            dt_20k.as_secs_f64() * 1_000.0,
        );

        assert!(
            dt_20k.as_secs_f64() < 1.0,
            "Z=20k, R=20k at rho={rho} took too long: {dt_20k:?}"
        );
        assert!(
            ratio_20k_vs_0 < 5.0,
            "Z=20k / Z=0 ratio={ratio_20k_vs_0:.2}x at rho={rho} suggests O(Z * R) scaling"
        );
    }

    // Also verify ask-side scaling at Z=0 vs Z=20_000 for rho=0.25 and rho=1.0.
    for rho in [0.25_f64, 1.0_f64] {
        let (acc_0, book_0, cfg_0) = build_short_chain_with_leading_zeros(0, rounds, rho);
        let (acc_20k, book_20k, cfg_20k) =
            build_short_chain_with_leading_zeros(20_000, rounds, rho);

        let t_0 = Instant::now();
        let rep_0 =
            simulate_cascade(black_box(&acc_0), black_box(&book_0), black_box(&cfg_0)).unwrap();
        let dt_0 = t_0.elapsed();

        let t_20k = Instant::now();
        let rep_20k = simulate_cascade(
            black_box(&acc_20k),
            black_box(&book_20k),
            black_box(&cfg_20k),
        )
        .unwrap();
        let dt_20k = t_20k.elapsed();

        assert_reports_bit_identical(
            &rep_20k,
            &rep_0,
            &format!("ask_scaling Z=20k vs Z=0 rho={rho}"),
        );

        let ns_0 = (dt_0.as_secs_f64() * 1.0e9) / (rounds as f64);
        let ns_20k = (dt_20k.as_secs_f64() * 1.0e9) / (rounds as f64);
        let ratio_20k_vs_0 = ns_20k / ns_0.max(1.0);

        eprintln!(
            "n5_1_short_scaling rho={rho}: Z=0 ({:.2} ms, {ns_0:.1} ns/round), Z=20k ({:.2} ms, {ns_20k:.1} ns/round), ratio_20k_vs_0={ratio_20k_vs_0:.2}x",
            dt_0.as_secs_f64() * 1_000.0,
            dt_20k.as_secs_f64() * 1_000.0,
        );

        assert!(
            dt_20k.as_secs_f64() < 1.0,
            "ask Z=20k, R=20k at rho={rho} took too long: {dt_20k:?}"
        );
        assert!(
            ratio_20k_vs_0 < 5.0,
            "ask Z=20k / Z=0 ratio={ratio_20k_vs_0:.2}x at rho={rho} suggests O(Z * R) scaling"
        );
    }
}

/// Builds the `k2_cascade_interior_zero_levels` scenario (`R` rounds, 1 long liquidation/round):
/// `bids: [81 x 1], [interior_zeros zero levels], [59 x 1e9]`.
/// Each round liquidates `position_qty = 2.0`, exhausting the `[81 x 1]` front level and
/// crossing the `interior_zeros` gap into `[59 x 1e9]`.
fn build_long_chain_with_interior_zeros(
    interior_zeros: usize,
    rounds: usize,
    replenishment_rate: f64,
) -> (Vec<SimulatedAccount>, BookDepthModel, CascadeConfig) {
    let initial_mark = 100.0_f64;
    let shocked_mark = 85.0_f64;
    let position_qty = 2.0_f64;
    // Exact power-of-two step delta (`1 / 512`) keeps `current_mark` exact over 20k rounds.
    let gamma = 1.0_f64 / 1024.0_f64;
    let step_delta = gamma * position_qty;

    let mut accounts = Vec::with_capacity(rounds);
    for step in 0..rounds {
        let p_step = shocked_mark - (step as f64) * step_delta;
        // `equity - mm = initial_cash - 200 + 1.90 * M`.
        // At `M = p_step`: `-0.0015` (breached); at `M = p_step + step_delta`: `+0.00221` (healthy).
        accounts.push(SimulatedAccount {
            account_id: (step + 1) as u64,
            initial_cash: 200.0 - 1.90 * p_step - 0.0015,
            position_qty,
            entry_price: initial_mark,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }

    let mut bid_levels = Vec::with_capacity(interior_zeros + 2);
    bid_levels.push(LiquidityLevel {
        price_ticks: 81,
        qty_lots: 1,
    });
    for _ in 0..interior_zeros {
        bid_levels.push(LiquidityLevel {
            price_ticks: 70,
            qty_lots: 0,
        });
    }
    bid_levels.push(LiquidityLevel {
        price_ticks: 59,
        qty_lots: 1_000_000_000,
    });

    let book = BookDepthModel {
        bid_levels,
        ask_levels: vec![LiquidityLevel {
            price_ticks: 101,
            qty_lots: 1_000,
        }],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate,
    };

    let config = CascadeConfig {
        initial_mark_price: initial_mark,
        initial_shock_pct: -0.15,
        permanent_impact_gamma: gamma,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 1.0e9,
        max_rounds: usize::MAX,
    };

    (accounts, book, config)
}

/// Mirrored ask-side `k2_cascade_interior_zero_levels` scenario (`R` rounds, 1 short liquidation/round):
/// `asks: [119 x 1], [interior_zeros zero levels], [141 x 1e9]`.
fn build_short_chain_with_interior_zeros(
    interior_zeros: usize,
    rounds: usize,
    replenishment_rate: f64,
) -> (Vec<SimulatedAccount>, BookDepthModel, CascadeConfig) {
    let initial_mark = 100.0_f64;
    let shocked_mark = 115.0_f64;
    let position_qty = -2.0_f64;
    let gamma = 1.0_f64 / 1024.0_f64;
    let step_delta = gamma * (-position_qty);

    let mut accounts = Vec::with_capacity(rounds);
    for step in 0..rounds {
        let p_step = shocked_mark + (step as f64) * step_delta;
        // `equity - mm = initial_cash + 200 - 2.10 * M`.
        // At `M = p_step`: `-0.0015` (breached); at `M = p_step - step_delta`: `+0.00260` (healthy).
        accounts.push(SimulatedAccount {
            account_id: (step + 1) as u64,
            initial_cash: 2.10 * p_step - 200.0 - 0.0015,
            position_qty,
            entry_price: initial_mark,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }

    let mut ask_levels = Vec::with_capacity(interior_zeros + 2);
    ask_levels.push(LiquidityLevel {
        price_ticks: 119,
        qty_lots: 1,
    });
    for _ in 0..interior_zeros {
        ask_levels.push(LiquidityLevel {
            price_ticks: 130,
            qty_lots: 0,
        });
    }
    ask_levels.push(LiquidityLevel {
        price_ticks: 141,
        qty_lots: 1_000_000_000,
    });

    let book = BookDepthModel {
        bid_levels: vec![LiquidityLevel {
            price_ticks: 99,
            qty_lots: 1_000,
        }],
        ask_levels,
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate,
    };

    let config = CascadeConfig {
        initial_mark_price: initial_mark,
        initial_shock_pct: 0.15,
        permanent_impact_gamma: gamma,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 1.0e9,
        max_rounds: usize::MAX,
    };

    (accounts, book, config)
}

#[test]
fn interior_zero_levels_bit_exact_vs_naive_oracle_long_and_short() {
    let rounds = 100_usize;
    for rho in [0.0_f64, 0.25_f64, 0.5_f64, 1.0_f64] {
        let mut baseline_long: Option<CascadeReport> = None;
        let mut baseline_short: Option<CascadeReport> = None;

        for z in [0_usize, 1_000_usize, 10_000_usize, 100_000_usize] {
            let (accounts_l, book_l, cfg_l) = build_long_chain_with_interior_zeros(z, rounds, rho);
            let actual_l = simulate_cascade(&accounts_l, &book_l, &cfg_l).unwrap();
            let expected_l = naive_simulate_cascade(&accounts_l, &book_l, &cfg_l).unwrap();

            assert_eq!(actual_l.accounts_liquidated, rounds);
            assert_eq!(actual_l.rounds_to_converge, rounds + 1);
            assert_reports_bit_identical(
                &actual_l,
                &expected_l,
                &format!("interior_long z={z} rho={rho}"),
            );
            if let Some(ref base) = baseline_long {
                assert_reports_bit_identical(
                    &actual_l,
                    base,
                    &format!("interior_long z={z} vs z=0 rho={rho}"),
                );
            } else {
                baseline_long = Some(actual_l);
            }

            let (accounts_s, book_s, cfg_s) = build_short_chain_with_interior_zeros(z, rounds, rho);
            let actual_s = simulate_cascade(&accounts_s, &book_s, &cfg_s).unwrap();
            let expected_s = naive_simulate_cascade(&accounts_s, &book_s, &cfg_s).unwrap();

            assert_eq!(actual_s.accounts_liquidated, rounds);
            assert_eq!(actual_s.rounds_to_converge, rounds + 1);
            assert_reports_bit_identical(
                &actual_s,
                &expected_s,
                &format!("interior_short z={z} rho={rho}"),
            );
            if let Some(ref base) = baseline_short {
                assert_reports_bit_identical(
                    &actual_s,
                    base,
                    &format!("interior_short z={z} vs z=0 rho={rho}"),
                );
            } else {
                baseline_short = Some(actual_s);
            }
        }
    }
}

#[test]
fn interior_zero_levels_scaling_is_o1_independent_of_z() {
    let rounds = 20_000_usize;
    let z_values = [0_usize, 1_000_usize, 10_000_usize, 100_000_usize];

    for rho in [0.0_f64, 0.25_f64, 0.5_f64, 1.0_f64] {
        let (acc_0, book_0, cfg_0) = build_long_chain_with_interior_zeros(0, rounds, rho);
        let warm =
            simulate_cascade(black_box(&acc_0), black_box(&book_0), black_box(&cfg_0)).unwrap();
        assert_eq!(warm.accounts_liquidated, rounds);
        assert_eq!(warm.rounds_to_converge, rounds + 1);

        let mut ns_by_z = Vec::with_capacity(z_values.len());
        let mut dt_by_z = Vec::with_capacity(z_values.len());

        for &z in &z_values {
            let (acc, book, cfg) = build_long_chain_with_interior_zeros(z, rounds, rho);
            let t = Instant::now();
            let rep = simulate_cascade(black_box(&acc), black_box(&book), black_box(&cfg)).unwrap();
            let dt = t.elapsed();

            assert_reports_bit_identical(
                &rep,
                &warm,
                &format!("interior_long_scaling Z={z} vs Z=0 rho={rho}"),
            );
            let ns_per_round = (dt.as_secs_f64() * 1.0e9) / (rounds as f64);
            ns_by_z.push(ns_per_round);
            dt_by_z.push(dt);
        }

        let ratio_100k_vs_0 = ns_by_z[3] / ns_by_z[0].max(1.0);
        eprintln!(
            "r6_p3_interior_long_scaling rho={rho}: Z=0 ({:.2} ms, {:.1} ns/round), Z=1k ({:.2} ms, {:.1} ns/round), Z=10k ({:.2} ms, {:.1} ns/round), Z=100k ({:.2} ms, {:.1} ns/round), ratio_100k_vs_0={ratio_100k_vs_0:.2}x",
            dt_by_z[0].as_secs_f64() * 1_000.0,
            ns_by_z[0],
            dt_by_z[1].as_secs_f64() * 1_000.0,
            ns_by_z[1],
            dt_by_z[2].as_secs_f64() * 1_000.0,
            ns_by_z[2],
            dt_by_z[3].as_secs_f64() * 1_000.0,
            ns_by_z[3],
        );

        assert!(
            dt_by_z[3].as_secs_f64() < 1.0,
            "interior long Z=100k, R=20k at rho={rho} took too long: {:?}",
            dt_by_z[3]
        );
        assert!(
            ratio_100k_vs_0 < 5.0,
            "interior long Z=100k / Z=0 ratio={ratio_100k_vs_0:.2}x at rho={rho} suggests O(Z * R) scaling"
        );
    }

    // Mirrored ask-side scaling across Z = 0, 1_000, 10_000, 100_000 and rho = 0.0, 0.25, 0.5, 1.0.
    for rho in [0.0_f64, 0.25_f64, 0.5_f64, 1.0_f64] {
        let (acc_0, book_0, cfg_0) = build_short_chain_with_interior_zeros(0, rounds, rho);
        let warm =
            simulate_cascade(black_box(&acc_0), black_box(&book_0), black_box(&cfg_0)).unwrap();
        assert_eq!(warm.accounts_liquidated, rounds);
        assert_eq!(warm.rounds_to_converge, rounds + 1);

        let mut ns_by_z = Vec::with_capacity(z_values.len());
        let mut dt_by_z = Vec::with_capacity(z_values.len());

        for &z in &z_values {
            let (acc, book, cfg) = build_short_chain_with_interior_zeros(z, rounds, rho);
            let t = Instant::now();
            let rep = simulate_cascade(black_box(&acc), black_box(&book), black_box(&cfg)).unwrap();
            let dt = t.elapsed();

            assert_reports_bit_identical(
                &rep,
                &warm,
                &format!("interior_short_scaling Z={z} vs Z=0 rho={rho}"),
            );
            let ns_per_round = (dt.as_secs_f64() * 1.0e9) / (rounds as f64);
            ns_by_z.push(ns_per_round);
            dt_by_z.push(dt);
        }

        let ratio_100k_vs_0 = ns_by_z[3] / ns_by_z[0].max(1.0);
        eprintln!(
            "r6_p3_interior_short_scaling rho={rho}: Z=0 ({:.2} ms, {:.1} ns/round), Z=1k ({:.2} ms, {:.1} ns/round), Z=10k ({:.2} ms, {:.1} ns/round), Z=100k ({:.2} ms, {:.1} ns/round), ratio_100k_vs_0={ratio_100k_vs_0:.2}x",
            dt_by_z[0].as_secs_f64() * 1_000.0,
            ns_by_z[0],
            dt_by_z[1].as_secs_f64() * 1_000.0,
            ns_by_z[1],
            dt_by_z[2].as_secs_f64() * 1_000.0,
            ns_by_z[2],
            dt_by_z[3].as_secs_f64() * 1_000.0,
            ns_by_z[3],
        );

        assert!(
            dt_by_z[3].as_secs_f64() < 1.0,
            "interior short Z=100k, R=20k at rho={rho} took too long: {:?}",
            dt_by_z[3]
        );
        assert!(
            ratio_100k_vs_0 < 5.0,
            "interior short Z=100k / Z=0 ratio={ratio_100k_vs_0:.2}x at rho={rho} suggests O(Z * R) scaling"
        );
    }
}
