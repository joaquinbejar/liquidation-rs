//! Regression tests for round-7 closeout and health fixes:
//! - `#29`: `phase == None` behaves like `Inactive` (`Healthy` returns `Recovered` for all targets)
//!   and `plan_closeout_for_phase_with_scratch` is re-exported at crate root.
//! - `#43`: `SingleLegStepCertificate::AffineBand` exact rational per-lot net slope + rounding-slack
//!   window eliminates zero-intent `BudgetExhausted` and linear scans.
//! - `#46`: `position_digest` folds high bits down after every word (no top-bit cancellation).
//! - `#47`: `MarginOnlyMonotone` refines to visible band and reuses position-wide even when `proj_cash >= 0`.
//! - `#50`: Unknown marks with `cash >= 0 && equity >= 0 && collateral >= mm` return `MarksUnknown`
//!   across all policies (including `Flat`) when not `Active`, and never escalate `MarginCall` past deadline.
//! - `#65`: Margin-only bisect skips levels with `0` counted evals when `proj_cash < 0` and cash delta `<= 0`.
//! - `#68`: Unknown marks on bankrupt/underwater accounts still run Stage 2 and allow `StartDutchAuction`
//!   / `TransferToBackstop` hand-off.
//! - `#69`: `cure_target = Initial` with `Maintenance`/auction/backstop policy reports `PlanUnavailable`
//!   (instead of `Open`) when `Recovered` is returned while `Active` and uncured.

use std::cell::Cell;

use liquidation_rs::traits::SingleLegStepCertificate;
use liquidation_rs::{
    AccountHealth, AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig,
    CloseoutOrdering, CloseoutOutcome, CloseoutPolicy, CloseoutTarget, CollateralPriority,
    InstrumentMarginProfile, LinearInstrumentRates, LiquidationError, LiquidationIntent,
    LiquidationPhase, LiquidationScratch, LiquidationStateTracker, LiquidityLevel,
    MarginCallConfig, MarginModel, MonotonicityGuarantee, PerPositionLinearModel, PositionSnapshot,
    PredicateContext, ReferencePriceMode, TimestampNs, XynthexOutcome, assess_health,
    plan_closeout_for_phase_with_scratch, plan_closeout_with_scratch, position_digest,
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

fn linear_model(mm_num: i128, im_num: i128, den: i128) -> PerPositionLinearModel {
    PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: im_num,
            mm_rate_num: mm_num,
            rate_den: den,
        },
    )
    .unwrap()
}

