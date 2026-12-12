//! Regression tests for Round-2 closeout monotonicity, budget fallback, health recovery,
//! ordering validation, O(1) position indexing, and ProRata scratch scaling fixes:
//! - #4 (N1): trivially false cash leg monotonicity, O(log k) margin-only bisection, Stage-3
//!   progress preservation on budget exhaustion, and Stage-2 survival docs.
//! - #8 (N2): `best_verified_k` / `best_verified_alpha` fallback on mid-refinement budget expiry.
//! - #18 (R1): O(1) `MarginModel::single_leg_monotone_for_position` & duplicate instrument rows.
//! - #29 (N3): `Healthy && equity >= 0` always returns `Recovered` regardless of policy target.
//! - #30 (N4): reject `SteppedBookSweep { ordering: CloseoutOrdering::ProRata, .. }`.
//! - #32 (N2 perf): `ProRataPortfolio` scratch Vecs eliminate the 64-position cliff with 0 warm allocs.

#![allow(clippy::too_many_arguments)]

use std::cell::Cell;

use liquidation_rs::{
    AccountHealth, AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig,
    CloseoutOrdering, CloseoutOutcome, CloseoutPolicy, CloseoutTarget, CollateralPriority,
    InstrumentMarginProfile, LinearInstrumentRates, LiquidationError, LiquidationIntent,
    LiquidationPhase, LiquidationScratch, LiquidityLevel, MarginModel, MonotonicityGuarantee,
    MonotonicityQuery, PerPositionLinearModel, PositionSnapshot, PredicateContext,
    ReferencePriceMode, assess_health, plan_closeout_for_phase_with_scratch,
    plan_closeout_with_scratch,
};

struct Book {
    sell: Vec<(u64, Vec<LiquidityLevel>)>,
    buy: Vec<(u64, Vec<LiquidityLevel>)>,
}

impl BookLiquidityView for Book {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        let map = if is_sell_close { &self.sell } else { &self.buy };
        map.iter()
            .find(|(id, _)| *id == instrument_id)
            .map_or(&[], |(_, l)| l.as_slice())
    }
}

struct SharedBook {
    levels: Vec<LiquidityLevel>,
}

impl BookLiquidityView for SharedBook {
    fn opposite_levels(&self, _instrument_id: u64, _is_sell_close: bool) -> &[LiquidityLevel] {
        &self.levels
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

#[test]
fn issue_4_n1_negative_and_zero_cash_monotone_and_margin_only_bisection() {
    let m = model(5, 10, 100);
    let positions = [pos(1, 1_000, 100)];

    // Scenario A (Bankrupt: cash = -1, fee = 5 bps at mark): cash leg is strictly false across
    // the entire level 1..=1000, so PredicateMonotone holds and takes the level in 0 evals.
    let bankrupt = AccountSnapshot::new(-1, 3_000, 3_000, 10_000, 5_000);
    assert_eq!(assess_health(&bankrupt, None), AccountHealth::Bankrupt);
    let book_mark = Book {
        sell: vec![(1, vec![lvl(100, 1_000)])],
        buy: vec![],
    };
    let ctx_bankrupt = PredicateContext {
        snapshot: &bankrupt,
        positions: &positions,
        target: CloseoutTarget::Maintenance,
        taker_fee_num: 5,
        taker_fee_den: 10_000,
        query: MonotonicityQuery::SingleLegClose {
            instrument_id: 1,
            price_ticks: 100,
            level_lots: 1_000,
        },
    };
    assert_eq!(
        m.monotone_domain(&ctx_bankrupt),
        MonotonicityGuarantee::PredicateMonotone
    );
    assert_eq!(
        m.single_leg_monotone_for_position(&ctx_bankrupt, 0, 100, 1_000),
        MonotonicityGuarantee::PredicateMonotone
    );

    let mut scratch = LiquidationScratch::default();
    for fallback in [false, true] {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &bankrupt,
            None,
            &positions,
            &[],
            &cfg(sweep(CloseoutTarget::Maintenance), 64, fallback, 5),
            &m,
            &book_mark,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
        assert_eq!(plan.evals_used, 0);
        assert_eq!(close_orders(&scratch), vec![(1, 1_000, 100)]);
    }

    // Also cash == 0 with negative 1-lot cash delta (5 bps fee -> -1 on k=1) is trivially monotone.
    let zero_cash = AccountSnapshot::new(0, 3_000, 3_000, 10_000, 5_000);
    let ctx_zero = PredicateContext {
        snapshot: &zero_cash,
        ..ctx_bankrupt
    };
    assert_eq!(
        m.monotone_domain(&ctx_zero),
        MonotonicityGuarantee::PredicateMonotone
    );
    let plan_zero = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &zero_cash,
        None,
        &positions,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 32, false, 5),
        &m,
        &book_mark,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_zero.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_zero.evals_used, 0);
    assert_eq!(close_orders(&scratch), vec![(1, 1_000, 100)]);

