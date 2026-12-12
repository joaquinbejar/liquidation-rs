//! Regression tests for `#139`:
//! Skip unused account-wide `MarginModel` valuation (and `is_additive_per_position` /
//! `monotone_domain` / per-position margin queries) across all `CloseoutTarget::Flat` paths:
//! `FullFlatten`, `SteppedBookSweep { target: Flat, .. }`, and
//! `ProRataPortfolio { target: Flat, .. }`.

use std::cell::Cell;

use liquidation_rs::traits::SingleLegStepCertificate;
use liquidation_rs::{
    AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOrdering,
    CloseoutOutcome, CloseoutPolicy, CloseoutTarget, CollateralPriority, InstrumentMarginProfile,
    LinearInstrumentRates, LiquidationError, LiquidationIntent, LiquidationPhase,
    LiquidationScratch, LiquidityLevel, MarginModel, MonotonicityGuarantee, PerPositionLinearModel,
    PositionSnapshot, PredicateContext, ReferencePriceMode, plan_closeout_for_phase_with_scratch,
    plan_closeout_with_scratch,
};

struct MultiBook {
    sell: Vec<(u64, Vec<LiquidityLevel>)>,
    buy: Vec<(u64, Vec<LiquidityLevel>)>,
}

impl BookLiquidityView for MultiBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        let side = if is_sell_close { &self.sell } else { &self.buy };
        side.iter()
            .find(|(id, _)| *id == instrument_id)
            .map_or(&[], |(_, lvls)| lvls.as_slice())
    }
}

#[derive(Default)]
struct MarginCallCounts {
    margin_for: Cell<usize>,
    profile: Cell<usize>,
    monotone_domain: Cell<usize>,
    single_leg_monotone_for_position: Cell<usize>,
    single_leg_margin_only_monotone: Cell<usize>,
    single_leg_step_certificate: Cell<usize>,
    is_additive_per_position: Cell<usize>,
    position_margin: Cell<usize>,
    position_maintenance_margin: Cell<usize>,
    exact_single_leg_cure_bounds: Cell<usize>,
    supports_next_margin_drop: Cell<usize>,
    next_margin_drop_k: Cell<usize>,
    single_leg_linear_margin_rate: Cell<usize>,
}

impl MarginCallCounts {
    fn reset(&self) {
        self.margin_for.set(0);
        self.profile.set(0);
        self.monotone_domain.set(0);
        self.single_leg_monotone_for_position.set(0);
        self.single_leg_margin_only_monotone.set(0);
        self.single_leg_step_certificate.set(0);
        self.is_additive_per_position.set(0);
        self.position_margin.set(0);
        self.position_maintenance_margin.set(0);
        self.exact_single_leg_cure_bounds.set(0);
        self.supports_next_margin_drop.set(0);
        self.next_margin_drop_k.set(0);
        self.single_leg_linear_margin_rate.set(0);
    }

    fn total(&self) -> usize {
        self.margin_for.get()
            + self.profile.get()
            + self.monotone_domain.get()
            + self.single_leg_monotone_for_position.get()
            + self.single_leg_margin_only_monotone.get()
            + self.single_leg_step_certificate.get()
            + self.is_additive_per_position.get()
            + self.position_margin.get()
            + self.position_maintenance_margin.get()
            + self.exact_single_leg_cure_bounds.get()
            + self.supports_next_margin_drop.get()
            + self.next_margin_drop_k.get()
            + self.single_leg_linear_margin_rate.get()
    }

