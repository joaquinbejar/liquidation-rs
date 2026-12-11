//! Regression tests for round-4 closeout and health fixes (`#50`, `#51`, `#54`, `#55`).

use std::cell::Cell;

use liquidation_rs::{
    AccountHealth, AccountSnapshot, BookLiquidityView, CloseOutcome, CloseTimeInForce,
    CloseoutConfig, CloseoutOrdering, CloseoutOutcome, CloseoutPolicy, CloseoutTarget,
    CollateralPriority, InstrumentMarginProfile, LinearInstrumentRates, LiquidationError,
    LiquidationIntent, LiquidationPhase, LiquidationScratch, LiquidationStateTracker,
    LiquidityLevel, MarginCallConfig, MarginModel, MonotonicityGuarantee, PerPositionLinearModel,
    PositionSnapshot, PredicateContext, ReferencePriceMode, TimestampNs, XynthexOutcome,
    assess_health, plan_closeout_for_phase_with_scratch, plan_closeout_with_scratch,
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

fn linear_model(mm_pct: i128, im_pct: i128, den: i128) -> PerPositionLinearModel {
    PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: im_pct,
            mm_rate_num: mm_pct,
            rate_den: den,
        },
    )
    .unwrap()
}

fn pos(id: u64, qty: i64, mark: u128) -> PositionSnapshot {
    PositionSnapshot {
        instrument_id: id,
        quantity_lots: qty,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: (i128::from(qty).abs() * (mark as i128)) / 10,
        maintenance_margin: (i128::from(qty).abs() * (mark as i128)) / 20,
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

fn cfg(policy: CloseoutPolicy, max_search_evals: u32, fallback: bool) -> CloseoutConfig {
    CloseoutConfig {
        policy,
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 16,
        taker_fee_num: 0,
        taker_fee_den: 1_000,
        max_search_evals,
        allow_non_monotone_fallback: fallback,
        tif: CloseTimeInForce::Ioc,
    }
}

fn close_orders(scratch: &LiquidationScratch) -> Vec<(u64, u64, u128)> {
    scratch
        .intents_buf
        .iter()
        .filter_map(|i| match *i {
            LiquidationIntent::SubmitCloseOrder {
                instrument_id,
                qty_lots,
                limit_ticks,
                ..
            } => Some((instrument_id, qty_lots, limit_ticks)),
            _ => None,
        })
        .collect()
}

struct CountingAndGuardModel {
    inner: PerPositionLinearModel,
    margin_for_calls: Cell<usize>,
    monotone_calls: Cell<usize>,
    override_im: Option<i128>,
}

impl MarginModel for CountingAndGuardModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.margin_for_calls.set(self.margin_for_calls.get() + 1);
        let (im, mm) = self.inner.margin_for(positions)?;
        Ok((self.override_im.unwrap_or(im), mm))
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.inner.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.monotone_calls.set(self.monotone_calls.get() + 1);
        self.inner.monotone_domain(ctx)
    }
}

