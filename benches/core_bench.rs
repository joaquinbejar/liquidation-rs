//! Criterion microbenchmarks for `liquidation-rs` hot paths.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use liquidation_rs::{AccountHealth, AccountSnapshot, assess_health, compute_insurance_draw};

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

fn bench_assess_health_healthy(c: &mut Criterion) {
    let snap = AccountSnapshot {
        cash: 10_000,
        equity: 12_000,
        collateral: 8_000,
        initial_margin: 4_000,
        maintenance_margin: 2_000,
    };
    c.bench_function("assess_health_healthy", |b| {
        b.iter(|| {
            black_box(assess_health(
                black_box(&snap),
                Some(AccountHealth::Healthy),
            ))
        });
    });
}

fn bench_assess_health_reduce_only(c: &mut Criterion) {
    let snap = AccountSnapshot {
        cash: 1_500,
        equity: 1_800,
        collateral: 1_800,
        initial_margin: 4_000,
        maintenance_margin: 2_000,
    };
    c.bench_function("assess_health_reduce_only", |b| {
        b.iter(|| {
            black_box(assess_health(
                black_box(&snap),
                Some(AccountHealth::Healthy),
            ))
        });
    });
}

fn bench_assess_health_bankrupt_hysteresis(c: &mut Criterion) {
    let snap = AccountSnapshot {
        cash: 100,
        equity: 1_500,
        collateral: 1_500,
        initial_margin: 4_000,
        maintenance_margin: 2_000,
    };
    c.bench_function("assess_health_bankrupt_hysteresis", |b| {
        b.iter(|| {
            black_box(assess_health(
                black_box(&snap),
                Some(AccountHealth::Bankrupt),
            ))
        });
    });
}

fn bench_assess_health_sweep_4096_accounts(c: &mut Criterion) {
    let accounts = build_accounts();
    c.bench_function("assess_health_sweep_4096_accounts", |b| {
        b.iter(|| {
            let mut due = 0_u64;
            for (snap, prev) in &accounts {
                if assess_health(snap, *prev) != AccountHealth::Healthy {
                    due += 1;
                }
            }
            black_box(due)
        });
    });
}

fn bench_compute_insurance_draw_partial(c: &mut Criterion) {
    c.bench_function("compute_insurance_draw_partial", |b| {
        b.iter(|| {
            black_box(compute_insurance_draw(
                black_box(500_000),
                black_box(125_000),
            ))
        });
    });
}

fn bench_compute_insurance_draw_full(c: &mut Criterion) {
    c.bench_function("compute_insurance_draw_full", |b| {
        b.iter(|| {
            black_box(compute_insurance_draw(
                black_box(125_000),
                black_box(500_000),
            ))
        });
    });
}

criterion_group!(
    benches,
    bench_assess_health_healthy,
    bench_assess_health_reduce_only,
    bench_assess_health_bankrupt_hysteresis,
    bench_assess_health_sweep_4096_accounts,
    bench_compute_insurance_draw_partial,
    bench_compute_insurance_draw_full,
);
criterion_main!(benches);
