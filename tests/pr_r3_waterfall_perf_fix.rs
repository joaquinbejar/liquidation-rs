//! Regression tests for #45 (`fix/r3-waterfall-repeat-price-cache`).
//!
//! Covers consecutive identical-price thin levels when `credited_collateral_per_lot`
//! is close to net sale proceeds per lot, `(price_ticks, max_infeasible_k)` caching
//! across repeated levels, non-positive slope caching, expanding `k_max` at the same
//! price, non-monotone dips (`first_pos_k`), mixed cash/MM shortfall transitions,
//! multi-asset / price-transition cache isolation, and randomized differential tests
//! against an exact brute-force oracle.

use liquidation_rs::waterfall::level_proceeds;
use liquidation_rs::{
    BookLiquidityView, CollateralPriority, LiquidationIntent, LiquidityLevel, ReferencePriceMode,
    U256, WaterfallSummary, ceil_to_tick, plan_collateral_waterfall,
};

struct MapBook {
    sell: Vec<(u64, Vec<LiquidityLevel>)>,
}

impl MapBook {
    fn single(asset_id: u64, levels: Vec<LiquidityLevel>) -> Self {
        Self {
            sell: vec![(asset_id, levels)],
        }
    }
}

impl BookLiquidityView for MapBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if !is_sell_close {
            return &[];
        }
        for (id, lvls) in &self.sell {
            if *id == instrument_id {
                return lvls.as_slice();
            }
        }
        &[]
    }
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut z = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        self.0 = z;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
        lo + (self.next_u64() % (hi_inclusive - lo + 1))
    }
}

#[allow(clippy::too_many_arguments)]
fn brute_force_waterfall(
    account_id: u64,
    priorities: &[CollateralPriority],
    book: &MapBook,
    initial_mm_shortfall: i128,
    initial_cash_shortfall: i128,
    max_levels: usize,
    taker_fee_num: i128,
    taker_fee_den: i128,
) -> (WaterfallSummary, Vec<LiquidationIntent>) {
    let mut mm_balance = initial_mm_shortfall.max(0);
    let mut rem_cash = initial_cash_shortfall.max(0);
    let mut summary = WaterfallSummary::default();
    let mut intents = Vec::new();
    let mut next_id = 1_u64;

    if (mm_balance <= 0 && rem_cash == 0) || max_levels == 0 {
        return (summary, intents);
    }

    for entry in priorities {
        if mm_balance <= 0 && rem_cash == 0 {
            break;
        }
        if entry.available_lots < entry.min_lot {
            continue;
        }
        let ref_price = match entry.reference_mode {
            ReferencePriceMode::Index => entry.index_price_ticks,
            ReferencePriceMode::Mark => entry.mark_price_ticks,
        };
        if ref_price == 0 {
            continue;
        }
        let sell_limit = ceil_to_tick(
            U256::mul_u128(ref_price, entry.max_slippage_den - entry.max_slippage_num),
            U256::from_u128(entry.max_slippage_den),
            entry.tick_size,
        )
        .unwrap();

        let mut remaining_asset_lots = entry.available_lots;
        for level in book
            .opposite_levels(entry.asset_id, true)
            .iter()
            .take(max_levels)
        {
            let rem_mm = mm_balance.max(0);
            if rem_mm == 0 && rem_cash == 0 {
                break;
            }
            if (remaining_asset_lots / entry.lot_size) * entry.lot_size < entry.min_lot
                || level.price_ticks < sell_limit
            {
                break;
            }
            if level.qty_lots == 0 {
                continue;
            }
            let max_step_lots = remaining_asset_lots.min(level.qty_lots);
            let grid_max = (max_step_lots / entry.lot_size) * entry.lot_size;
            if grid_max < entry.min_lot {
                continue;
            }
            let k_min = entry.min_lot.div_ceil(entry.lot_size);
            let k_max = grid_max / entry.lot_size;
            let price_i = i128::try_from(level.price_ticks).unwrap();

            let eval = |k: u64| {
                level_proceeds(
                    k * entry.lot_size,
                    price_i,
                    entry.contract_num,
                    entry.contract_den,
                    taker_fee_num,
                    taker_fee_den,
                    entry.credited_collateral_per_lot,
                )
                .unwrap()
            };

            let (max_cash, max_col_gain) = eval(k_max);
            let helps_cash = rem_cash > 0 && max_cash > 0;
            let first_pos_mm = (k_min..=k_max).find(|&k| eval(k).1 > 0);
            let helps_mm = rem_mm > 0 && first_pos_mm.is_some();

            if !helps_cash && !helps_mm {
                continue;
            }

            let k_cash = if helps_cash {
                (k_min..=k_max)
                    .find(|&k| eval(k).0 >= rem_cash)
                    .unwrap_or(k_max)
            } else {
                0
            };

            let (k_mm, mm_reached) = if helps_mm {
                if let Some(k) = (k_min..=k_max).find(|&k| eval(k).1 >= rem_mm) {
                    (k, true)
                } else if max_col_gain > 0 {
                    (k_max, false)
                } else {
                    (first_pos_mm.unwrap(), false)
                }
            } else {
                (0, false)
            };

            let mut k_chosen = k_cash.max(k_mm);
            if mm_reached
                && k_cash > k_mm
                && eval(k_chosen).1 < rem_mm
                && let Some(k_step) = ((k_chosen + 1)..=k_max).find(|&k| eval(k).1 >= rem_mm)
            {
                k_chosen = k_step;
            }

            let close_lots = k_chosen * entry.lot_size;
            let (level_cash, level_col_gain) = eval(k_chosen);
            intents.push(LiquidationIntent::SubmitSpotCollateralSale {
                intent_id: next_id,
                account: account_id,
                asset: entry.asset_id,
                qty_lots: close_lots,
                limit_ticks: level.price_ticks,
            });
            next_id += 1;
            remaining_asset_lots -= close_lots;
            rem_cash = rem_cash.saturating_sub(level_cash).max(0);
            mm_balance = mm_balance.checked_sub(level_col_gain).unwrap();
            summary.net_cash_proceeds += level_cash;
            summary.net_collateral_gain += level_col_gain;
            summary.intents_emitted += 1;
        }
    }

    (summary, intents)
}

