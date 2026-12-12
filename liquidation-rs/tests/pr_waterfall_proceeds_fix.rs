//! Regression tests for PR fixing issue #27 (`fix/waterfall-quantity-proceeds`).
//!
//! Covers quantity-level gross/fee/proceeds rounding, exact issue #27 reproduction,
//! fractional contract proceeds, non-monotone credited-collateral gain dips,
//! `lot_size`/`min_lot`/slippage/depth limits, wide U512 slope brackets, and
//! randomized differential testing against an exact `k_min..=k_max` search.

use liquidation_rs::waterfall::level_proceeds;
use liquidation_rs::{
    BookLiquidityView, CollateralPriority, LiquidationError, LiquidationIntent, LiquidityLevel,
    ReferencePriceMode, WaterfallSummary, plan_collateral_waterfall,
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
        self.sell
            .iter()
            .find(|(id, _)| *id == instrument_id)
            .map_or(&[], |(_, lvls)| lvls.as_slice())
    }
}

fn default_priority(asset_id: u64) -> CollateralPriority {
    CollateralPriority {
        asset_id,
        available_lots: 10,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 1,
        mark_price_ticks: 1,
        tick_size: 1,
        credited_collateral_per_lot: 0,
        max_slippage_num: 0,
        max_slippage_den: 1,
        reference_mode: ReferencePriceMode::Index,
    }
}

#[test]
fn issue_27_exact_repro_two_lots_unit_price_ten_percent_fee() {
    // Cash deficit 1, MM deficit 0, 2 available lots, single bid at price=1 qty=2,
    // unit contract multiplier and lot grid, 0 slippage, 10% taker fee rounded up.
    // 1 lot -> gross=1, fee=ceil(0.1)=1, net_cash=0.
    // 2 lots -> gross=2, fee=ceil(0.2)=1, net_cash=1 -> covers cash deficit!
    let book = MapBook::single(
        1,
        vec![LiquidityLevel {
            price_ticks: 1,
            qty_lots: 2,
        }],
    );
    let priorities = [CollateralPriority {
        available_lots: 2,
        ..default_priority(1)
    }];
    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let summary = plan_collateral_waterfall(
        7,
        &priorities,
        &book,
        0,
        1,
        10,
        1,
        10,
        &mut next_id,
        &mut intents,
    )
    .unwrap();

    assert_eq!(
        summary,
        WaterfallSummary {
            net_cash_proceeds: 1,
            net_collateral_gain: 1,
            intents_emitted: 1,
        }
    );
    assert_eq!(
        intents,
        vec![LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 1,
            account: 7,
            asset: 1,
            qty_lots: 2,
            limit_ticks: 1,
        }]
    );
    assert_eq!(next_id, 2);
}

#[test]
fn issue_27_fractional_gross_proceeds_floor_on_total_quantity() {
    // price=3, contract_num=1, contract_den=2, fee=0, rem_cash=3, available=2.
    // Single-lot gross is floor(3/2) = 1 (2 lots would have been projected as 2 < 3 under old code).
    // Quantity-level gross is floor(2 * 3 / 2) = 3, covering rem_cash=3 in one 2-lot sale.
    let book = MapBook::single(
        10,
        vec![LiquidityLevel {
            price_ticks: 3,
            qty_lots: 5,
        }],
    );
    let priorities = [CollateralPriority {
        available_lots: 2,
        contract_num: 1,
        contract_den: 2,
        index_price_ticks: 3,
        mark_price_ticks: 3,
        ..default_priority(10)
    }];
    let mut intents = Vec::new();
    let mut next_id = 10_u64;
    let summary = plan_collateral_waterfall(
        99,
        &priorities,
        &book,
        0,
        3,
        4,
        0,
        1,
        &mut next_id,
        &mut intents,
    )
    .unwrap();

    assert_eq!(
        summary,
        WaterfallSummary {
            net_cash_proceeds: 3,
            net_collateral_gain: 3,
            intents_emitted: 1,
        }
    );
    assert_eq!(
        intents,
        vec![LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 10,
            account: 99,
            asset: 10,
            qty_lots: 2,
            limit_ticks: 3,
        }]
    );
}

