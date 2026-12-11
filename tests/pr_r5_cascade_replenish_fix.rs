//! Regression tests for Round 5 Issue #62:
//! - Resets / shrinks `dirty_end` in `replenish_levels` so full replenishment clears the
//!   dirty prefix and partial replenishment tracks the highest level still below `initial_qty`.
//! - Verifies 100% bit-identical parity against the naive full-book reference oracle across
//!   `replenishment_rate = 1.0` (deep round-0 depletion followed by shallow rounds),
//!   IEEE-754 1-ULP rounding ties (`1.0 + f64::EPSILON`, `1.0 - f64::EPSILON / 2.0`,
//!   `1.0 - f64::EPSILON`), partial replenishment (`0.25`, `0.5`, `0.75`), and zero
//!   replenishment (`0.0`).
//! - Verifies multi-scale shallow-after-deep cascades (`500` vs `10_000` historical levels)
//!   produce identical traces and match the reference oracle bit-for-bit.

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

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

/// Naive full-book reference oracle (`O(accounts * rounds)` and full-book replenish).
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
        "{ctx}: trace len"
    );
    for (idx, (a, b)) in actual
        .per_round_trace
        .iter()
        .zip(&expected.per_round_trace)
        .enumerate()
    {
        assert_round_bit_identical(a, b, &format!("{ctx} round {idx}"));
    }
}

fn build_deep_then_shallow_fixture(
    hist_levels: usize,
    qty_per_level: u64,
    shallow_rounds: usize,
    flat_prices: bool,
    replenishment_rate: f64,
) -> (Vec<SimulatedAccount>, BookDepthModel, CascadeConfig) {
    let deep_qty = (hist_levels as f64) * (qty_per_level as f64);
    let gamma = 0.0001_f64;
    let mut accounts = Vec::with_capacity(1 + shallow_rounds);
    accounts.push(SimulatedAccount {
        account_id: 1,
        initial_cash: 0.0,
        position_qty: deep_qty,
        entry_price: 100_000.0,
        initial_margin_rate: 0.10,
        maintenance_margin_rate: 0.05,
    });
    let post_r0_mark = 85_000.0 - gamma * deep_qty;
    for k in 0..shallow_rounds {
        let p_k = post_r0_mark - (k as f64) * gamma;
        let threshold_cash = 100_000.0 - 0.95 * p_k;
        accounts.push(SimulatedAccount {
            account_id: (k as u64) + 2,
            initial_cash: threshold_cash - 0.00005,
            position_qty: 1.0,
            entry_price: 100_000.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }
    let book = BookDepthModel {
        bid_levels: (0..hist_levels as u128)
            .map(|lvl| LiquidityLevel {
                price_ticks: if flat_prices { 85_000 } else { 85_000 - lvl },
                qty_lots: qty_per_level,
            })
            .collect(),
        ask_levels: vec![LiquidityLevel {
            price_ticks: 100_001,
            qty_lots: 1_000,
        }],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate,
    };
    let config = CascadeConfig {
        initial_mark_price: 100_000.0,
        initial_shock_pct: -0.15,
        permanent_impact_gamma: gamma,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 1.0e12,
        max_rounds: 500,
    };
    (accounts, book, config)
}

#[test]
fn bit_exact_parity_across_full_partial_and_zero_replenishment() {
    for rho in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let (accounts, book, cfg) = build_deep_then_shallow_fixture(250, 20, 60, false, rho);
        let actual = simulate_cascade(&accounts, &book, &cfg).unwrap();
        let expected = naive_simulate_cascade(&accounts, &book, &cfg).unwrap();
        assert_eq!(actual.accounts_liquidated, 61);
        assert_eq!(actual.rounds_to_converge, 62);
        assert_reports_bit_identical(&actual, &expected, &format!("deep_then_shallow rho={rho}"));
    }
}

#[test]
fn bit_exact_parity_mixed_long_short_oscillating_replenishment_rates() {
    for rho in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let accounts = vec![
            // Round 0: deep sell across multiple bid levels + short buy across ask levels.
            SimulatedAccount {
                account_id: 1,
                initial_cash: 0.0,
                position_qty: 420.0,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            },
            SimulatedAccount {
                account_id: 2,
                initial_cash: 10.0,
                position_qty: -30.0,
                entry_price: 70.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            },
            // Round 1: triggered after downward move of -3.90 (mark = 81.10).
            SimulatedAccount {
                account_id: 3,
                initial_cash: 22.85,
                position_qty: 1.0,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            },
            // Round 2: triggered only if round 1 moves mark down further.
            SimulatedAccount {
                account_id: 4,
                initial_cash: 22.96,
                position_qty: 1.0,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            },
            // Deeply overcollateralized short that remains healthy.
            SimulatedAccount {
                account_id: 5,
                initial_cash: 5_000.0,
                position_qty: -10.0,
                entry_price: 85.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            },
        ];
        let book = BookDepthModel {
            bid_levels: (0..40_u128)
                .map(|lvl| LiquidityLevel {
                    price_ticks: 85 - lvl,
                    qty_lots: 15,
                })
                .collect(),
            ask_levels: (0..10_u128)
                .map(|lvl| LiquidityLevel {
                    price_ticks: 86 + lvl,
                    qty_lots: 10,
                })
                .collect(),
            tick_scale: 1.0,
            lot_scale: 1.0,
            replenishment_rate: rho,
        };
        let cfg = CascadeConfig {
            initial_mark_price: 100.0,
            initial_shock_pct: -0.15,
            permanent_impact_gamma: 0.01,
            max_unfilled_slippage_pct: 0.25,
            closeout_fee_rate: 0.001,
            initial_insurance_fund: 100_000.0,
            max_rounds: 32,
        };
        let actual = simulate_cascade(&accounts, &book, &cfg).unwrap();
        let expected = naive_simulate_cascade(&accounts, &book, &cfg).unwrap();
        assert_reports_bit_identical(&actual, &expected, &format!("mixed rho={rho}"));
    }
}

