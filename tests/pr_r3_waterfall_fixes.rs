//! Regression tests for #40 (signed collateral surplus carry) and #41 (exact Euclidean crossing).

use liquidation_rs::waterfall::{first_collateral_crossing_with_budget, level_proceeds};
use liquidation_rs::{
    BookLiquidityView, CollateralPriority, LiquidationError, LiquidationIntent, LiquidityLevel,
    ReferencePriceMode, U256, WaterfallSummary, ceil_to_tick, plan_collateral_waterfall,
};

struct MapBook {
    sell: Vec<(u64, Vec<LiquidityLevel>)>,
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

fn unit_priority(asset_id: u64, available_lots: u64, credited: i128) -> CollateralPriority {
    CollateralPriority {
        asset_id,
        available_lots,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 100,
        mark_price_ticks: 100,
        tick_size: 1,
        credited_collateral_per_lot: credited,
        max_slippage_num: 1,
        max_slippage_den: 10,
        reference_mode: ReferencePriceMode::Index,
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
fn brute_force_waterfall_signed_surplus(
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
fn issue_40_carry_surplus_across_assets_emits_two_sales() {
    // Repro from #40:
    // mm_shortfall = 0, cash_shortfall = 200, fee = 0,
    // 3 assets in priority order with 1 lot @ price 100 and credits (0, 150, 0).
    let priorities = [
        unit_priority(1, 1, 0),
        unit_priority(2, 1, 150),
        unit_priority(3, 1, 0),
    ];
    let book = MapBook {
        sell: vec![
            (
                1,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 1,
                }],
            ),
            (
                2,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 1,
                }],
            ),
            (
                3,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 1,
                }],
            ),
        ],
    };

    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let summary = plan_collateral_waterfall(
        7,
        &priorities,
        &book,
        0,
        200,
        10,
        0,
        1,
        &mut next_id,
        &mut intents,
    )
    .unwrap();

    assert_eq!(
        summary,
        WaterfallSummary {
            net_cash_proceeds: 200,
            net_collateral_gain: 50,
            intents_emitted: 2,
        }
    );
    assert_eq!(
        intents,
        vec![
            LiquidationIntent::SubmitSpotCollateralSale {
                intent_id: 1,
                account: 7,
                asset: 1,
                qty_lots: 1,
                limit_ticks: 100,
            },
            LiquidationIntent::SubmitSpotCollateralSale {
                intent_id: 2,
                account: 7,
                asset: 2,
                qty_lots: 1,
                limit_ticks: 100,
            },
        ]
    );
}

#[test]
fn issue_40_surplus_exhaustion_triggers_real_deficit_and_third_sale() {
    // Asset 1 (credit = 50 -> +50 gain, surplus = 50),
    // Asset 2 (credit = 200 -> -100 gain, exhausts 50 surplus and creates +50 deficit),
    // Asset 3 (credit = 0 -> +100 gain, covers the newly created 50 deficit).
    let priorities = [
        unit_priority(1, 1, 50),
        unit_priority(2, 1, 200),
        unit_priority(3, 1, 0),
    ];
    let book = MapBook {
        sell: vec![
            (
                1,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 1,
                }],
            ),
            (
                2,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 1,
                }],
            ),
            (
                3,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 1,
                }],
            ),
        ],
    };

    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let summary = plan_collateral_waterfall(
        9,
        &priorities,
        &book,
        0,
        200,
        10,
        0,
        1,
        &mut next_id,
        &mut intents,
    )
    .unwrap();

    assert_eq!(
        summary,
        WaterfallSummary {
            net_cash_proceeds: 300,
            net_collateral_gain: 50,
            intents_emitted: 3,
        }
    );
    assert_eq!(intents.len(), 3);
}

