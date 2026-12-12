//! Regression tests for Round-3 closeout & digest performance and liveness fixes:
//! - #18 (R3-P1): `&M` / `Box<M>` blanket `MarginModel` delegations and `SingleLegCloseAtIndex`
//!   so wrapping models keep `O(1)` position-indexed lookups instead of `O(P^2 * L)` scans.
//! - #43 (N-1): `BoundedStep` / `NonIncreasing` step certificate skips provably non-curing
//!   levels in `SteppedBookSweep` with 0 search evals instead of hitting `BudgetExhausted`.
//! - #46 (N-4): word-wise `position_digest` and moving `margin_for` after the `Healthy` early return.
//! - #47 (N-5): position-wide `single_leg_step_certificate` across `[worst_px, best_px]` and
//!   `NonIncreasing` at `levels[0]` without double-computing `single_leg_margin_step_bounds`.

#![allow(clippy::too_many_arguments)]

use std::cell::Cell;

use liquidation_rs::traits::SingleLegStepCertificate;
use liquidation_rs::{
    AccountHealth, AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig,
    CloseoutOrdering, CloseoutOutcome, CloseoutPolicy, CloseoutTarget, InstrumentMarginProfile,
    LinearInstrumentRates, LiquidationError, LiquidationIntent, LiquidationScratch, LiquidityLevel,
    MarginModel, MonotonicityGuarantee, MonotonicityQuery, PerPositionLinearModel,
    PositionSnapshot, PredicateContext, ReferencePriceMode, assess_health,
    plan_closeout_with_scratch, position_digest,
};

struct MapBook {
    sell: Vec<(u64, Vec<LiquidityLevel>)>,
    buy: Vec<(u64, Vec<LiquidityLevel>)>,
}

impl BookLiquidityView for MapBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        let map = if is_sell_close { &self.sell } else { &self.buy };
        map.iter()
            .find(|(id, _)| *id == instrument_id)
            .map_or(&[], |(_, l)| l.as_slice())
    }
}

struct SharedBook {
    sell: Vec<LiquidityLevel>,
    buy: Vec<LiquidityLevel>,
}

impl BookLiquidityView for SharedBook {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if is_sell_close { &self.sell } else { &self.buy }
    }
}

fn model(mm: i128, im: i128, den: i128) -> PerPositionLinearModel {
    PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: im,
            mm_rate_num: mm,
            rate_den: den,
        },
    )
    .unwrap()
}