#[test]
fn issue_45_repro_repeated_same_price_thin_levels_near_credited_collateral() {
    // Exact scenario from #45:
    // contract = 1 / 1e12, credited_collateral_per_lot = 1_000,
    // price chosen so net proceeds per lot = 1_000 + s (with small fee),
    // mm_shortfall = 1e12, repeated levels at the same price, each one lot short
    // of the first lot count whose integer col_gain reaches 1.
    let cden = 1_000_000_000_000_i128;
    let credited = 1_000_i128;
    let fee_num = 5_i128;
    let fee_den = 10_000_i128;
    let mm_gap = 1_000_000_000_000_i128;

    // Test all four s scales from issue #45 (plus a 2_000-level deep book for s = 1e-5).
    let cases = [
        // (extra_ticks_above_credited_gross, expected_first_crossing_k, num_levels)
        // gross_per_lot = 1000 * 1e12 / (1 - 0.0005) ~= 1_000_500_250_125_063
        (10_000_000_000_u128, 101_u64, 10_usize), // s ~ 1e-2
        (1_000_000_000_u128, 1_001_u64, 10_usize), // s ~ 1e-3
        (250_000_000_u128, 4_003_u64, 10_usize),  // s ~ 2.5e-4
        (10_000_000_u128, 100_051_u64, 2_000_usize), // s ~ 1e-5, deep repeat book
    ];

    for (delta_ticks, _approx_cross, num_levels) in cases {
        // Choose price so gross(1)*(1-fee) > 1000 by roughly delta_ticks / 1e12 per lot:
        // base break-even price = ceil(1000 * 1e12 * 10000 / 9995) = 1_000_500_250_125_063
        let base_price = 1_000_500_250_125_063_u128;
        let price = base_price + delta_ticks;
        let price_i = i128::try_from(price).unwrap();

        // Find exact first k >= 1 with col_gain(k) >= 1 by binary search around 1e12 / delta_ticks.
        let est = (cden as u128 / delta_ticks).max(1) as u64;
        let mut thin_qty = 0_u64;
        for probe in est.saturating_sub(200)..=(est + 2_000) {
            if probe == 0 {
                continue;
            }
            let (_, gain) =
                level_proceeds(probe, price_i, 1, cden, fee_num, fee_den, credited).unwrap();
            if gain >= 1 {
                thin_qty = probe - 1;
                break;
            }
        }
        assert!(
            thin_qty > 0,
            "failed to locate crossing for delta={delta_ticks}"
        );
        assert!(
            level_proceeds(thin_qty, price_i, 1, cden, fee_num, fee_den, credited)
                .unwrap()
                .1
                <= 0
        );
        assert!(
            level_proceeds(thin_qty + 1, price_i, 1, cden, fee_num, fee_den, credited)
                .unwrap()
                .1
                >= 1
        );

        let prio = [CollateralPriority {
            asset_id: 1,
            available_lots: 1_000_000_000,
            min_lot: 1,
            lot_size: 1,
            contract_num: 1,
            contract_den: cden,
            index_price_ticks: price,
            mark_price_ticks: price,
            tick_size: 1,
            credited_collateral_per_lot: credited,
            max_slippage_num: 1,
            max_slippage_den: 10,
            reference_mode: ReferencePriceMode::Index,
        }];

        // All `num_levels` identical-price thin levels at `thin_qty` -> 0 intents emitted.
        let book_infeasible = MapBook::single(
            1,
            vec![
                LiquidityLevel {
                    price_ticks: price,
                    qty_lots: thin_qty,
                };
                num_levels
            ],
        );
        let mut intents = Vec::new();
        let mut next_id = 1_u64;
        let summary = plan_collateral_waterfall(
            45,
            &prio,
            &book_infeasible,
            mm_gap,
            0,
            num_levels,
            fee_num,
            fee_den,
            &mut next_id,
            &mut intents,
        )
        .unwrap();
        assert_eq!(summary, WaterfallSummary::default());
        assert!(intents.is_empty());

        // Appending one more level at the same price with `thin_qty + 1` lots must still
        // find the exact crossing and emit 1 intent for `thin_qty + 1` lots.
        let mut levels_with_cross = vec![
            LiquidityLevel {
                price_ticks: price,
                qty_lots: thin_qty,
            };
            num_levels
        ];
        levels_with_cross.push(LiquidityLevel {
            price_ticks: price,
            qty_lots: thin_qty + 1,
        });
        let book_cross = MapBook::single(1, levels_with_cross);
        intents.clear();
        next_id = 1;
        let summary_cross = plan_collateral_waterfall(
            45,
            &prio,
            &book_cross,
            mm_gap,
            0,
            num_levels + 1,
            fee_num,
            fee_den,
            &mut next_id,
            &mut intents,
        )
        .unwrap();
        assert_eq!(summary_cross.intents_emitted, 1);
        assert_eq!(summary_cross.net_collateral_gain, 1);
        assert_eq!(
            intents,
            vec![LiquidationIntent::SubmitSpotCollateralSale {
                intent_id: 1,
                account: 45,
                asset: 1,
                qty_lots: thin_qty + 1,
                limit_ticks: price,
            }]
        );
    }
}