fn long_pos(id: u64, qty: i64, mark: u128) -> PositionSnapshot {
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

fn cfg_with(
    policy: CloseoutPolicy,
    slip_num: u128,
    slip_den: u128,
    fee_num: i128,
    fee_den: i128,
    max_search_evals: u32,
) -> CloseoutConfig {
    CloseoutConfig {
        policy,
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: slip_num,
        max_slippage_den: slip_den,
        max_levels: 64,
        taker_fee_num: fee_num,
        taker_fee_den: fee_den,
        max_search_evals,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    }
}

fn close_orders(scratch: &LiquidationScratch) -> Vec<(u64, u64, u128)> {
    scratch
        .intents_buf
        .iter()
        .filter_map(|intent| match *intent {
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

struct CountingModel {
    inner: PerPositionLinearModel,
    margin_for_calls: Cell<usize>,
    step_cert_calls: Cell<usize>,
}

impl CountingModel {
    fn new(mm_num: i128, im_num: i128, den: i128) -> Self {
        Self {
            inner: linear_model(mm_num, im_num, den),
            margin_for_calls: Cell::new(0),
            step_cert_calls: Cell::new(0),
        }
    }
}

impl MarginModel for CountingModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.margin_for_calls.set(self.margin_for_calls.get() + 1);
        self.inner.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.inner.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.inner.monotone_domain(ctx)
    }

    fn single_leg_monotone_for_position(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        price_ticks: u128,
        level_lots: u64,
    ) -> MonotonicityGuarantee {
        self.inner
            .single_leg_monotone_for_position(ctx, position_index, price_ticks, level_lots)
    }

    fn single_leg_margin_only_monotone(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        price_ticks: u128,
        level_lots: u64,
    ) -> bool {
        self.inner
            .single_leg_margin_only_monotone(ctx, position_index, price_ticks, level_lots)
    }

    fn single_leg_step_certificate(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        worst_price_ticks: u128,
        best_price_ticks: u128,
        level_lots: u64,
    ) -> SingleLegStepCertificate {
        self.step_cert_calls.set(self.step_cert_calls.get() + 1);
        self.inner.single_leg_step_certificate(
            ctx,
            position_index,
            worst_price_ticks,
            best_price_ticks,
            level_lots,
        )
    }

    fn is_additive_per_position(&self) -> bool {
        self.inner.is_additive_per_position()
    }

    fn position_margin(&self, pos: &PositionSnapshot) -> Result<(i128, i128), LiquidationError> {
        self.inner.position_margin(pos)
    }

    fn position_maintenance_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<i128, LiquidationError> {
        self.inner.position_maintenance_margin(pos)
    }
}

#[test]
fn issue_29_phase_none_behaves_like_inactive_and_crate_root_reexport() {
    let model = CountingModel::new(5, 10, 100);
    let positions = [long_pos(1, 1_000, 100)];
    let between_mm_im = AccountSnapshot::new(1_000, 6_000, 6_000, 10_000, 5_000);
    assert_eq!(assess_health(&between_mm_im, None), AccountHealth::Healthy);
    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 1_000)])]);
    let mut scratch = LiquidationScratch::default();

    let all_policies = [
        CloseoutPolicy::FullFlatten,
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Initial,
        },
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Flat,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 16,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Initial,
            non_monotone_grid_steps: 16,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 16,
        },
        CloseoutPolicy::StartDutchAuction {
            auction_id: 1,
            reserve_price_ticks: 100,
            duration_ns: 10,
        },
        CloseoutPolicy::TransferToBackstop {
            backstop_pool_id: 2,
        },
    ];

    // Phase-free `plan_closeout_with_scratch` (phase = None) and non-Active phases return
    // `Recovered` with 0 intents and 0 `margin_for` calls across EVERY policy/target.
    for policy in all_policies {
        model.margin_for_calls.set(0);
        let c = cfg_with(policy, 5, 100, 0, 10_000, 64);
        let plan_none = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &between_mm_im,
            None,
            &positions,
            &[],
            &c,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan_none.outcome, CloseoutOutcome::Recovered);
        assert_eq!(plan_none.intents_count, 0);
        assert_eq!(model.margin_for_calls.get(), 0);

        for phase in [
            LiquidationPhase::Inactive,
            LiquidationPhase::MarginCall {
                since: TimestampNs(1),
                deadline: TimestampNs(100),
            },
        ] {
            let plan_phase = plan_closeout_for_phase_with_scratch(
                2,
                7,
                1,
                0,
                &between_mm_im,
                None,
                phase,
                &positions,
                &[],
                &c,
                &model,
                &book,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(plan_phase.outcome, CloseoutOutcome::Recovered);
            assert_eq!(plan_phase.intents_count, 0);
            assert_eq!(model.margin_for_calls.get(), 0);
        }
    }

    // Active episode continues down to IM / Flat.
    let sweep_active = plan_closeout_for_phase_with_scratch(
        3,
        7,
        1,
        0,
        &between_mm_im,
        Some(AccountHealth::Healthy),
        LiquidationPhase::Active,
        &positions,
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Initial,
            },
            5,
            100,
            0,
            10_000,
            64,
        ),
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(sweep_active.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(1, 400, 100)]);

    let prorata_active = plan_closeout_for_phase_with_scratch(
        4,
        7,
        1,
        0,
        &between_mm_im,
        Some(AccountHealth::Healthy),
        LiquidationPhase::Active,
        &positions,
        &[],
        &cfg_with(
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Initial,
                non_monotone_grid_steps: 16,
            },
            5,
            100,
            0,
            10_000,
            64,
        ),
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(prorata_active.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(1, 437, 100)]);
}

