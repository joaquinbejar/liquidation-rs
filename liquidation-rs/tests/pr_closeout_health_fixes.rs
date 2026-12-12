//! Regression tests for PR-L1 (`fix/closeout-waterfall-health`).
//!
//! Covers issues #1, #2, #4, #5, #6, #7, #8, #11, #14, and #18.

use std::cell::Cell;

use liquidation_rs::{
    AccountHealth, AccountSnapshot, BookLiquidityView, CloseOutcome, CloseTimeInForce,
    CloseoutConfig, CloseoutOrdering, CloseoutOutcome, CloseoutPolicy, CloseoutTarget,
    CollateralPriority, InstrumentMarginProfile, LinearInstrumentRates, LiquidationError,
    LiquidationIntent, LiquidationPhase, LiquidationScratch, LiquidationStateTracker,
    LiquidityLevel, MarginCallConfig, MarginModel, MonotonicityGuarantee, MonotonicityQuery,
    PerPositionLinearModel, PositionSnapshot, PredicateContext, ReferencePriceMode, TimestampNs,
    XynthexOutcome, assess_health, plan_closeout_with_scratch, plan_collateral_waterfall,
};

struct TestBook {
    sell: Vec<(u64, Vec<LiquidityLevel>)>,
    buy: Vec<(u64, Vec<LiquidityLevel>)>,
    lookups: Cell<u64>,
}

impl TestBook {
    fn new(sell: Vec<(u64, Vec<LiquidityLevel>)>, buy: Vec<(u64, Vec<LiquidityLevel>)>) -> Self {
        Self {
            sell,
            buy,
            lookups: Cell::new(0),
        }
    }

    fn flat(sell: Vec<LiquidityLevel>, buy: Vec<LiquidityLevel>) -> Self {
        Self::new(vec![(1, sell)], vec![(1, buy)])
    }
}

impl BookLiquidityView for TestBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        self.lookups.set(self.lookups.get() + 1);
        let map = if is_sell_close { &self.sell } else { &self.buy };
        map.iter()
            .find(|(id, _)| *id == instrument_id)
            .map_or(&[], |(_, l)| l.as_slice())
    }
}

struct SharedBook {
    sell: Vec<LiquidityLevel>,
    buy: Vec<LiquidityLevel>,
    lookups: Cell<u64>,
}

impl BookLiquidityView for SharedBook {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        self.lookups.set(self.lookups.get() + 1);
        if is_sell_close { &self.sell } else { &self.buy }
    }
}

struct CountingAdditiveModel {
    inner: PerPositionLinearModel,
    additive: bool,
    margin_for_calls: Cell<u64>,
    pos_margin_calls: Cell<u64>,
    pos_mm_calls: Cell<u64>,
}

impl CountingAdditiveModel {
    fn new(inner: PerPositionLinearModel, additive: bool) -> Self {
        Self {
            inner,
            additive,
            margin_for_calls: Cell::new(0),
            pos_margin_calls: Cell::new(0),
            pos_mm_calls: Cell::new(0),
        }
    }
}

impl MarginModel for CountingAdditiveModel {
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

    fn is_additive_per_position(&self) -> bool {
        self.additive
    }

    fn position_margin(&self, pos: &PositionSnapshot) -> Result<(i128, i128), LiquidationError> {
        self.pos_margin_calls.set(self.pos_margin_calls.get() + 1);
        self.inner.position_margin(pos)
    }

    fn position_maintenance_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<i128, LiquidationError> {
        self.pos_mm_calls.set(self.pos_mm_calls.get() + 1);
        self.inner.position_maintenance_margin(pos)
    }
}

struct CustomNonAdditiveModel {
    inner: PerPositionLinearModel,
    force_guarantee: Option<MonotonicityGuarantee>,
}

impl MarginModel for CustomNonAdditiveModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.inner.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.inner.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.force_guarantee
            .unwrap_or_else(|| self.inner.monotone_domain(ctx))
    }
}

fn linear_model() -> PerPositionLinearModel {
    PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
    .unwrap()
}

fn pos(instrument_id: u64, qty: i64, mark: u128, lot_size: u64) -> PositionSnapshot {
    PositionSnapshot {
        instrument_id,
        quantity_lots: qty,
        mark_price_ticks: mark,
        index_price_ticks: mark,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size,
        initial_margin: i128::from(qty.unsigned_abs()) * (mark as i128) * 10 / 100,
        maintenance_margin: i128::from(qty.unsigned_abs()) * (mark as i128) * 5 / 100,
        estimated_cash_release_per_lot: 0,
        delta_notional: i128::from(qty) * (mark as i128),
        estimated_slippage_bps: 10,
    }
}

