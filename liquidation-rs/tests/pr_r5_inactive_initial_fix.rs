//! Regression tests for round-5 phase-aware Initial closeout fix (`#61`).

use std::cell::Cell;

use liquidation_rs::{
    AccountHealth, AccountSnapshot, BookLiquidityView, CloseOutcome, CloseTimeInForce,
    CloseoutConfig, CloseoutOrdering, CloseoutOutcome, CloseoutPolicy, CloseoutTarget,
    InstrumentMarginProfile, LinearInstrumentRates, LiquidationError, LiquidationIntent,
    LiquidationPhase, LiquidationScratch, LiquidationStateTracker, LiquidityLevel,
    MarginCallConfig, MarginModel, MonotonicityGuarantee, PerPositionLinearModel, PositionSnapshot,
    PredicateContext, ReferencePriceMode, TimestampNs, assess_health,
    plan_closeout_for_phase_with_scratch, plan_closeout_with_scratch,
};

struct TestBook {
    sell: Vec<(u64, Vec<LiquidityLevel>)>,
    buy: Vec<(u64, Vec<LiquidityLevel>)>,
}

impl TestBook {
    fn sell_only(sell: Vec<(u64, Vec<LiquidityLevel>)>) -> Self {
        Self { sell, buy: vec![] }
    }
}

impl BookLiquidityView for TestBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        let map = if is_sell_close { &self.sell } else { &self.buy };
        map.iter()
            .find(|(id, _)| *id == instrument_id)
            .map_or(&[], |(_, lvls)| lvls.as_slice())
    }
}

struct CountingModel {
    inner: PerPositionLinearModel,
    margin_for_calls: Cell<usize>,
    override_im: Option<i128>,
}

impl CountingModel {
    fn new(mm_pct: i128, im_pct: i128, den: i128) -> Self {
        Self {
            inner: PerPositionLinearModel::new(
                [],
                LinearInstrumentRates {
                    im_rate_num: im_pct,
                    mm_rate_num: mm_pct,
                    rate_den: den,
                },
            )
            .unwrap(),
            margin_for_calls: Cell::new(0),
            override_im: None,
        }
    }

    fn with_override_im(mm_pct: i128, im_pct: i128, den: i128, override_im: i128) -> Self {
        Self {
            inner: PerPositionLinearModel::new(
                [],
                LinearInstrumentRates {
                    im_rate_num: im_pct,
                    mm_rate_num: mm_pct,
                    rate_den: den,
                },
            )
            .unwrap(),
            margin_for_calls: Cell::new(0),
            override_im: Some(override_im),
        }
    }
}

impl MarginModel for CountingModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.margin_for_calls.set(self.margin_for_calls.get() + 1);
        let (im, mm) = self.inner.margin_for(positions)?;
        Ok((self.override_im.unwrap_or(im), mm))
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.inner.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.inner.monotone_domain(ctx)
    }
}

fn long_pos(id: u64, qty: i64, mark: u128) -> PositionSnapshot {
    let notional = i128::from(qty).abs() * (mark as i128);
    PositionSnapshot {
        instrument_id: id,
        quantity_lots: qty,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: notional / 10,
        maintenance_margin: notional / 20,
        estimated_cash_release_per_lot: 0,
        delta_notional: i128::from(qty) * (mark as i128),
        estimated_slippage_bps: 0,
    }
}

fn lvl(price_ticks: u128, qty_lots: u64) -> LiquidityLevel {
    LiquidityLevel {
        price_ticks,
        qty_lots,
    }
}

fn sweep_initial_cfg() -> CloseoutConfig {
    CloseoutConfig {
        policy: CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Initial,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 16,
        taker_fee_num: 0,
        taker_fee_den: 1_000,
        max_search_evals: 64,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    }
}

fn close_orders(scratch: &LiquidationScratch) -> Vec<(u64, bool, u64, u128)> {
    scratch
        .intents_buf
        .iter()
        .filter_map(|intent| match *intent {
            LiquidationIntent::SubmitCloseOrder {
                instrument_id,
                is_sell,
                qty_lots,
                limit_ticks,
                ..
            } => Some((instrument_id, is_sell, qty_lots, limit_ticks)),
            _ => None,
        })
        .collect()
}

