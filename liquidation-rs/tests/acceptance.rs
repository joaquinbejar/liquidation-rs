//! Mandatory acceptance & regression test suite for `liquidation-rs v0.2.0`.

use liquidation_rs::{
    AccountHealth, AccountSnapshot, AdlInstrumentInput, AdlPolicy, Adr0014Ranking,
    AuctionCancelReason, BookLiquidityView, CloseOutcome, CloseoutConfig, CloseoutOrdering,
    CloseoutOutcome, CloseoutPolicy, CloseoutTarget, CollateralPriority, CounterpartyCandidate,
    DefaultWaterfallPolicy, DeficitResolution, DutchAuctionConfig, InstrumentMarginProfile,
    InsuranceFund, InsuranceFundConfig, InsuranceInflowSource, InversePositionParams,
    LeftoverQuantaPolicy, LinearInstrumentRates, LinearPositionParams, LiquidationError,
    LiquidationIntent, LiquidationPhase, LiquidationPriceResult, LiquidationScratch,
    LiquidationStateTracker, LiquidityLevel, MarginCallConfig, MarginMode, MarginModel,
    MonotonicityGuarantee, OptionLiqParams, PenaltySplitConfig, PerPositionLinearModel,
    PositionSnapshot, PredicateContext, ProfitableAccount, ReferencePriceMode, ResidualDecision,
    SocializedResidualPolicy, SurvivorDfMember, TimestampNs, ValidatedAdlCandidate, XynthexOutcome,
    assess_health, cancel_auction_intent, compute_insurance_draw, decide_residual,
    dutch_auction_clearing_price, dutch_auction_discount_bps, evaluate_ccp_waterfall,
    inverse_bankruptcy_price, inverse_liquidation_price, linear_bankruptcy_price,
    linear_liquidation_price, linear_liquidation_price_cross,
    linear_liquidation_price_cross_ceteris_paribus, option_liquidation_price,
    plan_adl_with_scratch, plan_batch_with_scratch, plan_closeout_with_scratch,
    plan_socialized_loss, settle_auction_bid, split_liquidation_penalty,
};

struct TestBook {
    sell_levels: Vec<(u64, Vec<LiquidityLevel>)>,
    buy_levels: Vec<(u64, Vec<LiquidityLevel>)>,
}

impl TestBook {
    fn new() -> Self {
        Self {
            sell_levels: Vec::new(),
            buy_levels: Vec::new(),
        }
    }
}

impl BookLiquidityView for TestBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        let map = if is_sell_close {
            &self.sell_levels
        } else {
            &self.buy_levels
        };
        map.iter()
            .find(|(id, _)| *id == instrument_id)
            .map_or(&[], |(_, lvls)| lvls.as_slice())
    }
}

struct ConfigurableModel {
    inner: PerPositionLinearModel,
    force_guarantee: Option<MonotonicityGuarantee>,
    fail_on_eval: bool,
}

impl MarginModel for ConfigurableModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        if self.fail_on_eval {
            return Err(LiquidationError::MarginModel(
                "simulated model valuation error".to_string(),
            ));
        }
        self.inner.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.inner.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        if let Some(g) = self.force_guarantee {
            return g;
        }
        self.inner.monotone_domain(ctx)
    }
}

fn sample_pos(instrument_id: u64, qty: i64, mark: u128, mm: i128) -> PositionSnapshot {
    PositionSnapshot {
        instrument_id,
        quantity_lots: qty,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: mm * 2,
        maintenance_margin: mm,
        estimated_cash_release_per_lot: 0,
        delta_notional: i128::from(qty) * (mark as i128),
        estimated_slippage_bps: 10,
    }
}

#[test]
fn v01_smoke_compatibility() {
    let snap = AccountSnapshot::new(100, 100, 50, 100, 50);
    assert_eq!(assess_health(&snap, None), AccountHealth::Healthy);
    assert_eq!(
        compute_insurance_draw(500, 200),
        liquidation_rs::InsuranceDraw {
            drawn: 200,
            remaining_shortfall: 300,
        }
    );
    let _ = (MarginMode::Cross, DeficitResolution::AutoDeleveraging);
}

#[test]
fn unknown_marks_never_healthy_and_bankrupt_hysteresis() {
    let stale_healthy_numbers = AccountSnapshot {
        cash: 1_000,
        equity: 1_000,
        collateral: 1_000,
        initial_margin: 100,
        maintenance_margin: 50,
        marks_known: false,
    };
    assert_eq!(
        assess_health(&stale_healthy_numbers, None),
        AccountHealth::ReduceOnly
    );
    // Previously Bankrupt stays Bankrupt while marks are unknown even if collateral >= mm.
    assert_eq!(
        assess_health(&stale_healthy_numbers, Some(AccountHealth::Bankrupt)),
        AccountHealth::Bankrupt
    );
    let recovered = AccountSnapshot::new(1_000, 1_000, 1_000, 100, 50);
    assert_eq!(
        assess_health(&recovered, Some(AccountHealth::Bankrupt)),
        AccountHealth::Healthy
    );
}