fn cfg(policy: CloseoutPolicy) -> CloseoutConfig {
    CloseoutConfig {
        policy,
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 10,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 64,
        allow_non_monotone_fallback: true,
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

#[test]
fn issue_1_waterfall_continues_past_undersized_and_zero_levels() {
    let book = TestBook::new(
        vec![(
            42,
            vec![
                LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 1, // < min_lot (2) -> skip
                },
                LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 0, // zero qty -> skip
                },
                LiquidityLevel {
                    price_ticks: 99,
                    qty_lots: 3, // grid_max = (3/2)*2 = 2 >= min_lot (2) -> execute 2
                },
            ],
        )],
        vec![],
    );
    let priorities = [CollateralPriority {
        asset_id: 42,
        available_lots: 4,
        lot_size: 2,
        min_lot: 2,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        credited_collateral_per_lot: 0,
    }];
    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let summary = plan_collateral_waterfall(
        7,
        &priorities,
        &book,
        0,
        150,
        10,
        0,
        1,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(summary.intents_emitted, 1);
    assert_eq!(summary.net_cash_proceeds, 198);
    assert_eq!(
        intents,
        vec![LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 1,
            account: 7,
            asset: 42,
            qty_lots: 2,
            limit_ticks: 99,
        }]
    );
}

#[test]
fn issue_2_and_18_additive_hooks_running_margin_flat_counter_and_prorata_cache() {
    // 1. Default fallback hooks on non-additive custom model match margin_for.
    let inner = linear_model();
    let custom = CustomNonAdditiveModel {
        inner: inner.clone(),
        force_guarantee: None,
    };
    assert!(!custom.is_additive_per_position());
    let p = pos(1, 20, 100, 1);
    assert_eq!(custom.position_margin(&p).unwrap(), (200, 100));
    assert_eq!(custom.position_maintenance_margin(&p).unwrap(), 100);

    // 2. PerPositionLinearModel implements additive hooks + MM-only fast path.
    assert!(inner.is_additive_per_position());
    assert_eq!(inner.position_margin(&p).unwrap(), (200, 100));
    assert_eq!(inner.position_maintenance_margin(&p).unwrap(), 100);

    // 3. SteppedBookSweep with additive model calls margin_for ONLY ONCE across P=25 x 10 levels!
    // Large positive cash ensures PredicateMonotone while deeply negative collateral never cures.
    let positions: Vec<PositionSnapshot> = (1..=25_u64).map(|id| pos(id, 20, 100, 1)).collect();
    let book = SharedBook {
        sell: (0..10)
            .map(|i| LiquidityLevel {
                price_ticks: 100 - (i as u128 / 2),
                qty_lots: 2,
            })
            .collect(),
        buy: vec![],
        lookups: Cell::new(0),
    };
    let snap = AccountSnapshot::new(1_000_000_000, -1_000_000, -1_000_000, 0, 0);
    let counting = CountingAdditiveModel::new(inner.clone(), true);
    let mut scratch = LiquidationScratch::with_capacity(32, 300, 8);
    let plan = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg(CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        }),
        &counting,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan.intents_count, 250);
    assert_eq!(counting.margin_for_calls.get(), 1);
    assert!(counting.pos_mm_calls.get() > 0);
    assert_eq!(counting.pos_margin_calls.get(), 0);

    // 4. Closed-form min-k tight bracket for LinearTiers on huge level (1_000_000 lots).
    let huge_pos = pos(1, 1_000_000, 100, 1);
    let (im, mm) = inner.position_margin(&huge_pos).unwrap();
    let curable = AccountSnapshot::new(2_000_000, mm - 123_456, mm - 123_456, im, mm);
    let huge_book = TestBook::flat(
        vec![LiquidityLevel {
            price_ticks: 99,
            qty_lots: 1_000_000,
        }],
        vec![],
    );
    let c_fee = CloseoutConfig {
        taker_fee_num: 5,
        taker_fee_den: 10_000,
        ..cfg(CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        })
    };
    let huge_plan = plan_closeout_with_scratch(
        2,
        1,
        1,
        0,
        &curable,
        None,
        &[huge_pos],
        &[],
        &c_fee,
        &inner,
        &huge_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(huge_plan.outcome, CloseoutOutcome::TargetMet);
    assert!(
        huge_plan.evals_used <= 4,
        "expected tight LinearTiers bracket in <= 4 evals, got {}",
        huge_plan.evals_used
    );
    // Verify minimality: k - 1 fails, k cures.
    let closed_k = close_orders(&scratch)[0].1;
    assert!(closed_k > 1 && closed_k < 1_000_000);
    assert!(
        huge_plan.projected_collateral
            >= inner
                .position_maintenance_margin(&pos(1, 1_000_000 - closed_k as i64, 100, 1))
                .unwrap()
    );

    // 5. Flat SteppedBookSweep handles zero-qty positions in slice and tracks open_positions in O(1).
    let mut flat_pos = positions.clone();
    flat_pos[0].quantity_lots = 0;
    let flat_plan = plan_closeout_with_scratch(
        3,
        1,
        1,
        0,
        &snap,
        None,
        &flat_pos,
        &[],
        &cfg(CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Flat,
        }),
        &inner,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(flat_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(flat_plan.projected_remaining_positions, 0);
    assert_eq!(flat_plan.intents_count, 240);

    // 6. ProRataPortfolio calls book.opposite_levels ONLY ONCE per open position outside alpha loop.
    let pr_pos = [pos(1, 100, 100, 1), pos(2, -100, 100, 1)];
    let pr_book = TestBook::new(
        vec![(
            1,
            vec![LiquidityLevel {
                price_ticks: 100,
                qty_lots: 1_000,
            }],
        )],
        vec![(
            2,
            vec![LiquidityLevel {
                price_ticks: 100,
                qty_lots: 1_000,
            }],
        )],
    );
    let pr_snap = AccountSnapshot::new(10_000, 600, 600, 2_000, 1_000);
    let pr_plan = plan_closeout_with_scratch(
        4,
        1,
        1,
        0,
        &pr_snap,
        None,
        &pr_pos,
        &[],
        &cfg(CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 16,
        }),
        &inner,
        &pr_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(pr_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(
        pr_book.lookups.get(),
        2,
        "book lookup should happen once per open position"
    );
}

#[test]
fn issue_4_b1_cash_leg_strict_monotone_and_multilevel_cash_update() {
    let m = linear_model();
    let positions = [pos(1, 1_000, 100, 1)];
    // mm = 5000, collateral = 4980, cash = 10.
    let snap = AccountSnapshot::new(10, 4_980, 4_980, 10_000, 5_000);

    // Deep book (99 x 1000): cash leg goes negative (10 - 1000 = -990), so NotGuaranteed!
    let deep_ctx = PredicateContext {
        snapshot: &snap,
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
        m.monotone_domain(&deep_ctx),
        MonotonicityGuarantee::NotGuaranteed
    );

    // Thin book (99 x 10): 10 - 10 = 0 >= 0, so PredicateMonotone!
    let thin_ctx = PredicateContext {
        query: MonotonicityQuery::SingleLegClose {
            instrument_id: 1,
            price_ticks: 99,
            level_lots: 10,
        },
        ..deep_ctx
    };
    assert_eq!(
        m.monotone_domain(&thin_ctx),
        MonotonicityGuarantee::PredicateMonotone
    );

    // Exact equality release == cost (price 95, slip 5 == mm 5% of 100) must be NotGuaranteed.
    let eq_ctx = PredicateContext {
        query: MonotonicityQuery::SingleLegClose {
            instrument_id: 1,
            price_ticks: 95,
            level_lots: 1,
        },
        ..deep_ctx
    };
    assert_eq!(
        m.monotone_domain(&eq_ctx),
        MonotonicityGuarantee::NotGuaranteed
    );

    // B1 deep book with fallback enabled finds exact 5-lot cure instead of flattening.
    let deep_book = TestBook::flat(
        vec![LiquidityLevel {
            price_ticks: 99,
            qty_lots: 1_000,
        }],
        vec![],
    );
    let mut scratch = LiquidationScratch::default();
    let c_fb = cfg(CloseoutPolicy::SteppedBookSweep {
        ordering: CloseoutOrdering::LargestMaintenance,
        target: CloseoutTarget::Maintenance,
    });
    let plan = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &c_fb,
        &m,
        &deep_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(1, 5, 99)]);
    assert_eq!(plan.projected_cash, 5);
    assert_eq!(plan.projected_remaining_positions, 1);

    // With allow_non_monotone_fallback = false, deep book returns UnsupportedNonMonotone even when !cures_at_cap.
    let c_strict = CloseoutConfig {
        allow_non_monotone_fallback: false,
        ..c_fb
    };
    let strict_plan = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &c_strict,
        &m,
        &deep_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(strict_plan.outcome, CloseoutOutcome::UnsupportedNonMonotone);

    // Multi-level cash depletion: cash starts at 10, level 0 (99 x 1,000 -> no, 99 x 6? No, 99 x 4 uses 4 cash -> 6 left),
    // wait: use mm=5%, cash=10, col=4950 (gap=50), lvl0=(99 x 8) leaves cash=2, col=4942, mm=4960 (not cured),
    // lvl1=(99 x 50): cur_cash=2 < 50*1=50 so lvl1 must be NotGuaranteed and cure at k=5, NOT sweep 50!
    let snap_multi = AccountSnapshot::new(10, 4_950, 4_950, 10_000, 5_000);
    let multi_book = TestBook::flat(
        vec![
            LiquidityLevel {
                price_ticks: 99,
                qty_lots: 8,
            },
            LiquidityLevel {
                price_ticks: 99,
                qty_lots: 50,
            },
        ],
        vec![],
    );
    let multi_plan = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &snap_multi,
        None,
        &positions,
        &[],
        &c_strict,
        &m,
        &multi_book,
        &mut scratch,
    )
    .unwrap();
    // Level 0 (cash=10, cap=8) is monotone and doesn't cure; Level 1 (cur_cash=2, cap=50) is NotGuaranteed!
    assert_eq!(multi_plan.outcome, CloseoutOutcome::UnsupportedNonMonotone);
    assert_eq!(multi_plan.intents_count, 0);
}

