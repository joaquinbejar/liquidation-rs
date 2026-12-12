//! Regression tests for #66 (`fix/r7-waterfall-monotone-price-bound-and-bench`).
//!
//! Verifies the monotone price-bound extension to the per-asset repeat-price
//! cache in `plan_collateral_waterfall`:
//! - Exact issue #66 distinct-price descending thin-level scenarios across all
//!   reported slopes (`0.01`, `0.00025`, `0.00001`), plus deep 2,000-level books.
//! - Exact bit-for-bit parity against a brute-force oracle on:
//!   - distinct-price descending books (including growing `k_max` and crossing levels),
//!   - distinct-price ascending books (ensuring higher prices are never skipped),
//!   - non-monotone price books (rebounds above and drops below cached bounds),
//!   - mixed `cash_gap > 0` -> `cash_gap == 0` transitions (including `rem_mm == 0`
//!     turning positive after negative-gain cash sales),
//!   - non-positive slope levels at distinct prices,
//!   - multi-asset isolation, and
//!   - randomized differential testing across all book shapes.

use liquidation_rs::waterfall::{first_collateral_crossing_with_budget, level_proceeds};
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

#[allow(clippy::too_many_arguments)]
fn assert_parity(
    label: &str,
    account_id: u64,
    priorities: &[CollateralPriority],
    book: &MapBook,
    mm_gap: i128,
    cash_gap: i128,
    max_levels: usize,
    fee_num: i128,
    fee_den: i128,
) -> (WaterfallSummary, Vec<LiquidationIntent>) {
    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let summary = plan_collateral_waterfall(
        account_id,
        priorities,
        book,
        mm_gap,
        cash_gap,
        max_levels,
        fee_num,
        fee_den,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    let (bf_summary, bf_intents) = brute_force_waterfall(
        account_id, priorities, book, mm_gap, cash_gap, max_levels, fee_num, fee_den,
    );
    assert_eq!(summary, bf_summary, "summary mismatch in {label}");
    assert_eq!(intents, bf_intents, "intents mismatch in {label}");
    (summary, intents)
}

#[test]
fn issue_66_distinct_price_descending_thin_levels_and_crossing_parity() {
    // Exact scenario from issue #66 (N-2):
    // credited = 1_000, contract = 1 / 1e12, fee = 5 bps, levels 1 tick apart.
    let cden = 1_000_000_000_000_i128;
    let credited = 1_000_i128;
    let fee_num = 5_i128;
    let fee_den = 10_000_i128;
    let mm_gap = cden;
    let base_price = 1_000_500_250_125_063_u128;

    // Cover all three slopes reported in #66 (0.01, 0.00025, 0.00001) + deep 2,000-level book.
    let cases = [
        (10_000_000_000_u128, 10_usize),
        (250_000_000_u128, 10_usize),
        (10_000_000_u128, 10_usize),
        (10_000_000_u128, 2_000_usize),
    ];

    for (delta_ticks, num_levels) in cases {
        let top_price = base_price + delta_ticks;
        let top_price_i = i128::try_from(top_price).unwrap();

        // Find the true exact minimum first crossing at `top_price`.
        let upper = (cden as u128 / delta_ticks).max(1) as u64 + 10_000;
        let first_cross = first_collateral_crossing_with_budget(
            1,
            top_price_i,
            1,
            cden,
            fee_num,
            fee_den,
            credited,
            1,
            1,
            upper,
            256,
        )
        .unwrap()
        .expect("crossing must exist within upper bound");
        let thin_qty = first_cross - 1;
        for probe in 1..=thin_qty.min(2_000) {
            assert!(
                level_proceeds(probe, top_price_i, 1, cden, fee_num, fee_den, credited)
                    .unwrap()
                    .1
                    <= 0
            );
        }
        assert_eq!(
            level_proceeds(thin_qty, top_price_i, 1, cden, fee_num, fee_den, credited)
                .unwrap()
                .1,
            0
        );
        assert_eq!(
            level_proceeds(
                first_cross,
                top_price_i,
                1,
                cden,
                fee_num,
                fee_den,
                credited
            )
            .unwrap()
            .1,
            1
        );

        let prio = [CollateralPriority {
            asset_id: 1,
            available_lots: thin_qty.saturating_mul(num_levels as u64) * 4,
            min_lot: 1,
            lot_size: 1,
            contract_num: 1,
            contract_den: cden,
            index_price_ticks: top_price,
            mark_price_ticks: top_price,
            tick_size: 1,
            credited_collateral_per_lot: credited,
            max_slippage_num: 1,
            max_slippage_den: 10,
            reference_mode: ReferencePriceMode::Index,
        }];

        // Distinct descending levels (1 tick apart), all of size `thin_qty`: 0 intents.
        let distinct_thin: Vec<LiquidityLevel> = (0..num_levels)
            .map(|i| LiquidityLevel {
                price_ticks: top_price - (i as u128),
                qty_lots: thin_qty,
            })
            .collect();
        let mut intents = Vec::new();
        let mut next_id = 1_u64;
        let summary = plan_collateral_waterfall(
            66,
            &prio,
            &MapBook::single(1, distinct_thin.clone()),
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

        // For the 10-level shape, also verify crossing levels (3 * first_cross) and mixed books
        // against brute-force parity.
        if num_levels == 10 {
            let distinct_sell: Vec<LiquidityLevel> = (0..num_levels)
                .map(|i| LiquidityLevel {
                    price_ticks: top_price - (i as u128),
                    qty_lots: first_cross * 3,
                })
                .collect();
            let (sell_summary, sell_intents) = assert_parity(
                "issue_66_distinct_selling",
                66,
                &prio,
                &MapBook::single(1, distinct_sell),
                3,
                0,
                num_levels,
                fee_num,
                fee_den,
            );
            assert!(sell_summary.intents_emitted >= 1);
            assert!(sell_summary.net_collateral_gain >= 3);
            assert!(!sell_intents.is_empty());
        }
    }
}

#[test]
fn issue_66_distinct_price_descending_growing_k_max_parity() {
    // Descending book where early levels are thin (proving infeasibility up to k_max_0),
    // and later lower-priced levels have larger qty_lots (> k_max_0) that DO or DO NOT cross.
    let cden = 1_000_000_000_000_i128;
    let credited = 1_000_i128;
    let fee_num = 5_i128;
    let fee_den = 10_000_i128;
    let top_price = 1_000_500_250_125_063_u128 + 250_000_000;
    // At top_price, crossing is at 4999.
    // At top_price - 5, let's check crossing is slightly higher, say ~4999-5002.
    let prio = [CollateralPriority {
        asset_id: 1,
        available_lots: 100_000,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: cden,
        index_price_ticks: top_price,
        mark_price_ticks: top_price,
        tick_size: 1,
        credited_collateral_per_lot: credited,
        max_slippage_num: 1,
        max_slippage_den: 10,
        reference_mode: ReferencePriceMode::Index,
    }];

    // Book:
    // L0: top_price, qty 4_000 -> infeasible up to 4_000
    // L1: top_price - 1, qty 3_900 -> O(1) skip
    // L2: top_price - 2, qty 4_998 -> exceeds 4_000, still infeasible, updates bound to (top-2, 4_998)
    // L3: top_price - 3, qty 4_998 -> O(1) skip
    // L4: top_price - 4, qty 10_000 -> exceeds 4_998, crosses!
    // L5: top_price - 5, qty 4_990 -> O(1) skip (below top-2 and <= 4_998, or below kp-1)
    let book = MapBook::single(
        1,
        vec![
            LiquidityLevel {
                price_ticks: top_price,
                qty_lots: 4_000,
            },
            LiquidityLevel {
                price_ticks: top_price - 1,
                qty_lots: 3_900,
            },
            LiquidityLevel {
                price_ticks: top_price - 2,
                qty_lots: 4_998,
            },
            LiquidityLevel {
                price_ticks: top_price - 3,
                qty_lots: 4_998,
            },
            LiquidityLevel {
                price_ticks: top_price - 4,
                qty_lots: 10_000,
            },
            LiquidityLevel {
                price_ticks: top_price - 5,
                qty_lots: 4_990,
            },
        ],
    );

    let (summary, _) = assert_parity(
        "growing_k_max",
        10,
        &prio,
        &book,
        10,
        0,
        10,
        fee_num,
        fee_den,
    );
    assert_eq!(summary.intents_emitted, 1);
}

#[test]
fn issue_66_distinct_price_ascending_book_never_falsely_skips() {
    // Ascending price book: lower-priced levels have no positive col_gain,
    // higher-priced levels DO have positive col_gain.
    // Ensures `best_no_pos_col_price_ticks` never causes a higher price to be skipped.
    let prio = [CollateralPriority {
        asset_id: 1,
        available_lots: 500,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 10,
        index_price_ticks: 120,
        mark_price_ticks: 120,
        tick_size: 1,
        credited_collateral_per_lot: 10,
        max_slippage_num: 1,
        max_slippage_den: 2,
        reference_mode: ReferencePriceMode::Index,
    }];
    // At price <= 100: gross/lot <= 10 == credited -> non-positive slope!
    // At price = 101..105 with qty = 5: wait, 5 * 101 / 10 = 50, fee=0 -> 50 - 50 = 0!
    // At price = 102 with qty = 5: 5 * 102 / 10 = 51 -> col_gain = +1!
    // Book ascends from 98 -> 105:
    let book = MapBook::single(
        1,
        vec![
            LiquidityLevel {
                price_ticks: 98,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 99,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 100,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 101,
                qty_lots: 5,
            },
            LiquidityLevel {
                price_ticks: 102,
                qty_lots: 5,
            },
            LiquidityLevel {
                price_ticks: 103,
                qty_lots: 5,
            },
            LiquidityLevel {
                price_ticks: 104,
                qty_lots: 5,
            },
        ],
    );

    let (summary, intents) = assert_parity("ascending_book", 11, &prio, &book, 4, 0, 10, 0, 1);
    assert_eq!(summary.intents_emitted, 3);
    assert_eq!(summary.net_collateral_gain, 4);
    assert_eq!(intents.len(), 3);
}

#[test]
fn issue_66_non_monotone_price_book_and_mixed_cash_gap_parity() {
    // Tests:
    // 1. Non-monotone prices (dips below, rebounds above, drops below again).
    // 2. Mixed cash_gap > 0 -> cash_gap == 0 transitions.
    // 3. Case where mm_gap == 0 initially while cash_gap > 0, and negative col_gain from
    //    cash sales creates mm_balance > 0 for later distinct-price levels (must NOT have
    //    falsely cached no_pos_col while rem_mm == 0!).
    let prio = [CollateralPriority {
        asset_id: 1,
        available_lots: 1_000,
        min_lot: 1,
        lot_size: 2,
        contract_num: 1,
        contract_den: 10,
        index_price_ticks: 105,
        mark_price_ticks: 105,
        tick_size: 1,
        credited_collateral_per_lot: 10,
        max_slippage_num: 2,
        max_slippage_den: 10,
        reference_mode: ReferencePriceMode::Index,
    }];

    let non_monotone_book = MapBook::single(
        1,
        vec![
            LiquidityLevel {
                price_ticks: 101,
                qty_lots: 6,
            },
            LiquidityLevel {
                price_ticks: 99,
                qty_lots: 6,
            },
            LiquidityLevel {
                price_ticks: 100,
                qty_lots: 6,
            },
            LiquidityLevel {
                price_ticks: 103,
                qty_lots: 4,
            },
            LiquidityLevel {
                price_ticks: 98,
                qty_lots: 8,
            },
            LiquidityLevel {
                price_ticks: 102,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 101,
                qty_lots: 4,
            },
        ],
    );

    // Pure MM gap on non-monotone book
    assert_parity(
        "non_monotone_mm_only",
        12,
        &prio,
        &non_monotone_book,
        5,
        0,
        10,
        1,
        100,
    );

    // Mixed cash_gap > 0 and mm_gap > 0
    assert_parity(
        "non_monotone_mixed_cash_mm",
        13,
        &prio,
        &non_monotone_book,
        5,
        45,
        10,
        1,
        100,
    );

    // mm_gap == 0 initially, cash_gap > 0 sells at price 98 (negative col_gain -> mm_balance > 0),
    // followed by descending & rebounding prices!
    let cash_creates_mm_book = MapBook::single(
        1,
        vec![
            LiquidityLevel {
                price_ticks: 98,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 97,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 104,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 103,
                qty_lots: 10,
            },
        ],
    );
    let (s, _) = assert_parity(
        "cash_creates_mm_deficit",
        14,
        &prio,
        &cash_creates_mm_book,
        0,
        90,
        10,
        1,
        100,
    );
    assert!(s.intents_emitted >= 2);
}

#[test]
fn issue_66_randomized_distinct_descending_ascending_nonmonotone_differential() {
    let mut rng = Rng(0x6600_d157_12c7_beef);

    for case in 0..3_000_u64 {
        let num_assets = rng.range(1, 3) as usize;
        let mut priorities = Vec::with_capacity(num_assets);
        let mut sell_levels = Vec::with_capacity(num_assets);
        let shape = case % 3; // 0 = descending distinct, 1 = ascending distinct, 2 = non-monotone

        for a_idx in 0..num_assets {
            let asset_id = (a_idx as u64) + 1;
            let lot_size = rng.range(1, 4);
            let min_lot = lot_size * rng.range(1, 3) - rng.range(0, lot_size - 1);
            let available_lots = rng.range(0, 220);
            let contract_num = rng.range(1, 20) as i128;
            let contract_den = rng.range(1, 30) as i128;
            let tick_size = rng.range(1, 4) as u128;
            let ref_p = (rng.range(4, 40) as u128) * tick_size;
            let max_slippage_den = rng.range(5, 20) as u128;
            let max_slippage_num = rng.range(0, max_slippage_den as u64 - 1) as u128;
            let credited = match rng.range(0, 5) {
                0 => 0,
                1 => -(rng.range(1, 5) as i128),
                _ => rng.range(1, 25) as i128,
            };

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

            let n_lvls = rng.range(1, 20) as usize;
            let mut lvls = Vec::with_capacity(n_lvls);
            match shape {
                0 => {
                    // Strictly/weakly descending distinct prices (mostly 1 tick apart)
                    let mut p = ref_p + (rng.range(0, 4) as u128) * tick_size;
                    for _ in 0..n_lvls {
                        lvls.push(LiquidityLevel {
                            price_ticks: p,
                            qty_lots: rng.range(0, 40),
                        });
                        p = p.saturating_sub(rng.range(1, 2) as u128).max(1);
                    }
                }
                1 => {
                    // Ascending distinct prices within/above slippage band
                    let mut p = (ref_p / 2).max(1);
                    for _ in 0..n_lvls {
                        lvls.push(LiquidityLevel {
                            price_ticks: p,
                            qty_lots: rng.range(0, 40),
                        });
                        p += rng.range(1, 2) as u128;
                    }
                }
                _ => {
                    // Non-monotone random prices around ref_p
                    let lo_p = (ref_p / 2).max(1);
                    let hi_p = ref_p + 5 * tick_size;
                    for _ in 0..n_lvls {
                        let p = lo_p + (rng.range(0, (hi_p - lo_p) as u64) as u128);
                        lvls.push(LiquidityLevel {
                            price_ticks: p,
                            qty_lots: rng.range(0, 40),
                        });
                    }
                }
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
            rng.range(1, 140) as i128
        };
        let max_levels = rng.range(1, 24) as usize;
        let fee_den = rng.range(2, 50) as i128;
        let fee_num = rng.range(0, fee_den as u64 - 1) as i128;

        assert_parity(
            &format!("fuzz_case_{case}_shape_{shape}"),
            66,
            &priorities,
            &book,
            mm_gap,
            cash_gap,
            max_levels,
            fee_num,
            fee_den,
        );
    }
}