    // Scenario B (Thin positive cash = 10, col = 3000, bid 99 x 1000, fee = 0):
    // Full predicate is NotGuaranteed (cash crosses 0), but margin_only_monotone is true!
    // Planner bisects in O(log 1000) <= 10 evals, finds a = 500, checks cash_ok(500) == false,
    // and takes the level without a linear 1..1000 scan.
    let thin_cash = AccountSnapshot::new(10, 3_000, 3_000, 10_000, 5_000);
    let book_99 = Book {
        sell: vec![(1, vec![lvl(99, 1_000)])],
        buy: vec![],
    };
    let ctx_thin = PredicateContext {
        snapshot: &thin_cash,
        positions: &positions,
        target: CloseoutTarget::Maintenance,
        taker_fee_num: 0,
        taker_fee_den: 1,
        query: MonotonicityQuery::SingleLegClose {
            instrument_id: 1,
            price_ticks: 99,
            level_lots: 1_000,
        },
    };
    assert_eq!(
        m.monotone_domain(&ctx_thin),
        MonotonicityGuarantee::NotGuaranteed
    );
    assert!(m.single_leg_margin_only_monotone(&ctx_thin, 0, 99, 1_000));

    let plan_thin = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &thin_cash,
        None,
        &positions,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 64, true, 0),
        &m,
        &book_99,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_thin.outcome, CloseoutOutcome::PartialCloseout);
    assert!(plan_thin.evals_used <= 12);
    assert_eq!(close_orders(&scratch), vec![(1, 1_000, 99)]);

    // Huge 1_000_000-lot level also finishes in O(log 1e6) <= 21 evals (no linear scan).
    let huge_pos = [pos(1, 1_000_000, 100)];
    let huge_snap = AccountSnapshot::new(10, 3_000_000, 3_000_000, 10_000_000, 5_000_000);
    let huge_book = Book {
        sell: vec![(1, vec![lvl(99, 1_000_000)])],
        buy: vec![],
    };
    let huge_plan = plan_closeout_with_scratch(
        4,
        7,
        1,
        0,
        &huge_snap,
        None,
        &huge_pos,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 64, true, 0),
        &m,
        &huge_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(huge_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert!(huge_plan.evals_used <= 21);
    assert_eq!(close_orders(&scratch), vec![(1, 1_000_000, 99)]);

    // When cash = 600 >= 500, margin-only bisection finds minimal cure a = 500 with cash_ok(500) = true!
    let curable_thin = AccountSnapshot::new(600, 3_000, 3_000, 10_000, 5_000);
    let plan_cure = plan_closeout_with_scratch(
        5,
        7,
        1,
        0,
        &curable_thin,
        None,
        &positions,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 64, true, 0),
        &m,
        &book_99,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_cure.outcome, CloseoutOutcome::TargetMet);
    assert!(plan_cure.evals_used <= 12);
    assert_eq!(close_orders(&scratch), vec![(1, 500, 99)]);
    assert_eq!(plan_cure.projected_cash, 100);

    // S2 shipped bench scenario: 5 positions x 10 levels, cash = -1, -1e9, 0, strict & fallback.
    let s2_pos: Vec<PositionSnapshot> = (1..=5_u64).map(|id| pos(id, 20, 100)).collect();
    for lvl_lots in [2_u64, 20] {
        let s2_book = SharedBook {
            levels: (0..10)
                .map(|i| lvl(100 - (i as u128 / 2), lvl_lots))
                .collect(),
        };
        for cash in [-1_i128, -1_000_000_000, 0] {
            let s2_snap = AccountSnapshot::new(cash, 350, 350, 1_000, 500);
            for fallback in [false, true] {
                let p = plan_closeout_with_scratch(
                    6,
                    1,
                    1,
                    0,
                    &s2_snap,
                    None,
                    &s2_pos,
                    &[],
                    &cfg(sweep(CloseoutTarget::Maintenance), 32, fallback, 5),
                    &m,
                    &s2_book,
                    &mut scratch,
                )
                .unwrap();
                assert_eq!(p.outcome, CloseoutOutcome::PartialCloseout);
                assert_eq!(p.evals_used, 0);
                assert_eq!(total_lots(&scratch), 100);
                assert_eq!(p.projected_remaining_positions, 0);
            }
        }
    }
}