#[test]
fn issue_40_carry_surplus_across_levels_within_single_asset() {
    // Level 1 (price 100, 1 lot, credit 20) builds +80 surplus when raising 100 cash toward 200 cash gap.
    // Level 2 (price 100, 1 lot, credit 20) wait: credit 20 is per asset, so let's use price drop!
    // Level 1 @ 150 (1 lot, credit 90 -> cash 150, col_gain +60, rem_cash = 100, surplus = 60).
    // Level 2 @ 100 (1 lot, credit 90 -> cash 100, col_gain +10). Wait: to consume surplus on level 2,
    // price on level 2 must be < credit: e.g. ref = 100, slippage 30% -> sell_limit = 70.
    // Level 1 @ 120 (1 lot, credit 80 -> cash 120, gain +40, surplus = 40).
    // Level 2 @ 70 (1 lot, credit 80 -> cash 70, gain -10 -> surplus drops to 30, rem_cash = 10).
    // Level 3 @ 70 (1 lot, credit 80 -> cash 70, gain -10 -> surplus drops to 20, rem_cash = 0).
    // If asset 2 has credit 0 @ 100, it must NOT be called because surplus is still 20!
    let mut a1 = unit_priority(1, 3, 80);
    a1.max_slippage_num = 3;
    a1.max_slippage_den = 10;
    let a2 = unit_priority(2, 1, 0);
    let priorities = [a1, a2];
    let book = MapBook {
        sell: vec![
            (
                1,
                vec![
                    LiquidityLevel {
                        price_ticks: 120,
                        qty_lots: 1,
                    },
                    LiquidityLevel {
                        price_ticks: 70,
                        qty_lots: 1,
                    },
                    LiquidityLevel {
                        price_ticks: 70,
                        qty_lots: 1,
                    },
                ],
            ),
            (
                2,
                vec![LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 1,
                }],
            ),
        ],
    };

    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let summary = plan_collateral_waterfall(
        11,
        &priorities,
        &book,
        0,
        200,
        10,
        0,
        1,
        &mut next_id,
        &mut intents,
    )
    .unwrap();

    assert_eq!(
        summary,
        WaterfallSummary {
            net_cash_proceeds: 260,
            net_collateral_gain: 20,
            intents_emitted: 3,
        }
    );
    assert!(intents.iter().all(|i| matches!(
        i,
        LiquidationIntent::SubmitSpotCollateralSale { asset: 1, .. }
    )));
}

#[test]
fn issue_41_exact_repro_long_interval_first_feasible_crossing() {
    // Exact repro from #41:
    // 1 in-band bid at price 1 for 10_461_574 lots, lot_size = 1, min_lot = 1,
    // contract_num = 75_173, contract_den = 15_712,
    // taker_fee_num = 3_720, taker_fee_den = 6_392,
    // credited_collateral_per_lot = 2,
    // mm_shortfall = 3, cash_shortfall = 0.
    let priorities = [CollateralPriority {
        asset_id: 1,
        available_lots: 10_461_574,
        min_lot: 1,
        lot_size: 1,
        contract_num: 75_173,
        contract_den: 15_712,
        index_price_ticks: 1,
        mark_price_ticks: 1,
        tick_size: 1,
        credited_collateral_per_lot: 2,
        max_slippage_num: 1,
        max_slippage_den: 10,
        reference_mode: ReferencePriceMode::Index,
    }];
    let book = MapBook {
        sell: vec![(
            1,
            vec![LiquidityLevel {
                price_ticks: 1,
                qty_lots: 10_461_574,
            }],
        )],
    };

    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let summary = plan_collateral_waterfall(
        41,
        &priorities,
        &book,
        3,
        0,
        1,
        3_720,
        6_392,
        &mut next_id,
        &mut intents,
    )
    .unwrap();

    assert_eq!(summary.intents_emitted, 1);
    assert_eq!(summary.net_collateral_gain, 3);
    assert_eq!(summary.net_cash_proceeds, 12_559_351);
    assert_eq!(
        intents,
        vec![LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 1,
            account: 41,
            asset: 1,
            qty_lots: 6_279_674,
            limit_ticks: 1,
        }]
    );

    // Verify minimality across every k from the rational lower bound 6_276_944 up to 6_279_674.
    let (cash_at_ans, gain_at_ans) =
        level_proceeds(6_279_674, 1, 75_173, 15_712, 3_720, 6_392, 2).unwrap();
    assert_eq!((cash_at_ans, gain_at_ans), (12_559_351, 3));
    for k in 6_276_944_u64..6_279_674_u64 {
        let (_, g) = level_proceeds(k, 1, 75_173, 15_712, 3_720, 6_392, 2).unwrap();
        assert!(g < 3, "unexpected earlier crossing at k={k} with gain={g}");
    }
}

