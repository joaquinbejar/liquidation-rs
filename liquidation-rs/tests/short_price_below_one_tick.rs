//! Short liquidation and bankruptcy prices below one tick (#187): one rule for every solver.

use liquidation_rs::{
    InversePositionParams, LinearPositionParams, LiquidationPriceResult, MaintenanceMarginTier,
    TieredLinearPositionParams, inverse_bankruptcy_price, inverse_liquidation_price,
    linear_bankruptcy_price, linear_liquidation_price, linear_liquidation_price_cross,
    linear_liquidation_price_tiered,
};
use proptest::prelude::*;

/// Short of 1 lot, entry 100, tick 10, maintenance 5%, no fee.
const fn linear_short(allocated_collateral: i128) -> LinearPositionParams {
    LinearPositionParams {
        quantity_lots: -1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        entry_price_ticks: 100,
        allocated_collateral,
        maintenance_rate_num: 5,
        fee_rate_num: 0,
        rate_den: 100,
        tick_size: 10,
    }
}

/// Short of 100 units, entry 5, tick 10, maintenance 5%, no fee.
const fn inverse_short(coin_collateral_num: i128) -> InversePositionParams {
    InversePositionParams {
        notional_units: 100,
        entry_price_ticks: 5,
        is_long: false,
        coin_collateral_num,
        coin_collateral_den: 1,
        maintenance_rate_num: 5,
        fee_rate_num: 0,
        rate_den: 100,
        tick_size: 10,
    }
}

const fn tiered<'a>(
    p: &LinearPositionParams,
    tiers: &'a [MaintenanceMarginTier],
) -> TieredLinearPositionParams<'a> {
    TieredLinearPositionParams {
        quantity_lots: p.quantity_lots,
        lot_size: p.lot_size,
        contract_num: p.contract_num,
        contract_den: p.contract_den,
        entry_price_ticks: p.entry_price_ticks,
        allocated_collateral: p.allocated_collateral,
        tiers,
        fee_rate_num: p.fee_rate_num,
        rate_den: p.rate_den,
        tick_size: p.tick_size,
    }
}

const fn tier(notional_floor: u128, maintenance_rate_num: i128) -> MaintenanceMarginTier {
    MaintenanceMarginTier {
        notional_floor,
        maintenance_rate_num,
    }
}

#[test]
fn linear_short_is_never_below_one_tick() {
    for (collateral, liquidation, bankruptcy) in [
        (0, 90, 100),
        (-79, 20, 20),
        // The exact bankruptcy price is one tick.
        (-90, 10, 10),
        (-94, 10, 10),
        (-95, 10, 10),
        (-99, 10, 10),
        // Losses reach and then exceed the entry notional.
        (-100, 10, 10),
        (-101, 10, 10),
    ] {
        let p = linear_short(collateral);
        let expected = Ok(LiquidationPriceResult::Found(liquidation));
        assert_eq!(linear_liquidation_price(&p), expected, "{collateral}");
        assert_eq!(
            linear_liquidation_price_cross(linear_short(0), collateral),
            expected,
            "{collateral}"
        );
        assert_eq!(
            linear_bankruptcy_price(&p),
            Ok(LiquidationPriceResult::Found(bankruptcy)),
            "{collateral}"
        );
    }
}

#[test]
fn tiered_short_is_never_below_one_tick() {
    // The second case resolves in the upper tier, which starts at a notional of 2.
    for tiers in [[tier(0, 5), tier(50, 10)], [tier(0, 5), tier(2, 10)]] {
        for collateral in [-90, -94, -95, -99, -100, -101] {
            assert_eq!(
                linear_liquidation_price_tiered(&tiered(&linear_short(collateral), &tiers)),
                Ok(LiquidationPriceResult::Found(10)),
                "{collateral}"
            );
        }
    }
}

#[test]
fn inverse_short_is_never_below_one_tick() {
    for (collateral, liquidation, bankruptcy) in
        [(-1_000, 10, 10), (0, 10, 10), (10, 10, 10), (15, 10, 20)]
    {
        let p = inverse_short(collateral);
        assert_eq!(
            inverse_liquidation_price(&p),
            Ok(LiquidationPriceResult::Found(liquidation)),
            "{collateral}"
        );
        assert_eq!(
            inverse_bankruptcy_price(&p),
            Ok(LiquidationPriceResult::Found(bankruptcy)),
            "{collateral}"
        );
    }
    assert_eq!(
        inverse_liquidation_price(&inverse_short(20)),
        Ok(LiquidationPriceResult::Unliquidatable)
    );
}

/// Orders results by price: a short that cannot be liquidated sits above every price.
fn rank(result: LiquidationPriceResult) -> u128 {
    match result {
        LiquidationPriceResult::Found(price) => price,
        LiquidationPriceResult::Unliquidatable => u128::MAX,
        other => panic!("unexpected result {other:?}"),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    #[test]
    fn prop_short_prices_are_monotone_in_collateral(
        qty in 1_i64..40,
        entry in 1_u128..1_500,
        // Percent of entry value; the range crosses zero price and, for inverse, full coverage.
        collateral_pct in prop::array::uniform2(-130_i128..130),
        maintenance in 0_i128..200,
        tier_step in 0_i128..200,
        tier_floor in 1_u128..30_000,
        fee in 0_i128..50,
        tick_size in 1_u128..400,
    ) {
        let worse = collateral_pct[0].min(collateral_pct[1]);
        let better = collateral_pct[0].max(collateral_pct[1]);
        let tiers = [tier(0, maintenance), tier(tier_floor, maintenance + tier_step)];
        let notional = i128::from(qty) * entry as i128;

        let prices = |pct: i128| {
            let linear = LinearPositionParams {
                quantity_lots: -qty,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                entry_price_ticks: entry,
                allocated_collateral: notional * pct / 100,
                maintenance_rate_num: maintenance,
                fee_rate_num: fee,
                rate_den: 1_000,
                tick_size,
            };
            // Entry coin value is `notional_units / entry`, so `pct` of it is exact over `100 * entry`.
            let inverse = InversePositionParams {
                notional_units: qty.unsigned_abs().into(),
                entry_price_ticks: entry,
                is_long: false,
                coin_collateral_num: i128::from(qty) * pct,
                coin_collateral_den: 100 * entry as i128,
                maintenance_rate_num: maintenance,
                fee_rate_num: fee,
                rate_den: 1_000,
                tick_size,
            };
            [
                linear_liquidation_price(&linear),
                linear_bankruptcy_price(&linear),
                linear_liquidation_price_tiered(&tiered(&linear, &tiers)),
                inverse_liquidation_price(&inverse),
                inverse_bankruptcy_price(&inverse),
            ]
            .map(|result| rank(result.unwrap()))
        };

        for (low, high) in prices(worse).into_iter().zip(prices(better)) {
            prop_assert!(low >= tick_size);
            prop_assert!(low <= high, "{low} at {worse}% but {high} at {better}%");
        }
    }
}
