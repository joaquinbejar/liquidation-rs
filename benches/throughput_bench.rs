//! Percentile latency (`p50`, `p95`, `p99`, `p99.9`) and sustained throughput
//! (`ops/sec`) benchmark suite for `liquidation-rs`.
//!
//! Run with:
//! `cargo bench --bench throughput_bench`

#![allow(clippy::float_arithmetic)]

use std::hint::black_box;
use std::time::Instant;

#[cfg(feature = "analytics")]
use liquidation_rs::analytics::{
    BookDepthModel, CascadeConfig, SimulatedAccount, simulate_cascade,
};

use liquidation_rs::{
    AccountHealth, AccountSnapshot, AdlInstrumentInput, AdlPolicy, Adr0014Ranking,
    BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOrdering, CloseoutPolicy,
    CloseoutTarget, CounterpartyCandidate, InversePositionParams, LinearInstrumentRates,
    LinearPositionParams, LiquidationScratch, LiquidityLevel, PerPositionLinearModel,
    PositionSnapshot, ReferencePriceMode, assess_health, compute_insurance_draw,
    inverse_liquidation_price, linear_liquidation_price, plan_adl_with_scratch,
    plan_batch_with_scratch, plan_closeout_with_scratch,
};

const WARMUP_ITERS: usize = 10_000;
const SAMPLES: usize = 20_000;
const BATCH: usize = 64;

struct BenchStats {
    name: &'static str,
    p50_ns: f64,
    p95_ns: f64,
    p99_ns: f64,
    p999_ns: f64,
    mean_ns: f64,
    ops_per_sec: f64,
}

struct BenchBook {
    levels: [LiquidityLevel; 10],
}

impl BookLiquidityView for BenchBook {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if is_sell_close { &self.levels } else { &[] }
    }
}

fn measure<F: FnMut()>(
    name: &'static str,
    ops_per_iter: usize,
    batch: usize,
    samples: usize,
    mut f: F,
) -> BenchStats {
    for _ in 0..WARMUP_ITERS.min(samples) {
        f();
    }

    let mut samples_ns = Vec::with_capacity(samples);
    let total_start = Instant::now();
    for _ in 0..samples {
        let t0 = Instant::now();
        for _ in 0..batch {
            f();
        }
        let elapsed_ns = t0.elapsed().as_nanos() as f64 / (batch as f64);
        samples_ns.push(elapsed_ns);
    }
    let total_secs = total_start.elapsed().as_secs_f64();

    samples_ns.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| -> f64 {
        let idx = ((samples_ns.len() as f64) * p) as usize;
        samples_ns[idx.min(samples_ns.len() - 1)]
    };
    let mean_ns = samples_ns.iter().sum::<f64>() / (samples_ns.len() as f64);
    let total_ops = (samples * batch * ops_per_iter) as f64;

    BenchStats {
        name,
        p50_ns: pct(0.50),
        p95_ns: pct(0.95),
        p99_ns: pct(0.99),
        p999_ns: pct(0.999),
        mean_ns,
        ops_per_sec: total_ops / total_secs,
    }
}

fn build_accounts() -> Vec<(AccountSnapshot, Option<AccountHealth>)> {
    (0..4_096_i128)
        .map(|i| match i % 4 {
            0 => (
                AccountSnapshot::new(10_000 + i, 12_000 + i, 8_000, 4_000, 2_000),
                Some(AccountHealth::Healthy),
            ),
            1 => (
                AccountSnapshot::new(1_500, 1_800, 1_800, 4_000, 2_000),
                Some(AccountHealth::Healthy),
            ),
            2 => (
                AccountSnapshot::new(-250, 500, 500, 4_000, 2_000),
                Some(AccountHealth::ReduceOnly),
            ),
            _ => (
                AccountSnapshot::new(100, 1_500, 1_500, 4_000, 2_000),
                Some(AccountHealth::Bankrupt),
            ),
        })
        .collect()
}