    fn assert_all_zero(&self, label: &str) {
        assert_eq!(self.margin_for.get(), 0, "{label}: margin_for_calls");
        assert_eq!(self.profile.get(), 0, "{label}: profile_calls");
        assert_eq!(self.monotone_domain.get(), 0, "{label}: monotone_calls");
        assert_eq!(
            self.single_leg_monotone_for_position.get(),
            0,
            "{label}: single_leg_monotone_for_position_calls"
        );
        assert_eq!(
            self.single_leg_margin_only_monotone.get(),
            0,
            "{label}: single_leg_margin_only_monotone_calls"
        );
        assert_eq!(
            self.single_leg_step_certificate.get(),
            0,
            "{label}: single_leg_step_certificate_calls"
        );
        assert_eq!(
            self.is_additive_per_position.get(),
            0,
            "{label}: is_additive_calls"
        );
        assert_eq!(
            self.position_margin.get(),
            0,
            "{label}: position_margin_calls"
        );
        assert_eq!(
            self.position_maintenance_margin.get(),
            0,
            "{label}: position_maintenance_margin_calls"
        );
        assert_eq!(
            self.exact_single_leg_cure_bounds.get(),
            0,
            "{label}: exact_single_leg_cure_bounds_calls"
        );
        assert_eq!(
            self.supports_next_margin_drop.get(),
            0,
            "{label}: supports_next_margin_drop_calls"
        );
        assert_eq!(
            self.next_margin_drop_k.get(),
            0,
            "{label}: next_margin_drop_k_calls"
        );
        assert_eq!(
            self.single_leg_linear_margin_rate.get(),
            0,
            "{label}: single_leg_linear_margin_rate_calls"
        );
        assert_eq!(self.total(), 0, "{label}: total margin model calls");
    }
}

struct CountingMarginModel<M> {
    inner: M,
    counts: MarginCallCounts,
    quadratic_cost: bool,
}

impl<M> CountingMarginModel<M> {
    fn new(inner: M) -> Self {
        Self {
            inner,
            counts: MarginCallCounts::default(),
            quadratic_cost: false,
        }
    }

    fn new_quadratic(inner: M) -> Self {
        Self {
            inner,
            counts: MarginCallCounts::default(),
            quadratic_cost: true,
        }
    }
}

impl<M: MarginModel> MarginModel for CountingMarginModel<M> {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.counts.margin_for.set(self.counts.margin_for.get() + 1);
        if self.quadratic_cost {
            let mut checksum = 0_i128;
            for a in positions {
                for b in positions {
                    checksum = checksum
                        .wrapping_add(i128::from(a.quantity_lots) * i128::from(b.quantity_lots));
                }
            }
            std::hint::black_box(checksum);
        }
        self.inner.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.counts.profile.set(self.counts.profile.get() + 1);
        self.inner.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.counts
            .monotone_domain
            .set(self.counts.monotone_domain.get() + 1);
        self.inner.monotone_domain(ctx)
    }

    fn single_leg_monotone_for_position(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        price_ticks: u128,
        level_lots: u64,
    ) -> MonotonicityGuarantee {
        self.counts
            .single_leg_monotone_for_position
            .set(self.counts.single_leg_monotone_for_position.get() + 1);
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
        self.counts
            .single_leg_margin_only_monotone
            .set(self.counts.single_leg_margin_only_monotone.get() + 1);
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
        self.counts
            .single_leg_step_certificate
            .set(self.counts.single_leg_step_certificate.get() + 1);
        self.inner.single_leg_step_certificate(
            ctx,
            position_index,
            worst_price_ticks,
            best_price_ticks,
            level_lots,
        )
    }

    fn is_additive_per_position(&self) -> bool {
        self.counts
            .is_additive_per_position
            .set(self.counts.is_additive_per_position.get() + 1);
        self.inner.is_additive_per_position()
    }

    fn position_margin(&self, pos: &PositionSnapshot) -> Result<(i128, i128), LiquidationError> {
        self.counts
            .position_margin
            .set(self.counts.position_margin.get() + 1);
        self.inner.position_margin(pos)
    }

    fn position_maintenance_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<i128, LiquidationError> {
        self.counts
            .position_maintenance_margin
            .set(self.counts.position_maintenance_margin.get() + 1);
        self.inner.position_maintenance_margin(pos)
    }

    fn exact_single_leg_cure_bounds(
        &self,
        ctx: &PredicateContext<'_>,
        pos_index: usize,
        price_ticks: u128,
        close_cap: u64,
        base_other_req: i128,
    ) -> Option<Option<(u64, u64, Option<u64>)>> {
        self.counts
            .exact_single_leg_cure_bounds
            .set(self.counts.exact_single_leg_cure_bounds.get() + 1);
        self.inner.exact_single_leg_cure_bounds(
            ctx,
            pos_index,
            price_ticks,
            close_cap,
            base_other_req,
        )
    }

    fn supports_next_margin_drop(&self) -> bool {
        self.counts
            .supports_next_margin_drop
            .set(self.counts.supports_next_margin_drop.get() + 1);
        self.inner.supports_next_margin_drop()
    }

    fn next_margin_drop_k(
        &self,
        pos: &PositionSnapshot,
        target: CloseoutTarget,
        cur_k: u64,
        max_k: u64,
    ) -> Option<u64> {
        self.counts
            .next_margin_drop_k
            .set(self.counts.next_margin_drop_k.get() + 1);
        self.inner.next_margin_drop_k(pos, target, cur_k, max_k)
    }

    fn single_leg_linear_margin_rate(
        &self,
        instrument_id: u64,
        target: CloseoutTarget,
    ) -> Option<(u128, u128)> {
        self.counts
            .single_leg_linear_margin_rate
            .set(self.counts.single_leg_linear_margin_rate.get() + 1);
        self.inner
            .single_leg_linear_margin_rate(instrument_id, target)
    }
}