#[test]
fn level_proceeds_wide_u256_and_validation_and_overflow() {
    // Large price * contract_num * q exceeding u128::MAX while floor(... / contract_den) fits in i128.
    let price = 1_i128 << 80;
    let cnum = 1_i128 << 60;
    let cden = 1_i128 << 50;
    let q = 1_u64 << 20;
    // Exact gross = 2^(80 + 60 + 20 - 50) = 2^110.
    // Fee = ceil(2^110 * 1 / 100) = (2^110 + 99) / 100.
    let (cash, gain) = level_proceeds(q, price, cnum, cden, 1, 100, 3).unwrap();
    let expected_gross = 1_i128 << 110;
    let expected_fee = (expected_gross + 99) / 100;
    let expected_cash = expected_gross - expected_fee;
    assert_eq!(cash, expected_cash);
    assert_eq!(gain, expected_cash - 3 * i128::from(q));

    // Genuine overflow when gross > i128::MAX.
    assert_eq!(
        level_proceeds(u64::MAX, i128::MAX, 2, 1, 0, 1, 0),
        Err(LiquidationError::ArithmeticOverflow)
    );
    // Validation errors.
    assert!(matches!(
        level_proceeds(1, -1, 1, 1, 0, 1, 0),
        Err(LiquidationError::InvalidParameters(_))
    ));
    assert!(matches!(
        level_proceeds(1, 1, 1, 1, 1, 1, 0),
        Err(LiquidationError::InvalidParameters(_))
    ));
    assert_eq!(level_proceeds(0, 100, 1, 1, 1, 10, 50).unwrap(), (0, 0));
}

#[test]
fn non_monotone_mm_gain_dip_and_lot_grid_slippage_depth_caps() {
    // gross = floor(1.6 * q) => price=16, contract_num=1, contract_den=10, fee=35%, credited=1.
    // Exact slope = 1.6 * 0.65 - 1 = 0.04 > 0.
    // Key values:
    //   q=25: gross=40, fee=14, cash=26, col_gain=+1
    //   q=26: gross=41, fee=15, cash=26, col_gain=0  (non-monotone dip!)
    //   q=27: gross=43, fee=16, cash=27, col_gain=0
    //   q=30: gross=48, fee=17, cash=31, col_gain=+1
    //   q=50: gross=80, fee=28, cash=52, col_gain=+2
    //   q=51: gross=81, fee=29, cash=52, col_gain=+1 (non-monotone dip!)
    assert_eq!(level_proceeds(25, 16, 1, 10, 35, 100, 1).unwrap(), (26, 1));
    assert_eq!(level_proceeds(26, 16, 1, 10, 35, 100, 1).unwrap(), (26, 0));
    assert_eq!(level_proceeds(27, 16, 1, 10, 35, 100, 1).unwrap(), (27, 0));
    assert_eq!(level_proceeds(30, 16, 1, 10, 35, 100, 1).unwrap(), (31, 1));
    assert_eq!(level_proceeds(50, 16, 1, 10, 35, 100, 1).unwrap(), (52, 2));
    assert_eq!(level_proceeds(51, 16, 1, 10, 35, 100, 1).unwrap(), (52, 1));

    // Case 1: max_col_gain == 0 at k_max=26, rem_mm=1, rem_cash=0 -> must screen IN and emit q=25!
    let book26 = MapBook::single(
        1,
        vec![LiquidityLevel {
            price_ticks: 16,
            qty_lots: 26,
        }],
    );
    let prio = [CollateralPriority {
        available_lots: 100,
        contract_num: 1,
        contract_den: 10,
        index_price_ticks: 16,
        mark_price_ticks: 16,
        credited_collateral_per_lot: 1,
        ..default_priority(1)
    }];
    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let s1 = plan_collateral_waterfall(
        1,
        &prio,
        &book26,
        1,
        0,
        5,
        35,
        100,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s1.net_collateral_gain, 1);
    assert_eq!(s1.net_cash_proceeds, 26);
    assert_eq!(
        intents,
        vec![LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 1,
            account: 1,
            asset: 1,
            qty_lots: 25,
            limit_ticks: 16,
        }]
    );

    // Case 2: k_cash=27 lands in dip (col_gain=0), rem_mm=1, k_max=35 -> steps up to q=30!
    let book35 = MapBook::single(
        1,
        vec![LiquidityLevel {
            price_ticks: 16,
            qty_lots: 35,
        }],
    );
    intents.clear();
    next_id = 1;
    let s2 = plan_collateral_waterfall(
        1,
        &prio,
        &book35,
        1,
        27,
        5,
        35,
        100,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s2.net_cash_proceeds, 31);
    assert_eq!(s2.net_collateral_gain, 1);
    assert_eq!(
        intents,
        vec![LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 1,
            account: 1,
            asset: 1,
            qty_lots: 30,
            limit_ticks: 16,
        }]
    );

    // Case 3: lot_size > 1, min_lot, slippage, and max_levels depth cap.
    // lot_size=5, min_lot=10, slippage=10% around index=16 => sell_limit = ceil(16 * 0.9) = 15.
    // Level 0 (price=17, qty=7): grid_max = (7/5)*5 = 5 < min_lot=10 -> skipped.
    // Level 1 (price=16, qty=51): grid_max = 50 -> emits 50 lots (col_gain=2) when rem_mm=2.
    // Level 2 (price=15, qty=100): not reached because max_levels=2 OR rem_mm cured;
    // Level at price=14 (< sell_limit=15) would stop waterfall even if deficit remained.
    let book_multi = MapBook::single(
        2,
        vec![
            LiquidityLevel {
                price_ticks: 17,
                qty_lots: 7,
            },
            LiquidityLevel {
                price_ticks: 16,
                qty_lots: 51,
            },
            LiquidityLevel {
                price_ticks: 14,
                qty_lots: 500,
            },
        ],
    );
    let prio_grid = [CollateralPriority {
        asset_id: 2,
        available_lots: 200,
        min_lot: 10,
        lot_size: 5,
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
    intents.clear();
    next_id = 1;
    let s3 = plan_collateral_waterfall(
        2,
        &prio_grid,
        &book_multi,
        5, // rem_mm=5 -> level 1 emits 50 (gain=2), level 2 at price 14 < sell_limit 15 breaks!
        0,
        3,
        35,
        100,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s3.intents_emitted, 1);
    assert_eq!(s3.net_collateral_gain, 2);
    assert_eq!(
        intents,
        vec![LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 1,
            account: 2,
            asset: 2,
            qty_lots: 50,
            limit_ticks: 16,
        }]
    );

    // Depth cap max_levels=1 stops after level 0 (which was skipped due to < min_lot).
    intents.clear();
    next_id = 1;
    let s4 = plan_collateral_waterfall(
        2,
        &prio_grid,
        &book_multi,
        1,
        0,
        1,
        35,
        100,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s4, WaterfallSummary::default());
    assert!(intents.is_empty());
}