struct NonMarginOnlyModel {
    inner: PerPositionLinearModel,
}

impl MarginModel for NonMarginOnlyModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.inner.margin_for(positions)
    }
    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.inner.profile(instrument_id)
    }
    fn monotone_domain(&self, _ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        MonotonicityGuarantee::NotGuaranteed
    }
}

#[test]
fn issue_4_n1_stage3_progress_preserved_and_stage2_survives_budget_exhausted() {
    let inner = model(5, 10, 100);
    let non_mono = NonMarginOnlyModel {
        inner: inner.clone(),
    };
    let wf = [CollateralPriority {
        asset_id: 99,
        available_lots: 1,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 100,
        mark_price_ticks: 100,
        tick_size: 1,
        credited_collateral_per_lot: 0,
        max_slippage_num: 5,
        max_slippage_den: 100,
        reference_mode: ReferencePriceMode::Index,
    }];
    let p_big = pos(1, 1_000, 100);
    let snap = AccountSnapshot::new(-90, 4_880, 4_880, 10_000, 5_000);
    let mut scratch = LiquidationScratch::default();

    // 1. Exhaustion on the very first Stage-3 level (0 Stage-3 intents emitted) returns
    // BudgetExhausted and preserves Stage-2 spot sale intent only.
    let lvl0_exhaust_book = Book {
        sell: vec![(1, vec![lvl(99, 100)]), (99, vec![lvl(100, 1)])],
        buy: vec![],
    };
    let plan_no_s3 = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &[p_big],
        &wf,
        &cfg(sweep(CloseoutTarget::Maintenance), 2, true, 0),
        &non_mono,
        &lvl0_exhaust_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_no_s3.outcome, CloseoutOutcome::BudgetExhausted);
    assert_eq!(plan_no_s3.intents_count, 1);
    assert!(matches!(
        scratch.intents_buf[0],
        LiquidationIntent::SubmitSpotCollateralSale { asset: 99, .. }
    ));

    // 2. When Stage-3 already emitted close orders on Level 0 and exhausts budget on Level 1,
    // keep all emitted Stage-3 intents and return PartialCloseout so every pass makes progress.
    let progress_book = Book {
        sell: vec![
            (1, vec![lvl(100, 2), lvl(99, 100)]),
            (99, vec![lvl(100, 1)]),
        ],
        buy: vec![],
    };
    let plan_progress = plan_closeout_with_scratch(
        2,
        1,
        1,
        0,
        &snap,
        None,
        &[p_big],
        &wf,
        &cfg(sweep(CloseoutTarget::Maintenance), 2, true, 0),
        &non_mono,
        &progress_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_progress.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_progress.intents_count, 2);
    assert_eq!(close_orders(&scratch), vec![(1, 2, 100)]);
    assert_eq!(plan_progress.projected_cash, 10);
    assert_eq!(plan_progress.projected_collateral, 4_980);
}

struct PureBisectionMonoModel {
    inner: PerPositionLinearModel,
}

impl MarginModel for PureBisectionMonoModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.inner.margin_for(positions)
    }
    fn profile(&self, _instrument_id: u64) -> InstrumentMarginProfile {
        InstrumentMarginProfile::PortfolioEvaluated
    }
    fn monotone_domain(&self, _ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        MonotonicityGuarantee::PredicateMonotone
    }
}

