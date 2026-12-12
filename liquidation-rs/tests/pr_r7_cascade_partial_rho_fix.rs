//! Regression tests for Round 7 Issue #62 / N-3:
//! - Lazy per-level replenishment (`DepthCursor::last_round` + O(1) cursor reset at
//!   round end) eliminates the `O(D * R)` prefix walk after a deep round-0 sweep for
//!   both partial (`0 < rho < 1`) and full (`rho = 1`) replenishment.
//! - Verifies bit-exact parity vs the naive eager oracle on deep-sweep + 2,000-round
//!   shallow tails and on deep revisits with `delta <= 32`.
//! - Verifies `<= 1e-12` relative tolerance vs the naive eager oracle when deep levels
//!   are revisited after `delta > 32` (`rho = 0.25`, `0.5`) and bit-exact parity at
//!   `rho = 1.0`.
//! - Verifies `O(1)` per-round shallow cost independent of historical depth `D`
//!   (`D = 1,000` vs `D = 20,000` at `rho = 0.25` and `rho = 1.0`).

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

/// Naive eager-book reference oracle (full-book replenishment every round).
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

fn assert_rel_close(actual: f64, expected: f64, tol: f64, ctx: &str) {
    let denom = expected.abs().max(1.0);
    let rel = (actual - expected).abs() / denom;
    assert!(
        rel <= tol,
        "{ctx}: actual={actual} expected={expected} rel_err={rel} > tol={tol}"
    );
}

fn assert_reports_close(actual: &CascadeReport, expected: &CascadeReport, tol: f64, ctx: &str) {
    assert_rel_close(
        actual.terminal_price,
        expected.terminal_price,
        tol,
        &format!("{ctx}: terminal_price"),
    );
    assert_rel_close(
        actual.total_endogenous_slippage_pct,
        expected.total_endogenous_slippage_pct,
        tol,
        &format!("{ctx}: total_endogenous_slippage_pct"),
    );
    assert_eq!(
        actual.accounts_liquidated, expected.accounts_liquidated,
        "{ctx}: accounts_liquidated"
    );
    assert_rel_close(
        actual.total_closeout_notional,
        expected.total_closeout_notional,
        tol,
        &format!("{ctx}: total_closeout_notional"),
    );
    assert_rel_close(
        actual.peak_insurance_draw,
        expected.peak_insurance_draw,
        tol,
        &format!("{ctx}: peak_insurance_draw"),
    );
    assert_rel_close(
        actual.remaining_insurance_fund,
        expected.remaining_insurance_fund,
        tol,
        &format!("{ctx}: remaining_insurance_fund"),
    );
    assert_eq!(
        actual.insurance_exhausted, expected.insurance_exhausted,
        "{ctx}: insurance_exhausted"
    );
    assert_rel_close(
        actual.total_adl_shortfall,
        expected.total_adl_shortfall,
        tol,
        &format!("{ctx}: total_adl_shortfall"),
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
        assert_eq!(a.round, b.round, "{ctx} round {idx}: round");
        assert_eq!(
            a.newly_liquidated, b.newly_liquidated,
            "{ctx} round {idx}: newly_liquidated"
        );
        assert_rel_close(
            a.mark_price,
            b.mark_price,
            tol,
            &format!("{ctx} round {idx}: mark_price"),
        );
        assert_rel_close(
            a.closeout_notional,
            b.closeout_notional,
            tol,
            &format!("{ctx} round {idx}: closeout_notional"),
        );
        assert_rel_close(
            a.signed_net_flow,
            b.signed_net_flow,
            tol,
            &format!("{ctx} round {idx}: signed_net_flow"),
        );
        assert_rel_close(
            a.insurance_draw,
            b.insurance_draw,
            tol,
            &format!("{ctx} round {idx}: insurance_draw"),
        );
        assert_rel_close(
            a.adl_shortfall,
            b.adl_shortfall,
            tol,
            &format!("{ctx} round {idx}: adl_shortfall"),
        );
        assert_rel_close(
            a.endogenous_price_delta,
            b.endogenous_price_delta,
            tol,
            &format!("{ctx} round {idx}: endogenous_price_delta"),
        );
    }
}

