//! Percentile latency (`p50`, `p95`, `p99`, `p99.9`) and sustained throughput
//! (`ops/sec`) benchmark suite for `liquidation-rs`.
//!
//! Run with:
//! `cargo bench --bench throughput_bench`

#![allow(clippy::float_arithmetic)]

use std::hint::black_box;
use std::time::{Duration, Instant};

#[cfg(feature = "analytics")]
use liquidation_rs::analytics::{
    BookDepthModel, CascadeConfig, SimulatedAccount, simulate_cascade,
};

use liquidation_rs::traits::SingleLegStepCertificate;
use liquidation_rs::{
    AccountHealth, AccountSnapshot, AdlInstrumentInput, AdlPolicy, Adr0014Ranking,
    BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOrdering, CloseoutOutcome,
    CloseoutPolicy, CloseoutTarget, CollateralPriority, CounterpartyCandidate,
    InstrumentMarginProfile, InsuranceFund, InversePositionParams, LinearInstrumentRates,
    LinearPositionParams, LiquidationError, LiquidationIntent, LiquidationPriceResult,
    LiquidationScratch, LiquidityLevel, MarginModel, MonotonicityGuarantee, MonotonicityQuery,
    OptionLiqParams, PerPositionLinearModel, PositionSnapshot, PredicateContext,
    ReferencePriceMode, assess_health, compute_insurance_draw, inverse_liquidation_price,
    linear_liquidation_price, option_liquidation_price, plan_adl_with_scratch,
    plan_batch_with_scratch, plan_closeout_with_scratch, plan_collateral_waterfall,
    waterfall::level_proceeds,
};

struct SliceBook<'a> {
    levels: &'a [LiquidityLevel],
}

impl BookLiquidityView for SliceBook<'_> {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if is_sell_close { self.levels } else { &[] }
    }
}

struct BuySliceBook<'a> {
    levels: &'a [LiquidityLevel],
}

impl BookLiquidityView for BuySliceBook<'_> {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if is_sell_close { &[] } else { self.levels }
    }
}

const WARMUP_DURATION: Duration = Duration::from_millis(50);
const FAST_BATCH: usize = 4_096;
const FAST_SAMPLES: usize = 2_000;

struct BenchStats {
    name: &'static str,
    batch: usize,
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

struct OptionMonotoneModel {
    inner: PerPositionLinearModel,
}

impl MarginModel for OptionMonotoneModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.inner.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.inner.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        match ctx.query {
            MonotonicityQuery::OptionLiquidationPrice { .. } => {
                MonotonicityGuarantee::PredicateMonotone
            }
            _ => self.inner.monotone_domain(ctx),
        }
    }
}

struct QuadraticPortfolioMarginModel {
    inner: PerPositionLinearModel,
    margin_for_calls: std::cell::Cell<u64>,
}

impl MarginModel for QuadraticPortfolioMarginModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.margin_for_calls
            .set(self.margin_for_calls.get().wrapping_add(1));
        let mut cross = 0_i128;
        for a in positions {
            let qa = i128::from(a.quantity_lots);
            for b in positions {
                cross = cross.wrapping_add(qa.wrapping_mul(i128::from(b.quantity_lots)));
            }
        }
        let _ = black_box(cross);
        self.inner.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.inner.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.inner.monotone_domain(ctx)
    }
}

const SPLITMIX_C0: u64 = 0x9e37_79b9_7f4a_7c15;
const SPLITMIX_M1: u64 = 0xbf58_476d_1ce4_e5b9;
const SPLITMIX_M2: u64 = 0x94d0_49bb_1331_11eb;
const SEED_MIX_C: u64 = 0x517c_c1b7_2722_0a95;

#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(SPLITMIX_C0);
    x = (x ^ (x >> 30)).wrapping_mul(SPLITMIX_M1);
    x = (x ^ (x >> 27)).wrapping_mul(SPLITMIX_M2);
    x ^ (x >> 31)
}

#[inline]
const fn hash_account_zero_seed(account: u64) -> u64 {
    let h1 = splitmix64(account);
    splitmix64(h1 ^ SEED_MIX_C)
}

const fn mod_inv_odd_u64(a: u64) -> u64 {
    let mut x = a;
    let mut i = 0;
    while i < 6 {
        x = x.wrapping_mul(2_u64.wrapping_sub(a.wrapping_mul(x)));
        i += 1;
    }
    x
}

const fn inv_xor_rshift(mut y: u64, shift: u32) -> u64 {
    let mut s = shift;
    while s < 64 {
        y ^= y >> s;
        s <<= 1;
    }
    y
}

const fn inv_splitmix64(z: u64) -> u64 {
    let m1_inv = mod_inv_odd_u64(SPLITMIX_M1);
    let m2_inv = mod_inv_odd_u64(SPLITMIX_M2);
    let x = inv_xor_rshift(z, 31).wrapping_mul(m2_inv);
    let x = inv_xor_rshift(x, 27).wrapping_mul(m1_inv);
    inv_xor_rshift(x, 30).wrapping_sub(SPLITMIX_C0)
}

const fn invert_hash_zero_seed(target: u64) -> u64 {
    let h1 = inv_splitmix64(target) ^ SEED_MIX_C;
    inv_splitmix64(h1)
}

fn shuffled_u64s(n: usize) -> Vec<u64> {
    let mut state = 99_u64;
    let mut out: Vec<u64> = (0..n as u64).collect();
    for i in (1..n).rev() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let j = ((state >> 33) as usize) % (i + 1);
        out.swap(i, j);
    }
    out
}