fn lvl(price_ticks: u128, qty_lots: u64) -> LiquidityLevel {
    LiquidityLevel {
        price_ticks,
        qty_lots,
    }
}

fn linear_model(im_num: i128, mm_num: i128, rate_den: i128) -> PerPositionLinearModel {
    PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: im_num,
            mm_rate_num: mm_num,
            rate_den,
        },
    )
    .unwrap()
}

fn make_pos(instrument_id: u64, quantity_lots: i64, mark_ticks: u128) -> PositionSnapshot {
    let abs_notional = i128::from(quantity_lots.unsigned_abs()) * (mark_ticks as i128);
    PositionSnapshot {
        instrument_id,
        quantity_lots,
        mark_price_ticks: mark_ticks,
        index_price_ticks: mark_ticks,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: abs_notional / 10,
        maintenance_margin: abs_notional / 20,
        estimated_cash_release_per_lot: 0,
        delta_notional: i128::from(quantity_lots) * (mark_ticks as i128),
        estimated_slippage_bps: 0,
    }
}

fn make_cfg(policy: CloseoutPolicy) -> CloseoutConfig {
    CloseoutConfig {
        policy,
        reference_mode: ReferencePriceMode::Mark,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 64,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 64,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    }
}

#[test]
fn issue_139_exact_evidence_ten_lot_full_flatten_zero_margin_calls() {
    // Unhealthy account with known marks, 10-lot long position, FullFlatten, no waterfall.
    // Book has 6 lots @ 99 and 4 lots @ 98 (mark = 100, fee = 0):
    //   fill 6 @ 99 -> delta_col = -6, delta_cash = -6
    //   fill 4 @ 98 -> delta_col = -8, delta_cash = -8
    // Total: delta_cash = -14, delta_col = -14.
    let model = CountingMarginModel::new(linear_model(10, 5, 100));
    let book = MultiBook {
        sell: vec![(1, vec![lvl(99, 6), lvl(98, 4)])],
        buy: vec![],
    };
    let snap = AccountSnapshot::new(100, 40, 40, 100, 50);
    let positions = [make_pos(1, 10, 100)];
    let cfg = make_cfg(CloseoutPolicy::FullFlatten);
    let mut scratch = LiquidationScratch::with_capacity(8, 16, 4);

    let plan = plan_closeout_with_scratch(
        77,
        42,
        10,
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

    model
        .counts
        .assert_all_zero("issue_139_exact_evidence_ten_lot_full_flatten");
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan.evals_used, 0);
    assert_eq!(plan.projected_remaining_positions, 0);
    assert_eq!(plan.projected_cash, 100 - 14);
    assert_eq!(plan.projected_collateral, 40 - 6 - 8);
    assert_eq!(plan.projected_deficit, 0);
    assert_eq!(plan.intents_count, 2);
    assert_eq!(
        scratch.intents_buf.as_slice(),
        &[
            LiquidationIntent::SubmitCloseOrder {
                intent_id: 1,
                account: 42,
                instrument_id: 1,
                is_sell: true,
                qty_lots: 6,
                limit_ticks: 99,
                tif: CloseTimeInForce::Ioc,
                reduce_only: true,
            },
            LiquidationIntent::SubmitCloseOrder {
                intent_id: 2,
                account: 42,
                instrument_id: 1,
                is_sell: true,
                qty_lots: 4,
                limit_ticks: 98,
                tif: CloseTimeInForce::Ioc,
                reduce_only: true,
            },
        ]
    );
}