#[test]
fn bit_exact_parity_ieee754_one_ulp_tie_levels_at_full_replenishment() {
    // Exercise IEEE-754 1-ULP tie recovery across rounds at replenishment_rate = 1.0:
    // - lot_scale = 1.0 + EPSILON: bid_levels[1] (initial_qty = 1.0 + EPSILON) is depleted to
    //   EPSILON / 2.0 in round 0; round 0 replenish restores it to 1.0 (< initial_qty by 1 ULP).
    // - Round 1 only touches bid_levels[0] (shallow), so replenish must keep dirty_end >= 2 and
    //   finish restoring bid_levels[1] to 1.0 + EPSILON before round 2 sweeps past it again.
    for lot_scale in [
        1.0 + f64::EPSILON,
        1.0 - f64::EPSILON,
        1.0 - f64::EPSILON / 2.0,
    ] {
        let q0 = 100.0 * lot_scale;
        let gamma = 0.01_f64;
        let r0_flow = q0 + 1.0 + f64::EPSILON / 2.0;
        let mark_r1 = 85.0 - gamma * r0_flow;
        let mark_r2 = mark_r1 - gamma * 1.0;

        let accounts = vec![
            // Round 0: two longs consume level 0 + level 1 down to ~EPSILON/2 (or EPSILON/4).
            SimulatedAccount {
                account_id: 1,
                initial_cash: 0.0,
                position_qty: q0 + 0.5,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            },
            SimulatedAccount {
                account_id: 2,
                initial_cash: 0.0,
                position_qty: 0.5 + f64::EPSILON / 2.0,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            },
            // Round 1: shallow sell of 1.0 lot (only consumes bid_levels[0], never touches level 1).
            SimulatedAccount {
                account_id: 3,
                initial_cash: (100.0 - 0.95 * mark_r1) - 0.001,
                position_qty: 1.0,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            },
            // Round 2: deep sell consuming bid_levels[0] + all of bid_levels[1] + spillover to level 2.
            SimulatedAccount {
                account_id: 4,
                initial_cash: (q0 + 1.0 + 4.0 * f64::EPSILON) * (100.0 - 0.95 * mark_r2) - 0.001,
                position_qty: q0 + 1.0 + 4.0 * f64::EPSILON,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            },
        ];

        let book = BookDepthModel {
            bid_levels: vec![
                LiquidityLevel {
                    price_ticks: 85,
                    qty_lots: 100,
                },
                LiquidityLevel {
                    price_ticks: 80,
                    qty_lots: 1,
                },
                LiquidityLevel {
                    price_ticks: 70,
                    qty_lots: 10,
                },
            ],
            ask_levels: vec![LiquidityLevel {
                price_ticks: 101,
                qty_lots: 100,
            }],
            tick_scale: 1.0,
            lot_scale,
            replenishment_rate: 1.0,
        };
        let cfg = CascadeConfig {
            initial_mark_price: 100.0,
            initial_shock_pct: -0.15,
            permanent_impact_gamma: gamma,
            max_unfilled_slippage_pct: 0.25,
            closeout_fee_rate: 0.0,
            initial_insurance_fund: 100_000.0,
            max_rounds: 16,
        };

        let actual = simulate_cascade(&accounts, &book, &cfg).unwrap();
        let expected = naive_simulate_cascade(&accounts, &book, &cfg).unwrap();
        assert_eq!(actual.accounts_liquidated, 4);
        assert_eq!(actual.rounds_to_converge, 4);
        assert_eq!(actual.per_round_trace[0].newly_liquidated, 2);
        assert_eq!(actual.per_round_trace[1].newly_liquidated, 1);
        assert_eq!(actual.per_round_trace[2].newly_liquidated, 1);
        assert_eq!(actual.per_round_trace[3].newly_liquidated, 0);
        assert_reports_bit_identical(
            &actual,
            &expected,
            &format!("ulp_tie lot_scale={lot_scale}"),
        );
    }
}