#[test]
fn issue_50_r4_unknown_marks_flat_policies_and_margin_call_deadline() {
    let model = linear_model(5, 10, 100);
    let positions = [long_pos(1, 1_000, 100)];
    let stale_solvent = AccountSnapshot {
        cash: 9_000,
        equity: 9_000,
        collateral: 9_000,
        initial_margin: 10_000,
        maintenance_margin: 5_000,
        marks_known: false,
    };
    let under_mm = AccountSnapshot::new(9_000, 4_000, 4_000, 10_000, 5_000);
    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 400), lvl(99, 600)])]);
    let mut scratch = LiquidationScratch::default();

    let flat_policies = [
        CloseoutPolicy::FullFlatten,
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Flat,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 16,
        },
    ];
    let non_flat_policies = [
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Initial,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 16,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Initial,
            non_monotone_grid_steps: 16,
        },
        CloseoutPolicy::StartDutchAuction {
            auction_id: 9,
            reserve_price_ticks: 100,
            duration_ns: 10,
        },
        CloseoutPolicy::TransferToBackstop {
            backstop_pool_id: 3,
        },
    ];

    // Under phase=None and phase=Inactive, EVERY policy returns MarksUnknown with 0 intents.
    for policy in flat_policies.into_iter().chain(non_flat_policies) {
        let c = cfg_with(policy, 5, 100, 0, 10_000, 64);
        let p_none = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &stale_solvent,
            None,
            &positions,
            &[],
            &c,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(p_none.outcome, CloseoutOutcome::MarksUnknown);
        assert_eq!(p_none.intents_count, 0);

        let p_inactive = plan_closeout_for_phase_with_scratch(
            2,
            7,
            1,
            0,
            &stale_solvent,
            None,
            LiquidationPhase::Inactive,
            &positions,
            &[],
            &c,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(p_inactive.outcome, CloseoutOutcome::MarksUnknown);
        assert_eq!(p_inactive.intents_count, 0);
    }

    // Under phase=Active, Flat policies still flatten while Maintenance/Initial sweeps return MarksUnknown.
    for policy in flat_policies {
        let p_active = plan_closeout_for_phase_with_scratch(
            3,
            7,
            1,
            0,
            &stale_solvent,
            None,
            LiquidationPhase::Active,
            &positions,
            &[],
            &cfg_with(policy, 5, 100, 0, 10_000, 64),
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(p_active.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(close_orders(&scratch), vec![(1, 400, 100), (1, 600, 99)]);
    }

    // Tracker MarginCall arm: does NOT escalate past deadline on stale_marks_only.
    let mut tracker = LiquidationStateTracker::new(MarginCallConfig {
        grace_duration_ns: Some(100),
        cure_target: CloseoutTarget::Maintenance,
        hard_mm_bps: None,
    });
    assert_eq!(
        tracker.on_snapshot(&under_mm, TimestampNs(1)).unwrap(),
        LiquidationPhase::MarginCall {
            since: TimestampNs(1),
            deadline: TimestampNs(101),
        }
    );
    assert_eq!(
        tracker
            .on_snapshot(&stale_solvent, TimestampNs(50))
            .unwrap(),
        LiquidationPhase::MarginCall {
            since: TimestampNs(1),
            deadline: TimestampNs(101),
        }
    );
    // Past deadline with stale_marks_only -> stays in MarginCall (no escalation to Active).
    assert_eq!(
        tracker
            .on_snapshot(&stale_solvent, TimestampNs(101))
            .unwrap(),
        LiquidationPhase::MarginCall {
            since: TimestampNs(1),
            deadline: TimestampNs(101),
        }
    );
    assert_eq!(
        tracker
            .on_snapshot(&stale_solvent, TimestampNs(200))
            .unwrap(),
        LiquidationPhase::MarginCall {
            since: TimestampNs(1),
            deadline: TimestampNs(101),
        }
    );
    // If marks stay stale and collateral drops below MM past deadline -> escalates to Active.
    let stale_under_mm = AccountSnapshot {
        marks_known: false,
        ..under_mm
    };
    assert_eq!(
        tracker
            .on_snapshot(&stale_under_mm, TimestampNs(201))
            .unwrap(),
        LiquidationPhase::Active
    );
}

#[test]
fn issue_68_unknown_marks_bankrupt_account_stage2_and_auction_backstop() {
    let model = linear_model(5, 10, 100);
    let positions = [long_pos(1, 1_000, 100)];
    let bankrupt_stale = AccountSnapshot {
        cash: -500,
        equity: -500,
        collateral: -500,
        initial_margin: 10_000,
        maintenance_margin: 5_000,
        marks_known: false,
    };
    assert_eq!(
        assess_health(&bankrupt_stale, None),
        AccountHealth::Bankrupt
    );
    let prios = [CollateralPriority {
        asset_id: 50,
        available_lots: 100,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 10,
        mark_price_ticks: 10,
        tick_size: 1,
        credited_collateral_per_lot: 0,
        max_slippage_num: 5,
        max_slippage_den: 100,
        reference_mode: ReferencePriceMode::Index,
    }];
    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 1_000)]), (50, vec![lvl(10, 100)])]);
    let mut scratch = LiquidationScratch::default();

    // 1. Maintenance/Initial sweeps run Stage 2 and preserve the spot collateral sale in PartialCloseout.
    for target in [CloseoutTarget::Maintenance, CloseoutTarget::Initial] {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &bankrupt_stale,
            Some(AccountHealth::Bankrupt),
            &positions,
            &prios,
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target,
                },
                5,
                100,
                0,
                10_000,
                64,
            ),
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
        assert_eq!(plan.intents_count, 1);
        assert_eq!(plan.projected_cash, 0);
        assert_eq!(plan.projected_deficit, 0);
        assert!(matches!(
            scratch.intents_buf[0],
            LiquidationIntent::SubmitSpotCollateralSale {
                asset: 50,
                qty_lots: 50,
                limit_ticks: 10,
                ..
            }
        ));
    }

    // 2. StartDutchAuction & TransferToBackstop in Active phase emit BOTH Stage 2 sale and hand-off.
    for policy in [
        CloseoutPolicy::StartDutchAuction {
            auction_id: 42,
            reserve_price_ticks: 100,
            duration_ns: 60,
        },
        CloseoutPolicy::TransferToBackstop {
            backstop_pool_id: 9,
        },
    ] {
        let active_plan = plan_closeout_for_phase_with_scratch(
            2,
            7,
            1,
            0,
            &bankrupt_stale,
            Some(AccountHealth::Bankrupt),
            LiquidationPhase::Active,
            &positions,
            &prios,
            &cfg_with(policy, 5, 100, 0, 10_000, 64),
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(active_plan.outcome, CloseoutOutcome::PartialCloseout);
        assert_eq!(active_plan.intents_count, 2);
        assert!(matches!(
            scratch.intents_buf[0],
            LiquidationIntent::SubmitSpotCollateralSale {
                asset: 50,
                qty_lots: 50,
                ..
            }
        ));
        assert!(matches!(
            scratch.intents_buf[1],
            LiquidationIntent::StartAuction { .. } | LiquidationIntent::TransferToBackstop { .. }
        ));

        // Without spot collateral (proj_cash < 0), even phase=None emits the hand-off intent.
        let no_spot_plan = plan_closeout_with_scratch(
            3,
            7,
            1,
            0,
            &bankrupt_stale,
            Some(AccountHealth::Bankrupt),
            &positions,
            &[],
            &cfg_with(policy, 5, 100, 0, 10_000, 64),
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(no_spot_plan.outcome, CloseoutOutcome::PartialCloseout);
        assert_eq!(no_spot_plan.intents_count, 1);
        assert!(matches!(
            scratch.intents_buf[0],
            LiquidationIntent::StartAuction { .. } | LiquidationIntent::TransferToBackstop { .. }
        ));
    }

    // 3. FullFlatten runs Stage 2 + Stage 3 -> TargetMet with 2 intents.
    let ff_plan = plan_closeout_with_scratch(
        4,
        7,
        1,
        0,
        &bankrupt_stale,
        Some(AccountHealth::Bankrupt),
        &positions,
        &prios,
        &cfg_with(CloseoutPolicy::FullFlatten, 5, 100, 0, 10_000, 64),
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(ff_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(ff_plan.intents_count, 2);
    assert_eq!(ff_plan.projected_remaining_positions, 0);
}

#[test]
fn issue_69_cure_target_initial_with_maintenance_policy_reports_plan_unavailable() {
    let model = linear_model(5, 10, 100);
    let positions = [long_pos(1, 1_000, 100)];
    let under_mm = AccountSnapshot::new(1_000, 4_000, 4_000, 10_000, 5_000);
    let between_mm_im = AccountSnapshot::new(1_000, 6_000, 6_000, 10_000, 5_000);
    let book = TestBook::sell_only(vec![(1, vec![lvl(100, 1_000)])]);
    let mut scratch = LiquidationScratch::default();

    for policy in [
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 16,
        },
        CloseoutPolicy::StartDutchAuction {
            auction_id: 1,
            reserve_price_ticks: 100,
            duration_ns: 10,
        },
        CloseoutPolicy::TransferToBackstop {
            backstop_pool_id: 2,
        },
    ] {
        let mut tracker = LiquidationStateTracker::new(MarginCallConfig {
            grace_duration_ns: None,
            cure_target: CloseoutTarget::Initial,
            hard_mm_bps: None,
        });
        assert_eq!(
            tracker.on_snapshot(&under_mm, TimestampNs(1)).unwrap(),
            LiquidationPhase::Active
        );
        assert_eq!(
            tracker.on_snapshot(&between_mm_im, TimestampNs(2)).unwrap(),
            LiquidationPhase::Active
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1,
            7,
            1,
            0,
            &between_mm_im,
            tracker.last_health(),
            tracker.phase(),
            &positions,
            &[],
            &cfg_with(policy, 5, 100, 0, 10_000, 64),
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::Recovered);
        assert_eq!(plan.intents_count, 0);

        let x = tracker.on_closeout_result(
            plan.outcome,
            plan.projected_remaining_positions > 0,
            plan.projected_deficit > 0,
        );
        assert_eq!(x, XynthexOutcome::PlanUnavailable);
        assert_eq!(tracker.phase(), LiquidationPhase::Active);
    }
}

#[test]
fn issue_46_position_digest_no_top_bit_cancellation() {
    let base = [long_pos(7, 100, 100), long_pos(9, -250, 100)];
    let flipped_ids = [
        long_pos(7 | (1_u64 << 63), 100, 100),
        long_pos(9 | (1_u64 << 63), -250, 100),
    ];
    let flipped_qtys = [
        long_pos(7, 100 ^ i64::MIN, 100),
        long_pos(9, -250 ^ i64::MIN, 100),
    ];
    assert_ne!(position_digest(&base), position_digest(&flipped_ids));
    assert_ne!(position_digest(&base), position_digest(&flipped_qtys));
    assert_ne!(
        position_digest(&flipped_ids),
        position_digest(&flipped_qtys)
    );

    let four_a = [
        long_pos(1, 10, 100),
        long_pos(2, 20, 100),
        long_pos(3, 30, 100),
        long_pos(4, 40, 100),
    ];
    let four_b = [
        long_pos(1, 10, 100),
        long_pos(2 | (1_u64 << 63), 20, 100),
        long_pos(3 | (1_u64 << 63), 30, 100),
        long_pos(4, 40, 100),
    ];
    assert_ne!(position_digest(&four_a), position_digest(&four_b));

    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    for _ in 0..10_000 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let id1 = state & 0x7FFF_FFFF_FFFF_FFFF;
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let id2 = state & 0x7FFF_FFFF_FFFF_FFFF;
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let q1 = (state as i64) | 1;
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let q2 = (state as i64) | 1;

        let p_a = [long_pos(id1, q1, 100), long_pos(id2, q2, 100)];
        let p_b = [
            long_pos(id1 | (1_u64 << 63), q1, 100),
            long_pos(id2 | (1_u64 << 63), q2, 100),
        ];
        assert_ne!(position_digest(&p_a), position_digest(&p_b));
    }
}

#[test]
fn issue_43_affine_band_fractional_slope_and_rounding_slack() {
    let mut scratch = LiquidationScratch::default();

    // 1. R4-P1: 5 positions of 2,000,000 lots, contract 3/200, mm 1% / im 2%, 10 levels 9880..9790
    //    with 200,000 lots each, taker fee 5 bps, budget 32 -> 0 evals, 50 intents.
    let model_p1 = linear_model(1, 2, 100);
    let levels_p1: Vec<LiquidityLevel> = (0..10).map(|i| lvl(9_880 - i * 10, 200_000)).collect();
    let book_p1 = TestBook {
        sell: (1_u64..=5).map(|id| (id, levels_p1.clone())).collect(),
        buy: vec![],
    };
    let positions_p1: Vec<PositionSnapshot> = (1_u64..=5)
        .map(|id| PositionSnapshot {
            instrument_id: id,
            quantity_lots: 2_000_000,
            mark_price_ticks: 10_000,
            index_price_ticks: 10_000,
            tick_size: 1,
            contract_num: 3,
            contract_den: 200,
            lot_size: 1,
            initial_margin: 6_000_000,
            maintenance_margin: 3_000_000,
            estimated_cash_release_per_lot: 0,
            delta_notional: 300_000_000,
            estimated_slippage_bps: 0,
        })
        .collect();
    let (_, mm_p1) = model_p1.margin_for(&positions_p1).unwrap();
    for gap in [1_000_i128, 100_000_i128] {
        let col = mm_p1 - gap;
        let snap = AccountSnapshot::new(col, col, col, mm_p1 * 2, mm_p1);
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &snap,
            None,
            &positions_p1,
            &[],
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                5,
                100,
                5,
                10_000,
                32,
            ),
            &model_p1,
            &book_p1,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
        assert_eq!(plan.intents_count, 50);
        assert_eq!(plan.evals_used, 0);
    }

    // 2. R4-2 Scenario A: curable account with rounding slack straddling zero -> exact minimal 319 lots.
    let model_a = linear_model(2, 4, 100);
    let pos_a = [PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 4_595,
        mark_price_ticks: 78,
        index_price_ticks: 78,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: 14_337,
        maintenance_margin: 7_169,
        estimated_cash_release_per_lot: 0,
        delta_notional: 358_410,
        estimated_slippage_bps: 0,
    }];
    let snap_a = AccountSnapshot::new(1_474, 7_037, 7_037, 14_337, 7_169);
    let book_a = TestBook::sell_only(vec![(
        1,
        vec![lvl(77, 4_838), lvl(77, 2_009), lvl(76, 2_180)],
    )]);
    let plan_a = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &snap_a,
        None,
        &pos_a,
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            5,
            100,
            19,
            10_000,
            64,
        ),
        &model_a,
        &book_a,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_a.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(1, 319, 77)]);
    assert!(plan_a.evals_used <= 16);

    // 3. R4-2 Scenario B: non-curing level inside rounding slack -> 0 evals, sweeps whole level.
    let model_b = linear_model(5, 10, 1_000);
    let pos_b = [long_pos(1, 2_000, 10_001)];
    let (_, mm_b) = model_b.margin_for(&pos_b).unwrap();
    assert_eq!(mm_b, 100_010);
    let snap_b = AccountSnapshot::new(99_000, 99_000, 99_000, 200_020, mm_b);
    let book_b = TestBook::sell_only(vec![(1, vec![lvl(9_955, 2_000)])]);
    let plan_b = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &snap_b,
        None,
        &pos_b,
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            5,
            100,
            5,
            10_000,
            64,
        ),
        &model_b,
        &book_b,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_b.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_b.evals_used, 0);
    assert_eq!(close_orders(&scratch), vec![(1, 2_000, 9_955)]);

    // 4. R4-2 r4_a7 second curable example: level 1 skipped with 0 evals (lo > 538), level 2 finds 126.
    let model_a7 = linear_model(3, 6, 100);
    let pos_a7 = [long_pos(1, 774, 70)];
    let (_, mm_a7) = model_a7.margin_for(&pos_a7).unwrap();
    assert_eq!(mm_a7, 1_626);
    let snap_a7 = AccountSnapshot::new(1_569, 1_569, 1_569, mm_a7 * 2, mm_a7);
    let book_a7 = TestBook::sell_only(vec![(
        1,
        vec![lvl(68, 538), lvl(68, 4_040), lvl(68, 3_233)],
    )]);
    let plan_a7 = plan_closeout_with_scratch(
        4,
        7,
        1,
        0,
        &snap_a7,
        None,
        &pos_a7,
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            5,
            100,
            2,
            10_000,
            64,
        ),
        &model_a7,
        &book_a7,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_a7.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(1, 538, 68), (1, 126, 68)]);
    assert!(plan_a7.evals_used < 64);

    // 5. #4-C exact equality (slope_num == 0): 0 evals, sweeps full 1000 lots.
    let model_eq = linear_model(5, 10, 100);
    let pos_eq = [long_pos(1, 1_000, 100)];
    let snap_eq = AccountSnapshot::new(3_000, 3_000, 3_000, 10_000, 5_000);
    let book_eq = TestBook::sell_only(vec![(1, vec![lvl(95, 1_000)])]);
    let plan_eq = plan_closeout_with_scratch(
        5,
        7,
        1,
        0,
        &snap_eq,
        None,
        &pos_eq,
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            10,
            100,
            0,
            10_000,
            64,
        ),
        &model_eq,
        &book_eq,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_eq.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_eq.evals_used, 0);
    assert_eq!(close_orders(&scratch), vec![(1, 1_000, 95)]);

    // 6. Direct AffineBand certificate + &M / Box<M> forwarding check.
    let ctx_b = PredicateContext {
        snapshot: &snap_b,
        positions: &pos_b,
        target: CloseoutTarget::Maintenance,
        taker_fee_num: 5,
        taker_fee_den: 10_000,
        query: liquidation_rs::MonotonicityQuery::SingleLegCloseAtIndex {
            instrument_id: 1,
            position_index: 0,
            price_ticks: 9_955,
            level_lots: 2_000,
        },
    };
    let cert = model_b.single_leg_step_certificate(&ctx_b, 0, 9_955, 9_955, 2_000);
    assert!(matches!(
        cert,
        SingleLegStepCertificate::AffineBand {
            margin_slope_num,
            margin_slack_quanta: 4,
            cash_slack_quanta: 2,
            ..
        } if margin_slope_num < 0
    ));
    let model_ref: &PerPositionLinearModel = &model_b;
    let model_box: Box<PerPositionLinearModel> = Box::new(model_b.clone());
    assert_eq!(
        model_ref.single_leg_step_certificate(&ctx_b, 0, 9_955, 9_955, 2_000),
        cert
    );
    assert_eq!(
        model_box.single_leg_step_certificate(&ctx_b, 0, 9_955, 9_955, 2_000),
        cert
    );
}