#[test]
fn stateful_tracker_grace_monotonicity_and_xynthex_mapping() {
    let mut tracker = LiquidationStateTracker::new(MarginCallConfig {
        grace_duration_ns: Some(1_000),
        cure_target: CloseoutTarget::Maintenance,
        hard_mm_bps: Some(5_000),
    });

    // Soft breach enters MarginCall.
    let soft = AccountSnapshot::new(500, 500, 90, 200, 100);
    let p1 = tracker.on_snapshot(&soft, TimestampNs(10_000)).unwrap();
    assert_eq!(
        p1,
        LiquidationPhase::MarginCall {
            since: TimestampNs(10_000),
            deadline: TimestampNs(11_000),
        }
    );

    // Non-monotonic timestamp rejected explicitly.
    let back = tracker.on_snapshot(&soft, TimestampNs(9_999));
    assert!(matches!(
        back,
        Err(LiquidationError::NonMonotonicTimestamp { .. })
    ));

    // Reaching deadline escalates to Active.
    let p2 = tracker.on_snapshot(&soft, TimestampNs(11_000)).unwrap();
    assert_eq!(p2, LiquidationPhase::Active);

    // BudgetExhausted maps to Xynthex PlanUnavailable cleanly.
    assert_eq!(
        tracker.on_closeout_result(CloseoutOutcome::BudgetExhausted, true, true),
        XynthexOutcome::PlanUnavailable
    );
    assert_eq!(
        tracker.on_deficit_resolved(CloseOutcome::FlatByAdl),
        XynthexOutcome::ClosedByAdl
    );
}

#[test]
fn async_partial_ioc_stale_plan_rejection_and_replan() {
    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
    .unwrap();
    let mut book = TestBook::new();
    book.sell_levels.push((
        1,
        vec![LiquidityLevel {
            price_ticks: 100,
            qty_lots: 20,
        }],
    ));

    let pos = sample_pos(1, 20, 100, 100);
    // Collateral = 70 < MM(100). Closing 7 lots at 100 reduces MM to 65: 70 >= 65.
    let snap = AccountSnapshot::new(100, 70, 70, 200, 100);
    let cfg = CloseoutConfig {
        policy: CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 4,
        taker_fee_num: 0,
        taker_fee_den: 1_000,
        max_search_evals: 32,
        allow_non_monotone_fallback: false,
        tif: liquidation_rs::CloseTimeInForce::Ioc,
    };

    let mut scratch = LiquidationScratch::with_capacity(4, 16, 4);
    let plan1 = plan_closeout_with_scratch(
        1,
        10,
        42,
        2,
        &snap,
        None,
        &[pos],
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan1.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan1.header.expected_confirmed_seq, 42);
    // Host receives partial fill advancing confirmed sequence to 43 -> plan1 MUST be rejected as StalePlan.
    assert_eq!(
        plan1.header.validate_confirmed_seq(43),
        Err(LiquidationError::StalePlan {
            expected_seq: 42,
            actual_seq: 43,
        })
    );
}