/// Builds a deep round-0 sweep (`D` one-unit levels) followed by `R` 1-unit shallow rounds,
/// with optional follow-up deep whale sweeps scheduled at specific shallow-round indices.
fn build_n3_deep_then_shallow_with_revisits(
    hist_depth: usize,
    shallow_rounds: usize,
    revisits: &[(usize, f64)],
    replenishment_rate: f64,
) -> (Vec<SimulatedAccount>, BookDepthModel, CascadeConfig) {
    let gamma = 1.0e-4_f64;
    let initial_mark = 100_000.0_f64;
    let shocked_mark = initial_mark * 0.85;
    let deep_qty = hist_depth as f64;

    let mut accounts = Vec::with_capacity(1 + shallow_rounds + revisits.len());
    // Round 0 whale: sweeps all `hist_depth` bid levels.
    accounts.push(SimulatedAccount {
        account_id: 1,
        initial_cash: 0.0,
        position_qty: deep_qty,
        entry_price: initial_mark,
        initial_margin_rate: 0.10,
        maintenance_margin_rate: 0.05,
    });

    // Build sequential chain after round 0, accounting for cumulative flow of any revisit whales.
    let mut cumulative_flow = deep_qty;
    let mut next_revisit_idx = 0_usize;
    let mut next_id = 2_u64;

    for step in 0..shallow_rounds {
        let p_step = shocked_mark - gamma * cumulative_flow;
        let threshold_cash = initial_mark - 0.95 * p_step;
        accounts.push(SimulatedAccount {
            account_id: next_id,
            initial_cash: threshold_cash - 0.00005,
            position_qty: 1.0,
            entry_price: initial_mark,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
        next_id += 1;
        cumulative_flow += 1.0;

        while next_revisit_idx < revisits.len() && revisits[next_revisit_idx].0 == step + 1 {
            let revisit_qty = revisits[next_revisit_idx].1;
            let p_rev = shocked_mark - gamma * cumulative_flow;
            let cash_per_unit = initial_mark - 0.95 * p_rev;
            accounts.push(SimulatedAccount {
                account_id: next_id,
                initial_cash: revisit_qty * cash_per_unit - 0.5,
                position_qty: revisit_qty,
                entry_price: initial_mark,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            });
            next_id += 1;
            cumulative_flow += revisit_qty;
            next_revisit_idx += 1;
        }
    }

    let book = BookDepthModel {
        bid_levels: (0..hist_depth as u128)
            .map(|lvl| LiquidityLevel {
                price_ticks: 85_000 - lvl,
                qty_lots: 1,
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
        initial_mark_price: initial_mark,
        initial_shock_pct: -0.15,
        permanent_impact_gamma: gamma,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 1.0e12,
        max_rounds: usize::MAX,
    };

    (accounts, book, config)
}

#[test]
fn deep_sweep_10k_then_2k_shallow_rounds_bit_exact_vs_eager_oracle() {
    for rho in [0.25_f64, 0.5_f64, 1.0_f64] {
        let (accounts, book, cfg) =
            build_n3_deep_then_shallow_with_revisits(10_000, 2_000, &[], rho);
        let actual = simulate_cascade(&accounts, &book, &cfg).unwrap();
        let expected = naive_simulate_cascade(&accounts, &book, &cfg).unwrap();

        assert_eq!(actual.accounts_liquidated, 2_001);
        assert_eq!(actual.rounds_to_converge, 2_002);
        assert_reports_bit_identical(&actual, &expected, &format!("n3_10k_2k rho={rho}"));
    }
}

#[test]
fn revisiting_deep_levels_within_32_rounds_is_bit_exact() {
    // Round 0 sweeps all 10,000 levels; rounds 1..=31 touch only level 0;
    // round 32 revisits deep levels (delta = 32 <= 32), followed by 20 more shallow rounds.
    let revisits = [(31_usize, 9_500.0_f64)];
    for rho in [0.25_f64, 0.5_f64, 1.0_f64] {
        let (accounts, book, cfg) =
            build_n3_deep_then_shallow_with_revisits(10_000, 51, &revisits, rho);
        let actual = simulate_cascade(&accounts, &book, &cfg).unwrap();
        let expected = naive_simulate_cascade(&accounts, &book, &cfg).unwrap();

        assert_eq!(actual.accounts_liquidated, 53);
        assert_eq!(actual.rounds_to_converge, 54);
        assert_reports_bit_identical(&actual, &expected, &format!("revisit_delta_32 rho={rho}"));
    }
}

#[test]
fn revisiting_deep_levels_after_32_rounds_matches_oracle_within_1e12() {
    // Round 0 sweeps all D = 10,000 levels.
    // Round 10 revisits half of the book (delta = 10 <= 32).
    // Rounds 11..=2,000 are shallow (level 0 only).
    // Round 2,001 revisits all 10,000 levels (delta = 1,991 on 0..5,000 and delta = 2,001 on
    // 5,000..10,000 — both > 32), followed by 25 trailing shallow rounds.
    let revisits = [(10_usize, 5_000.0_f64), (2_000_usize, 9_500.0_f64)];
    for rho in [0.25_f64, 0.5_f64, 1.0_f64] {
        let (accounts, book, cfg) =
            build_n3_deep_then_shallow_with_revisits(10_000, 2_025, &revisits, rho);
        let actual = simulate_cascade(&accounts, &book, &cfg).unwrap();
        let expected = naive_simulate_cascade(&accounts, &book, &cfg).unwrap();

        assert_eq!(actual.accounts_liquidated, 2_028);
        assert_eq!(actual.rounds_to_converge, 2_028);

        if rho == 1.0 {
            assert_reports_bit_identical(&actual, &expected, "revisit_after_32 rho=1.0");
        } else {
            assert_reports_close(
                &actual,
                &expected,
                1.0e-12,
                &format!("revisit_after_32 rho={rho}"),
            );
        }
    }
}

#[test]
fn shallow_tail_after_deep_sweep_scales_o1_with_historical_depth() {
    let shallow_rounds = 20_000_usize;

    for rho in [0.25_f64, 1.0_f64] {
        let (acc_1k, book_1k, cfg_1k) =
            build_n3_deep_then_shallow_with_revisits(1_000, shallow_rounds, &[], rho);
        let (acc_20k, book_20k, cfg_20k) =
            build_n3_deep_then_shallow_with_revisits(20_000, shallow_rounds, &[], rho);

        // Warmup run to stabilize branch prediction / allocator cache.
        let rep_1k_warm =
            simulate_cascade(black_box(&acc_1k), black_box(&book_1k), black_box(&cfg_1k)).unwrap();
        assert_eq!(rep_1k_warm.accounts_liquidated, 1 + shallow_rounds);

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

        assert_eq!(rep_1k.accounts_liquidated, 1 + shallow_rounds);
        assert_eq!(rep_20k.accounts_liquidated, 1 + shallow_rounds);
        assert_eq!(rep_1k.rounds_to_converge, 2 + shallow_rounds);
        assert_eq!(rep_20k.rounds_to_converge, 2 + shallow_rounds);

        // Verify all 20,000 shallow rounds match across D=1k and D=20k (bit-identical trace).
        for r in 1..=shallow_rounds {
            assert_eq!(rep_1k.per_round_trace[r].newly_liquidated, 1);
            assert_eq!(rep_20k.per_round_trace[r].newly_liquidated, 1);
            assert_eq!(
                rep_1k.per_round_trace[r].closeout_notional.to_bits(),
                rep_20k.per_round_trace[r].closeout_notional.to_bits()
            );
        }

        let ns_1k = dt_1k.as_secs_f64() * 1.0e9;
        let ns_20k = dt_20k.as_secs_f64() * 1.0e9;
        let ratio = ns_20k / ns_1k.max(1.0);
        eprintln!(
            "n3_scaling rho={rho}: D=1k ({:.3} ms, {:.1} ns/round) vs D=20k ({:.3} ms, {:.1} ns/round), ratio={ratio:.2}x",
            dt_1k.as_secs_f64() * 1_000.0,
            ns_1k / (shallow_rounds as f64),
            dt_20k.as_secs_f64() * 1_000.0,
            ns_20k / (shallow_rounds as f64),
        );

        assert!(
            dt_20k.as_secs_f64() < 1.0,
            "D=20k, R=20k at rho={rho} took too long: {dt_20k:?}"
        );
        // A 20x jump in historical depth D must stay far below 20x total runtime
        // because shallow rounds are O(1) instead of O(D).
        assert!(
            ratio < 5.0,
            "D=20k / D=1k ratio={ratio:.2}x at rho={rho} suggests O(D * R) scaling"
        );
    }
}
