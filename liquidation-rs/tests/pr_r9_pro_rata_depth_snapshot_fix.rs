//! Regression tests for `#85`:
//! `ProRataPortfolio` snapshots visible book depth once per unique `(instrument_id, side)`
//! into [`LiquidationScratch`] and caches per-row slippage prefixes without duplicate book
//! lookups or O(rows * levels) copying.

use std::cell::{Cell, RefCell};

use liquidation_rs::{
    AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOutcome,
    CloseoutPolicy, CloseoutTarget, InstrumentMarginProfile, LinearInstrumentRates,
    LiquidationError, LiquidationIntent, LiquidationScratch, LiquidityLevel, MarginModel,
    MonotonicityGuarantee, MonotonicityQuery, PerPositionLinearModel, PositionSnapshot,
    PredicateContext, ReferencePriceMode, plan_closeout_with_scratch,
};

struct CountingBook {
    sell: Vec<(u64, Vec<LiquidityLevel>)>,
    buy: Vec<(u64, Vec<LiquidityLevel>)>,
    lookups: Cell<usize>,
    calls: RefCell<Vec<(u64, bool)>>,
}

impl CountingBook {
    fn new(sell: Vec<(u64, Vec<LiquidityLevel>)>, buy: Vec<(u64, Vec<LiquidityLevel>)>) -> Self {
        Self {
            sell,
            buy,
            lookups: Cell::new(0),
            calls: RefCell::new(Vec::new()),
        }
    }

    fn reset_counts(&self) {
        self.lookups.set(0);
        self.calls.borrow_mut().clear();
    }

    fn lookups(&self) -> usize {
        self.lookups.get()
    }

    fn calls(&self) -> Vec<(u64, bool)> {
        self.calls.borrow().clone()
    }
}

impl BookLiquidityView for CountingBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        self.lookups.set(self.lookups.get() + 1);
        self.calls.borrow_mut().push((instrument_id, is_sell_close));
        let map = if is_sell_close { &self.sell } else { &self.buy };
        map.iter()
            .find(|(id, _)| *id == instrument_id)
            .map_or(&[], |(_, lvls)| lvls.as_slice())
    }
}

fn lvl(price_ticks: u128, qty_lots: u64) -> LiquidityLevel {
    LiquidityLevel {
        price_ticks,
        qty_lots,
    }
}