#[test]
fn issue_8_n2_budget_exhaustion_uses_best_verified_cure() {
    let m = model(5, 10, 100);
    let positions = [pos(1, 1_000, 100)];
    let snap = AccountSnapshot::new(1_000_000, 4_980, 4_980, 10_000, 5_000);
    let book = Book {
        sell: vec![(1, vec![lvl(99, 1_000)])],
        buy: vec![],
    };
    let mut scratch = LiquidationScratch::default();

    // Scenario A: with max_search_evals = 1, k_est = 5 is verified on eval 1; checking k_est - 1
    // hits the budget and MUST return 5 instead of close_cap (1000).
    let plan1 = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 1, true, 0),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan1.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan1.evals_used, 1);
    assert_eq!(close_orders(&scratch), vec![(1, 5, 99)]);

    // Generic bisection (without LinearTiers k_est): mid=500, 250, 125 all cure; budget 3
    // falls back to best_verified_k = 125 instead of 1000.
    let pure_mono = PureBisectionMonoModel { inner: m.clone() };
    let plan_bisect = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 3, true, 0),
        &pure_mono,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_bisect.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan_bisect.evals_used, 3);
    assert_eq!(close_orders(&scratch), vec![(1, 125, 99)]);

    // Scenario B (two positions): pos 1 uses 63 evals (NotGuaranteed via wrapper), pos 2 has
    // 1 eval left and verifies k_est = 59 -> falls back to 59 instead of 1000.
    struct FirstPosNonMono {
        inner: PerPositionLinearModel,
    }
    impl MarginModel for FirstPosNonMono {
        fn margin_for(
            &self,
            positions: &[PositionSnapshot],
        ) -> Result<(i128, i128), LiquidationError> {
            self.inner.margin_for(positions)
        }
        fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
            self.inner.profile(instrument_id)
        }
        fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
            match ctx.query {
                MonotonicityQuery::SingleLegClose {
                    instrument_id: 1, ..
                }
                | MonotonicityQuery::SingleLegCloseAtIndex {
                    instrument_id: 1, ..
                } => MonotonicityGuarantee::NotGuaranteed,
                _ => self.inner.monotone_domain(ctx),
            }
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
    let mut a = pos(1, 64, 100);
    a.maintenance_margin = 1_000_000;
    let mut b = pos(2, 1_000, 100);
    b.estimated_cash_release_per_lot = 1;
    let two_pos = [a, b];
    let (im0, mm0) = m.margin_for(&two_pos).unwrap();
    let two_snap = AccountSnapshot::new(5, mm0 - 500, mm0 - 500, im0, mm0);
    let two_book = Book {
        sell: vec![(1, vec![lvl(99, 64)]), (2, vec![lvl(100, 1_000)])],
        buy: vec![],
    };
    let plan_two = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &two_snap,
        None,
        &two_pos,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 64, true, 0),
        &FirstPosNonMono { inner: m.clone() },
        &two_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_two.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan_two.evals_used, 64);
    assert_eq!(close_orders(&scratch), vec![(1, 64, 99), (2, 59, 100)]);

    // Scenario C / M2: ProRataPortfolio monotone bisection falls back to `right` (best verified alpha).
    let pr_pos = [pos(1, 100_000, 100)];
    let pr_snap = AccountSnapshot::new(1_000_000, 499_980, 499_980, 1_000_000, 500_000);
    let pr_book = Book {
        sell: vec![(1, vec![lvl(100, 100_000)])],
        buy: vec![],
    };
    let pr5 = plan_closeout_with_scratch(
        4,
        7,
        1,
        0,
        &pr_snap,
        None,
        &pr_pos,
        &[],
        &cfg(
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Maintenance,
                non_monotone_grid_steps: 4,
            },
            5,
            true,
            0,
        ),
        &pure_mono,
        &pr_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(pr5.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(pr5.evals_used, 5);
    assert_eq!(close_orders(&scratch), vec![(1, 3_130, 100)]);

    let pr13 = plan_closeout_with_scratch(
        5,
        7,
        1,
        0,
        &pr_snap,
        None,
        &pr_pos,
        &[],
        &cfg(
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Maintenance,
                non_monotone_grid_steps: 4,
            },
            13,
            true,
            0,
        ),
        &pure_mono,
        &pr_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(pr13.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(pr13.evals_used, 13);
    assert_eq!(close_orders(&scratch), vec![(1, 20, 100)]);
}

#[test]
fn issue_18_r1_position_indexed_monotone_and_duplicate_instrument_rows() {
    let m = model(5, 10, 100);
    let book = SharedBook {
        levels: (0..10).map(|i| lvl(100 - (i as u128 / 2), 2)).collect(),
    };
    let mut scratch = LiquidationScratch::with_capacity(16, 4_096, 64);

    // S3 (#75): distinct instruments each consume their own 20-lot book (40 lots total), while
    // duplicate (instrument_id, side) rows share the single 20-lot book without double-counting.
    let snap = AccountSnapshot::new(1_000_000_000, -1_000_000, -1_000_000, 0, 0);
    let mut pos_distinct = vec![pos(1, 20, 100), pos(2, 20, 100)];
    pos_distinct[0].maintenance_margin = 100;
    pos_distinct[1].maintenance_margin = 100;
    let mut pos_dup = pos_distinct.clone();
    pos_dup[0].instrument_id = 7;
    pos_dup[1].instrument_id = 7;

    let plan_distinct = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &pos_distinct,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 1_024, false, 5),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    let distinct_lots = total_lots(&scratch);
    assert_eq!(distinct_lots, 40);
    assert_eq!(plan_distinct.projected_remaining_positions, 0);

    let plan_dup = plan_closeout_with_scratch(
        2,
        1,
        1,
        0,
        &snap,
        None,
        &pos_dup,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 1_024, false, 5),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_distinct.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_dup.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_dup.intents_count, 10);
    assert_eq!(total_lots(&scratch), 20);
    assert_eq!(plan_dup.projected_remaining_positions, 1);

    // Duplicate [10, 10] rows on instrument 7 share the 20-lot book and close both rows completely
    // using position-indexed monotonicity certificates.
    let mut pos_dup_ten = vec![pos(7, 10, 100), pos(7, 10, 100)];
    pos_dup_ten[0].maintenance_margin = 100;
    pos_dup_ten[1].maintenance_margin = 100;
    let plan_dup_ten = plan_closeout_with_scratch(
        3,
        1,
        1,
        0,
        &snap,
        None,
        &pos_dup_ten,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 1_024, false, 5),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_dup_ten.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(total_lots(&scratch), 20);
    assert_eq!(plan_dup_ten.projected_remaining_positions, 0);

    // Duplicate instrument_id where row 0 has 0 lots (closed earlier) and row 1 is open:
    // monotone_domain (which searches by instrument_id) would hit row 0 and return NotGuaranteed,
    // while single_leg_monotone_for_position indexes row 1 directly in O(1).
    let mut row0_zero = pos(7, 0, 100);
    row0_zero.quantity_lots = 0;
    let row1_open = pos(7, 20, 100);
    let ctx_dup = PredicateContext {
        snapshot: &snap,
        positions: &[row0_zero, row1_open],
        target: CloseoutTarget::Maintenance,
        taker_fee_num: 5,
        taker_fee_den: 10_000,
        query: MonotonicityQuery::SingleLegClose {
            instrument_id: 7,
            price_ticks: 100,
            level_lots: 2,
        },
    };
    assert_eq!(
        m.monotone_domain(&ctx_dup),
        MonotonicityGuarantee::NotGuaranteed
    );
    assert_eq!(
        m.single_leg_monotone_for_position(&ctx_dup, 1, 100, 2),
        MonotonicityGuarantee::PredicateMonotone
    );
    let plan_dup_zero = plan_closeout_with_scratch(
        3,
        1,
        1,
        0,
        &snap,
        None,
        &[row0_zero, row1_open],
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), 1_024, false, 5),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_dup_zero.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(total_lots(&scratch), 20);

    // T2 scaling verification: counting wrapper using O(1) single_leg_monotone_for_position
    // performs 0 `monotone_domain` linear scans and calls `margin_for` only once.
    struct CountingIndexedModel {
        inner: PerPositionLinearModel,
        margin_for_calls: Cell<u64>,
        pos_calls: Cell<u64>,
        indexed_mono_calls: Cell<u64>,
        fallback_mono_calls: Cell<u64>,
    }
    impl MarginModel for CountingIndexedModel {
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
            self.fallback_mono_calls
                .set(self.fallback_mono_calls.get() + 1);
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
            self.inner.single_leg_monotone_for_position(
                ctx,
                position_index,
                price_ticks,
                level_lots,
            )
        }
        fn is_additive_per_position(&self) -> bool {
            true
        }
        fn position_margin(
            &self,
            pos: &PositionSnapshot,
        ) -> Result<(i128, i128), LiquidationError> {
            self.pos_calls.set(self.pos_calls.get() + 1);
            self.inner.position_margin(pos)
        }
        fn position_maintenance_margin(
            &self,
            pos: &PositionSnapshot,
        ) -> Result<i128, LiquidationError> {
            self.pos_calls.set(self.pos_calls.get() + 1);
            self.inner.position_maintenance_margin(pos)
        }
    }
    let p_count = 2_000_u64;
    let big_pos: Vec<PositionSnapshot> = (1..=p_count).map(|id| pos(id, 20, 100)).collect();
    let mut big_scratch = LiquidationScratch::with_capacity(2_048, 20_048, 16);
    let counting = CountingIndexedModel {
        inner: m,
        margin_for_calls: Cell::new(0),
        pos_calls: Cell::new(0),
        indexed_mono_calls: Cell::new(0),
        fallback_mono_calls: Cell::new(0),
    };
    let big_plan = plan_closeout_with_scratch(
        4,
        1,
        1,
        0,
        &snap,
        None,
        &big_pos,
        &[],
        &cfg(sweep(CloseoutTarget::Maintenance), u32::MAX, false, 5),
        &counting,
        &book,
        &mut big_scratch,
    )
    .unwrap();
    assert_eq!(big_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(big_plan.intents_count, 20_000);
    assert_eq!(counting.margin_for_calls.get(), 1);
    assert_eq!(counting.indexed_mono_calls.get(), 20_000);
    assert_eq!(counting.fallback_mono_calls.get(), 0);
}