#[test]
fn issue_41_budget_exhaustion_returns_explicit_indeterminate_error() {
    // AC #2: If the planner cannot establish minimality within its budget,
    // return an explicit indeterminate outcome (UnsupportedNonMonotone).
    let err = first_collateral_crossing_with_budget(
        1, 1, 75_173, 15_712, 3_720, 6_392, 2, 3, 6_276_944, 10_461_574, 2,
    )
    .unwrap_err();
    assert_eq!(err, LiquidationError::UnsupportedNonMonotone);

    // Consecutive Fibonacci denominators (F_28, F_29, F_30) force a >10-step Euclidean chain.
    let f28 = 317_811_i128;
    let f29 = 514_229_i128;
    let f30 = 832_040_i128;
    let ks = (f30 as u64) * (f30 as u64) + (f30 as u64) / 2;
    let err_fib = first_collateral_crossing_with_budget(
        1,
        1,
        f30 + f29,
        f30,
        f28,
        f30,
        1,
        1,
        ks,
        ks + 1_000_000,
        10,
    )
    .unwrap_err();
    assert_eq!(err_fib, LiquidationError::UnsupportedNonMonotone);

    let exact_fib = first_collateral_crossing_with_budget(
        1,
        1,
        f30 + f29,
        f30,
        f28,
        f30,
        1,
        1,
        ks,
        ks + 1_000_000,
        256,
    )
    .unwrap()
    .expect("exact crossing exists within interval");
    assert_eq!(exact_fib, ks + 98_209);
    let (_, g_exact) = level_proceeds(exact_fib, 1, f30 + f29, f30, f28, f30, 1).unwrap();
    assert!(g_exact >= 1);
    let (_, g_prev) = level_proceeds(exact_fib - 1, 1, f30 + f29, f30, f28, f30, 1).unwrap();
    assert!(g_prev < 1);
}

#[test]
fn issue_41_randomized_direct_lattice_solver_vs_brute_force() {
    let mut rng = Rng(0x4100_cafe_dead_beef);
    let mut tested = 0_usize;

    while tested < 2_500 {
        let lot_size = rng.range(1, 5);
        let price_i = rng.range(1, 50) as i128;
        let contract_num = rng.range(1, 200) as i128;
        let contract_den = rng.range(1, 200) as i128;
        let taker_fee_den = rng.range(2, 200) as i128;
        let taker_fee_num = rng.range(0, (taker_fee_den - 1) as u64) as i128;
        let credited = rng.range(1, 40) as i128;

        // Check slope > 0
        let lhs =
            (price_i as u128) * (contract_num as u128) * ((taker_fee_den - taker_fee_num) as u128);
        let rhs = (contract_den as u128) * (taker_fee_den as u128) * (credited as u128);
        if lhs <= rhs {
            continue;
        }

        let k_lo = rng.range(0, 500);
        let span = rng.range(1, 3_000);
        let k_max = k_lo + span;
        let min_gain = rng.range(1, 50) as i128;

        let got = first_collateral_crossing_with_budget(
            lot_size,
            price_i,
            contract_num,
            contract_den,
            taker_fee_num,
            taker_fee_den,
            credited,
            min_gain,
            k_lo,
            k_max,
            256,
        )
        .unwrap();

        let expected = (k_lo..=k_max).find(|&k| {
            level_proceeds(
                k * lot_size,
                price_i,
                contract_num,
                contract_den,
                taker_fee_num,
                taker_fee_den,
                credited,
            )
            .unwrap()
            .1 >= min_gain
        });

        assert_eq!(
            got, expected,
            "lattice solver mismatch: lot={lot_size} p={price_i} cn={contract_num}/{contract_den} fee={taker_fee_num}/{taker_fee_den} cr={credited} min_gain={min_gain} [{k_lo}..={k_max}]"
        );
        tested += 1;
    }
}

