//! Tiered linear liquidation price (#180): worked cases and a direct-search oracle.

use liquidation_rs::{
    LinearPositionParams, LiquidationError, LiquidationPriceResult, MaintenanceMarginTier,
    TieredLinearPositionParams, linear_liquidation_price, linear_liquidation_price_tiered,
    linear_liquidation_price_tiered_cross_ceteris_paribus,
};
use proptest::prelude::*;

const fn tier(notional_floor: u128, maintenance_rate_num: i128) -> MaintenanceMarginTier {
    MaintenanceMarginTier {
        notional_floor,
        maintenance_rate_num,
    }
}

/// 10% below a notional of 1_000, 20% above it.
const TWO_TIERS: [MaintenanceMarginTier; 2] = [tier(0, 10), tier(1_000, 20)];

const fn position(
    quantity_lots: i64,
    entry_price_ticks: u128,
    allocated_collateral: i128,
    tiers: &[MaintenanceMarginTier],
) -> TieredLinearPositionParams<'_> {
    TieredLinearPositionParams {
        quantity_lots,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        entry_price_ticks,
        allocated_collateral,
        tiers,
        fee_rate_num: 0,
        rate_den: 100,
        tick_size: 1,
    }
}

const fn flat(p: &TieredLinearPositionParams<'_>, rate: i128) -> LinearPositionParams {
    LinearPositionParams {
        quantity_lots: p.quantity_lots,
        lot_size: p.lot_size,
        contract_num: p.contract_num,
        contract_den: p.contract_den,
        entry_price_ticks: p.entry_price_ticks,
        allocated_collateral: p.allocated_collateral,
        maintenance_rate_num: rate,
        fee_rate_num: p.fee_rate_num,
        rate_den: p.rate_den,
        tick_size: p.tick_size,
    }
}

fn found(p: &TieredLinearPositionParams<'_>) -> u128 {
    match linear_liquidation_price_tiered(p).unwrap() {
        LiquidationPriceResult::Found(price) => price,
        other => panic!("expected a price, got {other:?}"),
    }
}

/// `(collateral + pnl - maintenance - fee) * contract_den * rate_den`, with maintenance summed
/// bracket by bracket instead of through the solver's deductions.
fn excess(p: &TieredLinearPositionParams<'_>, price: u128) -> i128 {
    let units =
        i128::from(p.quantity_lots.unsigned_abs()) * i128::from(p.lot_size) * p.contract_num;
    let notional = units * price as i128;
    let entry_notional = units * p.entry_price_ticks as i128;
    let pnl = if p.quantity_lots > 0 {
        notional - entry_notional
    } else {
        entry_notional - notional
    };
    let mut maintenance = 0;
    for (i, t) in p.tiers.iter().enumerate() {
        let floor = t.notional_floor as i128 * p.contract_den;
        let top = p.tiers.get(i + 1).map_or(notional, |next| {
            notional.min(next.notional_floor as i128 * p.contract_den)
        });
        maintenance += (top - floor).max(0) * t.maintenance_rate_num;
    }
    (p.allocated_collateral * p.contract_den + pnl) * p.rate_den
        - maintenance
        - notional * p.fee_rate_num
}

/// Scans the tick grid away from a safe price until the next tick no longer covers maintenance.
fn direct_search(p: &TieredLinearPositionParams<'_>) -> LiquidationPriceResult {
    let tick = p.tick_size;
    if p.quantity_lots > 0 {
        if excess(p, 0) >= 0 {
            return LiquidationPriceResult::Unliquidatable;
        }
        let mut price = tick;
        while excess(p, price) < 0 {
            price += tick;
        }
        LiquidationPriceResult::Found(price)
    } else {
        // A short price is never below one tick, even when that tick is already liquidatable.
        let mut price = tick;
        while excess(p, price + tick) >= 0 {
            price += tick;
        }
        LiquidationPriceResult::Found(price)
    }
}

#[test]
fn long_same_lower_and_boundary_tier() {
    // Stays in the upper tier: 0.8 * X + 100 = 2_000 - 300, X = 2_000.
    let same = position(10, 200, 300, &TWO_TIERS);
    assert_eq!(found(&same), 200);
    // Entry notional 2_000 falls into the lower tier: 0.9 * X = 720, X = 800.
    let lower = position(10, 200, 1_280, &TWO_TIERS);
    assert_eq!(found(&lower), 80);
    assert_ne!(
        linear_liquidation_price(&flat(&lower, 20)).unwrap(),
        LiquidationPriceResult::Found(80)
    );
    // Exactly on the boundary: 0.9 * 1_000 = 2_000 - 1_100.
    assert_eq!(found(&position(10, 200, 1_100, &TWO_TIERS)), 100);
}