#[test]
fn issue_29_n3_healthy_account_always_returns_recovered_for_all_targets() {
    let m = model(5, 10, 100);
    let positions = [pos(1, 1_000, 100)];
    let healthy_above_im = AccountSnapshot::new(1_000, 12_000, 12_000, 10_000, 5_000);
    assert_eq!(
        assess_health(&healthy_above_im, None),
        AccountHealth::Healthy
    );
    // collateral 6000 >= mm 5000, cash/equity >= 0 -> Healthy (even though collateral < im 10_000).
    let healthy_snap = AccountSnapshot::new(1_000, 6_000, 6_000, 10_000, 5_000);
    assert_eq!(assess_health(&healthy_snap, None), AccountHealth::Healthy);
    let book = Book {
        sell: vec![(1, vec![lvl(100, 1_000)])],
        buy: vec![],
    };
    let mut scratch = LiquidationScratch::default();

    let all_policies = [
        CloseoutPolicy::FullFlatten,
        sweep(CloseoutTarget::Flat),
        sweep(CloseoutTarget::Initial),
        sweep(CloseoutTarget::Maintenance),
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 4,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Initial,
            non_monotone_grid_steps: 4,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 4,
        },
    ];

    // collateral 12_000 >= im 10_000 returns Recovered for all policies including Initial.
    for policy in all_policies {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &healthy_above_im,
            None,
            &positions,
            &[],
            &cfg(policy, 64, true, 0),
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::Recovered,
            "policy {policy:?} liquidated a Healthy account above IM"
        );
        assert_eq!(plan.intents_count, 0);
        assert_eq!(plan.evals_used, 0);
        assert_eq!(plan.projected_remaining_positions, 1);
    }

    // collateral 6_000 (mm <= col < im) returns Recovered for ALL policies under phase=None,
    // and plans closeout to IM for Initial under phase=Active.
    for policy in [
        CloseoutPolicy::FullFlatten,
        sweep(CloseoutTarget::Flat),
        sweep(CloseoutTarget::Maintenance),
        sweep(CloseoutTarget::Initial),
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 4,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 4,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Initial,
            non_monotone_grid_steps: 4,
        },
    ] {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &healthy_snap,
            None,
            &positions,
            &[],
            &cfg(policy, 64, true, 0),
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::Recovered,
            "policy {policy:?} liquidated a Healthy account under phase=None"
        );
        assert_eq!(plan.intents_count, 0);
        assert_eq!(plan.evals_used, 0);
        assert_eq!(plan.projected_remaining_positions, 1);
    }

    for (policy, expected_lots) in [
        (sweep(CloseoutTarget::Initial), 400),
        (
            CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Initial,
                non_monotone_grid_steps: 4,
            },
            500,
        ),
    ] {
        let plan = plan_closeout_for_phase_with_scratch(
            1,
            7,
            1,
            0,
            &healthy_snap,
            None,
            LiquidationPhase::Active,
            &positions,
            &[],
            &cfg(policy, 64, true, 0),
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(close_orders(&scratch), vec![(1, expected_lots, 100)]);
    }

    // Solvent stale marks (ReduceOnly) returns MarksUnknown under phase=None,
    // and flattens when continuing an Active episode under explicit Flat policies.
    let stale_snap = AccountSnapshot {
        marks_known: false,
        ..healthy_snap
    };
    assert_ne!(assess_health(&stale_snap, None), AccountHealth::Healthy);
    let stale_plan_none = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &stale_snap,
        None,
        &positions,
        &[],
        &cfg(CloseoutPolicy::FullFlatten, 64, true, 0),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(stale_plan_none.outcome, CloseoutOutcome::MarksUnknown);
    assert_eq!(stale_plan_none.intents_count, 0);

    let stale_plan_active = plan_closeout_for_phase_with_scratch(
        3,
        7,
        1,
        0,
        &stale_snap,
        None,
        LiquidationPhase::Active,
        &positions,
        &[],
        &cfg(CloseoutPolicy::FullFlatten, 64, true, 0),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(stale_plan_active.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(1, 1_000, 100)]);
}