fn measure<F: FnMut()>(
    name: &'static str,
    ops_per_iter: usize,
    batch: usize,
    samples: usize,
    mut f: F,
) -> BenchStats {
    let warmup_start = Instant::now();
    let mut warmup_iters = 0_usize;
    while warmup_iters < 4 || warmup_start.elapsed() < WARMUP_DURATION {
        f();
        warmup_iters += 1;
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
        batch,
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
    let healthy_prevs = [
        Some(AccountHealth::Healthy),
        Some(AccountHealth::ReduceOnly),
        Some(AccountHealth::Bankrupt),
        None,
    ];
    let mut h_idx = 0_usize;
    let s1 = measure("assess_health_healthy", 1, FAST_BATCH, FAST_SAMPLES, || {
        let prev = healthy_prevs[h_idx & 3];
        h_idx = h_idx.wrapping_add(1);
        let _ = black_box(assess_health(black_box(&healthy), black_box(prev)));
    });

    let reduce_only = AccountSnapshot::new(1_500, 1_800, 1_800, 4_000, 2_000);
    let ro_prevs = [
        Some(AccountHealth::Healthy),
        Some(AccountHealth::ReduceOnly),
    ];
    let mut ro_idx = 0_usize;
    let s2 = measure(
        "assess_health_reduce_only",
        1,
        FAST_BATCH,
        FAST_SAMPLES,
        || {
            let prev = ro_prevs[ro_idx & 1];
            ro_idx = ro_idx.wrapping_add(1);
            let _ = black_box(assess_health(black_box(&reduce_only), black_box(prev)));
        },
    );

    let bankrupt = AccountSnapshot::new(100, 1_500, 1_500, 4_000, 2_000);
    let bankrupt_prev = Some(AccountHealth::Bankrupt);
    let s3 = measure(
        "assess_health_bankrupt_hysteresis",
        1,
        FAST_BATCH,
        FAST_SAMPLES,
        || {
            let _ = black_box(assess_health(
                black_box(&bankrupt),
                black_box(bankrupt_prev),
            ));
        },
    );

    let accounts = build_accounts();
    let s4 = measure("assess_health_sweep_4096_accounts", 4_096, 8, 2_000, || {
        let mut due = 0_u64;
        for (snap, prev) in black_box(&accounts) {
            if assess_health(snap, *prev) != AccountHealth::Healthy {
                due += 1;
            }
        }
        let _ = black_box(due);
    });

    let s5 = measure(
        "compute_insurance_draw_partial",
        1,
        FAST_BATCH,
        FAST_SAMPLES,
        || {
            let _ = black_box(compute_insurance_draw(
                black_box(500_000),
                black_box(125_000),
            ));
        },
    );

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
    let s6 = measure(
        "linear_liquidation_price",
        1,
        FAST_BATCH,
        FAST_SAMPLES,
        || {
            let _ = black_box(linear_liquidation_price(black_box(&lin)));
        },
    );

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
    let s7 = measure(
        "inverse_liquidation_price",
        1,
        FAST_BATCH,
        FAST_SAMPLES,
        || {
            let _ = black_box(inverse_liquidation_price(black_box(&inv)));
        },
    );

    let opt_model = OptionMonotoneModel {
        inner: PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 10,
                mm_rate_num: 5,
                rate_den: 100,
            },
        )
        .unwrap(),
    };
    let opt_snap = AccountSnapshot::new(500, 500, 500, 100, 50);
    let opt_pos = [PositionSnapshot {
        instrument_id: 10,
        quantity_lots: -2,
        mark_price_ticks: 20,
        index_price_ticks: 50_000,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 10,
        initial_margin: 100,
        maintenance_margin: 50,
        estimated_cash_release_per_lot: 0,
        delta_notional: -100_000,
        estimated_slippage_bps: 0,
    }];
    let opt_params = OptionLiqParams {
        instrument_id: 10,
        is_call: true,
        index_lo_ticks: 1,
        index_hi_ticks: 1_000_000_000,
        tick_size: 1,
        taker_fee_num: 1,
        taker_fee_den: 1_000,
        max_search_evals: 32,
    };
    let opt_res = option_liquidation_price(&opt_model, &opt_snap, &opt_pos, &opt_params, |idx| {
        Ok(idx >= 543_210_987)
    })
    .unwrap();
    assert_eq!(opt_res, LiquidationPriceResult::Found(543_210_987));
    let s_opt = measure("option_liquidation_price", 1, 256, 2_000, || {
        let _ = black_box(
            option_liquidation_price(
                &opt_model,
                black_box(&opt_snap),
                black_box(&opt_pos),
                black_box(&opt_params),
                |idx| Ok(black_box(idx) >= 543_210_987),
            )
            .unwrap(),
        );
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
    let mut scratch = LiquidationScratch::with_capacity(16, 4_096, 4_096);
    let due_64 = shuffled_u64s(64);
    let due_4096 = shuffled_u64s(4_096);

    assert_eq!(
        plan_batch_with_scratch(&due_64, 1, &mut scratch)
            .unwrap()
            .len(),
        64
    );
    let s8 = measure("plan_batch_64_accounts", 1, 256, 2_000, || {
        let _ = black_box(
            plan_batch_with_scratch(black_box(&due_64), 1, &mut scratch)
                .unwrap()
                .len(),
        );
    });
    assert_eq!(
        plan_batch_with_scratch(&due_4096, 1, &mut scratch)
            .unwrap()
            .len(),
        4_096
    );
    let s_batch_4096 = measure("plan_batch_4096_accounts", 1, 8, 1_000, || {
        let _ = black_box(
            plan_batch_with_scratch(black_box(&due_4096), 1, &mut scratch)
                .unwrap()
                .len(),
        );
    });
    let sweep_plan = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(sweep_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(sweep_plan.intents_count, 7);
    let s9 = measure("stepped_book_sweep_5pos_10lvl", 1, 64, 2_000, || {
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

    let full_book = BenchBook {
        levels: core::array::from_fn(|i| LiquidityLevel {
            price_ticks: 100 - (i as u128 / 2),
            qty_lots: 2,
        }),
    };
    let never_curing_snap =
        AccountSnapshot::new(1_000_000_000, -1_000_000_000, -1_000_000_000, 1_000, 500);
    let full_cfg = CloseoutConfig {
        max_search_evals: 1_024,
        ..cfg
    };
    let full_plan = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &never_curing_snap,
        None,
        &positions,
        &[],
        &full_cfg,
        &model,
        &full_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(full_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(full_plan.intents_count, 50);
    let s9_full = measure("stepped_book_sweep_5pos_10lvl_full", 1, 16, 2_000, || {
        let _ = black_box(
            plan_closeout_with_scratch(
                1,
                1,
                1,
                0,
                black_box(&never_curing_snap),
                None,
                black_box(&positions),
                &[],
                black_box(&full_cfg),
                &model,
                &full_book,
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
    let adl_plan = plan_adl_with_scratch(
        1,
        1,
        1,
        0,
        &[],
        5_000,
        &adl_inputs,
        adl_policy,
        &Adr0014Ranking,
        &mut adl_scratch,
    )
    .unwrap();
    assert_eq!(adl_plan.record.y_requested, 5_000);
    assert_eq!(adl_plan.record.actual_assigned, 5_000);
    assert_eq!(adl_plan.intents_count, 200);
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

    let mut adl_rng = 42_u64;
    let adl_all_needed_candidates: Vec<CounterpartyCandidate> = (1..=1_000_u64)
        .map(|id| {
            adl_rng = adl_rng
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let r1 = adl_rng >> 33;
            adl_rng = adl_rng
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let r2 = adl_rng >> 33;
            CounterpartyCandidate {
                account_id: id + 10,
                position_lots: -1,
                mark_value_quanta: 500 + (r1 % 100_000) as i128,
                basis_quanta: 450 + (r1 % 100_000) as i128,
                upnl_quanta: (r2 % 1_000_000) as i128 - 250_000,
                collateral_quanta: 1_000 + (r1 % 1_000_000) as i128,
                equity_quanta: 1_000,
                margin_quanta: 100,
                in_liquidation: id % 20 == 0,
                shortfall_x_quanta: 0,
            }
        })
        .collect();
    let adl_all_needed_inputs = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: 1_000,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &adl_all_needed_candidates,
    }];
    let adl_all_plan = plan_adl_with_scratch(
        1,
        1,
        1,
        0,
        &[],
        5_000,
        &adl_all_needed_inputs,
        adl_policy,
        &Adr0014Ranking,
        &mut adl_scratch,
    )
    .unwrap();
    assert_eq!(adl_all_plan.record.y_requested, 5_000);
    assert_eq!(adl_all_plan.record.actual_assigned, 5_000);
    assert_eq!(adl_all_plan.intents_count, 1_000);
    let s_adl_all = measure("plan_adl_1000_all_needed", 1, 4, 1_000, || {
        let _ = black_box(
            plan_adl_with_scratch(
                1,
                1,
                1,
                0,
                &[],
                5_000,
                black_box(&adl_all_needed_inputs),
                adl_policy,
                &Adr0014Ranking,
                &mut adl_scratch,
            )
            .unwrap(),
        );
    });

    #[allow(unused_mut)]
    let mut rows = vec![
        s1,
        s2,
        s3,
        s4,
        s5,
        s6,
        s7,
        s_opt,
        s8,
        s_batch_4096,
        s9,
        s9_full,
        s10,
        s_adl_all,
    ];

    for (label, n_pos, partial, expected_outcome, expected_intents) in [
        (
            "flat_sweep_16pos_10lvl",
            16_u64,
            false,
            CloseoutOutcome::TargetMet,
            64_usize,
        ),
        (
            "flat_sweep_64pos_10lvl",
            64_u64,
            false,
            CloseoutOutcome::TargetMet,
            256_usize,
        ),
        (
            "flat_sweep_128pos_10lvl",
            128_u64,
            false,
            CloseoutOutcome::TargetMet,
            512_usize,
        ),
        (
            "flat_sweep_64pos_partial",
            64_u64,
            true,
            CloseoutOutcome::PartialCloseout,
            262_usize,
        ),
    ] {
        let flat_positions: Vec<PositionSnapshot> = (1..=n_pos)
            .map(|id| PositionSnapshot {
                instrument_id: id,
                quantity_lots: if partial && id == n_pos { 200 } else { 20 },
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
        let flat_cfg = CloseoutConfig {
            policy: CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Flat,
            },
            ..cfg
        };
        let mut flat_scratch =
            LiquidationScratch::with_capacity(n_pos as usize, (n_pos * 10) as usize, 64);
        let flat_mm = i128::from(n_pos) * 100;
        let flat_snap =
            AccountSnapshot::new(100_000, flat_mm / 2, flat_mm / 2, flat_mm * 2, flat_mm);
        let flat_plan = plan_closeout_with_scratch(
            1,
            1,
            1,
            0,
            &flat_snap,
            None,
            &flat_positions,
            &[],
            &flat_cfg,
            &model,
            &book,
            &mut flat_scratch,
        )
        .unwrap();
        assert_eq!(flat_plan.outcome, expected_outcome, "{label}");
        assert_eq!(flat_plan.intents_count, expected_intents, "{label}");
        rows.push(measure(label, 1, 4, 1_000, || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    1,
                    1,
                    1,
                    0,
                    black_box(&flat_snap),
                    None,
                    black_box(&flat_positions),
                    &[],
                    black_box(&flat_cfg),
                    &model,
                    &book,
                    &mut flat_scratch,
                )
                .unwrap(),
            );
        }));
    }

    struct SingleBook {
        levels: [LiquidityLevel; 1],
    }
    impl BookLiquidityView for SingleBook {
        fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
            if is_sell_close { &self.levels } else { &[] }
        }
    }

    let wf_prio = [CollateralPriority {
        asset_id: 1,
        available_lots: 10_461_574,
        min_lot: 1,
        lot_size: 1,
        contract_num: 75_173,
        contract_den: 15_712,
        index_price_ticks: 1,
        mark_price_ticks: 1,
        tick_size: 1,
        credited_collateral_per_lot: 2,
        max_slippage_num: 1,
        max_slippage_den: 10,
        reference_mode: ReferencePriceMode::Index,
    }];
    let wf_book = SingleBook {
        levels: [LiquidityLevel {
            price_ticks: 1,
            qty_lots: 10_461_574,
        }],
    };
    let mut wf_intents = Vec::with_capacity(4);
    let mut wf_next_id = 1_u64;
    let wf_check = plan_collateral_waterfall(
        41,
        &wf_prio,
        &wf_book,
        3,
        0,
        1,
        3_720,
        6_392,
        &mut wf_next_id,
        &mut wf_intents,
    )
    .unwrap();
    assert_eq!(wf_check.intents_emitted, 1);
    assert_eq!(wf_check.net_collateral_gain, 3);
    assert_eq!(
        wf_intents[0],
        LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 1,
            account: 41,
            asset: 1,
            qty_lots: 6_279_674,
            limit_ticks: 1,
        }
    );
    let s_wf_long = measure(
        "waterfall_long_interval_nonmonotone",
        1,
        1_024,
        2_000,
        || {
            wf_intents.clear();
            let mut id = 1_u64;
            let _ = black_box(
                plan_collateral_waterfall(
                    41,
                    black_box(&wf_prio),
                    &wf_book,
                    3,
                    0,
                    1,
                    3_720,
                    6_392,
                    &mut id,
                    &mut wf_intents,
                )
                .unwrap(),
            );
        },
    );
    rows.push(s_wf_long);

    // NotGuaranteed gapped-book SteppedBookSweep (issue #43 / N-1).
    let gapped_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 2,
            mm_rate_num: 1,
            rate_den: 100,
        },
    )
    .unwrap();
    let gapped_positions: Vec<PositionSnapshot> = (1..=5)
        .map(|id| PositionSnapshot {
            instrument_id: id,
            quantity_lots: 20_000,
            mark_price_ticks: 10_000,
            index_price_ticks: 10_000,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1,
            lot_size: 1,
            initial_margin: 4_000_000,
            maintenance_margin: 2_000_000,
            estimated_cash_release_per_lot: 0,
            delta_notional: 200_000_000,
            estimated_slippage_bps: 0,
        })
        .collect();
    let (im0, mm0) = gapped_model.margin_for(&gapped_positions).unwrap();
    let gapped_snap = AccountSnapshot::new(0, mm0 - 5_000_000, mm0 - 5_000_000, im0, mm0);
    let gapped_book = BenchBook {
        levels: core::array::from_fn(|i| LiquidityLevel {
            price_ticks: 9_900 - (i as u128) * 10,
            qty_lots: 2_000,
        }),
    };
    let gapped_cfg = CloseoutConfig {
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
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    };
    let mut gapped_scratch = LiquidationScratch::with_capacity(16, 128, 16);
    let gapped_plan = plan_closeout_with_scratch(
        1,
        42,
        1,
        0,
        &gapped_snap,
        None,
        &gapped_positions,
        &[],
        &gapped_cfg,
        &gapped_model,
        &gapped_book,
        &mut gapped_scratch,
    )
    .unwrap();
    assert_eq!(gapped_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(gapped_plan.intents_count, 50);
    assert_eq!(gapped_plan.evals_used, 0);
    rows.push(measure(
        "stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed",
        1,
        16,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    1,
                    42,
                    1,
                    0,
                    black_box(&gapped_snap),
                    None,
                    black_box(&gapped_positions),
                    &[],
                    black_box(&gapped_cfg),
                    &gapped_model,
                    &gapped_book,
                    &mut gapped_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // Positive-slope AffineBand SteppedBookSweep with fractional contracts (issue #80 / R5-P3 & R5-P4).
    let affine_r5_p3_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 2,
            mm_rate_num: 1,
            rate_den: 100,
        },
    )
    .unwrap();
    let mut affine_r5_p3_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 2_000_000,
        mark_price_ticks: 10_000,
        index_price_ticks: 10_000,
        tick_size: 1,
        contract_num: 3,
        contract_den: 200,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 1,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (r5p3_im, r5p3_mm) = affine_r5_p3_model
        .position_margin(&affine_r5_p3_pos)
        .unwrap();
    affine_r5_p3_pos.initial_margin = r5p3_im;
    affine_r5_p3_pos.maintenance_margin = r5p3_mm;
    assert_eq!(r5p3_mm, 3_000_000);
    let affine_r5_p3_snap = AccountSnapshot::new(200, 2_999_600, 2_999_600, r5p3_im, r5p3_mm);
    let affine_r5_p3_levels = [
        LiquidityLevel {
            price_ticks: 9_953,
            qty_lots: 200_000,
        },
        LiquidityLevel {
            price_ticks: 9_952,
            qty_lots: 200_000,
        },
        LiquidityLevel {
            price_ticks: 9_951,
            qty_lots: 200_000,
        },
    ];
    let affine_r5_p3_book = SliceBook {
        levels: &affine_r5_p3_levels,
    };
    let affine_r5_p3_cfg = CloseoutConfig {
        policy: CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 32,
        taker_fee_num: 27,
        taker_fee_den: 10_000,
        max_search_evals: 32,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    };
    let r5p3_ctx = PredicateContext {
        snapshot: &affine_r5_p3_snap,
        positions: core::slice::from_ref(&affine_r5_p3_pos),
        target: CloseoutTarget::Maintenance,
        taker_fee_num: 27,
        taker_fee_den: 10_000,
        query: MonotonicityQuery::SingleLegCloseAtIndex {
            instrument_id: 10,
            position_index: 0,
            price_ticks: 9_953,
            level_lots: 200_000,
        },
    };
    assert!(matches!(
        affine_r5_p3_model.single_leg_step_certificate(&r5p3_ctx, 0, 9_953, 9_953, 200_000),
        SingleLegStepCertificate::AffineBand {
            margin_slope_num,
            cash_slope_num,
            ..
        } if margin_slope_num > 0 && cash_slope_num < 0
    ));
    let mut affine_scratch = LiquidationScratch::with_capacity(8, 64, 8);
    let r5p3_plan = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &affine_r5_p3_snap,
        None,
        core::slice::from_ref(&affine_r5_p3_pos),
        &[],
        &affine_r5_p3_cfg,
        &affine_r5_p3_model,
        &affine_r5_p3_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(r5p3_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(r5p3_plan.intents_count, 1);
    assert_eq!(r5p3_plan.projected_cash, 89);
    assert_eq!(r5p3_plan.projected_collateral, 2_998_467);
    assert!(
        r5p3_plan.evals_used <= 16,
        "2m_fractional evals={}",
        r5p3_plan.evals_used
    );
    let r5p3_evals_used = r5p3_plan.evals_used;
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 1_022,
            limit_ticks: 9_953,
            ..
        }
    ));
    let affine_r5_p3_positions = [affine_r5_p3_pos];
    rows.push(measure(
        "stepped_book_sweep_affine_band_2m_fractional",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    1,
                    7,
                    1,
                    0,
                    black_box(&affine_r5_p3_snap),
                    None,
                    black_box(&affine_r5_p3_positions),
                    &[],
                    black_box(&affine_r5_p3_cfg),
                    &affine_r5_p3_model,
                    &affine_r5_p3_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let mut affine_r5_p4_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 4_690,
        mark_price_ticks: 331,
        index_price_ticks: 331,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 5,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (r5p4_im, r5p4_mm) = affine_r5_p3_model
        .position_margin(&affine_r5_p4_pos)
        .unwrap();
    affine_r5_p4_pos.initial_margin = r5p4_im;
    affine_r5_p4_pos.maintenance_margin = r5p4_mm;
    assert_eq!(r5p4_mm, 16);
    let affine_r5_p4_snap = AccountSnapshot::new(15, 15, 15, r5p4_im, r5p4_mm);
    let affine_r5_p4_levels = [
        LiquidityLevel {
            price_ticks: 329,
            qty_lots: 1_772,
        },
        LiquidityLevel {
            price_ticks: 327,
            qty_lots: 285,
        },
        LiquidityLevel {
            price_ticks: 327,
            qty_lots: 1_092,
        },
    ];
    let affine_r5_p4_book = SliceBook {
        levels: &affine_r5_p4_levels,
    };
    let affine_r5_p4_cfg = CloseoutConfig {
        taker_fee_num: 19,
        taker_fee_den: 10_000,
        max_search_evals: 2_048,
        ..affine_r5_p3_cfg
    };
    let r5p4_ctx = PredicateContext {
        snapshot: &affine_r5_p4_snap,
        positions: core::slice::from_ref(&affine_r5_p4_pos),
        target: CloseoutTarget::Maintenance,
        taker_fee_num: 19,
        taker_fee_den: 10_000,
        query: MonotonicityQuery::SingleLegCloseAtIndex {
            instrument_id: 10,
            position_index: 0,
            price_ticks: 329,
            level_lots: 1_772,
        },
    };
    assert!(matches!(
        affine_r5_p3_model.single_leg_step_certificate(&r5p4_ctx, 0, 329, 329, 1_772),
        SingleLegStepCertificate::AffineBand {
            margin_slope_num,
            cash_slope_num,
            ..
        } if margin_slope_num > 0 && cash_slope_num > 0
    ));
    let r5p4_plan = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &affine_r5_p4_snap,
        None,
        core::slice::from_ref(&affine_r5_p4_pos),
        &[],
        &affine_r5_p4_cfg,
        &affine_r5_p3_model,
        &affine_r5_p4_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(r5p4_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(r5p4_plan.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 1_367,
            limit_ticks: 329,
            ..
        }
    ));
    let affine_r5_p4_positions = [affine_r5_p4_pos];
    rows.push(measure(
        "stepped_book_sweep_affine_band_pos_slope_jitter_scan",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    3,
                    7,
                    1,
                    0,
                    black_box(&affine_r5_p4_snap),
                    None,
                    black_box(&affine_r5_p4_positions),
                    &[],
                    black_box(&affine_r5_p4_cfg),
                    &affine_r5_p3_model,
                    &affine_r5_p4_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let affine_r5_p4_cfg_b32 = CloseoutConfig {
        max_search_evals: 32,
        ..affine_r5_p4_cfg
    };
    let r5p4_b32_plan = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &affine_r5_p4_snap,
        None,
        &affine_r5_p4_positions,
        &[],
        &affine_r5_p4_cfg_b32,
        &affine_r5_p3_model,
        &affine_r5_p4_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(r5p4_b32_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(r5p4_b32_plan.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 1_367,
            limit_ticks: 329,
            ..
        }
    ));
    rows.push(measure(
        "stepped_book_sweep_affine_band_pos_slope_jitter_scan_budget32",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    3,
                    7,
                    1,
                    0,
                    black_box(&affine_r5_p4_snap),
                    None,
                    black_box(&affine_r5_p4_positions),
                    &[],
                    black_box(&affine_r5_p4_cfg_b32),
                    &affine_r5_p3_model,
                    &affine_r5_p4_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // Wide-window AffineBand SteppedBookSweep (issue #76 / c4 & c7).
    let mut c4_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 10_000_000,
        mark_price_ticks: 1_000_000,
        index_price_ticks: 1_000_000,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (c4_im, c4_mm) = affine_r5_p3_model.position_margin(&c4_pos).unwrap();
    c4_pos.initial_margin = c4_im;
    c4_pos.maintenance_margin = c4_mm;
    let c4_snap = AccountSnapshot::new(1_000_000_000_000, c4_mm - 2, c4_mm - 2, c4_im, c4_mm);
    let c4_levels = [LiquidityLevel {
        price_ticks: 992_681,
        qty_lots: 10_000_000,
    }];
    let c4_book = SliceBook { levels: &c4_levels };
    let c4_positions = [c4_pos];
    let c4_cfg_b32 = CloseoutConfig {
        taker_fee_num: 27,
        taker_fee_den: 10_000,
        max_search_evals: 32,
        ..affine_r5_p3_cfg
    };
    let c4_plan_b32 = plan_closeout_with_scratch(
        4,
        7,
        1,
        0,
        &c4_snap,
        None,
        &c4_positions,
        &[],
        &c4_cfg_b32,
        &affine_r5_p3_model,
        &c4_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(c4_plan_b32.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(c4_plan_b32.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots,
            limit_ticks: 992_681,
            ..
        } if (2_632_600..=3_027_490).contains(&qty_lots)
    ));
    let c4_b32_lots = match affine_scratch.intents_buf[0] {
        LiquidationIntent::SubmitCloseOrder { qty_lots, .. } => qty_lots,
        _ => unreachable!(),
    };
    rows.push(measure(
        "stepped_book_sweep_affine_band_c4_1m_budget32",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    4,
                    7,
                    1,
                    0,
                    black_box(&c4_snap),
                    None,
                    black_box(&c4_positions),
                    &[],
                    black_box(&c4_cfg_b32),
                    &affine_r5_p3_model,
                    &c4_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let c4_cfg_b1024 = CloseoutConfig {
        max_search_evals: 1_024,
        ..c4_cfg_b32
    };
    let c4_plan_b1024 = plan_closeout_with_scratch(
        5,
        7,
        1,
        0,
        &c4_snap,
        None,
        &c4_positions,
        &[],
        &c4_cfg_b1024,
        &affine_r5_p3_model,
        &c4_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(c4_plan_b1024.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(c4_plan_b1024.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 2_632_600,
            limit_ticks: 992_681,
            ..
        }
    ));
    rows.push(measure(
        "stepped_book_sweep_affine_band_c4_1m_budget1024",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    5,
                    7,
                    1,
                    0,
                    black_box(&c4_snap),
                    None,
                    black_box(&c4_positions),
                    &[],
                    black_box(&c4_cfg_b1024),
                    &affine_r5_p3_model,
                    &c4_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let mut c7_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 1_000_000,
        mark_price_ticks: 1_000_000,
        index_price_ticks: 1_000_000,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (c7_im, c7_mm) = affine_r5_p3_model.position_margin(&c7_pos).unwrap();
    c7_pos.initial_margin = c7_im;
    c7_pos.maintenance_margin = c7_mm;
    let c7_snap = AccountSnapshot::new(1_000_000_000_000, c7_mm - 4, c7_mm - 4, c7_im, c7_mm);
    let c7_levels = [LiquidityLevel {
        price_ticks: 992_681,
        qty_lots: 1_000_000,
    }];
    let c7_book = SliceBook { levels: &c7_levels };
    let c7_positions = [c7_pos];
    let c7_plan = plan_closeout_with_scratch(
        6,
        7,
        1,
        0,
        &c7_snap,
        None,
        &c7_positions,
        &[],
        &c4_cfg_b32,
        &affine_r5_p3_model,
        &c7_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(c7_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(c7_plan.intents_count, 1);
    assert_eq!(c7_plan.evals_used, 0);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 1_000_000,
            limit_ticks: 992_681,
            ..
        }
    ));
    rows.push(measure(
        "stepped_book_sweep_affine_band_c7_1m_never_curing_budget32",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    6,
                    7,
                    1,
                    0,
                    black_box(&c7_snap),
                    None,
                    black_box(&c7_positions),
                    &[],
                    black_box(&c4_cfg_b32),
                    &affine_r5_p3_model,
                    &c7_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // Favourable-price AffineBand SteppedBookSweep (issue #96 / C8, 1/1M, budget 1e6).
    let c8_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 54,
            mm_rate_num: 27,
            rate_den: 10_000,
        },
    )
    .unwrap();
    let mut c8_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 20_000_000,
        mark_price_ticks: 1_000_000,
        index_price_ticks: 1_000_000,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (c8_im, c8_mm) = c8_model.position_margin(&c8_pos).unwrap();
    c8_pos.initial_margin = c8_im;
    c8_pos.maintenance_margin = c8_mm;
    let c8_snap = AccountSnapshot::new(1_000_000_000_000, c8_mm - 3, c8_mm - 3, c8_im, c8_mm);
    let c8_levels = [LiquidityLevel {
        price_ticks: 1_000_001,
        qty_lots: 20_000_000,
    }];
    let c8_book = SliceBook { levels: &c8_levels };
    let c8_positions = [c8_pos];
    let c8_cfg = CloseoutConfig {
        taker_fee_num: 27,
        taker_fee_den: 10_000,
        max_search_evals: 1_000_000,
        ..affine_r5_p3_cfg
    };
    let c8_plan = plan_closeout_with_scratch(
        7,
        7,
        1,
        0,
        &c8_snap,
        None,
        &c8_positions,
        &[],
        &c8_cfg,
        &c8_model,
        &c8_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(c8_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(c8_plan.intents_count, 1);
    assert!(c8_plan.evals_used <= 16, "C8 evals={}", c8_plan.evals_used);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 4_000_000,
            limit_ticks: 1_000_001,
            ..
        }
    ));
    let c8_evals_used = c8_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_c8_favorable_1m_budget1e6",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    7,
                    7,
                    1,
                    0,
                    black_box(&c8_snap),
                    None,
                    black_box(&c8_positions),
                    &[],
                    black_box(&c8_cfg),
                    &c8_model,
                    &c8_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // Favourable-price AffineBand SteppedBookSweep (issue #96 R8-2 / C11, mark 1e9, 1/1M, budget 1e6).
    let mut c11_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 20_000_000,
        mark_price_ticks: 1_000_000_000,
        index_price_ticks: 1_000_000_000,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (c11_im, c11_mm) = c8_model.position_margin(&c11_pos).unwrap();
    c11_pos.initial_margin = c11_im;
    c11_pos.maintenance_margin = c11_mm;
    let c11_snap = AccountSnapshot::new(1_000_000_000_000, c11_mm - 3, c11_mm - 3, c11_im, c11_mm);
    let c11_levels = [LiquidityLevel {
        price_ticks: 1_000_000_001,
        qty_lots: 20_000_000,
    }];
    let c11_book = SliceBook {
        levels: &c11_levels,
    };
    let c11_positions = [c11_pos];
    let c11_plan = plan_closeout_with_scratch(
        8,
        7,
        1,
        0,
        &c11_snap,
        None,
        &c11_positions,
        &[],
        &c8_cfg,
        &c8_model,
        &c11_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(c11_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(c11_plan.intents_count, 1);
    assert!(
        c11_plan.evals_used <= 16,
        "C11 evals={}",
        c11_plan.evals_used
    );
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 4_000_000,
            limit_ticks: 1_000_000_001,
            ..
        }
    ));
    let c11_evals_used = c11_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_c11_favorable_1e9_1m_budget1e6",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    8,
                    7,
                    1,
                    0,
                    black_box(&c11_snap),
                    None,
                    black_box(&c11_positions),
                    &[],
                    black_box(&c8_cfg),
                    &c8_model,
                    &c11_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // Fractional-mark N8-1 hoisted per-lot scan (e_mod_cd != 0, mm_drop_per_lot >= 1).
    let mut n8_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 100_000,
        mark_price_ticks: 10_000_001,
        index_price_ticks: 10_000_001,
        tick_size: 1,
        contract_num: 1,
        contract_den: 10_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (n8_im, n8_mm) = c8_model.position_margin(&n8_pos).unwrap();
    n8_pos.initial_margin = n8_im;
    n8_pos.maintenance_margin = n8_mm;
    let n8_snap = AccountSnapshot::new(1_000_000_000_000, n8_mm - 2, n8_mm - 2, n8_im, n8_mm);
    let n8_levels = [LiquidityLevel {
        price_ticks: 10_000_002,
        qty_lots: 100_000,
    }];
    let n8_book = SliceBook { levels: &n8_levels };
    let n8_positions = [n8_pos];
    let n8_plan = plan_closeout_with_scratch(
        9,
        7,
        1,
        0,
        &n8_snap,
        None,
        &n8_positions,
        &[],
        &c8_cfg,
        &c8_model,
        &n8_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(n8_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(n8_plan.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 20_001,
            limit_ticks: 10_000_002,
            ..
        }
    ));
    assert!(n8_plan.evals_used <= 32, "n8 evals={}", n8_plan.evals_used);
    let n8_evals_used = n8_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_n8_1_fractional_mark_scan",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    9,
                    7,
                    1,
                    0,
                    black_box(&n8_snap),
                    None,
                    black_box(&n8_positions),
                    &[],
                    black_box(&c8_cfg),
                    &c8_model,
                    &n8_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let mut r9_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 20_000_000,
        mark_price_ticks: 1_000_000_007,
        index_price_ticks: 1_000_000_007,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (r9_im, r9_mm) = c8_model.position_margin(&r9_pos).unwrap();
    r9_pos.initial_margin = r9_im;
    r9_pos.maintenance_margin = r9_mm;
    let r9_snap = AccountSnapshot::new(1_000_000_000_000, r9_mm - 3, r9_mm - 3, r9_im, r9_mm);
    let r9_levels = [LiquidityLevel {
        price_ticks: 1_000_000_008,
        qty_lots: 20_000_000,
    }];
    let r9_book = SliceBook { levels: &r9_levels };
    let r9_positions = [r9_pos];
    let r9_plan = plan_closeout_with_scratch(
        10,
        7,
        1,
        0,
        &r9_snap,
        None,
        &r9_positions,
        &[],
        &c8_cfg,
        &c8_model,
        &r9_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(r9_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(r9_plan.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 3_000_001,
            limit_ticks: 1_000_000_008,
            ..
        }
    ));
    assert!(
        r9_plan.evals_used <= 16,
        "r9_1 evals={}",
        r9_plan.evals_used
    );
    let r9_evals_used = r9_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_r9_1_fractional_1e9_7_budget1e6",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    10,
                    7,
                    1,
                    0,
                    black_box(&r9_snap),
                    None,
                    black_box(&r9_positions),
                    &[],
                    black_box(&c8_cfg),
                    &c8_model,
                    &r9_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let adv_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 56,
            mm_rate_num: 28,
            rate_den: 10_000,
        },
    )
    .unwrap();
    let mut adv_pos = n8_pos;
    let (adv_im, adv_mm) = adv_model.position_margin(&adv_pos).unwrap();
    adv_pos.initial_margin = adv_im;
    adv_pos.maintenance_margin = adv_mm;
    let adv_snap = AccountSnapshot::new(1_000_000_000_000, adv_mm - 2, adv_mm - 2, adv_im, adv_mm);
    let adv_levels = [LiquidityLevel {
        price_ticks: 9_999_002,
        qty_lots: 100_000,
    }];
    let adv_book = SliceBook {
        levels: &adv_levels,
    };
    let adv_positions = [adv_pos];
    let adv_plan = plan_closeout_with_scratch(
        11,
        7,
        1,
        0,
        &adv_snap,
        None,
        &adv_positions,
        &[],
        &c8_cfg,
        &adv_model,
        &adv_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(adv_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(adv_plan.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 4_004,
            limit_ticks: 9_999_002,
            ..
        }
    ));
    assert!(
        adv_plan.evals_used <= 2_000,
        "adv hoisted evals={}",
        adv_plan.evals_used
    );
    let adv_evals_used = adv_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_n8_1_hoisted_adverse_scan",
        1,
        1,
        500,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    11,
                    7,
                    1,
                    0,
                    black_box(&adv_snap),
                    None,
                    black_box(&adv_positions),
                    &[],
                    black_box(&c8_cfg),
                    &adv_model,
                    &adv_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let mut p1_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 111_142_857,
        mark_price_ticks: 1_000_000_007,
        index_price_ticks: 1_000_000_007,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (p1_im, p1_mm) = c8_model.position_margin(&p1_pos).unwrap();
    p1_pos.initial_margin = p1_im;
    p1_pos.maintenance_margin = p1_mm;
    let p1_snap = AccountSnapshot::new(1_000_000_000_000, p1_mm - 1, p1_mm - 1, p1_im, p1_mm);
    let p1_levels = [LiquidityLevel {
        price_ticks: 1_000_000_008,
        qty_lots: 3_000_000,
    }];
    let p1_book = SliceBook { levels: &p1_levels };
    let p1_positions = [p1_pos];
    let p1_cfg = CloseoutConfig {
        max_search_evals: 1_000,
        ..c8_cfg
    };
    let p1_plan = plan_closeout_with_scratch(
        12,
        7,
        1,
        0,
        &p1_snap,
        None,
        &p1_positions,
        &[],
        &p1_cfg,
        &c8_model,
        &p1_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(p1_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(p1_plan.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 1_000_000,
            limit_ticks: 1_000_000_008,
            ..
        }
    ));
    assert!(
        p1_plan.evals_used <= 64,
        "p1 gap1 evals={}",
        p1_plan.evals_used
    );
    let p1_evals_used = p1_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_r10_1_p1_gap1_budget1k",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    12,
                    7,
                    1,
                    0,
                    black_box(&p1_snap),
                    None,
                    black_box(&p1_positions),
                    &[],
                    black_box(&p1_cfg),
                    &c8_model,
                    &p1_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let mut p1s_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: -111_142_857,
        mark_price_ticks: 1_000_000_007,
        index_price_ticks: 1_000_000_007,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (p1s_im, p1s_mm) = c8_model.position_margin(&p1s_pos).unwrap();
    p1s_pos.initial_margin = p1s_im;
    p1s_pos.maintenance_margin = p1s_mm;
    let p1s_snap = AccountSnapshot::new(1_000_000_000_000, p1s_mm - 1, p1s_mm - 1, p1s_im, p1s_mm);
    let p1s_levels = [LiquidityLevel {
        price_ticks: 1_000_000_006,
        qty_lots: 3_000_000,
    }];
    let p1s_book = BuySliceBook {
        levels: &p1s_levels,
    };
    let p1s_positions = [p1s_pos];
    let p1s_plan = plan_closeout_with_scratch(
        13,
        7,
        1,
        0,
        &p1s_snap,
        None,
        &p1s_positions,
        &[],
        &p1_cfg,
        &c8_model,
        &p1s_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(p1s_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(p1s_plan.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 142_860,
            limit_ticks: 1_000_000_006,
            ..
        }
    ));
    assert!(
        p1s_plan.evals_used <= 64,
        "p1 short gap1 evals={}",
        p1s_plan.evals_used
    );
    let p1_short_evals_used = p1s_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_r11_1_p1_short_gap1_budget1k",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    13,
                    7,
                    1,
                    0,
                    black_box(&p1s_snap),
                    None,
                    black_box(&p1s_positions),
                    &[],
                    black_box(&p1_cfg),
                    &c8_model,
                    &p1s_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let mut q1s_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: -269_857_142_857,
        mark_price_ticks: 1_000_000_000_007,
        index_price_ticks: 1_000_000_000_007,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (q1s_im, q1s_mm) = c8_model.position_margin(&q1s_pos).unwrap();
    q1s_pos.initial_margin = q1s_im;
    q1s_pos.maintenance_margin = q1s_mm;
    let q1s_snap = AccountSnapshot::new(1_000_000_000_000, q1s_mm - 1, q1s_mm - 1, q1s_im, q1s_mm);
    let q1s_levels = [LiquidityLevel {
        price_ticks: 1_000_000_000_006,
        qty_lots: 2_000_000_000,
    }];
    let q1s_book = BuySliceBook {
        levels: &q1s_levels,
    };
    let q1s_positions = [q1s_pos];
    let q1s_plan = plan_closeout_with_scratch(
        14,
        7,
        1,
        0,
        &q1s_snap,
        None,
        &q1s_positions,
        &[],
        &p1_cfg,
        &c8_model,
        &q1s_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(q1s_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(q1s_plan.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 142_857_150,
            limit_ticks: 1_000_000_000_006,
            ..
        }
    ));
    assert!(
        q1s_plan.evals_used <= 64,
        "q1 short 1e9 evals={}",
        q1s_plan.evals_used
    );
    let q1_short_evals_used = q1s_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_r11_1_q1_short_1e9_budget1k",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    14,
                    7,
                    1,
                    0,
                    black_box(&q1s_snap),
                    None,
                    black_box(&q1s_positions),
                    &[],
                    black_box(&p1_cfg),
                    &c8_model,
                    &q1s_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let mut p8s_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: -264_570_000,
        mark_price_ticks: 1_000_000_007,
        index_price_ticks: 1_000_000_007,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (p8s_im, p8s_mm) = c8_model.position_margin(&p8s_pos).unwrap();
    p8s_pos.initial_margin = p8s_im;
    p8s_pos.maintenance_margin = p8s_mm;
    let p8s_snap = AccountSnapshot::new(1_000_000_000_000, p8s_mm - 1, p8s_mm - 1, p8s_im, p8s_mm);
    let p8s_levels = [LiquidityLevel {
        price_ticks: 1_000_000_006,
        qty_lots: 3_000_000,
    }];
    let p8s_book = BuySliceBook {
        levels: &p8s_levels,
    };
    let p8s_positions = [p8s_pos];
    let p8s_plan = plan_closeout_with_scratch(
        15,
        7,
        1,
        0,
        &p8s_snap,
        None,
        &p8s_positions,
        &[],
        &p1_cfg,
        &c8_model,
        &p8s_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(p8s_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(p8s_plan.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 141_430,
            limit_ticks: 1_000_000_006,
            ..
        }
    ));
    assert!(
        p8s_plan.evals_used <= 64,
        "p8 short j10000 evals={}",
        p8s_plan.evals_used
    );
    let p8_short_evals_used = p8s_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_r12_2_p8_short_j10000_budget1k",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    15,
                    7,
                    1,
                    0,
                    black_box(&p8s_snap),
                    None,
                    black_box(&p8s_positions),
                    &[],
                    black_box(&p1_cfg),
                    &c8_model,
                    &p8s_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    let s5_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 4,
            mm_rate_num: 2,
            rate_den: 33,
        },
    )
    .unwrap();
    let mut s5_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: -37_211_951_833,
        mark_price_ticks: 1_263_673_316_503,
        index_price_ticks: 1_263_673_316_503,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (s5_im, s5_mm) = s5_model.position_margin(&s5_pos).unwrap();
    s5_pos.initial_margin = s5_im;
    s5_pos.maintenance_margin = s5_mm;
    let s5_snap = AccountSnapshot::new(10_000_000_000_000, s5_mm - 1, s5_mm - 1, s5_im, s5_mm);
    let s5_levels = [LiquidityLevel {
        price_ticks: 1_263_673_316_502,
        qty_lots: 37_211_951_833,
    }];
    let s5_book = BuySliceBook { levels: &s5_levels };
    let s5_positions = [s5_pos];
    let s5_cfg = CloseoutConfig {
        taker_fee_num: 2,
        taker_fee_den: 33,
        ..p1_cfg
    };
    let s5_plan = plan_closeout_with_scratch(
        16,
        7,
        1,
        0,
        &s5_snap,
        None,
        &s5_positions,
        &[],
        &s5_cfg,
        &s5_model,
        &s5_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(s5_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(s5_plan.intents_count, 1);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 230_532,
            limit_ticks: 1_263_673_316_502,
            ..
        }
    ));
    assert!(
        s5_plan.evals_used <= 64,
        "s5_2_33 1e9 evals={}",
        s5_plan.evals_used
    );
    let s5_2_33_evals_used = s5_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_r12_3_s5_2_33_1e9_budget1k",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    16,
                    7,
                    1,
                    0,
                    black_box(&s5_snap),
                    None,
                    black_box(&s5_positions),
                    &[],
                    black_box(&s5_cfg),
                    &s5_model,
                    &s5_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // R13-1 A-8431 (7/300, c_d = 30_000, lot = 7, 244 y-entries) at budget 32.
    let a8431_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 14,
            mm_rate_num: 7,
            rate_den: 300,
        },
    )
    .unwrap();
    let mut a8431_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 17_293,
        mark_price_ticks: 21_420_001,
        index_price_ticks: 21_420_001,
        tick_size: 1,
        contract_num: 1,
        contract_den: 30_000,
        lot_size: 7,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (a8431_im, a8431_mm) = a8431_model.position_margin(&a8431_pos).unwrap();
    a8431_pos.initial_margin = a8431_im;
    a8431_pos.maintenance_margin = a8431_mm;
    let a8431_snap = AccountSnapshot::new(
        1_000_000_000_000,
        a8431_mm - 1,
        a8431_mm - 1,
        a8431_im,
        a8431_mm,
    );
    let a8431_levels = [LiquidityLevel {
        price_ticks: 21_420_004,
        qty_lots: 17_293,
    }];
    let a8431_book = SliceBook {
        levels: &a8431_levels,
    };
    let a8431_positions = [a8431_pos];
    let a8431_cfg = CloseoutConfig {
        taker_fee_num: 7,
        taker_fee_den: 300,
        max_search_evals: 32,
        ..p1_cfg
    };
    let a8431_plan = plan_closeout_with_scratch(
        17,
        7,
        1,
        0,
        &a8431_snap,
        None,
        &a8431_positions,
        &[],
        &a8431_cfg,
        &a8431_model,
        &a8431_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(a8431_plan.outcome, CloseoutOutcome::TargetMet);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 1_432,
            limit_ticks: 21_420_004,
            ..
        }
    ));
    assert!(
        a8431_plan.evals_used <= 16,
        "a8431 b32 evals={}",
        a8431_plan.evals_used
    );
    let a8431_evals_used = a8431_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_r13_1_a8431_budget32",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    17,
                    7,
                    1,
                    0,
                    black_box(&a8431_snap),
                    None,
                    black_box(&a8431_positions),
                    &[],
                    black_box(&a8431_cfg),
                    &a8431_model,
                    &a8431_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // R13-2 P8 77/1e4 gap=2 (>256 expanded x-entries -> chunked exact y-lift) at budget 1,000.
    let p8_77_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 154,
            mm_rate_num: 77,
            rate_den: 10_000,
        },
    )
    .unwrap();
    let mut p8_77_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: -18_570_000,
        mark_price_ticks: 1_000_000_007,
        index_price_ticks: 1_000_000_007,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (p8_77_im, p8_77_mm) = p8_77_model.position_margin(&p8_77_pos).unwrap();
    p8_77_pos.initial_margin = p8_77_im;
    p8_77_pos.maintenance_margin = p8_77_mm;
    let p8_77_snap = AccountSnapshot::new(
        1_000_000_000_000,
        p8_77_mm - 2,
        p8_77_mm - 2,
        p8_77_im,
        p8_77_mm,
    );
    let p8_77_positions = [p8_77_pos];
    let p8_77_cfg = CloseoutConfig {
        taker_fee_num: 77,
        taker_fee_den: 10_000,
        ..p1_cfg
    };
    let p8_77_plan = plan_closeout_with_scratch(
        18,
        7,
        1,
        0,
        &p8_77_snap,
        None,
        &p8_77_positions,
        &[],
        &p8_77_cfg,
        &p8_77_model,
        &p8s_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(p8_77_plan.outcome, CloseoutOutcome::TargetMet);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 1_998_577,
            limit_ticks: 1_000_000_006,
            ..
        }
    ));
    assert!(
        p8_77_plan.evals_used <= 64,
        "p8_77 gap2 evals={}",
        p8_77_plan.evals_used
    );
    let p8_77_evals_used = p8_77_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_r13_2_p8_77_1e4_gap2_budget1k",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    18,
                    7,
                    1,
                    0,
                    black_box(&p8_77_snap),
                    None,
                    black_box(&p8_77_positions),
                    &[],
                    black_box(&p8_77_cfg),
                    &p8_77_model,
                    &p8s_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // R13-3 LAS 6/7 c_d=1e9 adverse-sell borrow span-doubling at budget 1,000.
    let las_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 12,
            mm_rate_num: 6,
            rate_den: 7,
        },
    )
    .unwrap();
    let mut las_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 1_269_423_061,
        mark_price_ticks: 963_550_374_867,
        index_price_ticks: 963_550_374_867,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (las_im, las_mm) = las_model.position_margin(&las_pos).unwrap();
    las_pos.initial_margin = las_im;
    las_pos.maintenance_margin = las_mm;
    let las_snap = AccountSnapshot::new(10_000_000_000_000, las_mm - 1, las_mm - 1, las_im, las_mm);
    let las_levels = [LiquidityLevel {
        price_ticks: 963_550_374_866,
        qty_lots: 1_269_423_061,
    }];
    let las_book = SliceBook {
        levels: &las_levels,
    };
    let las_positions = [las_pos];
    let las_cfg = CloseoutConfig {
        taker_fee_num: 6,
        taker_fee_den: 7,
        ..p1_cfg
    };
    let las_plan = plan_closeout_with_scratch(
        19,
        7,
        1,
        0,
        &las_snap,
        None,
        &las_positions,
        &[],
        &las_cfg,
        &las_model,
        &las_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(las_plan.outcome, CloseoutOutcome::TargetMet);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 364_848_772,
            limit_ticks: 963_550_374_866,
            ..
        }
    ));
    assert!(
        las_plan.evals_used <= 32,
        "las 6/7 evals={}",
        las_plan.evals_used
    );
    let las_evals_used = las_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_r13_3_las_6_7_1e9_budget1k",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    19,
                    7,
                    1,
                    0,
                    black_box(&las_snap),
                    None,
                    black_box(&las_positions),
                    &[],
                    black_box(&las_cfg),
                    &las_model,
                    &las_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // R14-1 Q7-2599 (27/1e4, c_d=10_007, lot=3, dp=2, mark=1_565, q=4_183, col0=5) at budget 1e6.
    let q7_2599_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 54,
            mm_rate_num: 27,
            rate_den: 10_000,
        },
    )
    .unwrap();
    let mut q7_2599_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 4_183,
        mark_price_ticks: 1_565,
        index_price_ticks: 1_565,
        tick_size: 1,
        contract_num: 1,
        contract_den: 10_007,
        lot_size: 3,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (q7_2599_im, q7_2599_mm) = q7_2599_model.position_margin(&q7_2599_pos).unwrap();
    q7_2599_pos.initial_margin = q7_2599_im;
    q7_2599_pos.maintenance_margin = q7_2599_mm;
    let q7_2599_snap = AccountSnapshot::new(
        1_000_000_000_000,
        q7_2599_mm - 1,
        q7_2599_mm - 1,
        q7_2599_im,
        q7_2599_mm,
    );
    let q7_2599_levels = [LiquidityLevel {
        price_ticks: 1_567,
        qty_lots: 4_183,
    }];
    let q7_2599_book = SliceBook {
        levels: &q7_2599_levels,
    };
    let q7_2599_positions = [q7_2599_pos];
    let q7_2599_cfg = CloseoutConfig {
        taker_fee_num: 27,
        taker_fee_den: 10_000,
        max_search_evals: 1_000_000,
        ..p1_cfg
    };
    let q7_2599_plan = plan_closeout_with_scratch(
        20,
        7,
        1,
        0,
        &q7_2599_snap,
        None,
        &q7_2599_positions,
        &[],
        &q7_2599_cfg,
        &q7_2599_model,
        &q7_2599_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(q7_2599_plan.outcome, CloseoutOutcome::TargetMet);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 1_815,
            limit_ticks: 1_567,
            ..
        }
    ));
    assert!(
        q7_2599_plan.evals_used <= 32,
        "q7_2599 evals={}",
        q7_2599_plan.evals_used
    );
    let q7_2599_evals_used = q7_2599_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_q7_2599_budget1e6",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    20,
                    7,
                    1,
                    0,
                    black_box(&q7_2599_snap),
                    None,
                    black_box(&q7_2599_positions),
                    &[],
                    black_box(&q7_2599_cfg),
                    &q7_2599_model,
                    &q7_2599_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // R14-1 Q9 it=183 (77/1e6, c_d=10_007, cn=3, dp=3, mark=547, q=28_610, gap=14) at budget 1e6.
    let q9_183_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 154,
            mm_rate_num: 77,
            rate_den: 1_000_000,
        },
    )
    .unwrap();
    let mut q9_183_pos = PositionSnapshot {
        instrument_id: 10,
        quantity_lots: 28_610,
        mark_price_ticks: 547,
        index_price_ticks: 547,
        tick_size: 1,
        contract_num: 3,
        contract_den: 10_007,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (q9_183_im, q9_183_mm) = q9_183_model.position_margin(&q9_183_pos).unwrap();
    q9_183_pos.initial_margin = q9_183_im;
    q9_183_pos.maintenance_margin = q9_183_mm;
    let q9_183_snap = AccountSnapshot::new(
        1_000_000_000_000,
        q9_183_mm - 14,
        q9_183_mm - 14,
        q9_183_im,
        q9_183_mm,
    );
    let q9_183_levels = [LiquidityLevel {
        price_ticks: 550,
        qty_lots: 28_610,
    }];
    let q9_183_book = SliceBook {
        levels: &q9_183_levels,
    };
    let q9_183_positions = [q9_183_pos];
    let q9_183_cfg = CloseoutConfig {
        taker_fee_num: 77,
        taker_fee_den: 1_000_000,
        max_search_evals: 1_000_000,
        ..p1_cfg
    };
    let q9_183_plan = plan_closeout_with_scratch(
        21,
        7,
        1,
        0,
        &q9_183_snap,
        None,
        &q9_183_positions,
        &[],
        &q9_183_cfg,
        &q9_183_model,
        &q9_183_book,
        &mut affine_scratch,
    )
    .unwrap();
    assert_eq!(q9_183_plan.outcome, CloseoutOutcome::TargetMet);
    assert!(matches!(
        affine_scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 16_679,
            limit_ticks: 550,
            ..
        }
    ));
    assert!(
        q9_183_plan.evals_used <= 32,
        "q9_183 evals={}",
        q9_183_plan.evals_used
    );
    let q9_183_evals_used = q9_183_plan.evals_used;
    rows.push(measure(
        "stepped_book_sweep_affine_band_q9_183_budget1e6",
        1,
        64,
        2_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    21,
                    7,
                    1,
                    0,
                    black_box(&q9_183_snap),
                    None,
                    black_box(&q9_183_positions),
                    &[],
                    black_box(&q9_183_cfg),
                    &q9_183_model,
                    &q9_183_book,
                    &mut affine_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // InsuranceFund earmark update & rolling draw+insert across load 0.50 and load 0.75
    // (8,192 / 65,536 / 1,048,576 primary slots under 2-choice 8-slot buckets + overflow_count + AVL overflow tree #44/#88).
    const LARGE_BALANCE: i128 = 1_000_000_000_000_000_000_000;
    let measure_insurance_load_case = |rows: &mut Vec<BenchStats>,
                                       earmark_count: usize,
                                       set_name: &'static str,
                                       rolling_name: &'static str,
                                       batch: usize,
                                       samples: usize| {
        let mut earmark_fund = InsuranceFund::with_capacity(LARGE_BALANCE, earmark_count).unwrap();
        for acct in 1..=(earmark_count as u64) {
            earmark_fund.set_earmark(acct, 100, acct).unwrap();
        }
        assert_eq!(earmark_fund.earmark_of(1), 100);
        assert_eq!(
            earmark_fund.free_balance_for(1),
            LARGE_BALANCE - ((earmark_count as i128) - 1) * 100
        );
        let mut earmark_step = 0_u64;
        let mut earmark_slot = 0_usize;
        rows.push(measure(set_name, 1, batch, samples, || {
            earmark_step = earmark_step.wrapping_add(1);
            earmark_slot += 1;
            if earmark_slot == earmark_count {
                earmark_slot = 0;
            }
            let acct = (earmark_slot as u64) + 1;
            let amt = 100 + ((earmark_step >> 12) & 1) as i128;
            let _ = black_box(
                earmark_fund
                    .set_earmark(black_box(acct), black_box(amt), earmark_step)
                    .unwrap(),
            );
        }));
        drop(earmark_fund);

        let mut draw_fund = InsuranceFund::with_capacity(LARGE_BALANCE, earmark_count).unwrap();
        let mut live_ids: Vec<u64> = (1..=(earmark_count as u64)).collect();
        for &id in &live_ids {
            draw_fund.set_earmark(id, 100, id).unwrap();
        }
        let mut next_acct_id = (earmark_count as u64) + 1;
        let (pre_draw, pre_intent) = draw_fund.apply_draw(live_ids[0], 1, 1);
        assert_eq!(pre_draw.drawn, 1);
        assert_eq!(pre_draw.remaining_shortfall, 0);
        assert!(pre_intent.is_some());
        draw_fund.set_earmark(next_acct_id, 100, 1).unwrap();
        live_ids[0] = next_acct_id;
        let mut draw_step = 0_u64;
        let mut draw_slot = 0_usize;
        rows.push(measure(rolling_name, 1, batch, samples, || {
            draw_step = draw_step.wrapping_add(1);
            draw_slot += 1;
            if draw_slot == earmark_count {
                draw_slot = 0;
            }
            let old_id = live_ids[draw_slot];
            let (draw, draw_intent) = draw_fund.apply_draw(black_box(old_id), 1, draw_step);
            next_acct_id = next_acct_id.wrapping_add(1);
            live_ids[draw_slot] = next_acct_id;
            let set_intent = draw_fund.set_earmark(next_acct_id, 100, draw_step).unwrap();
            let _ = black_box((draw, draw_intent, set_intent));
        }));
    };

    for (earmark_count, set_name, rolling_name, batch, samples) in [
        (
            4_096_usize,
            "insurance_fund_set_earmark_4096",
            "insurance_fund_apply_draw_rolling_4096",
            FAST_BATCH,
            FAST_SAMPLES,
        ),
        (
            6_144_usize,
            "insurance_fund_set_earmark_6144_load_075",
            "insurance_fund_apply_draw_rolling_6144_load_075",
            FAST_BATCH,
            FAST_SAMPLES,
        ),
        (
            49_152_usize,
            "insurance_fund_set_earmark_49152_load_075",
            "insurance_fund_apply_draw_rolling_49152_load_075",
            1_024,
            1_000,
        ),
        (
            786_432_usize,
            "insurance_fund_set_earmark_786432_load_075",
            "insurance_fund_apply_draw_rolling_786432_load_075",
            256,
            1_000,
        ),
    ] {
        measure_insurance_load_case(
            &mut rows,
            earmark_count,
            set_name,
            rolling_name,
            batch,
            samples,
        );
    }

    // Consecutive-home 40k run set_earmark + release_earmark at seed=0 (issue #44 / R6-P1).
    const CONSEC_CAP: usize = 49_152; // 65,536 slots = 8,192 8-slot buckets
    const CONSEC_RUN: usize = 40_000;
    let mut consec_fund = InsuranceFund::with_capacity(LARGE_BALANCE, CONSEC_CAP).unwrap();
    assert_eq!(consec_fund.hash_seed(), 0);
    let mut consec_first_id = 0_u64;
    for i in 0..CONSEC_RUN {
        let id = invert_hash_zero_seed(i as u64);
        if i == 0 {
            consec_first_id = id;
        }
        consec_fund.set_earmark(id, 100, i as u64).unwrap();
    }
    assert_eq!(consec_fund.earmark_of(consec_first_id), 100);
    let head_ids: Vec<u64> = (1..=1_024_u64)
        .map(|k| invert_hash_zero_seed(k << 16))
        .collect();
    assert_eq!(consec_fund.earmark_of(head_ids[0]), 0);
    consec_fund.set_earmark(head_ids[0], 250, 1).unwrap();
    assert_eq!(consec_fund.earmark_of(head_ids[0]), 250);
    assert!(consec_fund.release_earmark(head_ids[0], 2).is_some());
    assert_eq!(consec_fund.earmark_of(head_ids[0]), 0);
    let mut consec_step = 10_u64;
    let mut head_idx = 0_usize;
    rows.push(measure(
        "insurance_fund_consecutive_home_40k_set_release",
        1,
        1_024,
        1_000,
        || {
            consec_step = consec_step.wrapping_add(1);
            let head_id = head_ids[head_idx];
            head_idx = (head_idx + 1) & 1_023;
            let set_intent = consec_fund
                .set_earmark(black_box(head_id), 250, consec_step)
                .unwrap();
            let rel_intent = consec_fund
                .release_earmark(black_box(head_id), consec_step)
                .unwrap();
            let _ = black_box((set_intent, rel_intent));
        },
    ));
    drop(consec_fund);

    // Honest table + 10,000 same-home overflow keys: absent non-colliding vs present overflow (issue #88 / N6-2).
    const OVERFLOW_KEYS: usize = 10_000;
    const HONEST_KEYS: usize = 20_000;
    let mut overflow_fund = InsuranceFund::with_capacity(LARGE_BALANCE, CONSEC_CAP).unwrap();
    assert_eq!(overflow_fund.hash_seed(), 0);
    let mut flooded_ids = Vec::with_capacity(OVERFLOW_KEYS);
    for i in 1..=OVERFLOW_KEYS {
        let id = invert_hash_zero_seed((i as u64) << 45);
        flooded_ids.push(id);
        overflow_fund.set_earmark(id, 42, i as u64).unwrap();
    }
    let mut honest_inserted = 0_usize;
    let mut honest_seq = 1_u64;
    while honest_inserted < HONEST_KEYS {
        let candidate = splitmix64(honest_seq.wrapping_add(77_000));
        honest_seq += 1;
        let h = hash_account_zero_seed(candidate);
        let b1 = (h as usize) & 8_191;
        let b2 = ((h >> 32) as usize) & 8_191;
        if b1 >= 2 && b2 >= 2 {
            overflow_fund
                .set_earmark(candidate, 17, 20_000 + honest_inserted as u64)
                .unwrap();
            honest_inserted += 1;
        }
    }
    let absent_honest_ids: Vec<u64> = (1..=4_096_u64)
        .map(|k| invert_hash_zero_seed((k << 1) | 1))
        .collect();
    for &id in &absent_honest_ids {
        assert_eq!(overflow_fund.earmark_of(id), 0);
    }
    let spilled_ids = &flooded_ids[16..];
    assert_eq!(overflow_fund.earmark_of(spilled_ids[0]), 42);
    let mut absent_idx = 0_usize;
    rows.push(measure(
        "insurance_fund_absent_honest_bucket_10k_overflow",
        1,
        FAST_BATCH,
        FAST_SAMPLES,
        || {
            let id = absent_honest_ids[absent_idx];
            absent_idx = (absent_idx + 1) & 4_095;
            let _ = black_box(overflow_fund.earmark_of(black_box(id)));
        },
    ));
    let mut spilled_idx = 0_usize;
    rows.push(measure(
        "insurance_fund_present_overflow_10k",
        1,
        256,
        1_000,
        || {
            let id = spilled_ids[spilled_idx];
            spilled_idx += 1;
            if spilled_idx == spilled_ids.len() {
                spilled_idx = 0;
            }
            let _ = black_box(overflow_fund.earmark_of(black_box(id)));
        },
    ));
    drop(overflow_fund);

    // Stage-2 credited collateral near break-even across 10 same-price thin levels (issue #45 / N-3).
    const CDEN: i128 = 1_000_000_000_000;
    const CREDITED: i128 = 1_000;
    const WF_PRICE: u128 = 1_000_500_250_125_063 + 250_000_000;
    const THIN_QTY: u64 = 4_998;
    let (_, gain_at_thin) =
        level_proceeds(THIN_QTY, WF_PRICE as i128, 1, CDEN, 5, 10_000, CREDITED).unwrap();
    let (_, gain_at_next) =
        level_proceeds(THIN_QTY + 1, WF_PRICE as i128, 1, CDEN, 5, 10_000, CREDITED).unwrap();
    assert_eq!(gain_at_thin, 0);
    assert_eq!(gain_at_next, 1);
    let credited_prio = [CollateralPriority {
        asset_id: 1,
        available_lots: THIN_QTY * 10,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: CDEN,
        index_price_ticks: WF_PRICE,
        mark_price_ticks: WF_PRICE,
        tick_size: 1,
        credited_collateral_per_lot: CREDITED,
        max_slippage_num: 1,
        max_slippage_den: 10,
        reference_mode: ReferencePriceMode::Index,
    }];
    let credited_book = BenchBook {
        levels: [LiquidityLevel {
            price_ticks: WF_PRICE,
            qty_lots: THIN_QTY,
        }; 10],
    };
    wf_intents.clear();
    let mut credited_next_id = 1_u64;
    let credited_check = plan_collateral_waterfall(
        42,
        &credited_prio,
        &credited_book,
        CDEN,
        0,
        10,
        5,
        10_000,
        &mut credited_next_id,
        &mut wf_intents,
    )
    .unwrap();
    assert_eq!(credited_check.intents_emitted, 0);
    assert_eq!(credited_check.net_collateral_gain, 0);
    rows.push(measure(
        "waterfall_credited_collateral_10lvl",
        1,
        256,
        2_000,
        || {
            wf_intents.clear();
            let mut id = 1_u64;
            let _ = black_box(
                plan_collateral_waterfall(
                    42,
                    black_box(&credited_prio),
                    &credited_book,
                    CDEN,
                    0,
                    10,
                    5,
                    10_000,
                    &mut id,
                    &mut wf_intents,
                )
                .unwrap(),
            );
        },
    ));

    // Stage-2 credited collateral near break-even across 10 distinct-price thin levels (issue #66 / N-2).
    let credited_distinct_book = BenchBook {
        levels: core::array::from_fn(|i| LiquidityLevel {
            price_ticks: WF_PRICE - (i as u128),
            qty_lots: THIN_QTY,
        }),
    };
    wf_intents.clear();
    let mut credited_distinct_next_id = 1_u64;
    let credited_distinct_check = plan_collateral_waterfall(
        42,
        &credited_prio,
        &credited_distinct_book,
        CDEN,
        0,
        10,
        5,
        10_000,
        &mut credited_distinct_next_id,
        &mut wf_intents,
    )
    .unwrap();
    assert_eq!(credited_distinct_check.intents_emitted, 0);
    assert_eq!(credited_distinct_check.net_collateral_gain, 0);
    rows.push(measure(
        "waterfall_credited_collateral_10lvl_distinct_prices",
        1,
        256,
        2_000,
        || {
            wf_intents.clear();
            let mut id = 1_u64;
            let _ = black_box(
                plan_collateral_waterfall(
                    42,
                    black_box(&credited_prio),
                    black_box(&credited_distinct_book),
                    CDEN,
                    0,
                    10,
                    5,
                    10_000,
                    &mut id,
                    &mut wf_intents,
                )
                .unwrap(),
            );
        },
    ));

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
        let rep = simulate_cascade(&accounts, &book, &cfg).unwrap();
        assert_eq!(rep.accounts_liquidated, 275);
        assert_eq!(rep.rounds_to_converge, 3);
        assert_eq!(rep.per_round_trace.len(), 3);
        let s11 = measure("cascade_simulator_500_accounts", 1, 1, 500, || {
            let _ = black_box(
                simulate_cascade(black_box(&accounts), black_box(&book), black_box(&cfg)).unwrap(),
            );
        });
        rows.push(s11);

        // Multi-round cascade (issue #33 / R3-P2): 500 sequential-trigger longs + 500 dust longs.
        let chain_len = 500_usize;
        let gamma = 0.02_f64;
        let mut multi_accounts = Vec::with_capacity(chain_len * 2);
        for k in 0..chain_len {
            let p_k = 85.0 - gamma * (k as f64);
            let threshold_cash = 100.0 - 0.95 * p_k;
            multi_accounts.push(SimulatedAccount {
                account_id: (k as u64) + 1,
                initial_cash: threshold_cash - 0.005,
                position_qty: 1.0,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            });
        }
        for d in 0..chain_len {
            multi_accounts.push(SimulatedAccount {
                account_id: (chain_len as u64) + (d as u64) + 1,
                initial_cash: 0.0,
                position_qty: 1.0e-9,
                entry_price: 100.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            });
        }
        let multi_book = BookDepthModel {
            bid_levels: (0..20_u128)
                .map(|lvl| LiquidityLevel {
                    price_ticks: 85 - lvl,
                    qty_lots: 500,
                })
                .collect(),
            ask_levels: vec![LiquidityLevel {
                price_ticks: 101,
                qty_lots: 1_000,
            }],
            tick_scale: 1.0,
            lot_scale: 1.0,
            replenishment_rate: 0.25,
        };
        let multi_cfg = CascadeConfig {
            initial_mark_price: 100.0,
            initial_shock_pct: -0.15,
            permanent_impact_gamma: gamma,
            max_unfilled_slippage_pct: 0.25,
            closeout_fee_rate: 0.0005,
            initial_insurance_fund: 100_000.0,
            max_rounds: 1_000,
        };
        let multi_rep = simulate_cascade(&multi_accounts, &multi_book, &multi_cfg).unwrap();
        assert_eq!(multi_rep.accounts_liquidated, 500);
        assert_eq!(multi_rep.rounds_to_converge, 501);
        assert_eq!(multi_rep.per_round_trace.len(), 501);
        rows.push(measure(
            "cascade_simulator_multi_round_1000_accounts",
            1,
            1,
            200,
            || {
                let _ = black_box(
                    simulate_cascade(
                        black_box(&multi_accounts),
                        black_box(&multi_book),
                        black_box(&multi_cfg),
                    )
                    .unwrap(),
                );
            },
        ));

        // Deep round-0 depletion followed by 200 shallow rounds at replenishment_rate = 1.0
        // (issue #62), varying historical depth independently of shallow depth.
        for (label, hist_levels, qty_per_level) in [
            (
                "cascade_full_replenish_deep_then_shallow_1000",
                1_000_usize,
                100_u64,
            ),
            (
                "cascade_full_replenish_deep_then_shallow_10000",
                10_000_usize,
                10_u64,
            ),
        ] {
            let shallow_rounds = 200_usize;
            let deep_qty = (hist_levels as f64) * (qty_per_level as f64);
            let deep_gamma = 0.0001_f64;
            let mut deep_accounts = Vec::with_capacity(1 + shallow_rounds);
            deep_accounts.push(SimulatedAccount {
                account_id: 1,
                initial_cash: 0.0,
                position_qty: deep_qty,
                entry_price: 100_000.0,
                initial_margin_rate: 0.10,
                maintenance_margin_rate: 0.05,
            });
            let post_r0_mark = 85_000.0 - deep_gamma * deep_qty;
            for k in 0..shallow_rounds {
                let p_k = post_r0_mark - (k as f64) * deep_gamma;
                let threshold_cash = 100_000.0 - 0.95 * p_k;
                deep_accounts.push(SimulatedAccount {
                    account_id: (k as u64) + 2,
                    initial_cash: threshold_cash - 0.00005,
                    position_qty: 1.0,
                    entry_price: 100_000.0,
                    initial_margin_rate: 0.10,
                    maintenance_margin_rate: 0.05,
                });
            }
            let deep_book = BookDepthModel {
                bid_levels: (0..hist_levels as u128)
                    .map(|lvl| LiquidityLevel {
                        price_ticks: 85_000 - lvl,
                        qty_lots: qty_per_level,
                    })
                    .collect(),
                ask_levels: vec![LiquidityLevel {
                    price_ticks: 100_001,
                    qty_lots: 1_000,
                }],
                tick_scale: 1.0,
                lot_scale: 1.0,
                replenishment_rate: 1.0,
            };
            let deep_cfg = CascadeConfig {
                initial_mark_price: 100_000.0,
                initial_shock_pct: -0.15,
                permanent_impact_gamma: deep_gamma,
                max_unfilled_slippage_pct: 0.25,
                closeout_fee_rate: 0.0005,
                initial_insurance_fund: 1.0e12,
                max_rounds: 500,
            };
            let deep_rep = simulate_cascade(&deep_accounts, &deep_book, &deep_cfg).unwrap();
            assert_eq!(deep_rep.accounts_liquidated, 201, "{label}");
            assert_eq!(deep_rep.rounds_to_converge, 202, "{label}");
            assert_eq!(deep_rep.per_round_trace.len(), 202, "{label}");
            rows.push(measure(label, 1, 1, 200, || {
                let _ = black_box(
                    simulate_cascade(
                        black_box(&deep_accounts),
                        black_box(&deep_book),
                        black_box(&deep_cfg),
                    )
                    .unwrap(),
                );
            }));
        }

        // Interior zero-quantity levels (`k2_cascade_interior_zero_levels`, issue #79 / #90):
        // 200 sequential-trigger longs crossing `Z = 0` vs `Z = 10,000` interior zero levels.
        for (label, interior_zeros) in [
            ("cascade_interior_zero_levels_0", 0_usize),
            ("cascade_interior_zero_levels_10000", 10_000_usize),
        ] {
            let rounds = 200_usize;
            let gamma = 1.0_f64 / 1024.0_f64;
            let position_qty = 2.0_f64;
            let step_delta = gamma * position_qty;
            let z_accounts: Vec<SimulatedAccount> = (0..rounds)
                .map(|step| {
                    let p_step = 85.0_f64 - (step as f64) * step_delta;
                    SimulatedAccount {
                        account_id: (step + 1) as u64,
                        initial_cash: 200.0 - 1.90 * p_step - 0.0015,
                        position_qty,
                        entry_price: 100.0,
                        initial_margin_rate: 0.10,
                        maintenance_margin_rate: 0.05,
                    }
                })
                .collect();
            let mut z_bid_levels = Vec::with_capacity(interior_zeros + 2);
            z_bid_levels.push(LiquidityLevel {
                price_ticks: 81,
                qty_lots: 1,
            });
            for _ in 0..interior_zeros {
                z_bid_levels.push(LiquidityLevel {
                    price_ticks: 70,
                    qty_lots: 0,
                });
            }
            z_bid_levels.push(LiquidityLevel {
                price_ticks: 59,
                qty_lots: 1_000_000_000,
            });
            let z_book = BookDepthModel {
                bid_levels: z_bid_levels,
                ask_levels: vec![LiquidityLevel {
                    price_ticks: 101,
                    qty_lots: 1_000,
                }],
                tick_scale: 1.0,
                lot_scale: 1.0,
                replenishment_rate: 0.25,
            };
            let z_cfg = CascadeConfig {
                initial_mark_price: 100.0,
                initial_shock_pct: -0.15,
                permanent_impact_gamma: gamma,
                max_unfilled_slippage_pct: 0.25,
                closeout_fee_rate: 0.0005,
                initial_insurance_fund: 1.0e9,
                max_rounds: usize::MAX,
            };
            let z_rep = simulate_cascade(&z_accounts, &z_book, &z_cfg).unwrap();
            assert_eq!(z_rep.accounts_liquidated, rounds, "{label}");
            assert_eq!(z_rep.rounds_to_converge, rounds + 1, "{label}");
            assert_eq!(z_rep.per_round_trace.len(), rounds + 1, "{label}");
            rows.push(measure(label, 1, 1, 200, || {
                let _ = black_box(
                    simulate_cascade(
                        black_box(&z_accounts),
                        black_box(&z_book),
                        black_box(&z_cfg),
                    )
                    .unwrap(),
                );
            }));
        }
    }

    let pr_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 2,
            mm_rate_num: 1,
            rate_den: 10,
        },
    )
    .unwrap();
    let mut pr_scratch_stats: Vec<(&'static str, usize, usize, usize, usize, usize)> = Vec::new();

    for (label, row_count, level_count, expected_outcome, expected_intents, batch) in [
        (
            "pro_rata_portfolio_flat_r1_l64",
            1_usize,
            64_usize,
            CloseoutOutcome::TargetMet,
            1_usize,
            64_usize,
        ),
        (
            "pro_rata_portfolio_flat_r16_l64",
            16_usize,
            64_usize,
            CloseoutOutcome::TargetMet,
            16_usize,
            16_usize,
        ),
        (
            "pro_rata_portfolio_flat_r128_l64",
            128_usize,
            64_usize,
            CloseoutOutcome::TargetMet,
            128_usize,
            4_usize,
        ),
        (
            "pro_rata_portfolio_flat_r128_l16",
            128_usize,
            16_usize,
            CloseoutOutcome::PartialCloseout,
            32_usize,
            4_usize,
        ),
        (
            "pro_rata_portfolio_flat_r128_l256",
            128_usize,
            256_usize,
            CloseoutOutcome::TargetMet,
            128_usize,
            4_usize,
        ),
    ] {
        let levels: Vec<LiquidityLevel> = (0..level_count as u128)
            .map(|i| LiquidityLevel {
                price_ticks: 10_000 - i,
                qty_lots: 10,
            })
            .collect();
        let pr_book = SliceBook { levels: &levels };
        let pr_positions = vec![
            PositionSnapshot {
                instrument_id: 1,
                quantity_lots: 5,
                mark_price_ticks: 10_000,
                index_price_ticks: 10_000,
                tick_size: 1,
                contract_num: 1,
                contract_den: 1,
                lot_size: 1,
                initial_margin: 10_000,
                maintenance_margin: 5_000,
                estimated_cash_release_per_lot: 0,
                delta_notional: 50_000,
                estimated_slippage_bps: 0,
            };
            row_count
        ];
        let pr_snap = AccountSnapshot::new(
            0,
            100,
            100,
            (row_count as i128) * 10_000,
            (row_count as i128) * 5_000,
        );
        let pr_cfg = CloseoutConfig {
            policy: CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Flat,
                non_monotone_grid_steps: 16,
            },
            reference_mode: ReferencePriceMode::Mark,
            max_slippage_num: 5,
            max_slippage_den: 100,
            max_levels: 512,
            taker_fee_num: 0,
            taker_fee_den: 1,
            max_search_evals: 64,
            allow_non_monotone_fallback: true,
            tif: CloseTimeInForce::Ioc,
        };
        let mut pr_scratch = LiquidationScratch::with_capacity(row_count, row_count * 2, 8);
        let pr_plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &pr_snap,
            None,
            &pr_positions,
            &[],
            &pr_cfg,
            &pr_model,
            &pr_book,
            &mut pr_scratch,
        )
        .unwrap();
        assert_eq!(pr_plan.outcome, expected_outcome, "{label}");
        assert_eq!(pr_plan.intents_count, expected_intents, "{label}");
        assert_eq!(pr_scratch.pro_rata_levels_len(), level_count, "{label}");
        pr_scratch_stats.push((
            label,
            row_count,
            level_count,
            pr_scratch.pro_rata_levels_len(),
            pr_scratch.pro_rata_levels_capacity(),
            pr_scratch.pro_rata_levels_len() * core::mem::size_of::<LiquidityLevel>(),
        ));
        rows.push(measure(label, 1, batch, 1_000, || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    1,
                    7,
                    1,
                    0,
                    black_box(&pr_snap),
                    None,
                    black_box(&pr_positions),
                    &[],
                    black_box(&pr_cfg),
                    &pr_model,
                    &pr_book,
                    &mut pr_scratch,
                )
                .unwrap(),
            );
        }));
    }

    let maint_levels: Vec<LiquidityLevel> = (0..64_u128)
        .map(|i| LiquidityLevel {
            price_ticks: 10_000 - i,
            qty_lots: 10,
        })
        .collect();
    let maint_book = SliceBook {
        levels: &maint_levels,
    };
    let maint_positions = vec![
        PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 10,
            mark_price_ticks: 10_000,
            index_price_ticks: 10_000,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1,
            lot_size: 1,
            initial_margin: 20_000,
            maintenance_margin: 10_000,
            estimated_cash_release_per_lot: 0,
            delta_notional: 100_000,
            estimated_slippage_bps: 0,
        };
        128
    ];
    let maint_snap = AccountSnapshot::new(100_000, 900_000, 900_000, 2_560_000, 1_280_000);
    let maint_cfg = CloseoutConfig {
        policy: CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 16,
        },
        reference_mode: ReferencePriceMode::Mark,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 512,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 64,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    };
    let mut maint_scratch = LiquidationScratch::with_capacity(128, 256, 8);
    let maint_plan = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &maint_snap,
        None,
        &maint_positions,
        &[],
        &maint_cfg,
        &pr_model,
        &maint_book,
        &mut maint_scratch,
    )
    .unwrap();
    assert_eq!(maint_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(maint_scratch.pro_rata_levels_len(), 64);
    pr_scratch_stats.push((
        "pro_rata_portfolio_maint_r128_l64",
        128,
        64,
        maint_scratch.pro_rata_levels_len(),
        maint_scratch.pro_rata_levels_capacity(),
        maint_scratch.pro_rata_levels_len() * core::mem::size_of::<LiquidityLevel>(),
    ));
    rows.push(measure(
        "pro_rata_portfolio_maint_r128_l64",
        1,
        4,
        1_000,
        || {
            let _ = black_box(
                plan_closeout_with_scratch(
                    2,
                    7,
                    1,
                    0,
                    black_box(&maint_snap),
                    None,
                    black_box(&maint_positions),
                    &[],
                    black_box(&maint_cfg),
                    &pr_model,
                    &maint_book,
                    &mut maint_scratch,
                )
                .unwrap(),
            );
        },
    ));

    // Prefix lookup scaling: all_equal vs alternating vs distinct slippage limits (#93).
    for (level_count, labels) in [
        (
            64_usize,
            [
                "pro_rata_portfolio_flat_r128_l64_all_equal",
                "pro_rata_portfolio_flat_r128_l64_alternating",
                "pro_rata_portfolio_flat_r128_l64_distinct",
            ],
        ),
        (
            256_usize,
            [
                "pro_rata_portfolio_flat_r128_l256_all_equal",
                "pro_rata_portfolio_flat_r128_l256_alternating",
                "pro_rata_portfolio_flat_r128_l256_distinct",
            ],
        ),
    ] {
        let levels: Vec<LiquidityLevel> = (0..level_count as u128)
            .map(|i| LiquidityLevel {
                price_ticks: 10_000 - i,
                qty_lots: 10,
            })
            .collect();
        let pr_book = SliceBook { levels: &levels };
        let prefix_cfg = CloseoutConfig {
            policy: CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Flat,
                non_monotone_grid_steps: 16,
            },
            reference_mode: ReferencePriceMode::Index,
            max_slippage_num: 0,
            max_slippage_den: 100,
            max_levels: 512,
            taker_fee_num: 0,
            taker_fee_den: 1,
            max_search_evals: 64,
            allow_non_monotone_fallback: true,
            tif: CloseTimeInForce::Ioc,
        };
        let prefix_snap = AccountSnapshot::new(0, 100, 100, 128 * 2_000, 128 * 1_000);
        for (mode, label) in labels.iter().enumerate() {
            let positions: Vec<PositionSnapshot> = (0..128_usize)
                .map(|i| {
                    let px = match mode {
                        0 => 9_950,
                        1 => 9_940 + ((i % 4) as u128) * 10,
                        _ => 9_850 + (i as u128),
                    };
                    PositionSnapshot {
                        instrument_id: 1,
                        quantity_lots: 1,
                        mark_price_ticks: px,
                        index_price_ticks: px,
                        tick_size: 1,
                        contract_num: 1,
                        contract_den: 1,
                        lot_size: 1,
                        initial_margin: 2_000,
                        maintenance_margin: 1_000,
                        estimated_cash_release_per_lot: 0,
                        delta_notional: 10_000,
                        estimated_slippage_bps: 0,
                    }
                })
                .collect();
            let mut prefix_scratch = LiquidationScratch::with_capacity(128, 256, 8);
            let plan = plan_closeout_with_scratch(
                3,
                7,
                1,
                0,
                &prefix_snap,
                None,
                &positions,
                &[],
                &prefix_cfg,
                &pr_model,
                &pr_book,
                &mut prefix_scratch,
            )
            .unwrap();
            assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "{label}");
            assert_eq!(plan.intents_count, 128, "{label}");
            assert_eq!(prefix_scratch.pro_rata_levels_len(), level_count, "{label}");
            pr_scratch_stats.push((
                label,
                128,
                level_count,
                prefix_scratch.pro_rata_levels_len(),
                prefix_scratch.pro_rata_levels_capacity(),
                prefix_scratch.pro_rata_levels_len() * core::mem::size_of::<LiquidityLevel>(),
            ));
            rows.push(measure(label, 1, 4, 1_000, || {
                let _ = black_box(
                    plan_closeout_with_scratch(
                        3,
                        7,
                        1,
                        0,
                        black_box(&prefix_snap),
                        None,
                        black_box(&positions),
                        &[],
                        black_box(&prefix_cfg),
                        &pr_model,
                        &pr_book,
                        &mut prefix_scratch,
                    )
                    .unwrap(),
                );
            }));
        }
    }

    // #139: Flat target skips unused initial/additive O(N^2) margin valuation on 64 positions.
    {
        const N: usize = 64;
        let q_model = QuadraticPortfolioMarginModel {
            inner: PerPositionLinearModel::new(
                [],
                LinearInstrumentRates {
                    im_rate_num: 10,
                    mm_rate_num: 5,
                    rate_den: 100,
                },
            )
            .unwrap(),
            margin_for_calls: std::cell::Cell::new(0),
        };
        let q_levels = [LiquidityLevel {
            price_ticks: 100,
            qty_lots: 10,
        }];
        let q_book = SliceBook { levels: &q_levels };
        let q_positions: Vec<PositionSnapshot> = (1..=N as u64)
            .map(|id| PositionSnapshot {
                instrument_id: id,
                quantity_lots: 10,
                mark_price_ticks: 100,
                index_price_ticks: 100,
                tick_size: 1,
                contract_num: 1,
                contract_den: 1,
                lot_size: 1,
                initial_margin: 100,
                maintenance_margin: 50,
                estimated_cash_release_per_lot: 0,
                delta_notional: 1_000,
                estimated_slippage_bps: 10,
            })
            .collect();
        let total_mm = (N as i128) * 50;
        let total_im = (N as i128) * 100;
        let q_snap = AccountSnapshot::new(100_000, total_mm / 2, total_mm / 2, total_im, total_mm);
        let q_base_cfg = CloseoutConfig {
            policy: CloseoutPolicy::FullFlatten,
            reference_mode: ReferencePriceMode::Mark,
            max_slippage_num: 5,
            max_slippage_den: 100,
            max_levels: 64,
            taker_fee_num: 0,
            taker_fee_den: 1,
            max_search_evals: 64,
            allow_non_monotone_fallback: true,
            tif: CloseTimeInForce::Ioc,
        };
        let mut q_scratch = LiquidationScratch::with_capacity(N, N * 2, 4);

        for (label, policy, expect_zero_margin_calls) in [
            (
                "flat_full_flatten_64pos_nontrivial_margin",
                CloseoutPolicy::FullFlatten,
                true,
            ),
            (
                "flat_stepped_sweep_64pos_nontrivial_margin",
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Flat,
                },
                true,
            ),
            (
                "flat_pro_rata_64pos_nontrivial_margin",
                CloseoutPolicy::ProRataPortfolio {
                    target: CloseoutTarget::Flat,
                    non_monotone_grid_steps: 4,
                },
                true,
            ),
            (
                "maint_stepped_sweep_64pos_nontrivial_margin",
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                false,
            ),
            (
                "maint_pro_rata_64pos_nontrivial_margin",
                CloseoutPolicy::ProRataPortfolio {
                    target: CloseoutTarget::Maintenance,
                    non_monotone_grid_steps: 4,
                },
                false,
            ),
        ] {
            let q_cfg = CloseoutConfig {
                policy,
                ..q_base_cfg
            };
            q_model.margin_for_calls.set(0);
            let plan = plan_closeout_with_scratch(
                1,
                7,
                1,
                0,
                &q_snap,
                None,
                &q_positions,
                &[],
                &q_cfg,
                &q_model,
                &q_book,
                &mut q_scratch,
            )
            .unwrap();
            assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "{label}");
            if expect_zero_margin_calls {
                assert_eq!(q_model.margin_for_calls.get(), 0, "{label}");
            } else {
                assert!(q_model.margin_for_calls.get() >= 1, "{label}");
            }
            rows.push(measure(label, 1, 8, 1_000, || {
                let _ = black_box(
                    plan_closeout_with_scratch(
                        1,
                        7,
                        1,
                        0,
                        black_box(&q_snap),
                        None,
                        black_box(&q_positions),
                        &[],
                        black_box(&q_cfg),
                        &q_model,
                        &q_book,
                        &mut q_scratch,
                    )
                    .unwrap(),
                );
            }));
        }
    }

    println!(
        "| Benchmark | Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Batch p99.9 (ns) | Mean (ns) | Throughput |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|");
    for s in rows {
        println!(
            "| {} | {} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} M ops/s |",
            s.name,
            s.batch,
            s.p50_ns,
            s.p95_ns,
            s.p99_ns,
            s.p999_ns,
            s.mean_ns,
            s.ops_per_sec / 1_000_000.0
        );
    }

    println!();
    println!(
        "| ProRata Benchmark | R | L | pro_rata_levels_len | pro_rata_levels_capacity | Snapshot Bytes |"
    );
    println!("|---|---:|---:|---:|---:|---:|");
    for (name, r, l, len, cap, bytes) in pr_scratch_stats {
        println!("| {name} | {r} | {l} | {len} | {cap} | {bytes} |");
    }
    println!();
    println!(
        "2m_fractional evals_used = {r5p3_evals_used}, c4_b32_lots = {c4_b32_lots}, C8 evals_used = {c8_evals_used}, C11 evals_used = {c11_evals_used}, N8-1 evals_used = {n8_evals_used}, R9-1 evals_used = {r9_evals_used}, hoisted_adverse evals_used = {adv_evals_used}, R10-1 P1 gap1 evals_used = {p1_evals_used}, R11-1 P1 short evals_used = {p1_short_evals_used}, R11-1 Q1 short evals_used = {q1_short_evals_used}, R12-2 P8 short j10000 evals_used = {p8_short_evals_used}, R12-3 S5 2/33 evals_used = {s5_2_33_evals_used}, R13-1 A-8431 evals_used = {a8431_evals_used}, R13-2 P8 77/1e4 gap2 evals_used = {p8_77_evals_used}, R13-3 LAS 6/7 evals_used = {las_evals_used}, R14-1 Q7-2599 evals_used = {q7_2599_evals_used}, R14-1 Q9 it=183 evals_used = {q9_183_evals_used}"
    );
}