#[test]
fn issue_139_full_flatten_with_cash_only_collateral_waterfall_zero_margin_calls() {
    // Negative cash (-500) and negative collateral (-100), marks_known = true.
    // Stage 2 collateral waterfall covers cash_gap = 500 and mm_gap = 0 - (-100) = 100
    // by selling 5 lots of non-credited spot collateral 999 @ 100 (raising +500 cash, +500 col).
    // Stage 3 FullFlatten closes the 10-lot long @ 99 (6 lots) and 98 (4 lots), delta_cash = -14,
    // delta_col = -14.
    let model = CountingMarginModel::new(linear_model(10, 5, 100));
    let book = MultiBook {
        sell: vec![(999, vec![lvl(100, 10)]), (1, vec![lvl(99, 6), lvl(98, 4)])],
        buy: vec![],
    };
    let collateral_priorities = [CollateralPriority {
        asset_id: 999,
        available_lots: 10,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 100,
        mark_price_ticks: 100,
        tick_size: 1,
        credited_collateral_per_lot: 0,
        max_slippage_num: 10,
        max_slippage_den: 100,
        reference_mode: ReferencePriceMode::Index,
    }];
    let snap = AccountSnapshot::new(-500, -100, -100, 100, 50);
    let positions = [make_pos(1, 10, 100)];
    let cfg = make_cfg(CloseoutPolicy::FullFlatten);
    let mut scratch = LiquidationScratch::with_capacity(8, 16, 4);

    let plan = plan_closeout_with_scratch(
        78,
        42,
        11,
        0,
        &snap,
        None,
        &positions,
        &collateral_priorities,
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();

    model
        .counts
        .assert_all_zero("full_flatten_with_cash_only_collateral_waterfall");
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan.evals_used, 0);
    assert_eq!(plan.projected_remaining_positions, 0);
    // Stage 2: cash -500 + 500 = 0, col -100 + 500 = 400, eq -100 + 500 = 400
    // Stage 3: cash 0 - 14 = -14, col 400 - 14 = 386, eq 400 - 14 = 386
    assert_eq!(plan.projected_cash, -14);
    assert_eq!(plan.projected_collateral, 386);
    assert_eq!(plan.projected_deficit, 0);
    assert_eq!(plan.intents_count, 3);
    assert_eq!(
        scratch.intents_buf.as_slice(),
        &[
            LiquidationIntent::SubmitSpotCollateralSale {
                intent_id: 1,
                account: 42,
                asset: 999,
                qty_lots: 5,
                limit_ticks: 100,
            },
            LiquidationIntent::SubmitCloseOrder {
                intent_id: 2,
                account: 42,
                instrument_id: 1,
                is_sell: true,
                qty_lots: 6,
                limit_ticks: 99,
                tif: CloseTimeInForce::Ioc,
                reduce_only: true,
            },
            LiquidationIntent::SubmitCloseOrder {
                intent_id: 3,
                account: 42,
                instrument_id: 1,
                is_sell: true,
                qty_lots: 4,
                limit_ticks: 98,
                tif: CloseTimeInForce::Ioc,
                reduce_only: true,
            },
        ]
    );

    // Also verify cash-only waterfall gap (cash < 0, collateral >= 0, mm_gap == 0 on Flat).
    model.counts.reset();
    let cash_only_snap = AccountSnapshot::new(-300, 10, 10, 100, 50);
    let cash_only_plan = plan_closeout_with_scratch(
        79,
        42,
        12,
        0,
        &cash_only_snap,
        None,
        &positions,
        &collateral_priorities,
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    model
        .counts
        .assert_all_zero("full_flatten_cash_only_gap_waterfall");
    assert_eq!(cash_only_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(cash_only_plan.evals_used, 0);
    assert_eq!(cash_only_plan.projected_remaining_positions, 0);
    // Stage 2 sells 3 lots @ 100 (+300 cash, +300 col) -> cash 0, col 310, eq 310.
    // Stage 3 closes 10 lots (-14 cash, -14 col) -> cash -14, col 296, eq 296.
    assert_eq!(cash_only_plan.projected_cash, -14);
    assert_eq!(cash_only_plan.projected_collateral, 296);
    assert_eq!(cash_only_plan.projected_deficit, 0);
    assert_eq!(cash_only_plan.intents_count, 3);
    assert_eq!(
        scratch.intents_buf[0],
        LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 1,
            account: 42,
            asset: 999,
            qty_lots: 3,
            limit_ticks: 100,
        }
    );
}

#[test]
fn issue_139_other_flat_policies_zero_margin_calls_without_and_with_waterfall() {
    let model = CountingMarginModel::new(linear_model(10, 5, 100));
    let book = MultiBook {
        sell: vec![(999, vec![lvl(100, 10)]), (1, vec![lvl(99, 6), lvl(98, 4)])],
        buy: vec![(2, vec![lvl(201, 5), lvl(202, 5)])],
    };
    let collateral_priorities = [CollateralPriority {
        asset_id: 999,
        available_lots: 10,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 100,
        mark_price_ticks: 100,
        tick_size: 1,
        credited_collateral_per_lot: 0,
        max_slippage_num: 10,
        max_slippage_den: 100,
        reference_mode: ReferencePriceMode::Index,
    }];
    let positions = [make_pos(1, 10, 100), make_pos(2, -10, 200)];
    // Pos 1 (long 10 @ 100): sells 6 @ 99, 4 @ 98 -> cash -14, col -14
    // Pos 2 (short 10 @ 200): buys 5 @ 201, 5 @ 202 -> cash -15, col -15
    // Combined Stage 3 deltas: cash = -29, col = -29.
    let mut scratch = LiquidationScratch::with_capacity(8, 16, 4);

    let policies = [
        (
            "full_flatten",
            CloseoutPolicy::FullFlatten,
            vec![
                (1_u64, true, 6, 99),
                (1, true, 4, 98),
                (2, false, 5, 201),
                (2, false, 5, 202),
            ],
        ),
        (
            "stepped_largest_mm_flat",
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Flat,
            },
            // Pos 2 has MM=100, Pos 1 has MM=50 -> Pos 2 closed first.
            vec![
                (2_u64, false, 5, 201),
                (2, false, 5, 202),
                (1, true, 6, 99),
                (1, true, 4, 98),
            ],
        ),
        (
            "pro_rata_flat",
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Flat,
                non_monotone_grid_steps: 4,
            },
            vec![
                (1_u64, true, 6, 99),
                (1, true, 4, 98),
                (2, false, 5, 201),
                (2, false, 5, 202),
            ],
        ),
    ];

    for (name, policy, expected_close_orders) in policies {
        // Without waterfall
        model.counts.reset();
        let snap_no_wf = AccountSnapshot::new(2_500, 80, 80, 300, 150);
        let cfg = make_cfg(policy);
        let plan_no_wf = plan_closeout_with_scratch(
            1,
            10,
            1,
            0,
            &snap_no_wf,
            None,
            &positions,
            &[],
            &cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        model
            .counts
            .assert_all_zero(&format!("{name}_no_waterfall"));
        assert_eq!(plan_no_wf.outcome, CloseoutOutcome::TargetMet, "{name}");
        assert_eq!(plan_no_wf.evals_used, 0, "{name}");
        assert_eq!(plan_no_wf.projected_remaining_positions, 0, "{name}");
        assert_eq!(plan_no_wf.projected_cash, 2_500 - 29, "{name}");
        assert_eq!(plan_no_wf.projected_collateral, 80 - 29, "{name}");
        assert_eq!(plan_no_wf.projected_deficit, 0, "{name}");
        assert_eq!(
            plan_no_wf.intents_count,
            expected_close_orders.len(),
            "{name}"
        );
        for (idx, (intent, &(inst, is_sell, qty, px))) in scratch
            .intents_buf
            .iter()
            .zip(expected_close_orders.iter())
            .enumerate()
        {
            assert_eq!(
                *intent,
                LiquidationIntent::SubmitCloseOrder {
                    intent_id: (idx + 1) as u64,
                    account: 10,
                    instrument_id: inst,
                    is_sell,
                    qty_lots: qty,
                    limit_ticks: px,
                    tif: CloseTimeInForce::Ioc,
                    reduce_only: true,
                },
                "{name} intent {idx}"
            );
        }

        // With cash-only Stage 2 waterfall (cash = -300, col = -50 -> sells 3 lots @ 100)
        model.counts.reset();
        let snap_wf = AccountSnapshot::new(-300, -50, -50, 300, 150);
        let plan_wf = plan_closeout_with_scratch(
            2,
            10,
            2,
            0,
            &snap_wf,
            None,
            &positions,
            &collateral_priorities,
            &cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        model
            .counts
            .assert_all_zero(&format!("{name}_with_waterfall"));
        assert_eq!(plan_wf.outcome, CloseoutOutcome::TargetMet, "{name}_wf");
        assert_eq!(plan_wf.evals_used, 0, "{name}_wf");
        assert_eq!(plan_wf.projected_remaining_positions, 0, "{name}_wf");
        // Stage 2: cash -300 + 300 = 0, col -50 + 300 = 250, eq -50 + 300 = 250
        // Stage 3: cash -29, col 250 - 29 = 221, eq 250 - 29 = 221
        assert_eq!(plan_wf.projected_cash, -29, "{name}_wf");
        assert_eq!(plan_wf.projected_collateral, 221, "{name}_wf");
        assert_eq!(plan_wf.projected_deficit, 0, "{name}_wf");
        assert_eq!(
            plan_wf.intents_count,
            1 + expected_close_orders.len(),
            "{name}_wf"
        );
        assert_eq!(
            scratch.intents_buf[0],
            LiquidationIntent::SubmitSpotCollateralSale {
                intent_id: 1,
                account: 10,
                asset: 999,
                qty_lots: 3,
                limit_ticks: 100,
            },
            "{name}_wf waterfall intent"
        );
    }
}

#[test]
fn issue_139_partial_closeout_thin_book_flat_policies_zero_margin_calls() {
    let model = CountingMarginModel::new(linear_model(10, 5, 100));
    let book = MultiBook {
        // Only 6 lots available vs 10 open lots.
        sell: vec![(1, vec![lvl(99, 4), lvl(98, 2)])],
        buy: vec![],
    };
    let snap = AccountSnapshot::new(100, 40, 40, 100, 50);
    let positions = [make_pos(1, 10, 100)];
    let mut scratch = LiquidationScratch::with_capacity(8, 16, 4);

    for (name, policy) in [
        ("full_flatten", CloseoutPolicy::FullFlatten),
        (
            "stepped_flat",
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Flat,
            },
        ),
        (
            "pro_rata_flat",
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Flat,
                non_monotone_grid_steps: 4,
            },
        ),
    ] {
        model.counts.reset();
        let cfg = make_cfg(policy);
        let plan = plan_closeout_with_scratch(
            9,
            10,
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

        model.counts.assert_all_zero(&format!("{name}_partial"));
        assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout, "{name}");
        assert_eq!(plan.evals_used, 0, "{name}");
        assert_eq!(plan.projected_remaining_positions, 1, "{name}");
        // 4 @ 99 (cash -4, col -4) + 2 @ 98 (cash -4, col -4) => cash -8, col -8
        assert_eq!(plan.projected_cash, 100 - 8, "{name}");
        assert_eq!(plan.projected_collateral, 40 - 8, "{name}");
        assert_eq!(plan.projected_deficit, 0, "{name}");
        assert_eq!(plan.intents_count, 2, "{name}");
    }
}