#[test]
fn issue_4_r3_randomized_vs_brute_force_minimal_zero_disagreements() {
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
    }

    #[allow(clippy::too_many_arguments)]
    fn brute(
        cash0: i128,
        col0: i128,
        qty: i128,
        mark: i128,
        rel: i128,
        fee_num: i128,
        fee_den: i128,
        mm_num: i128,
        levels: &[LiquidityLevel],
        limit: u128,
    ) -> Option<i128> {
        let (mut cash, mut col, mut closed) = (cash0, col0, 0_i128);
        for l in levels {
            if l.price_ticks < limit || closed == qty {
                break;
            }
            let cap = i128::from(l.qty_lots).min(qty - closed);
            let p = l.price_ticks as i128;
            let d = |x: i128| -> (i128, i128) {
                let gross = x * p;
                let fee = (gross * fee_num + fee_den - 1) / fee_den;
                let cold = x * (p - mark) - fee;
                (x * rel + cold, cold)
            };
            for x in 1..=cap {
                let (cd, cold) = d(x);
                let rem = qty - closed - x;
                let mm = (rem * mark * mm_num + 99) / 100;
                if cash + cd >= 0 && col + cold >= mm {
                    return Some(closed + x);
                }
            }
            let (cd, cold) = d(cap);
            cash += cd;
            col += cold;
            closed += cap;
        }
        None
    }

    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    let mut scratch = LiquidationScratch::default();
    let (mut checked, mut agree, mut mismatches) = (0_u32, 0_u32, 0_u32);

    for iter in 0..8_000_u64 {
        let mark = rng.range(50, 500) as u128;
        let qty = rng.range(1, 300) as i64;
        let mm_num = rng.range(1, 10) as i128;
        let fee_num = rng.range(0, 30) as i128;
        let rel = rng.range(0, 6) as i128 - 3;
        let model = PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: mm_num * 2,
                mm_rate_num: mm_num,
                rate_den: 100,
            },
        )
        .unwrap();
        let p = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: qty,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: rel,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let mm0 = (i128::from(qty) * mark as i128 * mm_num + 99) / 100;
        let col0 = mm0 - rng.range(1, 60) as i128;
        let cash0 = rng.range(0, 400) as i128 - 100;
        let snap = AccountSnapshot::new(cash0, col0.max(0), col0, mm0 * 2, mm0);
        let mut levels = Vec::new();
        let mut px = mark;
        for _ in 0..rng.range(1, 4) {
            px = px.saturating_sub(rng.range(0, 3) as u128);
            levels.push(LiquidityLevel {
                price_ticks: px,
                qty_lots: rng.range(1, 200),
            });
        }
        let book = TestBook::flat(levels.clone(), vec![]);
        let config = CloseoutConfig {
            policy: CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            reference_mode: ReferencePriceMode::Index,
            max_slippage_num: 10,
            max_slippage_den: 100,
            max_levels: 10,
            taker_fee_num: fee_num,
            taker_fee_den: 10_000,
            max_search_evals: 100_000,
            allow_non_monotone_fallback: true,
            tif: CloseTimeInForce::Ioc,
        };
        let limit = (mark * 90).div_ceil(100);
        let plan = plan_closeout_with_scratch(
            iter,
            7,
            1,
            0,
            &snap,
            None,
            &[p],
            &[],
            &config,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        if plan.outcome == CloseoutOutcome::Recovered {
            continue;
        }
        checked += 1;
        let closed: i128 = scratch
            .intents_buf
            .iter()
            .map(|i| match *i {
                LiquidationIntent::SubmitCloseOrder { qty_lots, .. } => i128::from(qty_lots),
                _ => 0,
            })
            .sum();
        let best = brute(
            cash0,
            col0,
            i128::from(qty),
            mark as i128,
            rel,
            fee_num,
            10_000,
            mm_num,
            &levels,
            limit,
        );
        match (best, plan.outcome) {
            (Some(b), CloseoutOutcome::TargetMet) if b == closed => agree += 1,
            (None, CloseoutOutcome::PartialCloseout) => agree += 1,
            _ => mismatches += 1,
        }
    }
    assert!(checked > 7_000);
    assert_eq!(
        mismatches, 0,
        "agreed {agree}/{checked}, mismatches={mismatches}"
    );
}