fn pos(instrument_id: u64, qty: i64, mark: u128) -> PositionSnapshot {
    PositionSnapshot {
        instrument_id,
        quantity_lots: qty,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: i128::from(qty.unsigned_abs()) * (mark as i128) * 10 / 100,
        maintenance_margin: i128::from(qty.unsigned_abs()) * (mark as i128) * 5 / 100,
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

fn cfg(policy: CloseoutPolicy, evals: u32, fallback: bool, fee_num: i128) -> CloseoutConfig {
    CloseoutConfig {
        policy,
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 10,
        taker_fee_num: fee_num,
        taker_fee_den: 10_000,
        max_search_evals: evals,
        allow_non_monotone_fallback: fallback,
        tif: CloseTimeInForce::Ioc,
    }
}

fn sweep(target: CloseoutTarget) -> CloseoutPolicy {
    CloseoutPolicy::SteppedBookSweep {
        ordering: CloseoutOrdering::LargestMaintenance,
        target,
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

fn total_lots(scratch: &LiquidationScratch) -> u64 {
    close_orders(scratch).into_iter().map(|(_, q, _)| q).sum()
}

struct CountingCertModel {
    inner: PerPositionLinearModel,
    margin_for_calls: Cell<u64>,
    monotone_domain_calls: Cell<u64>,
    indexed_mono_calls: Cell<u64>,
    margin_only_calls: Cell<u64>,
    step_cert_calls: Cell<u64>,
}

impl CountingCertModel {
    fn new(inner: PerPositionLinearModel) -> Self {
        Self {
            inner,
            margin_for_calls: Cell::new(0),
            monotone_domain_calls: Cell::new(0),
            indexed_mono_calls: Cell::new(0),
            margin_only_calls: Cell::new(0),
            step_cert_calls: Cell::new(0),
        }
    }
}

impl MarginModel for CountingCertModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.margin_for_calls.set(self.margin_for_calls.get() + 1);
        self.inner.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.inner.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.monotone_domain_calls
            .set(self.monotone_domain_calls.get() + 1);
        self.inner.monotone_domain(ctx)
    }

    fn single_leg_monotone_for_position(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        price_ticks: u128,
        level_lots: u64,
    ) -> MonotonicityGuarantee {
        self.indexed_mono_calls
            .set(self.indexed_mono_calls.get() + 1);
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
        self.margin_only_calls.set(self.margin_only_calls.get() + 1);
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
fn issue_18_blanket_ref_and_box_delegation_and_round1_wrapper_o1_lookup() {
    let m = model(10, 20, 100);
    let snap = AccountSnapshot::new(1_000_000_000, -1_000_000, -1_000_000, 0, 0);
    let book = SharedBook {
        sell: (0..10).map(|i| lvl(100 - (i as u128 / 2), 2)).collect(),
        buy: vec![],
    };

    // 1. Blanket impls for `&M`, `Box<M>`, `&dyn MarginModel`, and `Box<dyn MarginModel>` forward
    // all optional hooks including `is_additive_per_position` and `single_leg_step_certificate`.
    let positions: Vec<PositionSnapshot> = (1..=64).map(|id| pos(id, 20, 100)).collect();
    let mut s_ref = LiquidationScratch::with_capacity(64, 1_024, 16);
    let mut s_box = LiquidationScratch::with_capacity(64, 1_024, 16);
    let mut s_dyn = LiquidationScratch::with_capacity(64, 1_024, 16);
    let c = cfg(sweep(CloseoutTarget::Maintenance), u32::MAX, false, 5);

    let c_ref = CountingCertModel::new(m.clone());
    let ref_wrapper: &CountingCertModel = &c_ref;
    let p_ref = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &c,
        &ref_wrapper,
        &book,
        &mut s_ref,
    )
    .unwrap();
    assert_eq!(c_ref.margin_for_calls.get(), 1);
    assert_eq!(c_ref.step_cert_calls.get(), 64);
    assert_eq!(c_ref.monotone_domain_calls.get(), 0);

    let box_wrapper: Box<CountingCertModel> = Box::new(CountingCertModel::new(m.clone()));
    let p_box = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &c,
        &box_wrapper,
        &book,
        &mut s_box,
    )
    .unwrap();
    assert_eq!(box_wrapper.margin_for_calls.get(), 1);
    assert_eq!(box_wrapper.step_cert_calls.get(), 64);
    assert_eq!(p_ref, p_box);
    assert_eq!(close_orders(&s_ref), close_orders(&s_box));

    let dyn_ref: &dyn MarginModel = &m;
    let p_dyn_ref = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &c,
        dyn_ref,
        &book,
        &mut s_dyn,
    )
    .unwrap();
    assert_eq!(p_dyn_ref, p_ref);

    let dyn_box: Box<dyn MarginModel> = Box::new(m.clone());
    let p_dyn_box = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &c,
        &dyn_box,
        &book,
        &mut s_dyn,
    )
    .unwrap();
    assert_eq!(p_dyn_box, p_ref);

    // 2. Round-1 style wrapper (does NOT override round-2/3 hooks) still gets O(1) indexed
    // lookup via `MonotonicityQuery::SingleLegCloseAtIndex`, disambiguating duplicate rows.
    struct Round1Wrapper {
        inner: PerPositionLinearModel,
        monotone_calls: Cell<u64>,
        margin_for_calls: Cell<u64>,
    }
    impl MarginModel for Round1Wrapper {
        fn margin_for(
            &self,
            positions: &[PositionSnapshot],
        ) -> Result<(i128, i128), LiquidationError> {
            self.margin_for_calls.set(self.margin_for_calls.get() + 1);
            self.inner.margin_for(positions)
        }
        fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
            self.inner.profile(instrument_id)
        }
        fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
            self.monotone_calls.set(self.monotone_calls.get() + 1);
            // Verify `SingleLegCloseAtIndex` is supplied rather than `SingleLegClose`.
            assert!(matches!(
                ctx.query,
                MonotonicityQuery::SingleLegCloseAtIndex { .. }
            ));
            self.inner.monotone_domain(ctx)
        }
        fn is_additive_per_position(&self) -> bool {
            true
        }
        fn position_margin(
            &self,
            pos: &PositionSnapshot,
        ) -> Result<(i128, i128), LiquidationError> {
            self.inner.position_margin(pos)
        }
        fn position_maintenance_margin(
            &self,
            pos: &PositionSnapshot,
        ) -> Result<i128, LiquidationError> {
            self.inner.position_maintenance_margin(pos)
        }
    }

    let mut row0_zero = pos(7, 0, 100);
    row0_zero.quantity_lots = 0;
    let row1_open = pos(7, 20, 100);
    let r1 = Round1Wrapper {
        inner: m,
        monotone_calls: Cell::new(0),
        margin_for_calls: Cell::new(0),
    };
    let mut s_r1 = LiquidationScratch::with_capacity(8, 64, 8);
    let plan_dup = plan_closeout_with_scratch(
        2,
        1,
        1,
        0,
        &snap,
        None,
        &[row0_zero, row1_open],
        &[],
        &c,
        &r1,
        &book,
        &mut s_r1,
    )
    .unwrap();
    assert_eq!(plan_dup.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(total_lots(&s_r1), 20);
    assert_eq!(r1.margin_for_calls.get(), 1);
    assert_eq!(r1.monotone_calls.get(), 10);
}