#[test]
fn short_same_higher_and_boundary_tier() {
    // Stays in the lower tier: 1.1 * X = 800 + 80, X = 800.
    assert_eq!(found(&position(-10, 80, 80, &TWO_TIERS)), 80);
    // Entry notional 800 rises into the upper tier: 1.2 * X - 100 = 1_700, X = 1_500.
    let higher = position(-10, 80, 900, &TWO_TIERS);
    assert_eq!(found(&higher), 150);
    assert_ne!(
        linear_liquidation_price(&flat(&higher, 10)).unwrap(),
        LiquidationPriceResult::Found(150)
    );
    // Exactly on the boundary: 1.1 * 1_000 = 800 + 300.
    assert_eq!(found(&position(-10, 80, 300, &TWO_TIERS)), 100);
}

#[test]
fn already_liquidatable_position_can_resolve_in_the_opposite_tier() {
    // A long below maintenance has its liquidation price above entry, in a higher tier.
    assert_eq!(found(&position(10, 90, -900, &TWO_TIERS)), 213);
    // A short below maintenance has it below entry, in a lower tier.
    assert_eq!(found(&position(-10, 150, -620, &TWO_TIERS)), 80);
}

#[test]
fn one_thirtieth_is_exact() {
    // 1/30 and 1/20 over 60: (58/60) * X = 2_900, X = 3_000 with no rounding.
    let tiers = [tier(0, 2), tier(10_000, 3)];
    let mut p = position(1, 4_000, 1_100, &tiers);
    p.rate_den = 60;
    assert_eq!(found(&p), 3_000);
    assert_eq!(excess(&p, 3_000), 0);
}

#[test]
fn cross_holds_other_positions_fixed() {
    let isolated = position(10, 200, 1_280, &TWO_TIERS);
    let cross = position(10, 200, 0, &TWO_TIERS);
    assert_eq!(
        linear_liquidation_price_tiered_cross_ceteris_paribus(cross, 1_500, 220),
        linear_liquidation_price_tiered(&isolated)
    );
    assert_eq!(
        linear_liquidation_price_tiered_cross_ceteris_paribus(cross, i128::MIN, 1),
        Err(LiquidationError::ArithmeticOverflow)
    );
}

#[test]
fn result_cases() {
    assert_eq!(
        linear_liquidation_price_tiered(&position(10, 200, 2_000, &TWO_TIERS)).unwrap(),
        LiquidationPriceResult::Unliquidatable
    );
    let bad_tables: [&[MaintenanceMarginTier]; 6] = [
        &[],
        &[tier(1, 10)],
        &[tier(0, -1)],
        &[tier(0, 10), tier(0, 20)],
        &[tier(0, 20), tier(1_000, 10)],
        // The top tier leaves no room: 1 - m - f = 0.
        &[tier(0, 10), tier(1_000, 100)],
    ];
    for tiers in bad_tables {
        assert!(
            matches!(
                linear_liquidation_price_tiered(&position(10, 200, 300, tiers)).unwrap(),
                LiquidationPriceResult::InvalidParameters(_)
            ),
            "{tiers:?}"
        );
    }
    let mut wide = position(i64::MAX, u128::MAX, 0, &TWO_TIERS);
    wide.lot_size = u64::MAX;
    wide.contract_num = i128::MAX;
    assert_eq!(
        linear_liquidation_price_tiered(&wide),
        Err(LiquidationError::ArithmeticOverflow)
    );
}