#[test]
fn issue_5_closed_outcomes_transition_cleanly_and_uncovered_stays_sticky() {
    let unhealthy = AccountSnapshot::new(100, 100, 40, 100, 50);
    let healthy = AccountSnapshot::new(100, 100, 60, 100, 50);
    let bankrupt = AccountSnapshot::new(-1_000, -1_000, -1_000, 100, 50);

    // B2: Closed(Recovered) + Healthy -> Inactive, then unhealthy/bankrupt -> Active.
    let mut t = LiquidationStateTracker::new(MarginCallConfig::default());
    assert_eq!(
        t.on_snapshot(&unhealthy, TimestampNs(1)).unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(
        t.on_closeout_result(CloseoutOutcome::TargetMet, false, false),
        XynthexOutcome::Recovered
    );
    assert_eq!(t.phase(), LiquidationPhase::Closed(CloseOutcome::Recovered));
    assert_eq!(
        t.on_snapshot(&healthy, TimestampNs(2)).unwrap(),
        LiquidationPhase::Inactive
    );
    assert_eq!(
        t.on_snapshot(&unhealthy, TimestampNs(3)).unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(
        t.on_snapshot(&bankrupt, TimestampNs(4)).unwrap(),
        LiquidationPhase::Active
    );

    // Direct non-healthy snapshot from Closed(Recovered | FlatCovered | FlatByAdl) escalates via grace/Active.
    for outcome in [
        CloseOutcome::Recovered,
        CloseOutcome::FlatCovered,
        CloseOutcome::FlatByAdl,
    ] {
        let mut tr = LiquidationStateTracker::new(MarginCallConfig {
            grace_duration_ns: Some(500),
            cure_target: CloseoutTarget::Maintenance,
            hard_mm_bps: Some(5_000),
        });
        assert_eq!(
            tr.on_snapshot(&unhealthy, TimestampNs(1)).unwrap(),
            LiquidationPhase::MarginCall {
                since: TimestampNs(1),
                deadline: TimestampNs(501),
            }
        );
        tr.on_deficit_resolved(outcome);
        assert_eq!(tr.phase(), LiquidationPhase::Closed(outcome));
        assert_eq!(
            tr.on_snapshot(&unhealthy, TimestampNs(2)).unwrap(),
            LiquidationPhase::MarginCall {
                since: TimestampNs(2),
                deadline: TimestampNs(502),
            }
        );
    }

    // Closed(Uncovered) stays sticky on non-healthy snapshots.
    let mut t_unc = LiquidationStateTracker::new(MarginCallConfig::default());
    t_unc.on_deficit_resolved(CloseOutcome::Uncovered);
    assert_eq!(
        t_unc.on_snapshot(&bankrupt, TimestampNs(1)).unwrap(),
        LiquidationPhase::Closed(CloseOutcome::Uncovered)
    );
    assert_eq!(
        t_unc.on_snapshot(&healthy, TimestampNs(2)).unwrap(),
        LiquidationPhase::Inactive
    );
}

#[test]
fn issue_6_flat_non_healthy_accounts_never_report_recovered() {
    let m = linear_model();
    let bankrupt_snap = AccountSnapshot::new(-500, -500, -500, 0, 0);
    assert_eq!(assess_health(&bankrupt_snap, None), AccountHealth::Bankrupt);
    let empty_book = TestBook::flat(vec![], vec![]);
    let mut scratch = LiquidationScratch::default();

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
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &bankrupt_snap,
            None,
            &[],
            &[],
            &cfg(policy),
            &m,
            &empty_book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(plan.intents_count, 0);
        assert_eq!(plan.projected_deficit, 500);

        let mut tracker = LiquidationStateTracker::new(MarginCallConfig::default());
        assert_eq!(
            tracker.on_snapshot(&bankrupt_snap, TimestampNs(1)).unwrap(),
            LiquidationPhase::Active
        );
        let x = tracker.on_closeout_result(plan.outcome, false, plan.projected_deficit > 0);
        assert_eq!(x, XynthexOutcome::Uncovered);
        assert_eq!(tracker.phase(), LiquidationPhase::DeficitResolution);
    }

    // Target::Initial with cash >= 0, collateral >= im (0), but equity < 0 -> Bankrupt -> TargetMet, NOT Recovered.
    let neg_eq = AccountSnapshot::new(0, -100, 0, 0, 0);
    let init_plan = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &neg_eq,
        None,
        &[],
        &[],
        &cfg(CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Initial,
        }),
        &m,
        &empty_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(init_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(init_plan.projected_deficit, 100);

    // Defense-in-depth on tracker: Recovered with has_deficit=true goes to DeficitResolution.
    let mut t = LiquidationStateTracker::new(MarginCallConfig::default());
    assert_eq!(
        t.on_closeout_result(CloseoutOutcome::Recovered, false, true),
        XynthexOutcome::Uncovered
    );
    assert_eq!(t.phase(), LiquidationPhase::DeficitResolution);
}

#[test]
fn issue_7_pro_rata_lot_size_multiplier_and_upfront_validation() {
    let m = linear_model();
    let p_lot10 = pos(1, 5, 100, 10);
    let snap = AccountSnapshot::new(100, 100, 100, 500, 250);
    let book = TestBook::flat(
        vec![LiquidityLevel {
            price_ticks: 100,
            qty_lots: 1_000,
        }],
        vec![],
    );
    let mut scratch = LiquidationScratch::default();

    let pr = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &snap,
        None,
        &[p_lot10],
        &[],
        &cfg(CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 4,
        }),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(pr.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(1, 5, 100)]);
    assert_eq!(pr.projected_remaining_positions, 0);

    // Invalid lot_size / tick_size / contract_num / contract_den must return Err(InvalidParameters), never panic.
    let mut bad_lot = p_lot10;
    bad_lot.lot_size = 0;
    let mut bad_tick = p_lot10;
    bad_tick.tick_size = 0;
    let mut bad_cnum = p_lot10;
    bad_cnum.contract_num = 0;
    let mut bad_cden = p_lot10;
    bad_cden.contract_den = 0;
    for bad in [bad_lot, bad_tick, bad_cnum, bad_cden] {
        let err = plan_closeout_with_scratch(
            2,
            7,
            1,
            0,
            &AccountSnapshot::new(-1, 100, 100, 0, 0),
            None,
            &[bad],
            &[],
            &cfg(CloseoutPolicy::ProRataPortfolio {
                target: CloseoutTarget::Maintenance,
                non_monotone_grid_steps: 4,
            }),
            &m,
            &book,
            &mut scratch,
        );
        assert!(matches!(err, Err(LiquidationError::InvalidParameters(_))));
    }
}