#[test]
fn two_account_sequential_phase2_on_real_confirmed_book() {
    // Claude L2-1 acceptance test: plan_batch emits ONLY Phase-1 cancels in AccountId order;
    // executing Account 1 depletes real book before planning Account 2.
    let mut scratch = LiquidationScratch::with_capacity(4, 16, 8);
    let queue = plan_batch_with_scratch(&[20, 10, 20], 1, &mut scratch).unwrap();
    assert_eq!(queue, &[10, 20]);
    assert_eq!(
        scratch.intents_buf,
        vec![
            LiquidationIntent::CancelRestingOrders {
                intent_id: 1,
                account: 10,
            },
            LiquidationIntent::CancelRestingOrders {
                intent_id: 2,
                account: 20,
            },
        ]
    );

    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
    .unwrap();
    let cfg = CloseoutConfig {
        policy: CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 4,
        taker_fee_num: 0,
        taker_fee_den: 1_000,
        max_search_evals: 32,
        allow_non_monotone_fallback: false,
        tif: liquidation_rs::CloseTimeInForce::Ioc,
    };

    // Real book initially has 10 lots at 100 and 20 lots at 98.
    let mut book = TestBook::new();
    book.sell_levels.push((
        7,
        vec![
            LiquidityLevel {
                price_ticks: 100,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 98,
                qty_lots: 20,
            },
        ],
    ));

    let pos1 = sample_pos(7, 20, 100, 100);
    let snap1 = AccountSnapshot::new(100, 60, 60, 200, 100);
    let plan1 = plan_closeout_with_scratch(
        101,
        10,
        1,
        0,
        &snap1,
        None,
        &[pos1],
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan1.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(scratch.intents_buf.len(), 1);
    let filled_on_1 = match scratch.intents_buf[0] {
        LiquidationIntent::SubmitCloseOrder {
            qty_lots,
            limit_ticks,
            ..
        } => {
            assert_eq!(limit_ticks, 100);
            qty_lots
        }
        other => panic!("unexpected intent: {other:?}"),
    };
    assert_eq!(filled_on_1, 8);

    // Host executes Account 1 on the real book, depleting top level from 10 to 2 lots.
    book.sell_levels[0].1[0].qty_lots -= filled_on_1;

    // Now Account 2 plans Stage 3 on the CONFIRMED post-Account-1 book!
    let pos2 = sample_pos(7, 20, 100, 100);
    let snap2 = AccountSnapshot::new(100, 60, 60, 200, 100);
    let plan2 = plan_closeout_with_scratch(
        102,
        20,
        2,
        0,
        &snap2,
        None,
        &[pos2],
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan2.outcome, CloseoutOutcome::TargetMet);
    // Account 2 must hit both levels (2 @ 100, then remaining @ 96), proving no stale simulated depth!
    assert_eq!(scratch.intents_buf.len(), 2);
}

#[test]
fn linear_inverse_and_option_price_edge_cases() {
    // 1. Over-collateralized long linear position -> Unliquidatable (never 0!).
    let unliq = LinearPositionParams {
        quantity_lots: 10,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        entry_price_ticks: 100,
        allocated_collateral: 1_500,
        maintenance_rate_num: 50,
        fee_rate_num: 10,
        rate_den: 1_000,
        tick_size: 5,
    };
    assert_eq!(
        linear_liquidation_price(&unliq).unwrap(),
        LiquidationPriceResult::Unliquidatable
    );
    assert_eq!(
        linear_bankruptcy_price(&unliq).unwrap(),
        LiquidationPriceResult::Unliquidatable
    );

    // 2. 1 - m - f <= 0 -> InvalidParameters.
    let bad_rates = LinearPositionParams {
        maintenance_rate_num: 600,
        fee_rate_num: 400,
        ..unliq
    };
    assert!(matches!(
        linear_liquidation_price(&bad_rates).unwrap(),
        LiquidationPriceResult::InvalidParameters(_)
    ));

    // 3. Inverse contract conservative tick rounding: long UP, short DOWN; unliquidatable short.
    let inv_long = InversePositionParams {
        notional_units: 1_000,
        entry_price_ticks: 100,
        is_long: true,
        coin_collateral_num: 5,
        coin_collateral_den: 1,
        maintenance_rate_num: 50,
        fee_rate_num: 10,
        rate_den: 1_000,
        tick_size: 1,
    };
    let lp = inverse_liquidation_price(&inv_long).unwrap();
    let bp = inverse_bankruptcy_price(&inv_long).unwrap();
    match (lp, bp) {
        (LiquidationPriceResult::Found(l), LiquidationPriceResult::Found(b)) => {
            assert!(l > b && b < 100);
        }
        other => panic!("unexpected inverse long result: {other:?}"),
    }

    let inv_short_unliq = InversePositionParams {
        is_long: false,
        coin_collateral_num: 10,
        ..inv_long
    };
    assert_eq!(
        inverse_liquidation_price(&inv_short_unliq).unwrap(),
        LiquidationPriceResult::Unliquidatable
    );

    // 4. Cross helper + ceteris paribus equivalence.
    let c1 = linear_liquidation_price_cross(
        LinearPositionParams {
            allocated_collateral: 0,
            ..unliq
        },
        300,
    )
    .unwrap();
    let c2 = linear_liquidation_price_cross_ceteris_paribus(
        LinearPositionParams {
            allocated_collateral: 0,
            ..unliq
        },
        500,
        200,
    )
    .unwrap();
    assert_eq!(c1, c2);

    // 5. Option liquidation price: multi-leg -> UnsupportedNonMonotone; NoCrossingProven; BudgetExhausted.
    let linear_only = ConfigurableModel {
        inner: PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 10,
                mm_rate_num: 5,
                rate_den: 100,
            },
        )
        .unwrap(),
        force_guarantee: Some(MonotonicityGuarantee::PredicateMonotone),
        fail_on_eval: false,
    };
    let snap = AccountSnapshot::new(500, 500, 500, 100, 50);
    let p1 = sample_pos(10, -2, 20, 10);
    let p2 = sample_pos(11, -2, 20, 10);
    let opt_params = OptionLiqParams {
        instrument_id: 10,
        is_call: true,
        index_lo_ticks: 50,
        index_hi_ticks: 200,
        tick_size: 1,
        taker_fee_num: 1,
        taker_fee_den: 1_000,
        max_search_evals: 2,
    };
    assert_eq!(
        option_liquidation_price(&linear_only, &snap, &[p1, p2], &opt_params, |_| Ok(true))
            .unwrap(),
        LiquidationPriceResult::UnsupportedNonMonotone
    );
    assert_eq!(
        option_liquidation_price(&linear_only, &snap, &[p1], &opt_params, |_| Ok(false)).unwrap(),
        LiquidationPriceResult::NoCrossingProven
    );
    assert_eq!(
        option_liquidation_price(&linear_only, &snap, &[p1], &opt_params, |_| Ok(true)).unwrap(),
        LiquidationPriceResult::BudgetExhausted
    );
    // Exact crossing found when budget permits.
    let exact = option_liquidation_price(
        &linear_only,
        &snap,
        &[p1],
        &OptionLiqParams {
            max_search_evals: 32,
            ..opt_params
        },
        |idx| Ok(idx >= 123),
    )
    .unwrap();
    assert_eq!(exact, LiquidationPriceResult::Found(123));
}