#[test]
fn unreachable_huge_tier_does_not_overflow() {
    let tiers = [tier(0, 10), tier(1_000, 20), tier(u128::MAX, 30)];
    for (quantity, entry, collateral, scale) in [
        (10, 200, 1_280, i128::MAX / 100),
        (-10, 80, 900, i128::MAX / 200),
    ] {
        let scaled = tiers.map(|t| tier(t.notional_floor, t.maintenance_rate_num * scale));
        let mut p = position(quantity, entry, collateral, &scaled);
        p.rate_den = 100 * scale;
        p.contract_num = 1 << 60;
        p.contract_den = 1 << 60;
        assert_eq!(
            found(&p),
            found(&position(quantity, entry, collateral, &TWO_TIERS))
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    #[test]
    fn prop_matches_direct_search(
        is_long in any::<bool>(),
        qty in 1_i64..40,
        lot_size in 1_u64..5,
        contract_num in 1_i128..8,
        contract_den in 1_i128..8,
        entry in 1_u128..1_500,
        collateral_pct in -50_i128..130,
        widths_pct in prop::collection::vec(1_u128..80, 0..5),
        rate_steps in prop::collection::vec(0_i128..60, 5),
        fee in 0_i128..20,
        tick_size in 1_u128..12,
    ) {
        let units = u128::from(qty.unsigned_abs()) * u128::from(lot_size) * contract_num as u128;
        let notional = units * entry / contract_den as u128;
        let mut tiers = vec![tier(0, rate_steps[0])];
        for (width, step) in widths_pct.iter().zip(&rate_steps[1..]) {
            let last = tiers[tiers.len() - 1];
            tiers.push(tier(
                last.notional_floor + 1 + notional * width / 100,
                last.maintenance_rate_num + step,
            ));
        }
        let p = TieredLinearPositionParams {
            quantity_lots: if is_long { qty } else { -qty },
            lot_size,
            contract_num,
            contract_den,
            entry_price_ticks: entry,
            allocated_collateral: notional as i128 * collateral_pct / 100,
            tiers: &tiers,
            fee_rate_num: fee,
            rate_den: 600,
            tick_size,
        };
        let result = linear_liquidation_price_tiered(&p).unwrap();
        prop_assert_eq!(result, direct_search(&p));
        if tiers.len() == 1 {
            prop_assert_eq!(
                result,
                linear_liquidation_price(&flat(&p, tiers[0].maintenance_rate_num)).unwrap()
            );
        }
    }

    /// Collateral is chosen so that it equals maintenance plus fee exactly at a tier boundary.
    #[test]
    fn prop_exact_boundary_is_covered_and_next_tick_is_not(
        is_long in any::<bool>(),
        lots in 1_i64..20,
        entry in 1_u128..500,
        boundary_price in 1_u128..500,
        rates in (0_i128..6, 0_i128..6, 0_i128..6),
        fee in 0_i128..3,
    ) {
        // Lots are a multiple of `rate_den`, so the required collateral is an integer.
        let qty = lots * 20;
        let boundary = u128::from(qty.unsigned_abs()) * boundary_price;
        let tiers = [
            tier(0, rates.0),
            tier(boundary, rates.0 + rates.1),
            tier(boundary * 2, rates.0 + rates.1 + rates.2),
        ];
        let mut p = position(if is_long { qty } else { -qty }, entry, 0, &tiers);
        p.fee_rate_num = fee;
        p.rate_den = 20;
        let missing = -excess(&p, boundary_price);
        prop_assert_eq!(missing % p.rate_den, 0);
        p.allocated_collateral = missing / p.rate_den;

        prop_assert_eq!(found(&p), boundary_price);
        prop_assert_eq!(excess(&p, boundary_price), 0);
        let beyond = if is_long { boundary_price - 1 } else { boundary_price + 1 };
        prop_assert!(excess(&p, beyond) < 0);
        prop_assert_eq!(direct_search(&p), LiquidationPriceResult::Found(boundary_price));
    }

    #[test]
    fn prop_single_tier_is_identical_over_the_full_domain(
        quantity_lots in any::<i64>(),
        lot_size in any::<u64>(),
        contract_num in any::<i128>(),
        contract_den in any::<i128>(),
        entry_price_ticks in any::<u128>(),
        allocated_collateral in any::<i128>(),
        rates in (any::<i128>(), any::<i128>(), any::<i128>()),
        tick_size in any::<u128>(),
        shift in 0_u32..120,
    ) {
        let tiers = [tier(0, (rates.0 >> shift).max(0))];
        let p = TieredLinearPositionParams {
            quantity_lots,
            lot_size: lot_size >> (shift / 2),
            contract_num: (contract_num >> shift).saturating_abs(),
            contract_den: (contract_den >> shift).saturating_abs(),
            entry_price_ticks: entry_price_ticks >> shift,
            allocated_collateral: allocated_collateral >> (shift / 2),
            tiers: &tiers,
            fee_rate_num: (rates.1 >> shift).max(0),
            rate_den: (rates.2 >> (shift / 2)).saturating_abs(),
            tick_size: tick_size >> shift,
        };
        prop_assert_eq!(
            linear_liquidation_price_tiered(&p),
            linear_liquidation_price(&flat(&p, tiers[0].maintenance_rate_num))
        );
    }
}