#[test]
fn tiny_slope_bounded_scan_and_u512_fallback() {
    // 1. Tiny positive slope where k_hi - k_lo > 4096:
    // price=10_001, cnum=1, cden=10_000, fee=0, credited=1 => slope = 1/10_000 per lot.
    // rem_mm = 1 => k_lo = 10_000, k_hi = 30_000 (width 20_000 > MAX_SCAN=4096).
    let book_tiny = MapBook::single(
        3,
        vec![LiquidityLevel {
            price_ticks: 10_001,
            qty_lots: 50_000,
        }],
    );
    let prio_tiny = [CollateralPriority {
        asset_id: 3,
        available_lots: 50_000,
        contract_num: 1,
        contract_den: 10_000,
        index_price_ticks: 10_001,
        mark_price_ticks: 10_001,
        credited_collateral_per_lot: 1,
        ..default_priority(3)
    }];
    let mut intents = Vec::new();
    let mut next_id = 1_u64;
    let s_tiny = plan_collateral_waterfall(
        3,
        &prio_tiny,
        &book_tiny,
        1,
        0,
        5,
        0,
        1,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s_tiny.net_collateral_gain, 1);
    assert_eq!(
        intents,
        vec![LiquidationIntent::SubmitSpotCollateralSale {
            intent_id: 1,
            account: 3,
            asset: 3,
            qty_lots: 10_000,
            limit_ticks: 10_001,
        }]
    );

    // 2. Huge factors exceeding U256 in slope numerator (3 factors near 2^90 -> 2^270 > 2^256).
    let p_big = (1_u128 << 90) + 5;
    let cnum_big = 1_i128 << 90;
    let cden_big = 1_i128 << 120; // floor(q * p_big * cnum_big / cden_big) ~ q * 2^60
    let fden_big = 1_i128 << 90;
    let fnum_big = 1_i128 << 88; // 25% fee
    let credited_big = 1_i128 << 59; // ~0.5 * 2^60 < 0.75 * 2^60 => positive slope!
    let book_huge = MapBook::single(
        4,
        vec![LiquidityLevel {
            price_ticks: p_big,
            qty_lots: 100,
        }],
    );
    let prio_huge = [CollateralPriority {
        asset_id: 4,
        available_lots: 100,
        lot_size: 2,
        min_lot: 2,
        contract_num: cnum_big,
        contract_den: cden_big,
        index_price_ticks: p_big,
        mark_price_ticks: p_big,
        tick_size: 1,
        credited_collateral_per_lot: credited_big,
        max_slippage_num: 0,
        max_slippage_den: 1,
        reference_mode: ReferencePriceMode::Index,
    }];
    intents.clear();
    next_id = 1;
    let target_mm = 5_i128 << 60;
    let s_huge = plan_collateral_waterfall(
        4,
        &prio_huge,
        &book_huge,
        target_mm,
        0,
        5,
        fnum_big,
        fden_big,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s_huge.intents_emitted, 1);
    assert!(s_huge.net_collateral_gain >= target_mm);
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
        let sell_limit = liquidation_rs::ceil_to_tick(
            liquidation_rs::U256::mul_u128(
                ref_price,
                entry.max_slippage_den - entry.max_slippage_num,
            ),
            liquidation_rs::U256::from_u128(entry.max_slippage_den),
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
            mm_balance -= level_col_gain;
            summary.net_cash_proceeds += level_cash;
            summary.net_collateral_gain += level_col_gain;
            summary.intents_emitted += 1;
        }
    }

    (summary, intents)
}

#[test]
fn issue_27_randomized_differential_against_brute_force() {
    let mut rng = Rng(0x2700_2700_cafe_babe);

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

        let (bf_summary, bf_intents) = brute_force_waterfall(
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