#[test]
fn issue_50_unknown_marks_do_not_liquidate_solvent_account_or_escalate_tracker() {
    let m = CountingAndGuardModel {
        inner: linear_model(5, 10, 100),
        margin_for_calls: Cell::new(0),
        monotone_calls: Cell::new(0),
        override_im: None,
    };
    let positions = [pos(1, 1_000, 100)];
    let stale_solvent = AccountSnapshot {
        cash: 9_000,
        equity: 9_000,
        collateral: 9_000,
        initial_margin: 10_000,
        maintenance_margin: 5_000,
        marks_known: false,
    };
    assert_eq!(
        assess_health(&stale_solvent, None),
        AccountHealth::ReduceOnly
    );

    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 400), lvl(99, 600)])]);
    let mut scratch = LiquidationScratch::default();

    // 1. Margin-targeted policies and auction/backstop return MarksUnknown with 0 intents and no margin_for call.
    for (policy, evals) in [
        (
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            10_000,
        ),
        (
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            64,
        ),
        (
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Initial,
            },
            64,
        ),
        (
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Maintenance,
                non_monotone_grid_steps: 16,
            },
            64,
        ),
        (
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Initial,
                non_monotone_grid_steps: 16,
            },
            64,
        ),
        (
            CloseoutPolicy::StartDutchAuction {
                auction_id: 9,
                reserve_price_ticks: 100,
                duration_ns: 10,
            },
            64,
        ),
        (
            CloseoutPolicy::TransferToBackstop {
                backstop_pool_id: 3,
            },
            64,
        ),
    ] {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &stale_solvent,
            None,
            &positions,
            &[],
            &cfg(policy, evals, true),
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::MarksUnknown);
        assert_eq!(plan.intents_count, 0);
        assert_eq!(plan.evals_used, 0);
        assert_eq!(plan.projected_cash, 9_000);
        assert_eq!(plan.projected_collateral, 9_000);
        assert_eq!(plan.projected_deficit, 0);
        assert_eq!(plan.projected_remaining_positions, 1);
    }
    assert_eq!(m.margin_for_calls.get(), 0);

    // Negative equity with unknown marks preserves projected_deficit on MarksUnknown.
    let stale_neg_eq = AccountSnapshot {
        cash: 1_000,
        equity: -250,
        collateral: 9_000,
        initial_margin: 10_000,
        maintenance_margin: 5_000,
        marks_known: false,
    };
    let neg_eq_plan = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &stale_neg_eq,
        None,
        &positions,
        &[],
        &cfg(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            64,
            true,
        ),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(neg_eq_plan.outcome, CloseoutOutcome::MarksUnknown);
    assert_eq!(neg_eq_plan.projected_deficit, 250);
    assert_eq!(neg_eq_plan.intents_count, 0);

    // 2. Under phase=None (and Inactive), even explicit Flat policies return MarksUnknown on
    //    solvent stale marks; under phase=Active, explicit Flat policies flatten.
    for policy in [
        CloseoutPolicy::FullFlatten,
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Flat,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 16,
        },
    ] {
        let plan_none = plan_closeout_with_scratch(
            3,
            7,
            1,
            0,
            &stale_solvent,
            None,
            &positions,
            &[],
            &cfg(policy, 64, true),
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan_none.outcome, CloseoutOutcome::MarksUnknown);
        assert_eq!(plan_none.intents_count, 0);

        let plan_active = plan_closeout_for_phase_with_scratch(
            3,
            7,
            1,
            0,
            &stale_solvent,
            None,
            LiquidationPhase::Active,
            &positions,
            &[],
            &cfg(policy, 64, true),
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan_active.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(close_orders(&scratch), vec![(1, 400, 100), (1, 600, 99)]);
    }

    // 3. Tracker does not escalate Inactive or Closed(Recovered|FlatCovered|FlatByAdl) on solvent unknown marks,
    //    and on_closeout_result(MarksUnknown) maps to PlanUnavailable without mutating phase.
    for grace in [None, Some(1_000)] {
        let mut tracker = LiquidationStateTracker::new(MarginCallConfig {
            grace_duration_ns: grace,
            cure_target: CloseoutTarget::Maintenance,
            hard_mm_bps: None,
        });
        assert_eq!(
            tracker
                .on_snapshot_with_open_positions(&stale_solvent, TimestampNs(1), true)
                .unwrap(),
            LiquidationPhase::Inactive
        );
        assert_eq!(tracker.last_health(), Some(AccountHealth::ReduceOnly));
        assert_eq!(
            tracker.on_closeout_result(CloseoutOutcome::MarksUnknown, true, false),
            XynthexOutcome::PlanUnavailable
        );
        assert_eq!(tracker.phase(), LiquidationPhase::Inactive);

        for closed in [
            CloseOutcome::Recovered,
            CloseOutcome::FlatCovered,
            CloseOutcome::FlatByAdl,
        ] {
            let mut tr = LiquidationStateTracker::new(MarginCallConfig {
                grace_duration_ns: grace,
                cure_target: CloseoutTarget::Maintenance,
                hard_mm_bps: None,
            });
            tr.on_deficit_resolved(closed);
            assert_eq!(
                tr.on_snapshot_with_open_positions(&stale_solvent, TimestampNs(2), true)
                    .unwrap(),
                LiquidationPhase::Inactive
            );
            assert_eq!(tr.last_health(), Some(AccountHealth::ReduceOnly));
        }
    }

    // Active tracker stays Active when marks become unknown and MarksUnknown is reported.
    let mut active_tracker = LiquidationStateTracker::new(MarginCallConfig::default());
    let under_mm = AccountSnapshot::new(9_000, 4_000, 4_000, 10_000, 5_000);
    assert_eq!(
        active_tracker
            .on_snapshot(&under_mm, TimestampNs(1))
            .unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(
        active_tracker
            .on_snapshot(&stale_solvent, TimestampNs(2))
            .unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(
        active_tracker.on_closeout_result(CloseoutOutcome::MarksUnknown, true, false),
        XynthexOutcome::PlanUnavailable
    );
    assert_eq!(active_tracker.phase(), LiquidationPhase::Active);

    // Unknown marks with collateral < mm or cash < 0 or equity < 0 escalate normally.
    for bad_snap in [
        AccountSnapshot {
            collateral: 4_000,
            ..stale_solvent
        },
        AccountSnapshot {
            cash: -1,
            ..stale_solvent
        },
        AccountSnapshot {
            equity: -1,
            ..stale_solvent
        },
    ] {
        let mut tr = LiquidationStateTracker::new(MarginCallConfig::default());
        assert_eq!(
            tr.on_snapshot(&bad_snap, TimestampNs(1)).unwrap(),
            LiquidationPhase::Active
        );
    }
}

#[test]
fn issue_51_cure_target_initial_and_flat_hysteresis_and_phase_closeout() {
    let m = linear_model(5, 10, 100);
    let positions = [pos(1, 1_000, 100)];
    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 1_000)])]);
    let empty_book = TestBook::sell_only(vec![]);
    let mut scratch = LiquidationScratch::default();

    // 1. Repro from #51: under-MM -> Active; Healthy col 6000 (< IM 10_000) -> Active; planner closes to IM.
    let mut tracker = LiquidationStateTracker::new(MarginCallConfig {
        grace_duration_ns: None,
        cure_target: CloseoutTarget::Initial,
        hard_mm_bps: None,
    });
    let under_mm = AccountSnapshot::new(1_000, 4_000, 4_000, 10_000, 5_000);
    let between_mm_im = AccountSnapshot::new(1_000, 6_000, 6_000, 10_000, 5_000);
    let at_im = AccountSnapshot::new(1_000, 10_000, 10_000, 10_000, 5_000);

    assert_eq!(
        tracker.on_snapshot(&under_mm, TimestampNs(1)).unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(
        tracker.on_snapshot(&between_mm_im, TimestampNs(2)).unwrap(),
        LiquidationPhase::Active
    );

    let sweep_plan = plan_closeout_for_phase_with_scratch(
        1,
        7,
        1,
        0,
        &between_mm_im,
        tracker.last_health(),
        tracker.phase(),
        &positions,
        &[],
        &cfg(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Initial,
            },
            64,
            true,
        ),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(sweep_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(1, 400, 100)]);

    // When no liquidity exists, planner emits PartialCloseout and tracker stays Active/Open.
    let illiquid_plan = plan_closeout_for_phase_with_scratch(
        2,
        7,
        2,
        0,
        &between_mm_im,
        tracker.last_health(),
        tracker.phase(),
        &positions,
        &[],
        &cfg(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Initial,
            },
            64,
            true,
        ),
        &m,
        &empty_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(illiquid_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(
        tracker.on_closeout_result(
            illiquid_plan.outcome,
            illiquid_plan.projected_remaining_positions > 0,
            illiquid_plan.projected_deficit > 0,
        ),
        XynthexOutcome::Open
    );
    assert_eq!(tracker.phase(), LiquidationPhase::Active);

    // If a host passes CloseoutOutcome::Recovered while Active, !last_cure_satisfied, and open positions exist,
    // tracker keeps Active and returns XynthexOutcome::PlanUnavailable (#69).
    assert_eq!(
        tracker.on_closeout_result(CloseoutOutcome::Recovered, true, false),
        XynthexOutcome::PlanUnavailable
    );
    assert_eq!(tracker.phase(), LiquidationPhase::Active);

    // Once collateral >= IM, snapshot cures to Inactive and Recovered transitions to Inactive/Recovered.
    assert_eq!(
        tracker.on_snapshot(&at_im, TimestampNs(3)).unwrap(),
        LiquidationPhase::Inactive
    );
    assert_eq!(
        tracker.on_closeout_result(CloseoutOutcome::Recovered, true, false),
        XynthexOutcome::Recovered
    );
    assert_eq!(tracker.phase(), LiquidationPhase::Inactive);

    // 2. Fast Recovered check skips model.margin_for when collateral >= snapshot.initial_margin,
    //    and checks init_im when collateral < snapshot.initial_margin in phase=Active.
    let guard_above = CountingAndGuardModel {
        inner: linear_model(5, 10, 100),
        margin_for_calls: Cell::new(0),
        monotone_calls: Cell::new(0),
        override_im: None,
    };
    let fast_rec = plan_closeout_for_phase_with_scratch(
        3,
        7,
        1,
        0,
        &at_im,
        None,
        LiquidationPhase::Active,
        &positions,
        &[],
        &cfg(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Initial,
            },
            64,
            true,
        ),
        &guard_above,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(fast_rec.outcome, CloseoutOutcome::Recovered);
    assert_eq!(guard_above.margin_for_calls.get(), 0);

    // Stale snapshot.initial_margin > col, but model.margin_for returns init_im <= col -> Recovered with 0 intents.
    let guard_model_im_met = CountingAndGuardModel {
        inner: linear_model(5, 10, 100),
        margin_for_calls: Cell::new(0),
        monotone_calls: Cell::new(0),
        override_im: Some(5_500),
    };
    let model_rec = plan_closeout_for_phase_with_scratch(
        4,
        7,
        1,
        0,
        &between_mm_im,
        None,
        LiquidationPhase::Active,
        &positions,
        &[],
        &cfg(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Initial,
            },
            64,
            true,
        ),
        &guard_model_im_met,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(model_rec.outcome, CloseoutOutcome::Recovered);
    assert_eq!(model_rec.intents_count, 0);
    assert_eq!(guard_model_im_met.margin_for_calls.get(), 1);

    // 3. cure_target = Flat + plan_closeout_for_phase_with_scratch drives closeout when Active even if Healthy.
    let mut flat_tracker = LiquidationStateTracker::new(MarginCallConfig {
        grace_duration_ns: None,
        cure_target: CloseoutTarget::Flat,
        hard_mm_bps: None,
    });
    assert_eq!(
        flat_tracker
            .on_snapshot_with_open_positions(&under_mm, TimestampNs(1), true)
            .unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(
        flat_tracker
            .on_snapshot_with_open_positions(&at_im, TimestampNs(2), true)
            .unwrap(),
        LiquidationPhase::Active
    );

    // Stateless planner returns Recovered for Healthy Flat, and tracker prevents premature Inactive drop
    // while signaling PlanUnavailable (#69).
    let stateless_flat = plan_closeout_with_scratch(
        5,
        7,
        1,
        0,
        &at_im,
        flat_tracker.last_health(),
        &positions,
        &[],
        &cfg(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Flat,
            },
            64,
            true,
        ),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(stateless_flat.outcome, CloseoutOutcome::Recovered);
    assert_eq!(
        flat_tracker.on_closeout_result(stateless_flat.outcome, true, false),
        XynthexOutcome::PlanUnavailable
    );
    assert_eq!(flat_tracker.phase(), LiquidationPhase::Active);

    // Phase-aware planner flattens open positions while Active, and returns Recovered when Inactive.
    let inactive_flat = plan_closeout_for_phase_with_scratch(
        6,
        7,
        1,
        0,
        &at_im,
        flat_tracker.last_health(),
        LiquidationPhase::Inactive,
        &positions,
        &[],
        &cfg(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Flat,
            },
            64,
            true,
        ),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(inactive_flat.outcome, CloseoutOutcome::Recovered);
    assert_eq!(inactive_flat.intents_count, 0);

    for policy in [
        CloseoutPolicy::FullFlatten,
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Flat,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 4,
        },
    ] {
        let active_flat = plan_closeout_for_phase_with_scratch(
            7,
            7,
            1,
            0,
            &at_im,
            flat_tracker.last_health(),
            flat_tracker.phase(),
            &positions,
            &[],
            &cfg(policy, 64, true),
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(active_flat.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(active_flat.projected_remaining_positions, 0);
        assert_eq!(close_orders(&scratch), vec![(1, 1_000, 100)]);
    }
    assert_eq!(
        flat_tracker.on_closeout_result(CloseoutOutcome::TargetMet, false, false),
        XynthexOutcome::Recovered
    );
    assert_eq!(
        flat_tracker.phase(),
        LiquidationPhase::Closed(CloseOutcome::Recovered)
    );
}

#[test]
fn issue_54_dutch_auction_and_backstop_no_intents_when_no_positions() {
    let m = linear_model(5, 10, 100);
    let bankrupt_flat = AccountSnapshot::new(-100, -100, -100, 0, 0);
    let empty_book = TestBook::sell_only(vec![]);
    let mut scratch = LiquidationScratch::default();

    for policy in [
        CloseoutPolicy::StartDutchAuction {
            auction_id: 9,
            reserve_price_ticks: 100,
            duration_ns: 10,
        },
        CloseoutPolicy::TransferToBackstop {
            backstop_pool_id: 3,
        },
    ] {
        // Empty positions slice -> no auction/backstop intent emitted.
        let plan_empty = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &bankrupt_flat,
            None,
            &[],
            &[],
            &cfg(policy, 64, true),
            &m,
            &empty_book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan_empty.outcome, CloseoutOutcome::PartialCloseout);
        assert_eq!(plan_empty.intents_count, 0);
        assert!(scratch.intents_buf.is_empty());
        assert_eq!(plan_empty.projected_deficit, 100);
        assert_eq!(plan_empty.projected_remaining_positions, 0);

        // Zero-quantity position -> also no auction/backstop intent emitted.
        let plan_zero = plan_closeout_with_scratch(
            2,
            7,
            1,
            0,
            &bankrupt_flat,
            None,
            &[pos(1, 0, 100)],
            &[],
            &cfg(policy, 64, true),
            &m,
            &empty_book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan_zero.outcome, CloseoutOutcome::PartialCloseout);
        assert_eq!(plan_zero.intents_count, 0);
        assert_eq!(plan_zero.projected_deficit, 100);
        assert_eq!(plan_zero.projected_remaining_positions, 0);
    }

    // Stage-2 collateral sale still survives when flat account remains in deficit, without emitting StartAuction.
    let col_book = TestBook::sell_only(vec![(99, vec![lvl(50, 1)])]);
    let prios = [CollateralPriority {
        asset_id: 99,
        available_lots: 1,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 50,
        mark_price_ticks: 50,
        tick_size: 1,
        credited_collateral_per_lot: 0,
        max_slippage_num: 5,
        max_slippage_den: 100,
        reference_mode: ReferencePriceMode::Index,
    }];
    let stage2_plan = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &bankrupt_flat,
        None,
        &[],
        &prios,
        &cfg(
            CloseoutPolicy::StartDutchAuction {
                auction_id: 9,
                reserve_price_ticks: 100,
                duration_ns: 10,
            },
            64,
            true,
        ),
        &m,
        &col_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(stage2_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(stage2_plan.intents_count, 1);
    assert_eq!(stage2_plan.projected_deficit, 50);
    assert!(matches!(
        scratch.intents_buf[0],
        LiquidationIntent::SubmitSpotCollateralSale { .. }
    ));

    // Open position still emits StartAuction / TransferToBackstop as before.
    let open_pos = [pos(1, 10, 100)];
    let auction_open = plan_closeout_with_scratch(
        4,
        7,
        1,
        0,
        &bankrupt_flat,
        None,
        &open_pos,
        &[],
        &cfg(
            CloseoutPolicy::StartDutchAuction {
                auction_id: 9,
                reserve_price_ticks: 100,
                duration_ns: 10,
            },
            64,
            true,
        ),
        &m,
        &empty_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(auction_open.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(auction_open.intents_count, 1);
    assert!(matches!(
        scratch.intents_buf[0],
        LiquidationIntent::StartAuction { .. }
    ));

    let backstop_open = plan_closeout_with_scratch(
        5,
        7,
        1,
        0,
        &bankrupt_flat,
        None,
        &open_pos,
        &[],
        &cfg(
            CloseoutPolicy::TransferToBackstop {
                backstop_pool_id: 3,
            },
            64,
            true,
        ),
        &m,
        &empty_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(backstop_open.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(backstop_open.intents_count, 1);
    assert!(matches!(
        scratch.intents_buf[0],
        LiquidationIntent::TransferToBackstop { .. }
    ));
}

#[test]
fn issue_55_pro_rata_flat_short_circuit_and_grid_budget_validation() {
    let m = CountingAndGuardModel {
        inner: linear_model(5, 10, 100),
        margin_for_calls: Cell::new(0),
        monotone_calls: Cell::new(0),
        override_im: None,
    };
    let positions = [pos(1, 1_000, 100)];
    let snap = AccountSnapshot::new(4_000, 4_000, 4_000, 10_000, 5_000);
    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 1_000)])]);
    let mut scratch = LiquidationScratch::default();

    // 1. Repro from #55: ProRataPortfolio { target: Flat, non_monotone_grid_steps: 16 } with max_search_evals: 8
    //    short-circuits directly to alpha = 1 with evals_used == 0 and skips monotone_domain,
    //    regardless of allow_non_monotone_fallback.
    for fallback in [false, true] {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &snap,
            None,
            &positions,
            &[],
            &cfg(
                CloseoutPolicy::ProRataPortfolio {
                    target: CloseoutTarget::Flat,
                    non_monotone_grid_steps: 16,
                },
                8,
                fallback,
            ),
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(plan.evals_used, 0);
        assert_eq!(plan.projected_remaining_positions, 0);
        assert_eq!(close_orders(&scratch), vec![(1, 1_000, 100)]);
    }
    assert_eq!(m.monotone_calls.get(), 0);

    // 2. Non-Flat targets with allow_non_monotone_fallback = true and grid_steps.max(1) > max_search_evals
    //    are rejected upfront with InvalidParameters.
    for (target, grid_steps, max_evals) in [
        (CloseoutTarget::Maintenance, 16, 8),
        (CloseoutTarget::Initial, 16, 8),
        (CloseoutTarget::Maintenance, 100, 64),
        (CloseoutTarget::Maintenance, 2, 1),
    ] {
        let err = plan_closeout_with_scratch(
            2,
            7,
            1,
            0,
            &snap,
            None,
            &positions,
            &[],
            &cfg(
                CloseoutPolicy::ProRataPortfolio {
                    target,
                    non_monotone_grid_steps: grid_steps,
                },
                max_evals,
                true,
            ),
            &m,
            &book,
            &mut scratch,
        );
        assert!(
            matches!(err, Err(LiquidationError::InvalidParameters(_))),
            "expected InvalidParameters for target={target:?} grid_steps={grid_steps} max_evals={max_evals}"
        );
    }

    // 3. Valid boundary configs: grid_steps == max_search_evals, grid_steps == 0 with max_evals == 1,
    //    and allow_non_monotone_fallback == false with grid_steps > max_evals.
    let ok_exact = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg(
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Maintenance,
                non_monotone_grid_steps: 8,
            },
            8,
            true,
        ),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(ok_exact.outcome, CloseoutOutcome::TargetMet);

    let ok_zero_step = plan_closeout_with_scratch(
        4,
        7,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg(
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Maintenance,
                non_monotone_grid_steps: 0,
            },
            1,
            true,
        ),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(ok_zero_step.outcome, CloseoutOutcome::TargetMet);

    let strict_unsupported = plan_closeout_with_scratch(
        5,
        7,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg(
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Maintenance,
                non_monotone_grid_steps: 16,
            },
            8,
            false,
        ),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(
        strict_unsupported.outcome,
        CloseoutOutcome::UnsupportedNonMonotone
    );
}