#[test]
fn pro_rata_portfolio_monotonicity_vs_non_monotone_fallback() {
    let base_model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
    .unwrap();
    let mut book = TestBook::new();
    book.sell_levels.push((
        1,
        vec![LiquidityLevel {
            price_ticks: 100,
            qty_lots: 20,
        }],
    ));
    book.sell_levels.push((
        2,
        vec![LiquidityLevel {
            price_ticks: 100,
            qty_lots: 20,
        }],
    ));

    let p1 = sample_pos(1, 20, 100, 100);
    let p2 = sample_pos(2, 20, 100, 100);
    // MM total = 200; collateral = 120 -> need closing ~40% (alpha >= 4000 bps -> 8 lots/leg -> remaining MM = 120).
    let snap = AccountSnapshot::new(200, 120, 120, 400, 200);
    let mut scratch = LiquidationScratch::with_capacity(4, 16, 4);

    // Case A: NotGuaranteed with allow_non_monotone_fallback = false -> UnsupportedNonMonotone.
    let non_mono_model = ConfigurableModel {
        inner: base_model.clone(),
        force_guarantee: Some(MonotonicityGuarantee::NotGuaranteed),
        fail_on_eval: false,
    };
    let strict_cfg = CloseoutConfig {
        policy: CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 10,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 4,
        taker_fee_num: 0,
        taker_fee_den: 1_000,
        max_search_evals: 32,
        allow_non_monotone_fallback: false,
        tif: liquidation_rs::CloseTimeInForce::Ioc,
    };
    let res_strict = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &[p1, p2],
        &[],
        &strict_cfg,
        &non_mono_model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(res_strict.outcome, CloseoutOutcome::UnsupportedNonMonotone);

    // Case B: NotGuaranteed with fallback enabled -> bounded stepped search finds 4/10 (8 lots/leg).
    let fallback_cfg = CloseoutConfig {
        allow_non_monotone_fallback: true,
        ..strict_cfg
    };
    let res_fb = plan_closeout_with_scratch(
        2,
        1,
        1,
        0,
        &snap,
        None,
        &[p1, p2],
        &[],
        &fallback_cfg,
        &non_mono_model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(res_fb.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(res_fb.evals_used, 4);

    // Case C: Too tight budget on stepped search -> BudgetExhausted (distinct from UnsupportedNonMonotone!),
    // while ProRataPortfolio with non_monotone_grid_steps > max_search_evals rejects invalid config.
    let invalid_grid_cfg = CloseoutConfig {
        max_search_evals: 2,
        ..fallback_cfg
    };
    let res_invalid_grid = plan_closeout_with_scratch(
        3,
        1,
        1,
        0,
        &snap,
        None,
        &[p1, p2],
        &[],
        &invalid_grid_cfg,
        &non_mono_model,
        &book,
        &mut scratch,
    );
    assert!(matches!(
        res_invalid_grid,
        Err(LiquidationError::InvalidParameters(_))
    ));

    let neg_cash_snap = AccountSnapshot::new(-1, 120, 120, 400, 200);
    let budget_cfg = CloseoutConfig {
        policy: CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        max_search_evals: 2,
        ..fallback_cfg
    };
    let res_budget = plan_closeout_with_scratch(
        3,
        1,
        1,
        0,
        &neg_cash_snap,
        None,
        &[p1, p2],
        &[],
        &budget_cfg,
        &non_mono_model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(res_budget.outcome, CloseoutOutcome::BudgetExhausted);

    // Case D: MarginModel error propagates as Err (never masked as BudgetExhausted!).
    let err_model = ConfigurableModel {
        inner: base_model.clone(),
        force_guarantee: Some(MonotonicityGuarantee::PredicateMonotone),
        fail_on_eval: true,
    };
    let res_err = plan_closeout_with_scratch(
        4,
        1,
        1,
        0,
        &snap,
        None,
        &[p1, p2],
        &[],
        &strict_cfg,
        &err_model,
        &book,
        &mut scratch,
    );
    assert!(matches!(res_err, Err(LiquidationError::MarginModel(_))));

    // Case E: PredicateMonotone bisects alpha in <= 15 evals to exact 40% (8 lots/leg).
    let mono_model = ConfigurableModel {
        inner: base_model,
        force_guarantee: Some(MonotonicityGuarantee::PredicateMonotone),
        fail_on_eval: false,
    };
    let res_mono = plan_closeout_with_scratch(
        5,
        1,
        1,
        0,
        &snap,
        None,
        &[p1, p2],
        &[],
        &strict_cfg,
        &mono_model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(res_mono.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(res_mono.projected_remaining_positions, 2);
}

#[test]
fn collateral_waterfall_and_invalid_auction_duration() {
    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
    .unwrap();
    let mut book = TestBook::new();
    // Index 100, tick_size 5, slippage 5% -> ceil_to_tick(95, 1, 5) = 95.
    // Level 94 must be rejected by closed slippage bound!
    book.sell_levels.push((
        99,
        vec![
            LiquidityLevel {
                price_ticks: 96,
                qty_lots: 3,
            },
            LiquidityLevel {
                price_ticks: 94,
                qty_lots: 10,
            },
        ],
    ));

    let pos = sample_pos(1, 20, 100, 100);
    // Collateral 50 vs MM 100 -> 50 gap. Spot sale of 1 lot @ 96 covers > 50 net of 1% fee!
    let snap = AccountSnapshot::new(200, 50, 50, 200, 100);
    let wf = [CollateralPriority {
        asset_id: 99,
        available_lots: 5,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 100,
        mark_price_ticks: 100,
        tick_size: 5,
        credited_collateral_per_lot: 0,
        max_slippage_num: 5,
        max_slippage_den: 100,
        reference_mode: ReferencePriceMode::Index,
    }];
    let cfg = CloseoutConfig {
        policy: CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 4,
        taker_fee_num: 1,
        taker_fee_den: 100,
        max_search_evals: 32,
        allow_non_monotone_fallback: false,
        tif: liquidation_rs::CloseTimeInForce::Ioc,
    };
    let mut scratch = LiquidationScratch::with_capacity(4, 16, 4);
    let plan = plan_closeout_with_scratch(
        1,
        5,
        1,
        0,
        &snap,
        None,
        &[pos],
        &wf,
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(
        scratch.intents_buf,
        vec![LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 1,
            account: 5,
            asset: 99,
            qty_lots: 1,
            limit_ticks: 96,
        }]
    );

    // Dutch auction with duration_ns == 0 must return InvalidParameters.
    let bad_auction = CloseoutConfig {
        policy: CloseoutPolicy::StartDutchAuction {
            auction_id: 1,
            reserve_price_ticks: 100,
            duration_ns: 0,
        },
        ..cfg
    };
    assert!(matches!(
        plan_closeout_with_scratch(
            2,
            5,
            1,
            0,
            &snap,
            None,
            &[pos],
            &[],
            &bad_auction,
            &model,
            &book,
            &mut scratch,
        ),
        Err(LiquidationError::InvalidParameters(_))
    ));
}

#[test]
fn insurance_decide_residual_xynthex_adr0014_and_earmarks() {
    // 1. has_positions && X <= free_insurance -> OpenNoDraw (neither drawn nor ADL).
    assert_eq!(
        decide_residual(
            AccountHealth::Bankrupt,
            500,
            500,
            true,
            false,
            DefaultWaterfallPolicy::XynthexAdr0014,
        ),
        ResidualDecision::OpenNoDraw
    );

    // 2. has_positions && X > free_insurance with sellable XYZ -> RunAdl with postponed earmark.
    assert_eq!(
        decide_residual(
            AccountHealth::Bankrupt,
            1_200,
            400,
            true,
            true,
            DefaultWaterfallPolicy::XynthexAdr0014,
        ),
        ResidualDecision::RunAdl {
            y: 800,
            postpone_draw_if_sellable: true,
            insurance_draw_after_adl: 400,
        }
    );

    // 3. !has_positions && X > 0: waits if sellable, draws otherwise.
    assert_eq!(
        decide_residual(
            AccountHealth::Bankrupt,
            300,
            500,
            false,
            true,
            DefaultWaterfallPolicy::XynthexAdr0014,
        ),
        ResidualDecision::OpenNoDraw
    );
    assert_eq!(
        decide_residual(
            AccountHealth::Bankrupt,
            300,
            500,
            false,
            false,
            DefaultWaterfallPolicy::XynthexAdr0014,
        ),
        ResidualDecision::Draw { amount: 300 }
    );

    // 4. Concurrent earmarks & disabled penalty inflows (Xynthex v1 default).
    let mut fund = InsuranceFund::new(1_000, InsuranceFundConfig::default()).unwrap();
    let e1 = fund.set_earmark(1, 600, 10).unwrap();
    assert_eq!(
        e1,
        LiquidationIntent::SetInsuranceEarmark {
            intent_id: 10,
            account: 1,
            amount: 600,
        }
    );
    assert_eq!(fund.free_balance_for(2), 400);
    assert_eq!(
        fund.credit_inflow(1, 50, InsuranceInflowSource::LiquidationPenalty, 11)
            .unwrap(),
        None
    );
    assert_eq!(fund.balance(), 1_000);
}

#[test]
fn adl_adr0014_xm3_12_last_resort_cap_topup_and_reconciliation() {
    let mut scratch = LiquidationScratch::with_capacity(4, 16, 8);
    let instr_pos = sample_pos(1, 10, 100, 50);

    // Rejects max_shift >= 1 under Adr0014.
    assert!(matches!(
        plan_adl_with_scratch(
            1,
            99,
            1,
            0,
            &[instr_pos],
            100,
            &[],
            AdlPolicy::Adr0014 {
                max_shift_num: 1,
                max_shift_den: 1,
            },
            &Adr0014Ranking,
            &mut scratch,
        ),
        Err(LiquidationError::InvalidParameters(_))
    ));

    // Rejects i64 overflow in counterparty ranking factors upfront (Claude L2-3).
    let bad_cp = CounterpartyCandidate {
        account_id: 10,
        position_lots: -1,
        mark_value_quanta: 100,
        basis_quanta: 100,
        upnl_quanta: i128::from(i64::MAX) + 1,
        collateral_quanta: 500,
        equity_quanta: 500,
        margin_quanta: 50,
        in_liquidation: false,
        shortfall_x_quanta: 0,
    };
    assert!(matches!(
        ValidatedAdlCandidate::try_from_candidate(bad_cp),
        Err(LiquidationError::ArithmeticOverflow)
    ));

    // Three counterparties:
    // - Account 10: last_resort (in_liquidation = true) WITH shortfall_x = 0 -> ranks last, STILL receives shifted price!
    // - Account 20: last_resort AND bankrupt (shortfall_x = 50 > 0) -> ranks last, closes AT MARK!
    // - Account 30: healthy -> ranks first, receives shifted price.
    let candidates = [
        CounterpartyCandidate {
            account_id: 20,
            position_lots: -5,
            mark_value_quanta: 500,
            basis_quanta: 500,
            upnl_quanta: 100,
            collateral_quanta: 200,
            equity_quanta: -50,
            margin_quanta: 100,
            in_liquidation: true,
            shortfall_x_quanta: 50,
        },
        CounterpartyCandidate {
            account_id: 10,
            position_lots: -3,
            mark_value_quanta: 300,
            basis_quanta: 300,
            upnl_quanta: 80,
            collateral_quanta: 200,
            equity_quanta: 50,
            margin_quanta: 100,
            in_liquidation: true,
            shortfall_x_quanta: 0,
        },
        CounterpartyCandidate {
            account_id: 30,
            position_lots: -2,
            mark_value_quanta: 200,
            basis_quanta: 200,
            upnl_quanta: 40,
            collateral_quanta: 200,
            equity_quanta: 200,
            margin_quanta: 50,
            in_liquidation: false,
            shortfall_x_quanta: 0,
        },
    ];
    let inputs = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: 10,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &candidates,
    }];
    // Total N_all = 1000. Healthy(30)=200 + NonBankruptLastResort(10)=300 => N = 500.
    // Bankrupt(20)=500 closes at mark (`at_mark = true`).
    // Request Y = 400, max_shift = 50% (1/2 => cap = 250, Y_s = floor(400*500/1000) = 200 => Y' = 200).
    let plan = plan_adl_with_scratch(
        2,
        99,
        10,
        0,
        &[instr_pos],
        400,
        &inputs,
        AdlPolicy::Adr0014 {
            max_shift_num: 1,
            max_shift_den: 2,
        },
        &Adr0014Ranking,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.record.max_shift_clamped, None);
    assert_eq!(plan.record.n_all, 1_000);
    assert_eq!(plan.record.n_shifted, 500);
    assert_eq!(plan.record.y_s, 200);
    assert_eq!(plan.record.y_prime, 200);
    assert_eq!(plan.record.theoretical_unallocated, 200);
    // Healthy(30) first (2 lots), then among last_resort Account 20 has higher score (100/200 = 0.5 > 80/200 = 0.4),
    // so Account 20 closes 5 lots AT MARK, then Account 10 closes 3 lots at shifted price!
    assert_eq!(scratch.intents_buf.len(), 3);
    assert!(matches!(
        scratch.intents_buf[0],
        LiquidationIntent::ExecuteAdlClose {
            counterparty: 30,
            qty_lots: 2,
            at_mark: false,
            ..
        }
    ));
    assert!(matches!(
        scratch.intents_buf[1],
        LiquidationIntent::ExecuteAdlClose {
            counterparty: 20,
            qty_lots: 5,
            bankrupt_cash_quanta: 500,
            counterparty_cash_quanta: -500,
            at_mark: true,
            ..
        }
    ));
    assert!(matches!(
        scratch.intents_buf[2],
        LiquidationIntent::ExecuteAdlClose {
            counterparty: 10,
            qty_lots: 3,
            at_mark: false,
            ..
        }
    ));

    // Zero-sum invariant across every emitted intent + ccp_rounding_residual.
    let mut sum_cash = plan.record.ccp_rounding_residual;
    for intent in &scratch.intents_buf {
        if let LiquidationIntent::ExecuteAdlClose {
            bankrupt_cash_quanta,
            counterparty_cash_quanta,
            ..
        } = *intent
        {
            sum_cash += bankrupt_cash_quanta + counterparty_cash_quanta;
        }
    }
    assert_eq!(sum_cash, 0);

    // Capped + non-exact rounding case verifying theoretical_unallocated (Y - Y') vs expected_confirmed_residual (Codex #4).
    let two_healthy = [
        CounterpartyCandidate {
            account_id: 1,
            position_lots: -3,
            mark_value_quanta: 300,
            basis_quanta: 300,
            upnl_quanta: 50,
            collateral_quanta: 300,
            equity_quanta: 300,
            margin_quanta: 50,
            in_liquidation: false,
            shortfall_x_quanta: 0,
        },
        CounterpartyCandidate {
            account_id: 2,
            position_lots: -3,
            mark_value_quanta: 300,
            basis_quanta: 300,
            upnl_quanta: 40,
            collateral_quanta: 300,
            equity_quanta: 300,
            margin_quanta: 50,
            in_liquidation: false,
            shortfall_x_quanta: 0,
        },
        CounterpartyCandidate {
            account_id: 3,
            position_lots: -1,
            mark_value_quanta: 100,
            basis_quanta: 100,
            upnl_quanta: 10,
            collateral_quanta: 100,
            equity_quanta: 100,
            margin_quanta: 10,
            in_liquidation: false,
            shortfall_x_quanta: 0,
        },
    ];
    let inputs_cap = [AdlInstrumentInput {
        instrument_id: 2,
        bankrupt_qty_lots: 7,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &two_healthy,
    }];
    // N = 700, Y = 500, max_shift = 50% -> Y' = 350 -> 300*1050/700 = 450 exact, wait use 101*... or 700 vs Y=100, cap = 10% (70) -> N=700, 3/7 * 70 = 30. Let's use Y=100, max_shift=1/7? Wait: N=700, 3*1/7*700 -> Y' = floor(700 * 1/11) = 63 < 100.
    // On cp 1 (300): 300 * 763 / 700 = 327.0! On cp 1.. let's pick 3, 2, 2 with Y'=1 -> 3/7 -> Up gives +1 each = +3 relief while theoretical Y - Y' = 99!
    let plan_cap = plan_adl_with_scratch(
        3,
        99,
        11,
        0,
        &[sample_pos(2, 7, 100, 35)],
        100,
        &inputs_cap,
        AdlPolicy::Adr0014 {
            max_shift_num: 1,
            max_shift_den: 500,
        },
        &Adr0014Ranking,
        &mut scratch,
    )
    .unwrap();
    // cap = floor(700 / 500) = 1. Theoretical unallocated = 100 - 1 = 99.
    // Because all 3 counterparties receive RoundingMode::Up on fractional shift (3*1/700 > 0, +1 quantum each = +3 total),
    // actual confirmed relief is 3 quanta so expected_confirmed_residual = 97 != 99!
    assert_eq!(plan_cap.record.y_prime, 1);
    assert_eq!(plan_cap.record.theoretical_unallocated, 99);
    assert_eq!(plan_cap.record.expected_confirmed_residual, 97);
}

#[test]
fn generic_prorata_and_socialized_loss_one_quantum_residual_and_ccp_waterfall() {
    let mut scratch = LiquidationScratch::with_capacity(4, 16, 4);
    let cp = [
        CounterpartyCandidate {
            account_id: 2,
            position_lots: -5,
            mark_value_quanta: 500,
            basis_quanta: 500,
            upnl_quanta: 100,
            collateral_quanta: 500,
            equity_quanta: 500,
            margin_quanta: 50,
            in_liquidation: false,
            shortfall_x_quanta: 0,
        },
        CounterpartyCandidate {
            account_id: 1,
            position_lots: -5,
            mark_value_quanta: 500,
            basis_quanta: 500,
            upnl_quanta: 100,
            collateral_quanta: 500,
            equity_quanta: 500,
            margin_quanta: 50,
            in_liquidation: false,
            shortfall_x_quanta: 0,
        },
    ];
    let inputs = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: 10,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &cp,
    }];

    // Codex #4 acceptance case: Y = Y' = 1 quantum with two equal-weight counterparties!
    let p_un = plan_adl_with_scratch(
        1,
        99,
        1,
        0,
        &[sample_pos(1, 10, 100, 50)],
        1,
        &inputs,
        AdlPolicy::GenericProRata {
            max_shift_num: 1,
            max_shift_den: 2,
            leftover_policy: LeftoverQuantaPolicy::RemainUncovered,
        },
        &Adr0014Ranking,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(p_un.record.actual_assigned, 0);
    assert_eq!(p_un.record.remaining_uncovered, 1);

    // LargestRemainderByAccountId assigns the 1 quantum cleanly to lower AccountId (1).
    let p_lr = plan_adl_with_scratch(
        2,
        99,
        1,
        0,
        &[sample_pos(1, 10, 100, 50)],
        1,
        &inputs,
        AdlPolicy::GenericProRata {
            max_shift_num: 1,
            max_shift_den: 2,
            leftover_policy: LeftoverQuantaPolicy::LargestRemainderByAccountId,
        },
        &Adr0014Ranking,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(p_lr.record.actual_assigned, 1);
    assert_eq!(p_lr.record.remaining_uncovered, 0);

    // Socialized loss on Y = 1 across 2 equal winners: floor yields 0 + 0, residual = 1 explicitly tracked.
    let winners = [
        ProfitableAccount {
            account_id: 1,
            profit_quanta: 500,
        },
        ProfitableAccount {
            account_id: 2,
            profit_quanta: 500,
        },
    ];
    let mut next_id = 1_u64;
    let mut sort_buf = Vec::new();
    let sl = plan_socialized_loss(
        1,
        &winners,
        SocializedResidualPolicy::CcpAbsorbs,
        &mut next_id,
        &mut sort_buf,
        &mut scratch.intents_buf,
    )
    .unwrap();
    assert_eq!(sl.actual_collected, 0);
    assert_eq!(sl.rounding_residual, 1);
    assert_eq!(sl.ccp_absorbed, 1);
    assert_eq!(sl.remaining_uncovered, 0);

    // 4-stage TradFi CCP waterfall.
    let survivors = [
        SurvivorDfMember {
            account_id: 2,
            contribution_quanta: 300,
        },
        SurvivorDfMember {
            account_id: 1,
            contribution_quanta: 100,
        },
    ];
    let mut surv_scratch = Vec::new();
    let mut debits = Vec::new();
    let wf = evaluate_ccp_waterfall(
        1_000,
        200,
        150,
        250,
        &survivors,
        &mut surv_scratch,
        &mut debits,
    )
    .unwrap();
    assert_eq!(wf.defaulter_im_drawn, 200);
    assert_eq!(wf.defaulter_df_drawn, 150);
    assert_eq!(wf.ccp_sitg_drawn, 250);
    assert_eq!(wf.survivors_df_drawn, 400);
    assert_eq!(wf.remaining_uncovered, 0);
    assert_eq!(debits, vec![(1, 100), (2, 300)]);
}

#[test]
fn auction_dutch_curve_and_penalty_split() {
    let sell_cfg = DutchAuctionConfig {
        auction_id: 77,
        account: 901,
        start_ts: TimestampNs(1_000_000_000),
        duration_ns: 60_000_000_000,
        start_discount_bps: 50,
        max_discount_bps: 650,
        tick_size: 5,
        is_sell: true,
    };

    assert_eq!(
        dutch_auction_discount_bps(&sell_cfg, TimestampNs(1_000_000_000)).unwrap(),
        50
    );
    assert_eq!(
        dutch_auction_discount_bps(&sell_cfg, TimestampNs(31_000_000_000)).unwrap(),
        350
    );
    assert_eq!(
        dutch_auction_discount_bps(&sell_cfg, TimestampNs(61_000_000_000)).unwrap(),
        650
    );
    // Clamped past auction end.
    assert_eq!(
        dutch_auction_discount_bps(&sell_cfg, TimestampNs(120_000_000_000)).unwrap(),
        650
    );

    // Sell prices decay monotonically and align to tick_size = 5.
    let p_start =
        dutch_auction_clearing_price(&sell_cfg, 10_000, TimestampNs(1_000_000_000)).unwrap();
    let p_mid =
        dutch_auction_clearing_price(&sell_cfg, 10_000, TimestampNs(31_000_000_000)).unwrap();
    let p_end =
        dutch_auction_clearing_price(&sell_cfg, 10_000, TimestampNs(61_000_000_000)).unwrap();
    assert_eq!(p_start, 9_950);
    assert_eq!(p_mid, 9_650);
    assert_eq!(p_end, 9_350);
    assert!(p_start > p_mid && p_mid > p_end);
    assert_eq!(p_mid % 5, 0);

    // Short buyback climbs monotonically via ceil_to_tick.
    let buy_cfg = DutchAuctionConfig {
        is_sell: false,
        ..sell_cfg
    };
    let b_start =
        dutch_auction_clearing_price(&buy_cfg, 10_001, TimestampNs(1_000_000_000)).unwrap();
    let b_mid =
        dutch_auction_clearing_price(&buy_cfg, 10_001, TimestampNs(31_000_000_000)).unwrap();
    let b_end =
        dutch_auction_clearing_price(&buy_cfg, 10_001, TimestampNs(61_000_000_000)).unwrap();
    assert!(b_start <= b_mid && b_mid <= b_end);
    assert_eq!(b_start % 5, 0);
    assert_eq!(b_end % 5, 0);

    let settle =
        settle_auction_bid(&sell_cfg, 10, 555, 10_000, TimestampNs(31_000_000_000)).unwrap();
    assert_eq!(
        settle,
        LiquidationIntent::SettleAuction {
            intent_id: 10,
            account: 901,
            auction_id: 77,
            bidder_account: 555,
            clearing_price_ticks: 9_650,
        }
    );

    let cancel =
        cancel_auction_intent(&sell_cfg, 11, AuctionCancelReason::AccountRecovered).unwrap();
    assert_eq!(
        cancel,
        LiquidationIntent::CancelAuction {
            intent_id: 11,
            account: 901,
            auction_id: 77,
            reason: AuctionCancelReason::AccountRecovered,
        }
    );

    // Penalty split conservation and remainder routing.
    let split_ins_cfg = PenaltySplitConfig {
        liquidator_bps: 3_333,
        insurance_bps: 3_333,
        venue_bps: 3_334,
        insurance_inflows_enabled: true,
    };
    for total in [0_u128, 1, 7, 1_003, 999_999_999_997] {
        let s = split_liquidation_penalty(total, &split_ins_cfg).unwrap();
        assert_eq!(
            s.liquidator_quanta + s.insurance_quanta + s.venue_quanta,
            total
        );
    }

    let split_no_ins_cfg = PenaltySplitConfig {
        insurance_inflows_enabled: false,
        ..split_ins_cfg
    };
    let s_no_ins = split_liquidation_penalty(1_003, &split_no_ins_cfg).unwrap();
    assert_eq!(s_no_ins.insurance_quanta, 0);
    assert_eq!(s_no_ins.liquidator_quanta + s_no_ins.venue_quanta, 1_003);
}