#[test]
fn issue_61_inactive_healthy_below_initial_margin_returns_recovered_without_orders() {
    let model = CountingModel::new(5, 10, 100);
    let positions = [long_pos(1, 1_000, 100)];
    let between_mm_im = AccountSnapshot::new(1_000, 6_000, 6_000, 10_000, 5_000);
    assert_eq!(assess_health(&between_mm_im, None), AccountHealth::Healthy);

    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 1_000)])]);
    let cfg = sweep_initial_cfg();
    let mut scratch = LiquidationScratch::default();

    let plan = plan_closeout_for_phase_with_scratch(
        1,
        7,
        1,
        0,
        &between_mm_im,
        None,
        LiquidationPhase::Inactive,
        &positions,
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();

    assert_eq!(plan.outcome, CloseoutOutcome::Recovered);
    assert_eq!(plan.intents_count, 0);
    assert!(scratch.intents_buf.is_empty());
    assert_eq!(plan.evals_used, 0);
    assert_eq!(plan.projected_cash, 1_000);
    assert_eq!(plan.projected_collateral, 6_000);
    assert_eq!(plan.projected_deficit, 0);
    assert_eq!(plan.projected_remaining_positions, 1);
    assert_eq!(model.margin_for_calls.get(), 0);

    // ProRataPortfolio with Initial target also honors Inactive and returns Recovered immediately.
    let pro_rata_cfg = CloseoutConfig {
        policy: CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Initial,
            non_monotone_grid_steps: 4,
        },
        ..cfg
    };
    let pro_rata_plan = plan_closeout_for_phase_with_scratch(
        2,
        7,
        1,
        0,
        &between_mm_im,
        None,
        LiquidationPhase::Inactive,
        &positions,
        &[],
        &pro_rata_cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();

    assert_eq!(pro_rata_plan.outcome, CloseoutOutcome::Recovered);
    assert_eq!(pro_rata_plan.intents_count, 0);
    assert!(scratch.intents_buf.is_empty());
    assert_eq!(model.margin_for_calls.get(), 0);
}

#[test]
fn issue_61_non_active_phases_below_initial_margin_return_recovered_without_orders() {
    let model = CountingModel::new(5, 10, 100);
    let positions = [long_pos(1, 1_000, 100)];
    let between_mm_im = AccountSnapshot::new(1_000, 6_000, 6_000, 10_000, 5_000);
    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 1_000)])]);
    let cfg = sweep_initial_cfg();
    let mut scratch = LiquidationScratch::default();

    let non_active_phases = [
        LiquidationPhase::MarginCall {
            since: TimestampNs(10),
            deadline: TimestampNs(20),
        },
        LiquidationPhase::AuctionPending {
            auction_id: 99,
            deadline: TimestampNs(20),
        },
        LiquidationPhase::DeficitResolution,
        LiquidationPhase::Closed(CloseOutcome::Recovered),
        LiquidationPhase::Closed(CloseOutcome::FlatCovered),
        LiquidationPhase::Closed(CloseOutcome::FlatByAdl),
        LiquidationPhase::Closed(CloseOutcome::Uncovered),
    ];

    for (idx, phase) in non_active_phases.into_iter().enumerate() {
        let plan = plan_closeout_for_phase_with_scratch(
            10 + idx as u64,
            7,
            1,
            0,
            &between_mm_im,
            Some(AccountHealth::Healthy),
            phase,
            &positions,
            &[],
            &cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();

        assert_eq!(
            plan.outcome,
            CloseoutOutcome::Recovered,
            "phase {phase:?} should not liquidate a Healthy account below IM"
        );
        assert_eq!(plan.intents_count, 0);
        assert!(scratch.intents_buf.is_empty());
        assert_eq!(plan.evals_used, 0);
        assert_eq!(plan.projected_remaining_positions, 1);
    }
    assert_eq!(model.margin_for_calls.get(), 0);
}