#[test]
fn issue_8_endpoint_checks_uncounted_fallback_at_cap_and_truncate_on_budget_exhausted() {
    let m = linear_model();
    let book = SharedBook {
        sell: (0..10)
            .map(|i| LiquidityLevel {
                price_ticks: 100 - (i as u128 / 2),
                qty_lots: 5,
            })
            .collect(),
        buy: vec![],
        lookups: Cell::new(0),
    };

    // 1. T3 scenario: 20 positions x 4 levels (80 endpoint checks), budget 32 -> PartialCloseout with 0 search evals!
    let positions: Vec<PositionSnapshot> = (1..=20_u64).map(|id| pos(id, 20, 100, 1)).collect();
    let snap = AccountSnapshot::new(1_000, 1, 1, 4_000, 2_000);
    let c32 = CloseoutConfig {
        max_search_evals: 32,
        allow_non_monotone_fallback: false,
        ..cfg(CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        })
    };
    let mut scratch = LiquidationScratch::with_capacity(32, 256, 8);
    let plan = plan_closeout_with_scratch(
        1,
        1,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &c32,
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan.intents_count, 80);
    assert_eq!(plan.evals_used, 0);

    // 2. BudgetExhausted while cures_at_cap == true falls back to close_cap (TargetMet).
    let non_mono = CustomNonAdditiveModel {
        inner: m.clone(),
        force_guarantee: Some(MonotonicityGuarantee::NotGuaranteed),
    };
    let p1 = pos(1, 20, 100, 1);
    let curable_snap = AccountSnapshot::new(100, 70, 70, 200, 100);
    let cap_book = TestBook::flat(
        vec![LiquidityLevel {
            price_ticks: 100,
            qty_lots: 20,
        }],
        vec![],
    );
    let c_tiny = CloseoutConfig {
        max_search_evals: 2, // scan needs 6, cap 20 cures -> fallback to 20!
        allow_non_monotone_fallback: true,
        ..c32
    };
    let cap_plan = plan_closeout_with_scratch(
        2,
        1,
        1,
        0,
        &curable_snap,
        None,
        &[p1],
        &[],
        &c_tiny,
        &non_mono,
        &cap_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(cap_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(1, 20, 100)]);

    // 3a. BudgetExhausted before any Stage-3 intent is emitted preserves Stage-2 only.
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
    // Stage 2 raises +100 cash & +100 col (so cash=-90+100=10, col=4880+100=4980 vs mm=5000).
    let p_big = pos(1, 1_000, 100, 1);
    let snap_s2 = AccountSnapshot::new(-90, 4_880, 4_880, 10_000, 5_000);
    let c_trunc = CloseoutConfig {
        max_search_evals: 2,
        allow_non_monotone_fallback: true,
        ..c32
    };
    let lvl_book_lvl0_exhaust = TestBook::new(
        vec![
            (
                1,
                vec![LiquidityLevel {
                    price_ticks: 99,
                    qty_lots: 100,
                }],
            ),
            (
                99,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 1,
                }],
            ),
        ],
        vec![],
    );
    let b_plan_s2_only = plan_closeout_with_scratch(
        3,
        1,
        1,
        0,
        &snap_s2,
        None,
        &[p_big],
        &wf,
        &c_trunc,
        &non_mono,
        &lvl_book_lvl0_exhaust,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(b_plan_s2_only.outcome, CloseoutOutcome::BudgetExhausted);
    assert_eq!(b_plan_s2_only.intents_count, 1);
    assert_eq!(scratch.intents_buf.len(), 1);
    assert!(matches!(
        scratch.intents_buf[0],
        LiquidationIntent::SubmitSpotCollateralSale { asset: 99, .. }
    ));
    assert_eq!(b_plan_s2_only.projected_cash, 10);
    assert_eq!(b_plan_s2_only.projected_collateral, 4_980);
    assert_eq!(b_plan_s2_only.projected_remaining_positions, 1);

    // 3b. When Stage-3 already emitted a close order on Level 0 and Level 1 exhausts budget,
    // Level-0's Stage-3 progress is preserved alongside Stage-2 and PartialCloseout is returned.
    let lvl_book_small = TestBook::new(
        vec![
            (
                1,
                vec![
                    LiquidityLevel {
                        price_ticks: 100,
                        qty_lots: 2,
                    },
                    LiquidityLevel {
                        price_ticks: 99,
                        qty_lots: 100,
                    },
                ],
            ),
            (
                99,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 1,
                }],
            ),
        ],
        vec![],
    );
    let b_plan = plan_closeout_with_scratch(
        4,
        1,
        1,
        0,
        &snap_s2,
        None,
        &[p_big],
        &wf,
        &c_trunc,
        &non_mono,
        &lvl_book_small,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(b_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(b_plan.intents_count, 2);
    assert_eq!(scratch.intents_buf.len(), 2);
    assert!(matches!(
        scratch.intents_buf[0],
        LiquidationIntent::SubmitSpotCollateralSale { asset: 99, .. }
    ));
    assert_eq!(close_orders(&scratch), vec![(1, 2, 100)]);
    assert_eq!(b_plan.projected_cash, 10);
    assert_eq!(b_plan.projected_collateral, 4_980);
    assert_eq!(b_plan.projected_remaining_positions, 1);
}

#[test]
fn issue_11_tracker_enforces_cure_target_maintenance_initial_and_flat() {
    // 1. CureTarget::Initial: Active/MarginCall do not cure between MM and IM; Inactive stays Inactive.
    let mut t_init = LiquidationStateTracker::new(MarginCallConfig {
        grace_duration_ns: Some(1_000),
        cure_target: CloseoutTarget::Initial,
        hard_mm_bps: None,
    });
    let between = AccountSnapshot::new(100, 100, 50, 100, 50);
    let under_mm = AccountSnapshot::new(100, 100, 40, 100, 50);
    let at_im = AccountSnapshot::new(100, 100, 100, 100, 50);

    // Healthy account between MM and IM stays Inactive initially.
    assert_eq!(
        t_init.on_snapshot(&between, TimestampNs(1)).unwrap(),
        LiquidationPhase::Inactive
    );
    // Breaching MM enters MarginCall.
    assert_eq!(
        t_init.on_snapshot(&under_mm, TimestampNs(2)).unwrap(),
        LiquidationPhase::MarginCall {
            since: TimestampNs(2),
            deadline: TimestampNs(1_002),
        }
    );
    // Moving back to MM (still < IM) remains in MarginCall before deadline, escalates at deadline.
    assert_eq!(
        t_init.on_snapshot(&between, TimestampNs(500)).unwrap(),
        LiquidationPhase::MarginCall {
            since: TimestampNs(2),
            deadline: TimestampNs(1_002),
        }
    );
    assert_eq!(
        t_init.on_snapshot(&between, TimestampNs(1_002)).unwrap(),
        LiquidationPhase::Active
    );
    // Remains Active until collateral >= IM.
    assert_eq!(
        t_init.on_snapshot(&between, TimestampNs(1_100)).unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(
        t_init.on_snapshot(&at_im, TimestampNs(1_200)).unwrap(),
        LiquidationPhase::Inactive
    );

    // 2. CureTarget::Flat: requires no open positions via on_snapshot_with_open_positions (or 0 margins).
    let mut t_flat = LiquidationStateTracker::new(MarginCallConfig {
        grace_duration_ns: None,
        cure_target: CloseoutTarget::Flat,
        hard_mm_bps: None,
    });
    assert_eq!(
        t_flat
            .on_snapshot_with_open_positions(&under_mm, TimestampNs(1), true)
            .unwrap(),
        LiquidationPhase::Active
    );
    // Even collateral >= IM does not cure Flat while open positions remain!
    assert_eq!(
        t_flat
            .on_snapshot_with_open_positions(&at_im, TimestampNs(2), true)
            .unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(
        t_flat
            .on_snapshot_with_open_positions(&at_im, TimestampNs(3), false)
            .unwrap(),
        LiquidationPhase::Inactive
    );

    // Fallback on_snapshot with Flat infers open positions from im/mm > 0.
    assert_eq!(
        t_flat.on_snapshot(&under_mm, TimestampNs(4)).unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(
        t_flat.on_snapshot(&at_im, TimestampNs(5)).unwrap(),
        LiquidationPhase::Active
    );
    let flat_snap = AccountSnapshot::new(100, 100, 100, 0, 0);
    assert_eq!(
        t_flat.on_snapshot(&flat_snap, TimestampNs(6)).unwrap(),
        LiquidationPhase::Inactive
    );
}

#[test]
fn issue_14_i128_min_delta_notional_cash_and_equity_never_overflow() {
    let m = linear_model();
    let mut p_min = pos(1, 10, 100, 1);
    p_min.delta_notional = i128::MIN;
    let mut p_max = pos(2, 10, 100, 1);
    p_max.delta_notional = i128::MAX;

    let snap = AccountSnapshot::new(i128::MIN, i128::MIN, 10, 200, 100);
    let book = TestBook::new(
        vec![
            (
                1,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 10,
                }],
            ),
            (
                2,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 10,
                }],
            ),
        ],
        vec![],
    );
    let mut scratch = LiquidationScratch::default();

    // HighestDeltaRisk sorts i128::MIN (magnitude 2^127) ahead of i128::MAX (magnitude 2^127 - 1).
    let plan = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &snap,
        None,
        &[p_max, p_min],
        &[],
        &cfg(CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::HighestDeltaRisk,
            target: CloseoutTarget::Maintenance,
        }),
        &m,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan.projected_deficit, i128::MAX);
    assert_eq!(close_orders(&scratch), vec![(1, 10, 100), (2, 10, 100)]);

    // FullFlatten with equity = i128::MIN and empty book saturates deficit to i128::MAX without panicking.
    let empty = TestBook::flat(vec![], vec![]);
    let ff = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &snap,
        None,
        &[p_min],
        &[],
        &cfg(CloseoutPolicy::FullFlatten),
        &m,
        &empty,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(ff.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(ff.projected_deficit, i128::MAX);
}
