//! Regression tests for Round 3 Issue #33 residual (`R3-P2`):
//! - Drops dust watch entries that remain `Healthy` even across the extreme reachable
//!   mark range for their side instead of rechecking them in every subsequent round.
//! - Moves surviving quantization-band rows into sorted tighter-threshold queues (`band_down`
//!   and `band_up`) instead of `O(watch * rounds)` per-round linear scans.
//! - Verifies 100% bit-identical parity against the naive `O(accounts * rounds)` reference
//!   oracle across dust longs, dust shorts (both unreached and eventually breached),
//!   quantization-band accounts, non-monotone quantization boundary cases (`q=1e-6, mm=0.9`),
//!   high-MM longs (`mm_rate > 1`), `mm_rate = 1.0`, oscillating mixed books, and 1,000
//!   randomized differential cases.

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

/// Exact `O(accounts * rounds)` reference oracle for bit-exact parity testing.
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

fn build_chain_with_dust_longs(
    chain_len: usize,
    dust_count: usize,
) -> (Vec<SimulatedAccount>, BookDepthModel, CascadeConfig) {
    // Reproduces Round 3 R3-P2 scenario (`n4_cascade_chain_variants`):
    // `chain_len` long accounts spaced so each round's impact (`gamma = 0.001`) tips
    // exactly one more account starting from mark 85.0, plus `dust_count` dust longs
    // (`position_qty = 1e-9, initial_cash = 0.0, entry_price = 100.0, mm = 0.05`).
    // Their trigger is 100 / 0.95 = 105.26 >= 85.0, so the cursor pops all dust rows
    // in round 0, while equity and mm both quantize to 0 at 1e-6 for all reachable marks.
    let gamma = 0.001_f64;
    let mut accounts = Vec::with_capacity(chain_len + dust_count);
    for k in 0..chain_len {
        let p_k = 85.0 - gamma * (k as f64);
        let threshold_cash = 100.0 - 0.95 * p_k;
        accounts.push(SimulatedAccount {
            account_id: (k as u64) + 1,
            initial_cash: threshold_cash - 0.0002,
            position_qty: 1.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }
    for d in 0..dust_count {
        accounts.push(SimulatedAccount {
            account_id: (chain_len as u64) + (d as u64) + 1,
            initial_cash: 0.0,
            position_qty: 1.0e-9,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }

    let book = BookDepthModel {
        bid_levels: vec![LiquidityLevel {
            price_ticks: 80,
            qty_lots: (chain_len as u64) + 100,
        }],
        ask_levels: vec![],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate: 0.0,
    };

    let cfg = CascadeConfig {
        initial_mark_price: 100.0,
        initial_shock_pct: -0.15,
        permanent_impact_gamma: gamma,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 1_000_000.0,
        max_rounds: usize::MAX,
    };

    (accounts, book, cfg)
}

#[test]
fn issue_33_r3_p2_dust_longs_40k_chain_subquadratic_and_matches_oracle() {
    // Exact bit-parity against naive oracle at A = 500 chain + 500 dust longs.
    let (accts_500, book_500, cfg_500) = build_chain_with_dust_longs(500, 500);
    let fast_500 = simulate_cascade(&accts_500, &book_500, &cfg_500).unwrap();
    let naive_500 = naive_simulate_cascade(&accts_500, &book_500, &cfg_500).unwrap();
    assert_reports_bit_identical(&fast_500, &naive_500);
    assert_eq!(fast_500.accounts_liquidated, 500);
    assert_eq!(fast_500.rounds_to_converge, 501);

    // Measure scaling across A = 5,000 -> 40,000 (previously 105ms -> 6.54s in release).
    let mut elapsed_40k = 0.0_f64;
    for &n in &[5_000_usize, 20_000, 40_000] {
        let (accts, book, cfg) = build_chain_with_dust_longs(n, n);
        let t0 = Instant::now();
        let rep = simulate_cascade(black_box(&accts), black_box(&book), black_box(&cfg)).unwrap();
        let dt = t0.elapsed();
        assert_eq!(rep.accounts_liquidated, n);
        assert_eq!(rep.rounds_to_converge, n + 1);
        eprintln!(
            "issue_33_r3_p2_dust_longs_A={n}_elapsed_ms={:.3}",
            dt.as_secs_f64() * 1_000.0
        );
        if n == 40_000 {
            elapsed_40k = dt.as_secs_f64();
        }
    }
    assert!(
        elapsed_40k < 1.0,
        "40k chain + 40k dust longs took too long (expected sub-second even in debug): {elapsed_40k:.3}s"
    );
}

#[test]
fn issue_33_r3_p2_dust_shorts_tight_queue_fast_and_breaches_at_600() {
    // 1. Dust shorts (`q = -1e-9, cash = 0, entry = 100, mm = 0.05`) alongside a rising
    // short chain: conservative trigger is 100/1.05 = 95.24 <= mark 115, so all dust shorts
    // are popped in round 0, stay Healthy until mark >= 600, and sit in `band_up` in O(1)/round.
    let n = 10_000_usize;
    let gamma = 0.001_f64;
    let mut accts = Vec::with_capacity(2 * n);
    for k in 0..n {
        let p_k = 115.0 + gamma * (k as f64);
        let threshold_cash = 1.05 * p_k - 100.0;
        accts.push(SimulatedAccount {
            account_id: (k as u64) + 1,
            initial_cash: threshold_cash - 0.0002,
            position_qty: -1.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }
    for d in 0..n {
        accts.push(SimulatedAccount {
            account_id: (n as u64) + (d as u64) + 1,
            initial_cash: 0.0,
            position_qty: -1.0e-9,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }
    let book = BookDepthModel {
        bid_levels: vec![],
        ask_levels: vec![LiquidityLevel {
            price_ticks: 130,
            qty_lots: (n as u64) + 1_000,
        }],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate: 0.0,
    };
    let cfg = CascadeConfig {
        initial_mark_price: 100.0,
        initial_shock_pct: 0.15,
        permanent_impact_gamma: gamma,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 1_000_000.0,
        max_rounds: usize::MAX,
    };

    let t0 = Instant::now();
    let rep = simulate_cascade(black_box(&accts), black_box(&book), black_box(&cfg)).unwrap();
    let dt = t0.elapsed();
    assert_eq!(rep.accounts_liquidated, n);
    assert_eq!(rep.rounds_to_converge, n + 1);
    assert!(
        dt.as_secs_f64() < 1.0,
        "10k short chain + 10k dust shorts took too long: {dt:?}"
    );

    // 2. When mark actually climbs past 600.0, those dust shorts DO breach at exact quantum
    // crossing and match the naive oracle bit-identically.
    let mut climb_accts = Vec::new();
    for k in 0..200 {
        let p_k = 115.0 + 2.5 * (k as f64);
        let threshold_cash = 1.05 * p_k - 100.0;
        climb_accts.push(SimulatedAccount {
            account_id: (k as u64) + 1,
            initial_cash: threshold_cash - 0.01,
            position_qty: -1.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }
    for d in 0..25 {
        climb_accts.push(SimulatedAccount {
            account_id: 1_000 + d,
            initial_cash: 0.0,
            position_qty: -1.0e-9 - (d as f64) * 1.0e-11,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        });
    }
    let climb_cfg = CascadeConfig {
        initial_mark_price: 100.0,
        initial_shock_pct: 0.15,
        permanent_impact_gamma: 2.5,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.0005,
        initial_insurance_fund: 1_000_000.0,
        max_rounds: usize::MAX,
    };
    let fast_climb = simulate_cascade(&climb_accts, &book, &climb_cfg).unwrap();
    let naive_climb = naive_simulate_cascade(&climb_accts, &book, &climb_cfg).unwrap();
    assert_reports_bit_identical(&fast_climb, &naive_climb);
    assert_eq!(fast_climb.accounts_liquidated, 225);
}

#[test]
fn issue_33_r3_p2_quantization_non_monotone_and_high_mm_oscillating_parity() {
    // Covers two subtle mathematical corner cases:
    // 1. Long with `q = 1e-6, entry = 100, cash = 99.6e-6, mm = 0.9`:
    //    - At M = 0.0001: equity = -0.3999e-6 (rounds to 0), mm ~ 0 (rounds to 0) -> Healthy.
    //    - At M = 0.6:    equity = +0.2e-6    (rounds to 0), mm = 0.54e-6 (rounds to 1) -> Breached!
    //    - At M = 10.0:   equity = 9.6e-6     (rounds to 10), mm = 9.0e-6 (rounds to 9) -> Healthy.
    //    Ensure an oscillating cascade that visits M = 0.0001 and bounces back to M = 0.6
    //    catches the breach bit-identically with the naive oracle.
    let sneaky_long = SimulatedAccount {
        account_id: 1,
        initial_cash: 99.6e-6,
        position_qty: 1.0e-6,
        entry_price: 100.0,
        initial_margin_rate: 0.95,
        maintenance_margin_rate: 0.90,
    };
    // High-MM long (mm_rate = 1.25 -> Upward trigger) plus mm_rate = 1.0 (AlwaysWatch) dust + band.
    let high_mm_long = SimulatedAccount {
        account_id: 2,
        initial_cash: 10.0,
        position_qty: 1.0e-6,
        entry_price: 100.0,
        initial_margin_rate: 1.50,
        maintenance_margin_rate: 1.25,
    };
    let mm_one_dust = SimulatedAccount {
        account_id: 3,
        initial_cash: 0.0,
        position_qty: 1.0e-9,
        entry_price: 100.0,
        initial_margin_rate: 1.0,
        maintenance_margin_rate: 1.0,
    };
    let mm_one_healthy = SimulatedAccount {
        account_id: 4,
        initial_cash: 500.0,
        position_qty: 1.0,
        entry_price: 100.0,
        initial_margin_rate: 1.0,
        maintenance_margin_rate: 1.0,
    };
    // Drivers that push mark down first, then a short liquidates and pushes mark up to ~0.6.
    let down_driver = SimulatedAccount {
        account_id: 5,
        initial_cash: 0.0,
        position_qty: 10.0,
        entry_price: 100.0,
        initial_margin_rate: 0.10,
        maintenance_margin_rate: 0.05,
    };
    let up_driver = SimulatedAccount {
        account_id: 6,
        initial_cash: -100.0,
        position_qty: -0.5999,
        entry_price: 100.0,
        initial_margin_rate: 0.10,
        maintenance_margin_rate: 0.05,
    };

    let accts = vec![
        sneaky_long,
        high_mm_long,
        mm_one_dust,
        mm_one_healthy,
        down_driver,
        up_driver,
    ];
    let book = BookDepthModel {
        bid_levels: vec![LiquidityLevel {
            price_ticks: 1,
            qty_lots: 100,
        }],
        ask_levels: vec![LiquidityLevel {
            price_ticks: 2,
            qty_lots: 100,
        }],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate: 0.5,
    };

    for &gamma in &[0.1, 0.5, 1.0, 10.0] {
        let cfg = CascadeConfig {
            initial_mark_price: 100.0,
            initial_shock_pct: -0.90,
            permanent_impact_gamma: gamma,
            max_unfilled_slippage_pct: 0.25,
            closeout_fee_rate: 0.001,
            initial_insurance_fund: 10_000.0,
            max_rounds: 32,
        };
        let actual = simulate_cascade(&accts, &book, &cfg).unwrap();
        let expected = naive_simulate_cascade(&accts, &book, &cfg).unwrap();
        assert_reports_bit_identical(&actual, &expected);
    }

    // Direct test starting at min_mark_floor = 0.0001 then driven to M = 0.6 by a single short.
    let bounce_accts = vec![
        sneaky_long,
        SimulatedAccount {
            account_id: 10,
            initial_cash: 0.0,
            position_qty: -0.5999,
            entry_price: 0.0001,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
    ];
    let bounce_cfg = CascadeConfig {
        initial_mark_price: 100.0,
        initial_shock_pct: -0.999999,
        permanent_impact_gamma: 1.0,
        max_unfilled_slippage_pct: 0.1,
        closeout_fee_rate: 0.0,
        initial_insurance_fund: 1_000.0,
        max_rounds: 16,
    };
    let fast_bounce = simulate_cascade(&bounce_accts, &book, &bounce_cfg).unwrap();
    let naive_bounce = naive_simulate_cascade(&bounce_accts, &book, &bounce_cfg).unwrap();
    assert_reports_bit_identical(&fast_bounce, &naive_bounce);
    assert_eq!(fast_bounce.accounts_liquidated, 2);
}

#[test]
fn issue_33_r3_p2_randomized_dust_and_band_1000_cases_bit_identical() {
    let mut rng = XorShift64(0xCAFE_BABE_F00D_1234);

    for case_idx in 0..1_000 {
        let n_accts = ((rng.next() % 70) + 1) as usize;
        let p0 = rng.range_f64(5.0, 400.0);
        let shock = rng.range_f64(-0.60, 0.60);
        let shocked = (p0 * (1.0 + shock)).max(p0 * 1.0e-6);
        let gamma = if rng.next().is_multiple_of(6) {
            0.0
        } else {
            rng.range_f64(0.0001, 0.25)
        };
        let max_rounds = ((rng.next() % 30) + 1) as usize;

        let accounts: Vec<SimulatedAccount> = (0..n_accts)
            .map(|i| {
                let kind = rng.next() % 10;
                let qty = match kind {
                    0 => 0.0,
                    // Dust longs and shorts (`1e-11`..`1e-6`)
                    1 | 2 => rng.range_f64(1.0e-11, 1.0e-6),
                    3 | 4 => -rng.range_f64(1.0e-11, 1.0e-6),
                    // Regular longs and shorts
                    5..=7 => rng.range_f64(0.1, 20.0),
                    _ => -rng.range_f64(0.1, 20.0),
                };
                let entry = p0 * rng.range_f64(0.5, 1.5);
                let mm_rate = match rng.next() % 16 {
                    0 => 0.0,
                    1 => 1.0,
                    2 => 1.0 + rng.range_f64(-5.0e-10, 5.0e-10),
                    3 => rng.range_f64(1.01, 1.6),
                    4 => rng.range_f64(0.85, 0.99),
                    _ => rng.range_f64(0.02, 0.25),
                };
                let im_rate = mm_rate + rng.range_f64(0.0, 0.20);
                let abs_q = qty.abs();
                let cash = match rng.next() % 4 {
                    // Right inside the 1e-6 quantization band around shocked mark
                    0 if abs_q > 0.0 => {
                        let jitter = rng.range_f64(-1.5e-6, 1.5e-6);
                        abs_q * shocked * mm_rate - qty * (shocked - entry) + jitter
                    }
                    // Near zero cash (dust longs trigger above shocked mark)
                    1 => rng.range_f64(-1.0e-6, 1.0e-6),
                    // Deeply underwater or well-funded
                    _ => abs_q * entry * rng.range_f64(-0.2, 0.5),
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

        let n_bids = (rng.next() % 6) as usize;
        let n_asks = (rng.next() % 6) as usize;
        let bid_levels = (0..n_bids)
            .map(|l| LiquidityLevel {
                price_ticks: (1000_usize.saturating_sub(l * 5)) as u128,
                qty_lots: rng.next() % 40,
            })
            .collect();
        let ask_levels = (0..n_asks)
            .map(|l| LiquidityLevel {
                price_ticks: (1005 + l * 5) as u128,
                qty_lots: rng.next() % 40,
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