#[test]
fn issue_40_and_41_randomized_waterfall_differential_against_brute_force() {
    let mut rng = Rng(0x4041_1234_5678_9abc);

    for case in 0..2_000_u64 {
        let num_assets = rng.range(1, 3) as usize;
        let mut priorities = Vec::with_capacity(num_assets);
        let mut sell_levels = Vec::with_capacity(num_assets);

        for a_idx in 0..num_assets {
            let asset_id = (a_idx as u64) + 1;
            let lot_size = rng.range(1, 5);
            let min_lot = lot_size * rng.range(1, 3) - rng.range(0, lot_size - 1);
            let available_lots = rng.range(0, 140);
            let contract_num = rng.range(1, 25) as i128;
            let contract_den = rng.range(1, 30) as i128;
            let tick_size = rng.range(1, 4) as u128;
            let ref_p = (rng.range(1, 25) as u128) * tick_size;
            let max_slippage_den = rng.range(5, 20) as u128;
            let max_slippage_num = rng.range(0, max_slippage_den as u64 - 1) as u128;
            let credited = match rng.range(0, 4) {
                0 => 0,
                1 => rng.range(1, 8) as i128,
                2 => -(rng.range(1, 5) as i128),
                _ => rng.range(0, 20) as i128,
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

            let num_lvls = rng.range(1, 5) as usize;
            let mut lvls = Vec::with_capacity(num_lvls);
            let mut cur_p = ref_p + (rng.range(0, 4) as u128) * tick_size;
            for _ in 0..num_lvls {
                let qty = rng.range(0, 60);
                lvls.push(LiquidityLevel {
                    price_ticks: cur_p,
                    qty_lots: qty,
                });
                let drop = (rng.range(0, 2) as u128) * tick_size;
                cur_p = cur_p.saturating_sub(drop).max(1);
            }
            sell_levels.push((asset_id, lvls));
        }

        let book = MapBook { sell: sell_levels };
        let mm_gap = if rng.range(0, 4) == 0 {
            0
        } else {
            rng.range(1, 80) as i128
        };
        let cash_gap = if rng.range(0, 4) == 0 {
            0
        } else {
            rng.range(1, 150) as i128
        };
        let max_levels = rng.range(1, 6) as usize;
        let fee_den = rng.range(2, 40) as i128;
        let fee_num = rng.range(0, fee_den as u64 - 1) as i128;

        let mut actual_intents = Vec::new();
        let mut next_id = 1_u64;
        let actual_summary = plan_collateral_waterfall(
            42,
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

        let (bf_summary, bf_intents) = brute_force_waterfall_signed_surplus(
            42,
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

#[test]
fn issue_41_step_up_when_cash_exceeds_mm_crossing_and_dips_below_target() {
    // Ensure k_cash > k_mm step-up branch uses exact lattice crossing rather than scan/bisect.
    // Find a small non-monotone parameter tuple where level_col_gain(k_mm) >= target,
    // level_col_gain(k_cash) < target, and a later k_step > k_cash restores >= target.
    let mut found = false;
    'outer: for lot_size in [1_u64, 2] {
        for cn in 1_i128..12 {
            for cd in 2_i128..12 {
                for fn_ in 1_i128..6 {
                    for fd in (fn_ + 1)..10 {
                        for cr in 1_i128..8 {
                            let eval = |k: u64| {
                                level_proceeds(k * lot_size, 5, cn, cd, fn_, fd, cr).unwrap()
                            };
                            if eval(20).1 <= 0 {
                                continue;
                            }
                            let target_mm = 2;
                            if let Some(k_mm) = (1_u64..=20).find(|&k| eval(k).1 >= target_mm)
                                && let Some(k_cash) = ((k_mm + 1)..=20)
                                    .find(|&k| eval(k).1 < target_mm && eval(k).0 > 0)
                                && let Some(k_step) =
                                    ((k_cash + 1)..=20).find(|&k| eval(k).1 >= target_mm)
                            {
                                let target_cash = eval(k_cash).0;
                                let prio = [CollateralPriority {
                                    asset_id: 1,
                                    available_lots: 20 * lot_size,
                                    min_lot: 1,
                                    lot_size,
                                    contract_num: cn,
                                    contract_den: cd,
                                    index_price_ticks: 5,
                                    mark_price_ticks: 5,
                                    tick_size: 1,
                                    credited_collateral_per_lot: cr,
                                    max_slippage_num: 1,
                                    max_slippage_den: 10,
                                    reference_mode: ReferencePriceMode::Index,
                                }];
                                let book = MapBook {
                                    sell: vec![(
                                        1,
                                        vec![LiquidityLevel {
                                            price_ticks: 5,
                                            qty_lots: 20 * lot_size,
                                        }],
                                    )],
                                };
                                let mut intents = Vec::new();
                                let mut next_id = 1_u64;
                                let summary = plan_collateral_waterfall(
                                    99,
                                    &prio,
                                    &book,
                                    target_mm,
                                    target_cash,
                                    1,
                                    fn_,
                                    fd,
                                    &mut next_id,
                                    &mut intents,
                                )
                                .unwrap();
                                assert_eq!(summary.intents_emitted, 1);
                                assert_eq!(
                                    intents[0],
                                    LiquidationIntent::SubmitSpotCollateralSale {
                                        intent_id: 1,
                                        account: 99,
                                        asset: 1,
                                        qty_lots: k_step * lot_size,
                                        limit_ticks: 5,
                                    }
                                );
                                found = true;
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(found, "failed to construct cash-vs-mm dip step-up fixture");
}