#[test]
fn issue_43_non_increasing_levels_skip_linear_scan_with_zero_evals() {
    // Exact scenario from #43 (N-1):
    // 5 long positions of 20,000 lots, mark = index = 10,000 ticks, mm = 1%, im = 2%,
    // taker fee = 5 bps, max slippage = 5%, book of 10 levels from 1.0% to 1.9% below mark,
    // 2,000 lots per level, allow_non_monotone_fallback = true.
    let m = model(1, 2, 100);
    let positions: Vec<PositionSnapshot> = (1..=5)
        .map(|id| {
            let mut p = pos(id, 20_000, 10_000);
            p.initial_margin = 4_000_000;
            p.maintenance_margin = 2_000_000;
            p
        })
        .collect();
    let (im0, mm0) = m.margin_for(&positions).unwrap();
    let snap = AccountSnapshot::new(0, mm0 - 5_000_000, mm0 - 5_000_000, im0, mm0);
    let non_mono_book = SharedBook {
        sell: (0..10)
            .map(|i| lvl(9_900 - (i as u128) * 10, 2_000))
            .collect(),
        buy: vec![],
    };
    let mut scratch = LiquidationScratch::with_capacity(16, 128, 16);

    for budget in [32_u32, 1_024, 1_000_000] {
        let plan = plan_closeout_with_scratch(
            1,
            42,
            1,
            0,
            &snap,
            None,
            &positions,
            &[],
            &cfg(sweep(CloseoutTarget::Maintenance), budget, true, 5),
            &m,
            &non_mono_book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
        assert_eq!(plan.intents_count, 50);
        assert_eq!(plan.evals_used, 0);
        assert_eq!(total_lots(&scratch), 100_000);
    }

    // Strict mode (allow_non_monotone_fallback = false) still rejects non-monotone levels.
    let strict = plan_closeout_with_scratch(
        2,
        42,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 32, false, 5),
        &m,
        &non_mono_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(strict.outcome, CloseoutOutcome::UnsupportedNonMonotone);
    assert_eq!(strict.intents_count, 0);

    // Mixed book (0.1% to 1.0% below mark: first 9 levels monotone, 10th level non-increasing):
    // 1,000 lots per level with budget 32 completes all 50 intents with 0 search evals.
    let mixed_book = SharedBook {
        sell: (1..=10)
            .map(|i| lvl(10_000 - (i as u128) * 10, 1_000))
            .collect(),
        buy: vec![],
    };
    let mixed_plan = plan_closeout_with_scratch(
        3,
        42,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 32, true, 5),
        &m,
        &mixed_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(mixed_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(mixed_plan.intents_count, 50);
    assert_eq!(mixed_plan.evals_used, 0);
    assert_eq!(total_lots(&scratch), 50_000);

    // Symmetric short positions on non-increasing ask levels (1.0% to 1.9% above mark).
    let short_positions: Vec<PositionSnapshot> = (1..=5)
        .map(|id| {
            let mut p = pos(id, -20_000, 10_000);
            p.initial_margin = 4_000_000;
            p.maintenance_margin = 2_000_000;
            p
        })
        .collect();
    let ask_book = SharedBook {
        sell: vec![],
        buy: (0..10)
            .map(|i| lvl(10_100 + (i as u128) * 10, 2_000))
            .collect(),
    };
    let short_plan = plan_closeout_with_scratch(
        4,
        42,
        1,
        0,
        &snap,
        None,
        &short_positions,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 32, true, 5),
        &m,
        &ask_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(short_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(short_plan.intents_count, 50);
    assert_eq!(short_plan.evals_used, 0);
    assert_eq!(total_lots(&scratch), 100_000);

    // Positive-slope BoundedStep check: max_net_margin_step > 0, but close_cap * max_net < gap.
    // At price = 9,990 (slip 10), mm = 1% (rel 100), fee = 5 bps (~5): max_net = +85/lot.
    // With gap = 1_000_000 and level of 5,000 lots (5,000 * 85 = 425,000 < 1,000,000), skip scan!
    let gap_book = SharedBook {
        sell: vec![lvl(9_990, 5_000)],
        buy: vec![],
    };
    let mut small_cash_pos = pos(1, 5_000, 10_000);
    small_cash_pos.estimated_cash_release_per_lot = 100; // forces cash_delta > 0 (not MarginOnly)
    let gap_snap = AccountSnapshot::new(0, -900_000, -900_000, 1_000_000, 500_000);
    let gap_plan = plan_closeout_with_scratch(
        5,
        42,
        1,
        0,
        &gap_snap,
        None,
        &[small_cash_pos],
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 32, true, 5),
        &m,
        &gap_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(gap_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(gap_plan.evals_used, 0);
    assert_eq!(total_lots(&scratch), 5_000);
}

#[test]
fn issue_46_word_wise_digest_and_healthy_skips_margin_for() {
    // 1. Healthy early return never calls `margin_for`.
    struct PanicOnMarginFor(PerPositionLinearModel);
    impl MarginModel for PanicOnMarginFor {
        fn margin_for(
            &self,
            _positions: &[PositionSnapshot],
        ) -> Result<(i128, i128), LiquidationError> {
            panic!("margin_for must not be called for Healthy accounts");
        }
        fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
            self.0.profile(instrument_id)
        }
        fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
            self.0.monotone_domain(ctx)
        }
    }

    let inner = model(5, 10, 100);
    let positions: Vec<PositionSnapshot> = (1..=128).map(|id| pos(id, 10, 100)).collect();
    let healthy_snap = AccountSnapshot::new(10_000, 100_000, 100_000, 20_000, 10_000);
    assert_eq!(assess_health(&healthy_snap, None), AccountHealth::Healthy);
    let book = SharedBook {
        sell: vec![lvl(100, 1_000)],
        buy: vec![],
    };
    let mut scratch = LiquidationScratch::with_capacity(256, 256, 16);
    let guard = PanicOnMarginFor(inner);

    for policy in [
        CloseoutPolicy::FullFlatten,
        sweep(CloseoutTarget::Maintenance),
        sweep(CloseoutTarget::Initial),
        sweep(CloseoutTarget::Flat),
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 4,
        },
    ] {
        let plan = plan_closeout_with_scratch(
            1,
            99,
            10,
            0,
            &healthy_snap,
            None,
            &positions,
            &[],
            &cfg(policy, 32, true, 5),
            &guard,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::Recovered);
        assert_eq!(plan.intents_count, 0);
        assert_eq!(plan.projected_remaining_positions, 128);
        assert_eq!(
            plan.header.expected_position_digest,
            position_digest(&positions)
        );
    }

    // 2. Word-wise `position_digest` is deterministic and sensitive to id, qty, sign, and order.
    let base = [pos(1, 10, 100), pos(2, -20, 200)];
    let d_base = position_digest(&base);
    assert_eq!(d_base, position_digest(&base));
    assert_ne!(position_digest(&[]), d_base);

    let mut diff_high_bit = base;
    diff_high_bit[1].quantity_lots ^= 1_i64 << 62;
    assert_ne!(position_digest(&diff_high_bit), d_base);

    let mut diff_sign = base;
    diff_sign[0].quantity_lots = -10;
    assert_ne!(position_digest(&diff_sign), d_base);

    let mut diff_id = base;
    diff_id[0].instrument_id = 3;
    assert_ne!(position_digest(&diff_id), d_base);

    let swapped = [base[1], base[0]];
    assert_ne!(position_digest(&swapped), d_base);
}

#[test]
fn issue_47_position_wide_certificate_and_no_double_step_bounds() {
    let book = SharedBook {
        sell: (0..10).map(|i| lvl(100 - (i as u128 / 2), 2)).collect(),
        buy: vec![],
    };
    let snap = AccountSnapshot::new(1_000_000_000, -1_000_000, -1_000_000, 0, 0);
    let positions: Vec<PositionSnapshot> = (1..=200).map(|id| pos(id, 20, 100)).collect();
    let mut scratch = LiquidationScratch::with_capacity(256, 4_096, 16);

    // Case A: slippage_limit_ticks (95) itself is PredicateMonotone (mm = 10%, max_slip = 5%, fee = 5 bps).
    // Expects exactly 1 `single_leg_step_certificate` call per position (200 total for 2,000 levels).
    let counting_a = CountingCertModel::new(model(10, 20, 100));
    let plan_a = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), u32::MAX, false, 5),
        &counting_a,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_a.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_a.intents_count, 2_000);
    assert_eq!(counting_a.step_cert_calls.get(), 200);
    assert_eq!(counting_a.indexed_mono_calls.get(), 0);
    assert_eq!(counting_a.margin_only_calls.get(), 0);
    assert_eq!(counting_a.monotone_domain_calls.get(), 0);

    // Case B: slippage_limit_ticks (95) fails (5% + 5 bps > 5%), while visible band [96, 100] passes.
    // Expects 2 calls per position (400 total vs 2,000 per-level calls).
    let counting_b = CountingCertModel::new(model(5, 10, 100));
    let plan_b = plan_closeout_with_scratch(
        2,
        1,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), u32::MAX, false, 5),
        &counting_b,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_b.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_b.intents_count, 2_000);
    assert_eq!(counting_b.step_cert_calls.get(), 400);
    assert_eq!(counting_b.indexed_mono_calls.get(), 0);
    assert_eq!(counting_b.margin_only_calls.get(), 0);

    // Case C: NonIncreasing book (#43) with fallback enabled: 2 cert calls per position (limit + visible band),
    // 0 per-level cert calls across 10 levels, 0 margin_only calls, 0 search evals.
    let counting_c = CountingCertModel::new(model(1, 2, 100));
    let non_inc_book = SharedBook {
        sell: (0..10).map(|i| lvl(99 - i as u128, 2)).collect(),
        buy: vec![],
    };
    let mut cfg_c = cfg(sweep(CloseoutTarget::Maintenance), 32, true, 5);
    cfg_c.max_slippage_num = 15;
    let plan_c = plan_closeout_with_scratch(
        3,
        1,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg_c,
        &counting_c,
        &non_inc_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_c.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_c.intents_count, 2_000);
    assert_eq!(plan_c.evals_used, 0);
    assert_eq!(counting_c.step_cert_calls.get(), 400);
    assert_eq!(counting_c.indexed_mono_calls.get(), 0);
    assert_eq!(counting_c.margin_only_calls.get(), 0);

    // Case D: Adversarial non-monotone rounding counterexample (u = 1, d = 3, mark = 3, fn = 1, fd = 4,
    // cash = 0, limit = 3, levels[0] = 4): limit = 3 passes `max_cash <= 0 && cash + k1 < 0`,
    // whereas exec = 4 has col = [-1, -1, 0, -1] (cures at k = 3, fails at k = 4).
    // Position-wide range check across [3, 4] must catch this and find the true minimal cure k = 3.
    let adv_m = model(1, 1, 1);
    let mut adv_pos = pos(1, 4, 3);
    adv_pos.contract_num = 1;
    adv_pos.contract_den = 3;
    let (im0, mm0) = adv_m.margin_for(&[adv_pos]).unwrap(); // ceil(ceil(4*3/3) * 1/1) = 4
    // At k = 3, remaining qty = 1 -> mm(1) = ceil(ceil(3/3)*1/1) = 1; col(3) = 0; so start col = 1.
    let adv_snap = AccountSnapshot::new(0, 1, 1, im0, mm0);
    let adv_book = SharedBook {
        sell: vec![lvl(4, 4)],
        buy: vec![],
    };
    let mut adv_cfg = cfg(sweep(CloseoutTarget::Maintenance), 64, true, 1);
    adv_cfg.taker_fee_den = 4;
    adv_cfg.max_slippage_num = 0; // limit = 3
    let adv_plan = plan_closeout_with_scratch(
        4,
        1,
        1,
        0,
        &adv_snap,
        None,
        &[adv_pos],
        &[],
        &adv_cfg,
        &adv_m,
        &adv_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(adv_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(1, 3, 4)]);
}

