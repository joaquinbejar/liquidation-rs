use super::*;

#[test]
fn linear_and_inverse_prices_basic() {
    let lin = LinearPositionParams {
        quantity_lots: 10,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        entry_price_ticks: 10_000,
        allocated_collateral: 10_000,
        maintenance_rate_num: 50,
        fee_rate_num: 10,
        rate_den: 10_000,
        tick_size: 1,
    };
    assert_eq!(
        linear_liquidation_price(&lin).unwrap(),
        LiquidationPriceResult::Found(9_055)
    );
    assert_eq!(
        linear_bankruptcy_price(&lin).unwrap(),
        LiquidationPriceResult::Found(9_010)
    );

    let inv = InversePositionParams {
        notional_units: 100_000,
        entry_price_ticks: 50_000,
        is_long: false,
        coin_collateral_num: 2,
        coin_collateral_den: 1,
        maintenance_rate_num: 50,
        fee_rate_num: 10,
        rate_den: 1_000,
        tick_size: 1,
    };
    assert_eq!(
        inverse_liquidation_price(&inv).unwrap(),
        LiquidationPriceResult::Unliquidatable
    );
}