#[test]
fn issue_61_active_phase_after_breach_sizes_to_initial_margin() {
    let model = CountingModel::new(5, 10, 100);
    let positions = [long_pos(1, 1_000, 100)];
    let under_mm = AccountSnapshot::new(1_000, 4_000, 4_000, 10_000, 5_000);
    let between_mm_im = AccountSnapshot::new(1_000, 6_000, 6_000, 10_000, 5_000);
    let at_im = AccountSnapshot::new(1_000, 10_000, 10_000, 10_000, 5_000);
    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 1_000)])]);
    let cfg = sweep_initial_cfg();
    let mut scratch = LiquidationScratch::default();

    let mut tracker = LiquidationStateTracker::new(MarginCallConfig {
        grace_duration_ns: None,
        cure_target: CloseoutTarget::Initial,
        hard_mm_bps: None,
    });

    // Before any MM breach, account stays Inactive and phase-aware planner emits 0 intents.
    assert_eq!(
        tracker.on_snapshot(&between_mm_im, TimestampNs(1)).unwrap(),
        LiquidationPhase::Inactive
    );
    let before_breach = plan_closeout_for_phase_with_scratch(
        1,
        7,
        1,
        0,
        &between_mm_im,
        tracker.last_health(),
        tracker.phase(),
        &positions,
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(before_breach.outcome, CloseoutOutcome::Recovered);
    assert_eq!(before_breach.intents_count, 0);
    assert_eq!(model.margin_for_calls.get(), 0);

    // Breach MM -> Active; then partial recovery between MM and IM stays Active and closes 400 lots.
    assert_eq!(
        tracker.on_snapshot(&under_mm, TimestampNs(2)).unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(
        tracker.on_snapshot(&between_mm_im, TimestampNs(3)).unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(tracker.last_health(), Some(AccountHealth::Healthy));

    let active_plan = plan_closeout_for_phase_with_scratch(
        2,
        7,
        2,
        0,
        &between_mm_im,
        tracker.last_health(),
        tracker.phase(),
        &positions,
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(active_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(active_plan.intents_count, 1);
    assert_eq!(active_plan.projected_remaining_positions, 1);
    assert_eq!(close_orders(&scratch), vec![(1, true, 400, 100)]);
    assert!(model.margin_for_calls.get() > 0);

    // Once collateral >= IM, even Active returns Recovered with 0 intents and 0 margin_for calls.
    model.margin_for_calls.set(0);
    let active_above_im = plan_closeout_for_phase_with_scratch(
        3,
        7,
        3,
        0,
        &at_im,
        tracker.last_health(),
        LiquidationPhase::Active,
        &positions,
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(active_above_im.outcome, CloseoutOutcome::Recovered);
    assert_eq!(active_above_im.intents_count, 0);
    assert_eq!(model.margin_for_calls.get(), 0);
}

#[test]
fn issue_61_and_29_phase_free_behaves_like_inactive_while_active_continues_to_im() {
    let model = CountingModel::new(5, 10, 100);
    let positions = [long_pos(1, 1_000, 100)];
    let between_mm_im = AccountSnapshot::new(1_000, 6_000, 6_000, 10_000, 5_000);
    let at_im = AccountSnapshot::new(1_000, 10_000, 10_000, 10_000, 5_000);
    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 1_000)])]);
    let cfg_initial = sweep_initial_cfg();
    let mut scratch = LiquidationScratch::default();

    // Phase-free plan_closeout_with_scratch treats phase=None like Inactive:
    // Healthy accounts return Recovered with 0 intents and 0 margin_for calls for ALL targets (#29).
    for target in [
        CloseoutTarget::Maintenance,
        CloseoutTarget::Initial,
        CloseoutTarget::Flat,
    ] {
        model.margin_for_calls.set(0);
        let cfg = CloseoutConfig {
            policy: CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target,
            },
            ..cfg_initial
        };
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &between_mm_im,
            Some(AccountHealth::Healthy),
            &positions,
            &[],
            &cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::Recovered);
        assert_eq!(plan.intents_count, 0);
        assert_eq!(model.margin_for_calls.get(), 0);
    }

    // Active episode continuation via plan_closeout_for_phase_with_scratch sizes to IM.
    let active_initial = plan_closeout_for_phase_with_scratch(
        2,
        7,
        1,
        0,
        &between_mm_im,
        Some(AccountHealth::Healthy),
        LiquidationPhase::Active,
        &positions,
        &[],
        &cfg_initial,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(active_initial.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(active_initial.intents_count, 1);
    assert_eq!(close_orders(&scratch), vec![(1, true, 400, 100)]);

    // At or above IM, Active returns Recovered without calling model.margin_for.
    model.margin_for_calls.set(0);
    let fast_recovered = plan_closeout_for_phase_with_scratch(
        3,
        7,
        2,
        0,
        &at_im,
        None,
        LiquidationPhase::Active,
        &positions,
        &[],
        &cfg_initial,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(fast_recovered.outcome, CloseoutOutcome::Recovered);
    assert_eq!(fast_recovered.intents_count, 0);
    assert_eq!(model.margin_for_calls.get(), 0);

    // In Active, if snapshot.initial_margin is stale (> collateral) but model.margin_for <= collateral,
    // returns Recovered after checking model.margin_for.
    let guard_model = CountingModel::with_override_im(5, 10, 100, 5_500);
    let model_recovered = plan_closeout_for_phase_with_scratch(
        4,
        7,
        3,
        0,
        &between_mm_im,
        None,
        LiquidationPhase::Active,
        &positions,
        &[],
        &cfg_initial,
        &guard_model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(model_recovered.outcome, CloseoutOutcome::Recovered);
    assert_eq!(model_recovered.intents_count, 0);
    assert_eq!(guard_model.margin_for_calls.get(), 1);
}