fn linear_model(mm_num: i128, im_num: i128, rate_den: i128) -> PerPositionLinearModel {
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

fn make_pos(
    instrument_id: u64,
    qty_lots: i64,
    mark_ticks: u128,
    model: &PerPositionLinearModel,
) -> PositionSnapshot {
    let mut p = PositionSnapshot {
        instrument_id,
        quantity_lots: qty_lots,
        mark_price_ticks: mark_ticks,
        index_price_ticks: mark_ticks,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (im, mm) = model.position_margin(&p).unwrap();
    p.initial_margin = im;
    p.maintenance_margin = mm;
    p
}

fn cfg(
    target: CloseoutTarget,
    reference_mode: ReferencePriceMode,
    slip_num: u128,
    slip_den: u128,
    max_levels: usize,
) -> CloseoutConfig {
    CloseoutConfig {
        policy: CloseoutPolicy::ProRataPortfolio {
            target,
            non_monotone_grid_steps: 16,
        },
        reference_mode,
        max_slippage_num: slip_num,
        max_slippage_den: slip_den,
        max_levels,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 64,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    }
}

fn close_orders(scratch: &LiquidationScratch) -> Vec<(u64, bool, u64, u128)> {
    scratch
        .intents_buf
        .iter()
        .filter_map(|i| match *i {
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

fn total_emitted_lots(scratch: &LiquidationScratch) -> u64 {
    close_orders(scratch)
        .iter()
        .map(|(_, _, qty, _)| *qty)
        .sum()
}

#[test]
fn issue_85_exact_reproducer_128_rows_64_levels_single_lookup() {
    let model = linear_model(1, 2, 10);
    let levels: Vec<LiquidityLevel> = (0..64_u128).map(|i| lvl(10_000 - i, 10)).collect();
    let book = CountingBook::new(vec![(1, levels)], vec![]);

    // 128 equal long rows (5 lots each = 640 total lots) matching 64 levels * 10 lots = 640 lots.
    let row5 = make_pos(1, 5, 10_000, &model);
    let positions_5 = vec![row5; 128];
    let snap = AccountSnapshot::new(0, 100, 100, 128_000, 64_000);
    let mut scratch = LiquidationScratch::with_capacity(128, 256, 8);
    let config = cfg(CloseoutTarget::Flat, ReferencePriceMode::Mark, 5, 100, 64);

    let plan_full = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &snap,
        None,
        &positions_5,
        &[],
        &config,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();

    assert_eq!(plan_full.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan_full.projected_remaining_positions, 0);
    assert_eq!(book.lookups(), 1);
    assert_eq!(book.calls(), vec![(1, true)]);
    assert_eq!(scratch.pro_rata_levels_len(), 64);
    assert_eq!(total_emitted_lots(&scratch), 640);

    let expected_orders_5: Vec<(u64, bool, u64, u128)> = (0..128_usize)
        .map(|row_idx| (1, true, 5, 10_000 - (row_idx as u128 / 2)))
        .collect();
    assert_eq!(close_orders(&scratch), expected_orders_5);

    // 128 equal long rows (10 lots each = 1,280 total lots) against 64 levels * 10 lots = 640 lots.
    book.reset_counts();
    let row10 = make_pos(1, 10, 10_000, &model);
    let positions_10 = vec![row10; 128];
    let plan_partial = plan_closeout_with_scratch(
        2,
        7,
        2,
        0,
        &snap,
        None,
        &positions_10,
        &[],
        &config,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();

    assert_eq!(plan_partial.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_partial.projected_remaining_positions, 64);
    assert_eq!(book.lookups(), 1);
    assert_eq!(book.calls(), vec![(1, true)]);
    assert_eq!(scratch.pro_rata_levels_len(), 64);
    assert_eq!(total_emitted_lots(&scratch), 640);

    let expected_orders_10: Vec<(u64, bool, u64, u128)> = (0..64_u128)
        .map(|lvl_idx| (1, true, 10, 10_000 - lvl_idx))
        .collect();
    assert_eq!(close_orders(&scratch), expected_orders_10);

    // `max_levels == 0` performs zero book lookups and caches zero levels.
    book.reset_counts();
    let zero_lvl_cfg = cfg(CloseoutTarget::Flat, ReferencePriceMode::Mark, 5, 100, 0);
    let plan_zero = plan_closeout_with_scratch(
        3,
        7,
        3,
        0,
        &snap,
        None,
        &positions_10,
        &[],
        &zero_lvl_cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_zero.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(book.lookups(), 0);
    assert_eq!(scratch.pro_rata_levels_len(), 0);
    assert_eq!(total_emitted_lots(&scratch), 0);

    // Invalid position parameters fail upfront before any book lookup.
    book.reset_counts();
    let mut bad_pos = row10;
    bad_pos.lot_size = 0;
    let err = plan_closeout_with_scratch(
        4,
        7,
        4,
        0,
        &snap,
        None,
        &[row10, bad_pos],
        &[],
        &config,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap_err();
    assert!(matches!(err, LiquidationError::InvalidParameters(_)));
    assert_eq!(book.lookups(), 0);
}

#[test]
fn issue_85_heterogeneous_row_slippage_limits_and_shared_cursor() {
    let model = linear_model(1, 2, 10);
    let mut scratch = LiquidationScratch::with_capacity(16, 64, 8);

    // Sell-side (long positions) book: 5 levels at 100, 99, 98, 97, 96 (10 lots each = 50 lots).
    // With 1% max slippage:
    // - mark = 100 -> limit = ceil(99.00) = 99 -> prefix len = 2 ([100, 99])
    // - mark = 98  -> limit = ceil(97.02) = 98 -> prefix len = 3 ([100, 99, 98])
    // - mark = 96  -> limit = ceil(95.04) = 96 -> prefix len = 5 ([100, 99, 98, 97, 96])
    let sell_levels = vec![
        lvl(100, 10),
        lvl(99, 10),
        lvl(98, 10),
        lvl(97, 10),
        lvl(96, 10),
    ];
    let buy_levels = vec![
        lvl(100, 10),
        lvl(101, 10),
        lvl(102, 10),
        lvl(103, 10),
        lvl(104, 10),
    ];
    let book = CountingBook::new(vec![(1, sell_levels)], vec![(1, buy_levels)]);

    // 1. Long / Sell, Flat: wider-first vs tighter-first.
    let wide_long = make_pos(1, 25, 96, &model); // permits all 5 levels [100..=96]
    let tight_long = make_pos(1, 15, 100, &model); // permits only 2 levels [100, 99]
    let snap_flat = AccountSnapshot::new(0, 10, 10, 800, 400);
    let cfg_flat = cfg(CloseoutTarget::Flat, ReferencePriceMode::Mark, 1, 100, 32);

    // Wider first: wide_long consumes [100(10), 99(10), 98(5)] -> cursor at idx 2, used 5;
    // tight_long has level_len = 2, so cursor.next_level_idx (2) >= 2 -> closes 0!
    book.reset_counts();
    let plan_wide_first = plan_closeout_with_scratch(
        10,
        1,
        1,
        0,
        &snap_flat,
        None,
        &[wide_long, tight_long],
        &[],
        &cfg_flat,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(book.lookups(), 1);
    assert_eq!(scratch.pro_rata_levels_len(), 5);
    assert_eq!(plan_wide_first.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_wide_first.projected_remaining_positions, 1);
    assert_eq!(
        close_orders(&scratch),
        vec![(1, true, 10, 100), (1, true, 10, 99), (1, true, 5, 98)]
    );

    // Tighter first: tight_long consumes [100(10), 99(5)] -> cursor at idx 1, used 5;
    // wide_long resumes from idx 1, used 5 -> consumes [99(5), 98(10), 97(10)].
    book.reset_counts();
    let plan_tight_first = plan_closeout_with_scratch(
        11,
        1,
        2,
        0,
        &snap_flat,
        None,
        &[tight_long, wide_long],
        &[],
        &cfg_flat,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(book.lookups(), 1);
    assert_eq!(scratch.pro_rata_levels_len(), 5);
    assert_eq!(plan_tight_first.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan_tight_first.projected_remaining_positions, 0);
    assert_eq!(
        close_orders(&scratch),
        vec![
            (1, true, 10, 100),
            (1, true, 5, 99),
            (1, true, 5, 99),
            (1, true, 10, 98),
            (1, true, 10, 97),
        ]
    );

    // 2. Short / Buy, Flat: wider-first vs tighter-first.
    // With 1% max slippage:
    // - mark = 100 -> limit = floor(101.00) = 101 -> prefix len = 2 ([100, 101])
    // - mark = 104 -> limit = floor(105.04) = 105 -> prefix len = 5 ([100..=104])
    let wide_short = make_pos(1, -25, 104, &model);
    let tight_short = make_pos(1, -15, 100, &model);

    book.reset_counts();
    let plan_short_wide_first = plan_closeout_with_scratch(
        12,
        1,
        3,
        0,
        &snap_flat,
        None,
        &[wide_short, tight_short],
        &[],
        &cfg_flat,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(book.lookups(), 1);
    assert_eq!(scratch.pro_rata_levels_len(), 5);
    assert_eq!(
        plan_short_wide_first.outcome,
        CloseoutOutcome::PartialCloseout
    );
    assert_eq!(plan_short_wide_first.projected_remaining_positions, 1);
    assert_eq!(
        close_orders(&scratch),
        vec![(1, false, 10, 100), (1, false, 10, 101), (1, false, 5, 102)]
    );

    book.reset_counts();
    let plan_short_tight_first = plan_closeout_with_scratch(
        13,
        1,
        4,
        0,
        &snap_flat,
        None,
        &[tight_short, wide_short],
        &[],
        &cfg_flat,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(book.lookups(), 1);
    assert_eq!(scratch.pro_rata_levels_len(), 5);
    assert_eq!(plan_short_tight_first.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan_short_tight_first.projected_remaining_positions, 0);
    assert_eq!(
        close_orders(&scratch),
        vec![
            (1, false, 10, 100),
            (1, false, 5, 101),
            (1, false, 5, 101),
            (1, false, 10, 102),
            (1, false, 10, 103),
        ]
    );

    // 3. Maintenance target (long/sell and short/buy), plus verifying MonotonicityQuery leg slices
    //    match each row's exact slippage prefix and `last_limit` cache handles mixed/repeated limits.
    struct PrefixInspectingModel {
        inner: PerPositionLinearModel,
        seen_leg_lens: RefCell<Vec<usize>>,
    }
    impl MarginModel for PrefixInspectingModel {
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
            if let MonotonicityQuery::ProRataPortfolio { legs } = ctx.query {
                let mut guard = self.seen_leg_lens.borrow_mut();
                guard.clear();
                for leg in legs {
                    guard.push(leg.available_levels.len());
                }
            }
            self.inner.monotone_domain(ctx)
        }
    }

    let inspect_model = PrefixInspectingModel {
        inner: model.clone(),
        seen_leg_lens: RefCell::new(Vec::new()),
    };
    let cfg_maint = cfg(
        CloseoutTarget::Maintenance,
        ReferencePriceMode::Mark,
        1,
        100,
        32,
    );

    // Long Maintenance: rows [tight_100 (len 2), tight_100_dup (len 2), mid_98 (len 3), wide_96 (len 5)]
    // Total MM = (10*100 + 10*100 + 10*98 + 10*96) * 0.1 = 394; col = 300 -> underwater!
    let long_rows = [
        make_pos(1, 10, 100, &model),
        make_pos(1, 10, 100, &model),
        make_pos(1, 10, 98, &model),
        make_pos(1, 10, 96, &model),
    ];
    let snap_maint = AccountSnapshot::new(100, 300, 300, 800, 394);
    book.reset_counts();
    let plan_long_maint = plan_closeout_with_scratch(
        14,
        1,
        5,
        0,
        &snap_maint,
        None,
        &long_rows,
        &[],
        &cfg_maint,
        &inspect_model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_long_maint.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(book.lookups(), 1);
    assert_eq!(scratch.pro_rata_levels_len(), 5);
    assert_eq!(&*inspect_model.seen_leg_lens.borrow(), &[2, 2, 3, 5]);
    // Ensure no intent exceeded its row's slippage limit and every level was within capacity.
    for &(inst, is_sell, qty, px) in &close_orders(&scratch) {
        assert_eq!(inst, 1);
        assert!(is_sell);
        assert!(qty <= 10);
        assert!(px >= 96);
    }

    // Short Maintenance: rows [wide_104 (len 5), tight_100 (len 2), tight_100_dup (len 2)]
    // Total MM = (20*104 + 10*100 + 10*100) * 0.1 = 408; col = 300 -> underwater!
    let short_rows = [
        make_pos(1, -20, 104, &model),
        make_pos(1, -10, 100, &model),
        make_pos(1, -10, 100, &model),
    ];
    let snap_short_maint = AccountSnapshot::new(100, 300, 300, 800, 408);
    book.reset_counts();
    let plan_short_maint = plan_closeout_with_scratch(
        15,
        1,
        6,
        0,
        &snap_short_maint,
        None,
        &short_rows,
        &[],
        &cfg_maint,
        &inspect_model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_short_maint.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(book.lookups(), 1);
    assert_eq!(scratch.pro_rata_levels_len(), 5);
    assert_eq!(&*inspect_model.seen_leg_lens.borrow(), &[5, 2, 2]);
}

#[test]
fn issue_85_multi_instrument_and_both_sides_one_lookup_per_unique_pair() {
    let model = linear_model(1, 2, 10);
    let book = CountingBook::new(
        vec![
            (1, vec![lvl(100, 10), lvl(99, 10), lvl(98, 10)]),
            (2, vec![lvl(200, 15), lvl(199, 15)]),
            (4, vec![lvl(400, 50)]),
        ],
        vec![
            (1, vec![lvl(101, 8), lvl(102, 8)]),
            (
                3,
                vec![lvl(301, 20), lvl(302, 20), lvl(303, 20), lvl(304, 20)],
            ),
            (4, vec![lvl(401, 50)]),
        ],
    );

    let positions = [
        // 3 long rows on inst 1 -> 1 sell lookup (3 levels)
        make_pos(1, 5, 100, &model),
        make_pos(1, 5, 100, &model),
        make_pos(1, 5, 100, &model),
        // 2 short rows on inst 1 -> 1 buy lookup (2 levels)
        make_pos(1, -4, 100, &model),
        make_pos(1, -4, 100, &model),
        // 4 long rows on inst 2 -> 1 sell lookup (2 levels)
        make_pos(2, 3, 200, &model),
        make_pos(2, 3, 200, &model),
        make_pos(2, 3, 200, &model),
        make_pos(2, 3, 200, &model),
        // 2 short rows on inst 3 -> 1 buy lookup (4 levels, capped to max_levels=3)
        make_pos(3, -10, 300, &model),
        make_pos(3, -10, 300, &model),
        // zero-qty row on inst 4 -> skipped, 0 lookups!
        make_pos(4, 0, 400, &model),
    ];

    let snap = AccountSnapshot::new(0, 100, 100, 20_000, 10_000);
    let mut scratch = LiquidationScratch::with_capacity(16, 64, 8);
    let config = cfg(CloseoutTarget::Flat, ReferencePriceMode::Mark, 5, 100, 3);

    let plan = plan_closeout_with_scratch(
        20,
        9,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &config,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();

    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan.projected_remaining_positions, 0);
    // Exactly 1 lookup per unique `(instrument_id, side)` among open rows:
    // (1, false), (1, true), (2, true), (3, false) -> 4 lookups total.
    assert_eq!(book.lookups(), 4);
    assert_eq!(
        book.calls(),
        vec![(1, false), (1, true), (2, true), (3, false)]
    );
    // Total snapshotted levels = 2 + 3 + 2 + min(4, 3) = 10.
    assert_eq!(scratch.pro_rata_levels_len(), 10);
    // Total lots closed = 15 + 8 + 12 + 20 = 55.
    assert_eq!(total_emitted_lots(&scratch), 55);
}