#[test]
fn issue_30_n4_stepped_sweep_rejects_pro_rata_ordering() {
    let m = model(5, 10, 100);
    let positions = [pos(1, 100, 100), pos(2, 100, 100)];
    let snap = AccountSnapshot::new(1_000_000, 900, 900, 2_000, 1_000);
    let book = Book {
        sell: vec![(1, vec![lvl(100, 100)]), (2, vec![lvl(100, 100)])],
        buy: vec![],
    };
    let mut scratch = LiquidationScratch::default();

    for target in [
        CloseoutTarget::Maintenance,
        CloseoutTarget::Initial,
        CloseoutTarget::Flat,
    ] {
        let err = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &snap,
            None,
            &positions,
            &[],
            &cfg(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::ProRata,
                    target,
                },
                64,
                true,
                0,
            ),
            &m,
            &book,
            &mut scratch,
        );
        assert!(
            matches!(err, Err(LiquidationError::InvalidParameters(_))),
            "expected InvalidParameters for SteppedBookSweep + ProRata + {target:?}, got {err:?}"
        );
    }
}

#[test]
fn issue_32_n2_pro_rata_no_64_leg_cliff_and_zero_warm_allocs() {
    struct ProRataMonotone {
        inner: PerPositionLinearModel,
    }
    impl MarginModel for ProRataMonotone {
        fn margin_for(
            &self,
            positions: &[PositionSnapshot],
        ) -> Result<(i128, i128), LiquidationError> {
            self.inner.margin_for(positions)
        }
        fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
            self.inner.profile(instrument_id)
        }
        fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
            match ctx.query {
                MonotonicityQuery::ProRataPortfolio { .. } => {
                    MonotonicityGuarantee::PredicateMonotone
                }
                _ => self.inner.monotone_domain(ctx),
            }
        }
    }

    let m = ProRataMonotone {
        inner: model(5, 10, 100),
    };
    let book = SharedBook {
        levels: (0..10).map(|i| lvl(100 - (i as u128 / 2), 1_000)).collect(),
    };
    let mut scratch = LiquidationScratch::with_capacity(300, 512, 16);

    // T7: P = 64, 65, 66, 256 all work identically in strict monotone mode (no 64-position cliff).
    for p in [64_u64, 65, 66, 256] {
        let positions: Vec<PositionSnapshot> = (1..=p).map(|id| pos(id, 100, 100)).collect();
        let mm_total = 500 * i128::from(p);
        let snap = AccountSnapshot::new(
            1_000_000,
            mm_total * 6 / 10,
            mm_total * 6 / 10,
            mm_total * 2,
            mm_total,
        );
        let plan = plan_closeout_with_scratch(
            1,
            1,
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
                64,
                false,
                5,
            ),
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert!(plan.evals_used <= 14);
        assert_eq!(plan.intents_count, p as usize);
        // ~40.x% per leg (41 lots per 100-lot leg at 5 bps fee), well below grid step 43/100.
        assert!(total_lots(&scratch) <= 41 * p);
    }

    // Repeated warm calls on P = 256 (> 64 legs) preserve deterministic outputs and scratch capacity.
    let positions_256: Vec<PositionSnapshot> = (1..=256_u64).map(|id| pos(id, 100, 100)).collect();
    let mm_256 = 500 * 256_i128;
    let snap_256 = AccountSnapshot::new(
        1_000_000,
        mm_256 * 6 / 10,
        mm_256 * 6 / 10,
        mm_256 * 2,
        mm_256,
    );
    let c_pr = cfg(
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 16,
        },
        64,
        false,
        5,
    );
    let warm = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap_256,
        None,
        &positions_256,
        &[],
        &c_pr,
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    let cap_pos = scratch.positions_buf.capacity();
    let cap_intents = scratch.intents_buf.capacity();
    let cap_ranked = scratch.ranked_buf.capacity();
    let cap_saved = scratch.saved_qty_buf.capacity();
    let hot = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap_256,
        None,
        &positions_256,
        &[],
        &c_pr,
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(warm, hot);
    assert_eq!(scratch.positions_buf.capacity(), cap_pos);
    assert_eq!(scratch.intents_buf.capacity(), cap_intents);
    assert_eq!(scratch.ranked_buf.capacity(), cap_ranked);
    assert_eq!(scratch.saved_qty_buf.capacity(), cap_saved);
}

