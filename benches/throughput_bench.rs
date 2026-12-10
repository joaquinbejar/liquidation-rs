//! Percentile latency (`p50`, `p95`, `p99`, `p99.9`) and sustained throughput
//! (`ops/sec`) benchmark suite for `liquidation-rs`.
//!
//! Run with:
//! `cargo bench --bench throughput_bench`

#![allow(clippy::float_arithmetic)]

use std::hint::black_box;
use std::time::Instant;

use liquidation_rs::{AccountHealth, AccountSnapshot, assess_health, compute_insurance_draw};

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
                AccountSnapshot {
                    cash: 10_000 + i,
                    equity: 12_000 + i,
                    collateral: 8_000,
                    initial_margin: 4_000,
                    maintenance_margin: 2_000,
                },
                Some(AccountHealth::Healthy),
            ),
            1 => (
                AccountSnapshot {
                    cash: 1_500,
                    equity: 1_800,
                    collateral: 1_800,
                    initial_margin: 4_000,
                    maintenance_margin: 2_000,
                },
                Some(AccountHealth::Healthy),
            ),
            2 => (
                AccountSnapshot {
                    cash: -250,
                    equity: 500,
                    collateral: 500,
                    initial_margin: 4_000,
                    maintenance_margin: 2_000,
                },
                Some(AccountHealth::ReduceOnly),
            ),
            _ => (
                AccountSnapshot {
                    cash: 100,
                    equity: 1_500,
                    collateral: 1_500,
                    initial_margin: 4_000,
                    maintenance_margin: 2_000,
                },
                Some(AccountHealth::Bankrupt),
            ),
        })
        .collect()
}

fn main() {
    let healthy = AccountSnapshot {
        cash: 10_000,
        equity: 12_000,
        collateral: 8_000,
        initial_margin: 4_000,
        maintenance_margin: 2_000,
    };
    let s1 = measure("assess_health_healthy", 1, BATCH, SAMPLES, || {
        let _ = black_box(assess_health(
            black_box(&healthy),
            Some(AccountHealth::Healthy),
        ));
    });

    let reduce_only = AccountSnapshot {
        cash: 1_500,
        equity: 1_800,
        collateral: 1_800,
        initial_margin: 4_000,
        maintenance_margin: 2_000,
    };
    let s2 = measure("assess_health_reduce_only", 1, BATCH, SAMPLES, || {
        let _ = black_box(assess_health(
            black_box(&reduce_only),
            Some(AccountHealth::Healthy),
        ));
    });

    let bankrupt = AccountSnapshot {
        cash: 100,
        equity: 1_500,
        collateral: 1_500,
        initial_margin: 4_000,
        maintenance_margin: 2_000,
    };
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

    let s6 = measure("compute_insurance_draw_full", 1, BATCH, SAMPLES, || {
        let _ = black_box(compute_insurance_draw(
            black_box(125_000),
            black_box(500_000),
        ));
    });

    println!(
        "| Benchmark | p50 (ns) | p95 (ns) | p99 (ns) | p99.9 (ns) | Mean (ns) | Throughput |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|");
    for s in [s1, s2, s3, s4, s5, s6] {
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