fn main() {
    let healthy = AccountSnapshot::new(10_000, 12_000, 8_000, 4_000, 2_000);
    let s1 = measure("assess_health_healthy", 1, BATCH, SAMPLES, || {
        let _ = black_box(assess_health(
            black_box(&healthy),
            Some(AccountHealth::Healthy),
        ));
    });

    let reduce_only = AccountSnapshot::new(1_500, 1_800, 1_800, 4_000, 2_000);
    let s2 = measure("assess_health_reduce_only", 1, BATCH, SAMPLES, || {
        let _ = black_box(assess_health(
            black_box(&reduce_only),
            Some(AccountHealth::Healthy),
        ));
    });

    let bankrupt = AccountSnapshot::new(100, 1_500, 1_500, 4_000, 2_000);
    let s3 = measure(
        "assess_health_bankrupt_hysteresis",
        1,
        BATCH,
        SAMPLES,
        || {
            let _ = black_box(assess_health(
                black_box(&bankrupt),
                Some(AccountHealth::Bankrupt),
            ));
        },
    );

    let accounts = build_accounts();
    let s4 = measure("assess_health_sweep_4096_accounts", 4_096, 8, 2_000, || {
        let mut due = 0_u64;
        for (snap, prev) in &accounts {
            if assess_health(snap, *prev) != AccountHealth::Healthy {
                due += 1;
            }
        }
        let _ = black_box(due);
    });

    let s5 = measure("compute_insurance_draw_partial", 1, BATCH, SAMPLES, || {
        let _ = black_box(compute_insurance_draw(
            black_box(500_000),
            black_box(125_000),
        ));
    });

    let lin = LinearPositionParams {
        quantity_lots: 25,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        entry_price_ticks: 50_000,
        allocated_collateral: 120_000,
        maintenance_rate_num: 50,
        fee_rate_num: 5,
        rate_den: 1_000,
        tick_size: 5,
    };
    let s6 = measure("linear_liquidation_price", 1, BATCH, SAMPLES, || {
        let _ = black_box(linear_liquidation_price(black_box(&lin)));
    });

    let inv = InversePositionParams {
        notional_units: 100_000,
        entry_price_ticks: 50_000,
        is_long: true,
        coin_collateral_num: 1,
        coin_collateral_den: 2,
        maintenance_rate_num: 50,
        fee_rate_num: 5,
        rate_den: 1_000,
        tick_size: 5,
    };
    let s7 = measure("inverse_liquidation_price", 1, BATCH, SAMPLES, || {
        let _ = black_box(inverse_liquidation_price(black_box(&inv)));
    });

    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
    .unwrap();
    let book = BenchBook {
        levels: core::array::from_fn(|i| LiquidityLevel {
            price_ticks: 100 - (i as u128 / 2),
            qty_lots: 5,
        }),
    };
    let positions: Vec<PositionSnapshot> = (1..=5)
        .map(|id| PositionSnapshot {
            instrument_id: id,
            quantity_lots: 20,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1,
            lot_size: 1,
            initial_margin: 200,
            maintenance_margin: 100,
            estimated_cash_release_per_lot: 0,
            delta_notional: 2_000,
            estimated_slippage_bps: 10,
        })
        .collect();
    let snap = AccountSnapshot::new(1_000, 350, 350, 1_000, 500);
    let cfg = CloseoutConfig {
        policy: CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 10,
        taker_fee_num: 5,
        taker_fee_den: 10_000,
        max_search_evals: 32,
        allow_non_monotone_fallback: false,
        tif: CloseTimeInForce::Ioc,
    };
    let mut scratch = LiquidationScratch::with_capacity(16, 64, 64);
    let due: Vec<u64> = (0..64).rev().collect();

    let s8 = measure("plan_batch_64_accounts", 1, 16, 10_000, || {
        let _ = black_box(plan_batch_with_scratch(black_box(&due), 1, &mut scratch).len());
    });
    let s9 = measure("stepped_book_sweep_5pos_10lvl", 1, 16, 10_000, || {
        let _ = black_box(
            plan_closeout_with_scratch(
                1,
                1,
                1,
                0,
                black_box(&snap),
                None,
                black_box(&positions),
                &[],
                black_box(&cfg),
                &model,
                &book,
                &mut scratch,
            )
            .unwrap(),
        );
    });

    let adl_candidates: Vec<CounterpartyCandidate> = (1..=1_000_u64)
        .map(|id| CounterpartyCandidate {
            account_id: id + 10,
            position_lots: -5,
            mark_value_quanta: 500,
            basis_quanta: 450,
            upnl_quanta: i128::from((id % 200) as i64 + 10),
            collateral_quanta: 1_000,
            equity_quanta: 1_000,
            margin_quanta: 100,
            in_liquidation: id % 20 == 0,
            shortfall_x_quanta: 0,
        })
        .collect();
    let adl_inputs = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: 1_000,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &adl_candidates,
    }];
    let adl_policy = AdlPolicy::Adr0014 {
        max_shift_num: 1,
        max_shift_den: 2,
    };
    let mut adl_scratch = LiquidationScratch::with_capacity(16, 1_024, 1_024);
    let s10 = measure(
        "adl_rank_and_allocate_1000_counterparties",
        1,
        8,
        2_000,
        || {
            let _ = black_box(
                plan_adl_with_scratch(
                    1,
                    1,
                    1,
                    0,
                    &[],
                    5_000,
                    black_box(&adl_inputs),
                    adl_policy,
                    &Adr0014Ranking,
                    &mut adl_scratch,
                )
                .unwrap(),
            );
        },
    );

    #[allow(unused_mut)]
    let mut rows = vec![s1, s2, s3, s4, s5, s6, s7, s8, s9, s10];

    #[cfg(feature = "analytics")]
    {
        let accounts: Vec<SimulatedAccount> = (0..500_u64)
            .map(|i| SimulatedAccount {
                account_id: i + 1,
                initial_cash: 800.0 + ((i % 20) as f64) * 150.0,
                position_qty: 100.0,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            })
            .collect();
        let book = BookDepthModel {
            bid_levels: (0..20_u128)
                .map(|lvl| LiquidityLevel {
                    price_ticks: 90 - lvl,
                    qty_lots: 1_500,
                })
                .collect(),
            ask_levels: vec![LiquidityLevel {
                price_ticks: 101,
                qty_lots: 10_000,
            }],
            tick_scale: 1.0,
            lot_scale: 1.0,
            replenishment_rate: 0.25,
        };
        let cfg = CascadeConfig {
            initial_mark_price: 100.0,
            initial_shock_pct: -0.15,
            permanent_impact_gamma: 0.0002,
            max_unfilled_slippage_pct: 0.25,
            closeout_fee_rate: 0.0005,
            initial_insurance_fund: 50_000.0,
            max_rounds: 16,
        };
        let s11 = measure("cascade_simulator_500_accounts", 1, 1, 500, || {
            let _ = black_box(
                simulate_cascade(black_box(&accounts), black_box(&book), black_box(&cfg)).unwrap(),
            );
        });
        rows.push(s11);
    }

    println!(
        "| Benchmark | p50 (ns) | p95 (ns) | p99 (ns) | p99.9 (ns) | Mean (ns) | Throughput |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|");
    for s in rows {
        println!(
            "| {} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.2} M ops/s |",
            s.name,
            s.p50_ns,
            s.p95_ns,
            s.p99_ns,
            s.p999_ns,
            s.mean_ns,
            s.ops_per_sec / 1_000_000.0
        );
    }
}