#[test]
fn issue_4_and_8_n8_multi_position_differential_vs_brute_force() {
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
    fn brute_sweep(
        positions: &[PositionSnapshot],
        cash0: i128,
        col0: i128,
        target: CloseoutTarget,
        book: &Book,
        c: &CloseoutConfig,
        m: &PerPositionLinearModel,
    ) -> (CloseoutOutcome, Vec<(u64, u64, u128)>, i128, i128) {
        let mut ps = positions.to_vec();
        let (mut cash, mut col) = (cash0, col0);
        let mut out = Vec::new();
        let mut order: Vec<usize> = (0..ps.len())
            .filter(|&i| ps[i].quantity_lots != 0)
            .collect();
        order.sort_by(|&a, &b| {
            ps[b]
                .maintenance_margin
                .cmp(&ps[a].maintenance_margin)
                .then(ps[a].instrument_id.cmp(&ps[b].instrument_id))
        });
        let tm = |ps: &[PositionSnapshot]| -> i128 {
            let (im, mm) = m.margin_for(ps).unwrap();
            if target == CloseoutTarget::Initial {
                im
            } else {
                mm
            }
        };
        for idx in order {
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
                    if cash + cd >= 0 && col + cold >= tm(&trial) {
                        out.push((p0.instrument_id, k, l.price_ticks));
                        return (CloseoutOutcome::TargetMet, out, cash + cd, col + cold);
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
                out.push((p0.instrument_id, cap, l.price_ticks));
            }
        }
        (CloseoutOutcome::PartialCloseout, out, cash, col)
    }

    let mut rng = Rng(0x1357_9BDF_2468_ACE1);
    let mut scratch = LiquidationScratch::default();
    let mut checked = 0_u32;

    for iter in 0..10_000_u64 {
        let mm_num = rng.range(1, 10) as i128;
        let m = model(mm_num, mm_num * 2, 100);
        let npos = rng.range(1, 3) as usize;
        let mut positions = Vec::new();
        let mut sell = Vec::new();
        let mut buy = Vec::new();
        for i in 0..npos {
            let mark = rng.range(50, 500) as u128;
            let qty = rng.irange(1, 120) * if rng.next().is_multiple_of(3) { -1 } else { 1 };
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
            let mut px = mark as i64 + rng.irange(-2, 2);
            for _ in 0..rng.range(1, 4) {
                if qty > 0 {
                    px -= rng.irange(0, 3);
                } else {
                    px += rng.irange(0, 3);
                }
                levels.push(lvl(px.max(1) as u128, rng.range(0, 90)));
            }
            if qty > 0 {
                sell.push((p.instrument_id, levels));
            } else {
                buy.push((p.instrument_id, levels));
            }
            positions.push(p);
        }
        let book = Book { sell, buy };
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
        let col0 = tgt0 - rng.range(1, 120) as i128;
        let cash0 = rng.irange(-60, 1_500) as i128;
        let snap = AccountSnapshot::new(cash0, col0, col0, im0, mm0);
        let fee_num = rng.range(0, 30) as i128;
        let mut c = cfg(sweep(target), 1_000_000, true, fee_num);
        c.max_slippage_num = 10;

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
        let (b_out, b_orders, b_cash, b_col) =
            brute_sweep(&positions, cash0, col0, target, &book, &c, &m);
        assert_eq!(plan.outcome, b_out, "iter={iter}");
        assert_eq!(orders, b_orders, "iter={iter}");
        assert_eq!(plan.projected_cash, b_cash, "iter={iter}");
        assert_eq!(plan.projected_collateral, b_col, "iter={iter}");
    }
    assert!(checked > 6_000);
}