#[test]
fn multi_scale_shallow_after_deep_identical_traces() {
    // 500 levels x 200 lots vs 10,000 levels x 10 lots (same total depth 100,000 lots).
    // With flat prices on the bid book, round-by-round traces must be bit-identical across scales
    // and match the naive full-book reference oracle.
    let (acc_500, book_500, cfg_500) = build_deep_then_shallow_fixture(500, 200, 150, true, 1.0);
    let (acc_10k, book_10k, cfg_10k) = build_deep_then_shallow_fixture(10_000, 10, 150, true, 1.0);

    let rep_500 = simulate_cascade(&acc_500, &book_500, &cfg_500).unwrap();
    let rep_10k = simulate_cascade(&acc_10k, &book_10k, &cfg_10k).unwrap();
    let ref_500 = naive_simulate_cascade(&acc_500, &book_500, &cfg_500).unwrap();

    assert_eq!(rep_500.accounts_liquidated, 151);
    assert_eq!(rep_500.rounds_to_converge, 152);
    assert_reports_bit_identical(&rep_500, &ref_500, "multi_scale_flat 500 vs oracle");
    assert_reports_bit_identical(&rep_10k, &rep_500, "multi_scale_flat 10k vs 500");

    // Also verify descending-price books (different round-0 VWAP, identical subsequent shallow rounds).
    let (desc_acc_500, desc_book_500, desc_cfg_500) =
        build_deep_then_shallow_fixture(500, 200, 150, false, 1.0);
    let (desc_acc_10k, desc_book_10k, desc_cfg_10k) =
        build_deep_then_shallow_fixture(10_000, 10, 150, false, 1.0);

    let desc_rep_500 = simulate_cascade(&desc_acc_500, &desc_book_500, &desc_cfg_500).unwrap();
    let desc_rep_10k = simulate_cascade(&desc_acc_10k, &desc_book_10k, &desc_cfg_10k).unwrap();
    let desc_ref_10k =
        naive_simulate_cascade(&desc_acc_10k, &desc_book_10k, &desc_cfg_10k).unwrap();

    assert_reports_bit_identical(
        &desc_rep_10k,
        &desc_ref_10k,
        "multi_scale_desc 10k vs oracle",
    );
    assert_eq!(
        desc_rep_500.per_round_trace.len(),
        desc_rep_10k.per_round_trace.len()
    );
    for r in 1..desc_rep_500.per_round_trace.len() {
        assert_round_bit_identical(
            &desc_rep_500.per_round_trace[r],
            &desc_rep_10k.per_round_trace[r],
            &format!("multi_scale_desc shallow round {r}"),
        );
    }
}