#[test]
fn issue_43_and_47_randomized_fallback_differential_vs_brute_force() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn range(&mut self, lo: u64, hi: u64) -> u64 {
            lo + self.next() % (hi - lo + 1)
        }
        fn irange(&mut self, lo: i64, hi: i64) -> i64 {
            lo + (self.next() % (hi - lo + 1) as u64) as i64
        }
    }
    fn fdiv(a: i128, b: i128) -> i128 {
        a.div_euclid(b)
    }
    fn cdiv(a: i128, b: i128) -> i128 {
        -((-a).div_euclid(b))
    }
    fn deltas(
        p: &PositionSnapshot,
        k: i128,
        exec: i128,
        fee_num: i128,
        fee_den: i128,
    ) -> (i128, i128) {
        let units = k * i128::from(p.lot_size);
        let gross = (units * p.contract_num * exec) / p.contract_den;
        let fee = cdiv(gross * fee_num, fee_den);
        let mark = p.mark_price_ticks as i128;
        let diff = if p.quantity_lots > 0 {
            exec - mark
        } else {
            mark - exec
        };
        let pnl = fdiv(units * p.contract_num * diff, p.contract_den);
        let col = pnl - fee;
        (k * p.estimated_cash_release_per_lot + col, col)
    }

    let mut rng = Rng(0xCAFE_BABE_1234_5678);
    let mut scratch = LiquidationScratch::default();
    let mut checked = 0_u32;

    for iter in 0..4_000_u64 {
        let mm_num = rng.range(1, 5) as i128;
        let m = model(mm_num, mm_num * 2, 100);
        let npos = rng.range(1, 3) as usize;
        let mut positions = Vec::new();
        let mut sell = Vec::new();
        let mut buy = Vec::new();
        for i in 0..npos {
            let mark = rng.range(50, 500) as u128;
            let qty = rng.irange(1, 60) * if rng.next().is_multiple_of(3) { -1 } else { 1 };
            let (cn, cd) = [(1, 1), (1, 3), (3, 2), (7, 100)][(rng.next() % 4) as usize];
            let p = PositionSnapshot {
                instrument_id: 10 + i as u64,
                quantity_lots: qty,
                mark_price_ticks: mark,
                index_price_ticks: (mark as i64 + rng.irange(-2, 2)) as u128,
                tick_size: 1,
                contract_num: cn,
                contract_den: cd,
                lot_size: [1_u64, 3, 10][(rng.next() % 3) as usize],
                initial_margin: 0,
                maintenance_margin: rng.range(0, 3) as i128,
                estimated_cash_release_per_lot: rng.irange(-3, 3) as i128,
                delta_notional: 0,
                estimated_slippage_bps: 0,
            };
            let mut levels = Vec::new();
            let mut px = mark as i64 + rng.irange(-5, 5);
            let nlevels = rng.range(1, 5);
            for _ in 0..nlevels {
                // Include occasional unsorted levels to exercise `in_cert_band` guard.
                let step = rng.irange(-1, 5);
                if qty > 0 {
                    px -= step;
                } else {
                    px += step;
                }
                levels.push(lvl(px.max(1) as u128, rng.range(0, 40)));
            }
            if qty > 0 {
                sell.push((p.instrument_id, levels));
            } else {
                buy.push((p.instrument_id, levels));
            }
            positions.push(p);
        }
        let book = MapBook { sell, buy };
        let target = if rng.next().is_multiple_of(3) {
            CloseoutTarget::Initial
        } else {
            CloseoutTarget::Maintenance
        };
        let (im0, mm0) = m.margin_for(&positions).unwrap();
        let tgt0 = if target == CloseoutTarget::Initial {
            im0
        } else {
            mm0
        };
        let col0 = tgt0 - rng.range(1, 200) as i128;
        let cash0 = rng.irange(-60, 800) as i128;
        let snap = AccountSnapshot::new(cash0, col0, col0, im0, mm0);
        let fee_num = rng.range(0, 80) as i128;
        let mut c = cfg(sweep(target), 1_000_000, true, fee_num);
        c.max_slippage_num = 15;

        let plan = plan_closeout_with_scratch(
            iter,
            7,
            1,
            0,
            &snap,
            None,
            &positions,
            &[],
            &c,
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        if plan.outcome == CloseoutOutcome::Recovered {
            continue;
        }
        checked += 1;
        let orders = close_orders(&scratch);

        // Brute-force reference sweep.
        let mut ps = positions.clone();
        let (mut cash, mut col) = (cash0, col0);
        let mut b_orders = Vec::new();
        let mut order: Vec<usize> = (0..ps.len())
            .filter(|&i| ps[i].quantity_lots != 0)
            .collect();
        order.sort_by(|&a, &b| {
            ps[b]
                .maintenance_margin
                .cmp(&ps[a].maintenance_margin)
                .then(ps[a].instrument_id.cmp(&ps[b].instrument_id))
        });
        let mut b_out = CloseoutOutcome::PartialCloseout;
        'outer: for idx in order {
            let p0 = ps[idx];
            let is_sell = p0.quantity_lots > 0;
            let refp = p0.index_price_ticks as i128;
            let (sn, sd) = (c.max_slippage_num as i128, c.max_slippage_den as i128);
            let limit = if is_sell {
                cdiv(refp * (sd - sn), sd)
            } else {
                fdiv(refp * (sd + sn), sd)
            };
            let levels = book.opposite_levels(p0.instrument_id, is_sell);
            let mut rem = p0.quantity_lots.unsigned_abs();
            for l in levels.iter().take(c.max_levels) {
                let px = l.price_ticks as i128;
                let within = if is_sell { px >= limit } else { px <= limit };
                if rem == 0 || !within {
                    break;
                }
                if l.qty_lots == 0 {
                    continue;
                }
                let cap = rem.min(l.qty_lots);
                let cur = ps[idx];
                for k in 1..=cap {
                    let (cd, cold) =
                        deltas(&cur, i128::from(k), px, c.taker_fee_num, c.taker_fee_den);
                    let mut trial = ps.clone();
                    trial[idx].quantity_lots = if is_sell {
                        cur.quantity_lots - k as i64
                    } else {
                        cur.quantity_lots + k as i64
                    };
                    let (im_t, mm_t) = m.margin_for(&trial).unwrap();
                    let req_t = if target == CloseoutTarget::Initial {
                        im_t
                    } else {
                        mm_t
                    };
                    if cash + cd >= 0 && col + cold >= req_t {
                        b_orders.push((p0.instrument_id, k, l.price_ticks));
                        cash += cd;
                        col += cold;
                        b_out = CloseoutOutcome::TargetMet;
                        break 'outer;
                    }
                }
                let (cd, cold) =
                    deltas(&cur, i128::from(cap), px, c.taker_fee_num, c.taker_fee_den);
                cash += cd;
                col += cold;
                ps[idx].quantity_lots = if is_sell {
                    cur.quantity_lots - cap as i64
                } else {
                    cur.quantity_lots + cap as i64
                };
                rem -= cap;
                b_orders.push((p0.instrument_id, cap, l.price_ticks));
            }
        }

        assert_eq!(plan.outcome, b_out, "iter={iter}");
        assert_eq!(orders, b_orders, "iter={iter}");
        assert_eq!(plan.projected_cash, cash, "iter={iter}");
        assert_eq!(plan.projected_collateral, col, "iter={iter}");
    }
    assert!(checked > 2_500);
}