#[test]
fn issue_47_margin_only_certificate_refined_and_reused_positive_cash() {
    let model = CountingModel::new(10, 20, 100);
    let levels: Vec<LiquidityLevel> = (1_u128..=10).map(|i| lvl(10_000 - i, 200)).collect();
    let book = TestBook {
        sell: (1_u64..=5).map(|id| (id, levels.clone())).collect(),
        buy: vec![],
    };
    let positions: Vec<PositionSnapshot> =
        (1_u64..=5).map(|id| long_pos(id, 2_000, 10_000)).collect();
    let mut scratch = LiquidationScratch::default();

    // Cash 500_000 (< 1_010_000 at 5% band limit, >= 20_000 at visible book):
    // position-wide cert starts MarginOnlyMonotone, refines on visible band to PredicateMonotone
    // -> 2 calls per position = 10 calls total (instead of 55).
    let snap_refines = AccountSnapshot::new(
        500_000,
        -1_000_000_000,
        -1_000_000_000,
        20_000_000,
        10_000_000,
    );
    model.step_cert_calls.set(0);
    let p1 = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &snap_refines,
        None,
        &positions,
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            5,
            100,
            5,
            10_000,
            64,
        ),
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(p1.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(p1.intents_count, 50);
    assert_eq!(model.step_cert_calls.get(), 10);

    // Cash 5_000 (positive, turns negative inside visible band, so refined cert stays MarginOnlyMonotone):
    // Position 1 reuses MarginOnlyMonotone across levels 1..=10 (including while proj_cash >= 0 on
    // early levels) in 2 calls; Positions 2..=5 see proj_cash < 0 and get PredicateMonotone in 1
    // call each -> 6 calls total (instead of 15 or 55).
    let snap_reused = AccountSnapshot::new(
        5_000,
        -1_000_000_000,
        -1_000_000_000,
        20_000_000,
        10_000_000,
    );
    model.step_cert_calls.set(0);
    let p2 = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &snap_reused,
        None,
        &positions,
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            5,
            100,
            5,
            10_000,
            64,
        ),
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(p2.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(p2.intents_count, 50);
    assert_eq!(model.step_cert_calls.get(), 6);

    // Single position where proj_cash stays >= 0 across multiple levels while MarginOnlyMonotone
    // holds on the visible band: reused across all 10 levels in exactly 2 calls.
    let one_pos = [long_pos(1, 2_000, 10_000)];
    let one_book = TestBook::sell_only(vec![(1, levels)]);
    model.step_cert_calls.set(0);
    let p3 = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &snap_reused,
        None,
        &one_pos,
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            5,
            100,
            5,
            10_000,
            64,
        ),
        &model,
        &one_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(p3.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(p3.intents_count, 10);
    assert_eq!(model.step_cert_calls.get(), 2);
}

#[test]
fn issue_65_margin_only_negative_cash_skips_bisect_zero_evals() {
    let model = linear_model(1, 2, 100);
    let positions = [PositionSnapshot {
        instrument_id: 1,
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
    }];
    // Margin gap = 400_000 (mm = 2_000_000, col = 1_600_000), cash = 10_000.
    // Cash turns negative inside level 1 and stays negative with cash_delta <= 0 on every level.
    let snap = AccountSnapshot::new(10_000, 1_600_000, 1_600_000, 4_000_000, 2_000_000);
    let levels: Vec<LiquidityLevel> = (0..9).map(|i| lvl(9_990 - i * 10, 2_000)).collect();
    let book = TestBook::sell_only(vec![(1, levels)]);
    let mut scratch = LiquidationScratch::default();

    for budget in [1_u32, 32, 1_024] {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &snap,
            None,
            &positions,
            &[],
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                5,
                100,
                5,
                10_000,
                budget,
            ),
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
        assert_eq!(plan.intents_count, 9);
        assert_eq!(plan.evals_used, 0);
        let closed_lots: u64 = close_orders(&scratch).iter().map(|(_, q, _)| *q).sum();
        assert_eq!(closed_lots, 18_000);
    }
}