#[test]
fn issue_45_expanding_k_max_and_non_positive_slope_at_same_price() {
    // 1. Expanding k_max at the same price:
    //    Level 0: qty=50 (infeasible) -> max_infeasible_k = 50
    //    Level 1: qty=40 (<= 50, cache hit)
    //    Level 2: qty=80 (> 50, still infeasible) -> max_infeasible_k = 80
    //    Level 3: qty=75 (<= 80, cache hit)
    //    Level 4: qty=150 (> 80, crossing exists at k=101!) -> emits 101 lots.
    let price = 1_000_500_250_125_063_u128 + 10_000_000_000_u128;
    let cden = 1_000_000_000_000_i128;
    let prio = [CollateralPriority {
        asset_id: 7,
        available_lots: 1_000,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: cden,
        index_price_ticks: price,
        mark_price_ticks: price,
        tick_size: 1,
        credited_collateral_per_lot: 1_000,
        max_slippage_num: 1,
        max_slippage_den: 10,
        reference_mode: ReferencePriceMode::Index,
    }];
    let book = MapBook::single(
        7,
        vec![
            LiquidityLevel {
                price_ticks: price,
                qty_lots: 50,
            },
            LiquidityLevel {
                price_ticks: price,
                qty_lots: 40,
            },
            LiquidityLevel {
                price_ticks: price,
                qty_lots: 80,
            },
            LiquidityLevel {
                price_ticks: price,
                qty_lots: 75,
            },
            LiquidityLevel {
                price_ticks: price,
                qty_lots: 150,
            },
        ],
    );
    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let summary = plan_collateral_waterfall(
        7,
        &prio,
        &book,
        1,
        0,
        10,
        5,
        10_000,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    let (bf_summary, bf_intents) = brute_force_waterfall(7, &prio, &book, 1, 0, 10, 5, 10_000);
    assert_eq!(summary, bf_summary);
    assert_eq!(intents, bf_intents);
    assert_eq!(summary.intents_emitted, 1);

    // 2. Non-positive slope across expanding and shrinking same-price levels -> 0 intents.
    let prio_non_pos = [CollateralPriority {
        asset_id: 8,
        available_lots: 5_000,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 100,
        mark_price_ticks: 100,
        tick_size: 1,
        credited_collateral_per_lot: 100, // fee > 0 => net_cash_per_lot < 100 => slope <= 0
        max_slippage_num: 1,
        max_slippage_den: 10,
        reference_mode: ReferencePriceMode::Index,
    }];
    let book_non_pos = MapBook::single(
        8,
        vec![
            LiquidityLevel {
                price_ticks: 100,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 100,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 100,
                qty_lots: 250,
            },
            LiquidityLevel {
                price_ticks: 100,
                qty_lots: 100,
            },
        ],
    );
    intents.clear();
    next_id = 1;
    let s_np = plan_collateral_waterfall(
        8,
        &prio_non_pos,
        &book_non_pos,
        50,
        0,
        10,
        1,
        1_000,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s_np, WaterfallSummary::default());
    assert!(intents.is_empty());
}

#[test]
fn issue_45_non_monotone_dip_and_mixed_cash_mm_transitions() {
    // Dip example: price=16, cnum=1, cden=10, fee=35/100, cr=1 -> q=25 (+1), q=26 (0), q=24 (0).
    // Repeated same-price levels with qty [24, 26, 24, 26, 50] and rem_mm = 3:
    // - Level 0 (24): infeasible -> max_infeasible_k = 24
    // - Level 1 (26): finds first_pos_k = 25, sells 25 (rem_mm -> 2)
    // - Level 2 (24): <= max_infeasible_k (24) -> O(1) skip
    // - Level 3 (26): cache hit on first_pos_k = 25, sells 25 (rem_mm -> 1)
    // - Level 4 (50): max_col_gain = 2 >= 1 -> cures rem_mm.
    let prio_dip = [CollateralPriority {
        asset_id: 1,
        available_lots: 500,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 10,
        index_price_ticks: 16,
        mark_price_ticks: 16,
        tick_size: 1,
        credited_collateral_per_lot: 1,
        max_slippage_num: 1,
        max_slippage_den: 10,
        reference_mode: ReferencePriceMode::Index,
    }];
    let book_dip = MapBook::single(
        1,
        vec![
            LiquidityLevel {
                price_ticks: 16,
                qty_lots: 24,
            },
            LiquidityLevel {
                price_ticks: 16,
                qty_lots: 26,
            },
            LiquidityLevel {
                price_ticks: 16,
                qty_lots: 24,
            },
            LiquidityLevel {
                price_ticks: 16,
                qty_lots: 26,
            },
            LiquidityLevel {
                price_ticks: 16,
                qty_lots: 50,
            },
        ],
    );
    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let s_dip = plan_collateral_waterfall(
        1,
        &prio_dip,
        &book_dip,
        3,
        0,
        10,
        35,
        100,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    let (bf_dip, bf_dip_intents) =
        brute_force_waterfall(1, &prio_dip, &book_dip, 3, 0, 10, 35, 100);
    assert_eq!(s_dip, bf_dip);
    assert_eq!(intents, bf_dip_intents);

    // Case 2: rem_mm = 0, rem_cash > 0 on Level 0 at price=90 with credited=100 (lossy col_gain = -10).
    // Level 0 sells 1 lot for cash=90 -> mm_balance rises from 0 to +10!
    // Level 1 at the SAME price=90 must NOT wrongly skip helps_mm (here slope <= 0 anyway,
    // wait: test both slope <= 0 and positive slope with dip!).
    // With price=16, cnum=1, cden=10, fee=35/100, cr=1:
    // q=10 => gross=16, fee=6, cash=10, col_gain=0 (doesn't change mm_balance=0)
    // q=26 => gross=41, fee=15, cash=26, col_gain=0
    // q=27 => gross=43, fee=16, cash=27, col_gain=0
    // Better: cr=2 at price=16 => q=1 => cash=1, col_gain=-1! So selling cash=1 creates rem_mm=1!
    let prio_flip = [
        CollateralPriority {
            asset_id: 1,
            available_lots: 10,
            min_lot: 1,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            index_price_ticks: 100,
            mark_price_ticks: 100,
            tick_size: 1,
            credited_collateral_per_lot: 150,
            max_slippage_num: 1,
            max_slippage_den: 10,
            reference_mode: ReferencePriceMode::Index,
        },
        CollateralPriority {
            asset_id: 2,
            available_lots: 10,
            min_lot: 1,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            index_price_ticks: 100,
            mark_price_ticks: 100,
            tick_size: 1,
            credited_collateral_per_lot: 0,
            max_slippage_num: 1,
            max_slippage_den: 10,
            reference_mode: ReferencePriceMode::Index,
        },
    ];
    let book_flip = MapBook {
        sell: vec![
            (
                1,
                vec![
                    LiquidityLevel {
                        price_ticks: 100,
                        qty_lots: 1,
                    },
                    LiquidityLevel {
                        price_ticks: 100,
                        qty_lots: 1,
                    },
                ],
            ),
            (
                2,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 2,
                }],
            ),
        ],
    };
    intents.clear();
    next_id = 1;
    let s_flip = plan_collateral_waterfall(
        2,
        &prio_flip,
        &book_flip,
        0,
        150,
        5,
        0,
        1,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    let (bf_flip, bf_flip_intents) =
        brute_force_waterfall(2, &prio_flip, &book_flip, 0, 150, 5, 0, 1);
    assert_eq!(s_flip, bf_flip);
    assert_eq!(intents, bf_flip_intents);
}

#[test]
fn issue_45_multi_asset_and_price_transitions_do_not_bleed_cache() {
    // Asset 1 has infeasible thin levels at price=101, then price=100 (also thin),
    // then price=101 again (unsorted edge case) with enough qty to cross.
    // Asset 2 has the exact same price=101 with lower credited collateral so it IS feasible.
    let prios = [
        CollateralPriority {
            asset_id: 1,
            available_lots: 500,
            min_lot: 1,
            lot_size: 1,
            contract_num: 1,
            contract_den: 10,
            index_price_ticks: 101,
            mark_price_ticks: 101,
            tick_size: 1,
            credited_collateral_per_lot: 10,
            max_slippage_num: 1,
            max_slippage_den: 10,
            reference_mode: ReferencePriceMode::Index,
        },
        CollateralPriority {
            asset_id: 2,
            available_lots: 500,
            min_lot: 1,
            lot_size: 1,
            contract_num: 1,
            contract_den: 10,
            index_price_ticks: 101,
            mark_price_ticks: 101,
            tick_size: 1,
            credited_collateral_per_lot: 5,
            max_slippage_num: 1,
            max_slippage_den: 10,
            reference_mode: ReferencePriceMode::Index,
        },
    ];
    let book = MapBook {
        sell: vec![
            (
                1,
                vec![
                    LiquidityLevel {
                        price_ticks: 101,
                        qty_lots: 5,
                    },
                    LiquidityLevel {
                        price_ticks: 101,
                        qty_lots: 5,
                    },
                    LiquidityLevel {
                        price_ticks: 100,
                        qty_lots: 5,
                    },
                    LiquidityLevel {
                        price_ticks: 100,
                        qty_lots: 5,
                    },
                    LiquidityLevel {
                        price_ticks: 101,
                        qty_lots: 20,
                    },
                ],
            ),
            (
                2,
                vec![
                    LiquidityLevel {
                        price_ticks: 101,
                        qty_lots: 5,
                    },
                    LiquidityLevel {
                        price_ticks: 101,
                        qty_lots: 5,
                    },
                ],
            ),
        ],
    };

    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let summary = plan_collateral_waterfall(
        9,
        &prios,
        &book,
        10,
        0,
        10,
        0,
        1,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    let (bf_summary, bf_intents) = brute_force_waterfall(9, &prios, &book, 10, 0, 10, 0, 1);
    assert_eq!(summary, bf_summary);
    assert_eq!(intents, bf_intents);
}

#[test]
fn issue_45_randomized_repeated_same_price_levels_differential() {
    let mut rng = Rng(0x4500_ca11_feed_babe);

    for case in 0..2_000_u64 {
        let num_assets = rng.range(1, 3) as usize;
        let mut priorities = Vec::with_capacity(num_assets);
        let mut sell_levels = Vec::with_capacity(num_assets);

        for a_idx in 0..num_assets {
            let asset_id = (a_idx as u64) + 1;
            let lot_size = rng.range(1, 4);
            let min_lot = lot_size * rng.range(1, 3) - rng.range(0, lot_size - 1);
            let available_lots = rng.range(0, 200);
            let contract_num = rng.range(1, 20) as i128;
            let contract_den = rng.range(1, 30) as i128;
            let tick_size = rng.range(1, 4) as u128;
            let ref_p = (rng.range(2, 30) as u128) * tick_size;
            let max_slippage_den = rng.range(5, 20) as u128;
            let max_slippage_num = rng.range(0, max_slippage_den as u64 - 1) as u128;
            let credited = rng.range(1, 25) as i128;

            priorities.push(CollateralPriority {
                asset_id,
                available_lots,
                min_lot,
                lot_size,
                contract_num,
                contract_den,
                index_price_ticks: ref_p,
                mark_price_ticks: ref_p,
                tick_size,
                credited_collateral_per_lot: credited,
                max_slippage_num,
                max_slippage_den,
                reference_mode: ReferencePriceMode::Index,
            });

            // Build book with repeated runs of identical-price thin/varied levels.
            let num_price_tiers = rng.range(1, 4) as usize;
            let mut lvls = Vec::new();
            let mut cur_p = ref_p + (rng.range(0, 3) as u128) * tick_size;
            for _ in 0..num_price_tiers {
                let run_len = rng.range(1, 8) as usize;
                for _ in 0..run_len {
                    let qty = rng.range(0, 40);
                    lvls.push(LiquidityLevel {
                        price_ticks: cur_p,
                        qty_lots: qty,
                    });
                }
                let drop = (rng.range(1, 3) as u128) * tick_size;
                cur_p = cur_p.saturating_sub(drop).max(1);
            }
            sell_levels.push((asset_id, lvls));
        }

        let book = MapBook { sell: sell_levels };
        let mm_gap = if rng.range(0, 5) == 0 {
            0
        } else {
            rng.range(1, 100) as i128
        };
        let cash_gap = if rng.range(0, 2) == 0 {
            0
        } else {
            rng.range(1, 120) as i128
        };
        let max_levels = rng.range(1, 24) as usize;
        let fee_den = rng.range(2, 50) as i128;
        let fee_num = rng.range(0, fee_den as u64 - 1) as i128;

        let mut actual_intents = Vec::new();
        let mut next_id = 1_u64;
        let actual_summary = plan_collateral_waterfall(
            45,
            &priorities,
            &book,
            mm_gap,
            cash_gap,
            max_levels,
            fee_num,
            fee_den,
            &mut next_id,
            &mut actual_intents,
        )
        .unwrap();

        let (bf_summary, bf_intents) = brute_force_waterfall(
            45,
            &priorities,
            &book,
            mm_gap,
            cash_gap,
            max_levels,
            fee_num,
            fee_den,
        );

        assert_eq!(
            actual_summary, bf_summary,
            "summary mismatch on case {case}"
        );
        assert_eq!(
            actual_intents, bf_intents,
            "intents mismatch on case {case}"
        );
    }
}