#[test]
fn issue_139_phase_marks_and_empty_positions_flat_audit() {
    let model = CountingMarginModel::new(linear_model(10, 5, 100));
    let book = MultiBook {
        sell: vec![(1, vec![lvl(99, 10)])],
        buy: vec![],
    };
    let positions = [make_pos(1, 10, 100)];
    let mut scratch = LiquidationScratch::with_capacity(8, 16, 4);

    let policies = [
        ("full_flatten", CloseoutPolicy::FullFlatten),
        (
            "stepped_flat",
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Flat,
            },
        ),
        (
            "pro_rata_flat",
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Flat,
                non_monotone_grid_steps: 4,
            },
        ),
    ];

    for (name, policy) in policies {
        let cfg = make_cfg(policy);

        // 1. Healthy + Active => continues flattening, 0 margin calls.
        model.counts.reset();
        let healthy_snap = AccountSnapshot::new(1_000, 1_000, 1_000, 100, 50);
        let plan = plan_closeout_for_phase_with_scratch(
            1,
            10,
            1,
            0,
            &healthy_snap,
            None,
            LiquidationPhase::Active,
            &positions,
            &[],
            &cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        model
            .counts
            .assert_all_zero(&format!("{name}_healthy_active"));
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(plan.intents_count, 1);

        // 2. Healthy + Inactive => Recovered immediately, 0 margin calls.
        model.counts.reset();
        let plan = plan_closeout_for_phase_with_scratch(
            2,
            10,
            2,
            0,
            &healthy_snap,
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
        model
            .counts
            .assert_all_zero(&format!("{name}_healthy_inactive"));
        assert_eq!(plan.outcome, CloseoutOutcome::Recovered);
        assert_eq!(plan.intents_count, 0);

        // 3. Stale marks (marks_known = false) + Active => flattens anyway, 0 margin calls.
        model.counts.reset();
        let mut stale_snap = AccountSnapshot::new(1_000, 1_000, 1_000, 100, 50);
        stale_snap.marks_known = false;
        let plan = plan_closeout_for_phase_with_scratch(
            3,
            10,
            3,
            0,
            &stale_snap,
            None,
            LiquidationPhase::Active,
            &positions,
            &[],
            &cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        model
            .counts
            .assert_all_zero(&format!("{name}_stale_active"));
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(plan.intents_count, 1);

        // 4. Stale marks (marks_known = false) + Inactive (healthy-looking) => MarksUnknown, 0 calls.
        model.counts.reset();
        let plan = plan_closeout_for_phase_with_scratch(
            4,
            10,
            4,
            0,
            &stale_snap,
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
        model
            .counts
            .assert_all_zero(&format!("{name}_stale_inactive"));
        assert_eq!(plan.outcome, CloseoutOutcome::MarksUnknown);
        assert_eq!(plan.intents_count, 0);

        // 5. Empty positions (unhealthy negative cash, marks_known = true) => TargetMet, 0 calls.
        model.counts.reset();
        let empty_unhealthy = AccountSnapshot::new(-50, -50, -50, 0, 0);
        let plan = plan_closeout_for_phase_with_scratch(
            5,
            10,
            5,
            0,
            &empty_unhealthy,
            None,
            LiquidationPhase::Active,
            &[],
            &[],
            &cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        model.counts.assert_all_zero(&format!("{name}_empty"));
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(plan.intents_count, 0);
        assert_eq!(plan.projected_deficit, 50);
    }
}

#[test]
fn issue_139_large_64_position_portfolio_flat_vs_non_flat_margin_calls() {
    const N: usize = 64;
    let model = CountingMarginModel::new_quadratic(linear_model(10, 5, 100));
    let sell: Vec<(u64, Vec<LiquidityLevel>)> = (1..=N as u64)
        .map(|id| (id, vec![lvl(100, 10), lvl(99, 10)]))
        .collect();
    let book = MultiBook { sell, buy: vec![] };
    let positions: Vec<PositionSnapshot> = (1..=N as u64).map(|id| make_pos(id, 10, 100)).collect();
    let total_mm = (N as i128) * 50;
    let total_im = (N as i128) * 100;
    let snap = AccountSnapshot::new(100_000, total_mm / 2, total_mm / 2, total_im, total_mm);
    let mut scratch = LiquidationScratch::with_capacity(N, N * 2, 4);

    // All three Flat policies must make 0 MarginModel calls on 64 positions.
    for (name, policy) in [
        ("full_flatten_64", CloseoutPolicy::FullFlatten),
        (
            "stepped_flat_64",
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Flat,
            },
        ),
        (
            "pro_rata_flat_64",
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Flat,
                non_monotone_grid_steps: 4,
            },
        ),
    ] {
        model.counts.reset();
        let cfg = make_cfg(policy);
        let plan = plan_closeout_with_scratch(
            10,
            7,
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
        model.counts.assert_all_zero(name);
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "{name}");
        assert_eq!(plan.intents_count, N, "{name}");
        assert_eq!(plan.projected_remaining_positions, 0, "{name}");
        assert_eq!(plan.evals_used, 0, "{name}");
    }

    // Non-Flat targets (Maintenance and Initial) MUST still invoke model.margin_for.
    for (name, policy) in [
        (
            "stepped_maint_64",
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
        ),
        (
            "stepped_initial_64",
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Initial,
            },
        ),
        (
            "pro_rata_maint_64",
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Maintenance,
                non_monotone_grid_steps: 4,
            },
        ),
        (
            "pro_rata_initial_64",
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Initial,
                non_monotone_grid_steps: 4,
            },
        ),
    ] {
        model.counts.reset();
        let cfg = make_cfg(policy);
        let plan = plan_closeout_with_scratch(
            11,
            7,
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
        assert!(
            model.counts.margin_for.get() >= 1,
            "{name}: expected at least 1 margin_for call, got 0"
        );
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "{name}");
    }
}
