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

use liquidation_rs::{
    AccountHealth, AccountSnapshot, AdlInstrumentInput, AdlPolicy, Adr0014Ranking,
    BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOrdering, CloseoutOutcome,
    CloseoutPolicy, CloseoutTarget, CollateralPriority, CounterpartyCandidate,
    InstrumentMarginProfile, InversePositionParams, LinearInstrumentRates, LinearPositionParams,
    LiquidationError, LiquidationIntent, LiquidationPriceResult, LiquidationScratch,
    LiquidityLevel, MarginModel, MonotonicityGuarantee, MonotonicityQuery, OptionLiqParams,
    PerPositionLinearModel, PositionSnapshot, PredicateContext, ReferencePriceMode, assess_health,
    compute_insurance_draw, inverse_liquidation_price, linear_liquidation_price,
    option_liquidation_price, plan_adl_with_scratch, plan_batch_with_scratch,
    plan_closeout_with_scratch, plan_collateral_waterfall,
};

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

    assert_eq!(plan_batch_with_scratch(&due_64, 1, &mut scratch).len(), 64);
    let s8 = measure("plan_batch_64_accounts", 1, 256, 2_000, || {
        let _ = black_box(plan_batch_with_scratch(black_box(&due_64), 1, &mut scratch).len());
    });
    assert_eq!(
        plan_batch_with_scratch(&due_4096, 1, &mut scratch).len(),
        4_096
    );
    let s_batch_4096 = measure("plan_batch_4096_accounts", 1, 8, 1_000, || {
        let _ = black_box(plan_batch_with_scratch(black_box(&due_4096), 1, &mut scratch).len());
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
}
