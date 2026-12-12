//! End-to-end demonstration of stateless health checks, stateful margin-call
//! phase tracking, and exact linear, cross, inverse, and option liquidation prices.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use liquidation_examples::standard_linear_model;
use liquidation_rs::prelude::*;

fn main() -> Result<(), LiquidationError> {
    // 1. Stateless AccountHealth with unknown marks and Bankrupt hysteresis.
    let healthy = AccountSnapshot::new(1_000, 1_000, 1_000, 200, 100);
    assert_eq!(assess_health(&healthy, None), AccountHealth::Healthy);

    let mut stale = healthy;
    stale.marks_known = false;
    assert_eq!(assess_health(&stale, None), AccountHealth::ReduceOnly);
    assert_eq!(
        assess_health(&stale, Some(AccountHealth::Bankrupt)),
        AccountHealth::Bankrupt
    );

    // 2. Stateful LiquidationStateTracker across grace window, hard breach, and cure.
    let mut tracker = LiquidationStateTracker::new(MarginCallConfig {
        grace_duration_ns: Some(1_000),
        cure_target: CloseoutTarget::Maintenance,
        hard_mm_bps: Some(5_000),
    });
    let soft_breach = AccountSnapshot::new(500, 500, 90, 200, 100);
    assert_eq!(
        tracker.on_snapshot(&soft_breach, TimestampNs(10_000))?,
        LiquidationPhase::MarginCall {
            since: TimestampNs(10_000),
            deadline: TimestampNs(11_000),
        }
    );
    assert_eq!(
        tracker.on_snapshot(&soft_breach, TimestampNs(11_000))?,
        LiquidationPhase::Active
    );
    assert_eq!(
        tracker.on_snapshot(&healthy, TimestampNs(12_000))?,
        LiquidationPhase::Inactive
    );

    // 3. Linear isolated & cross liquidation/bankruptcy prices.
    let linear = LinearPositionParams {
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
        linear_liquidation_price(&linear)?,
        LiquidationPriceResult::Found(9_055)
    );
    assert_eq!(
        linear_bankruptcy_price(&linear)?,
        LiquidationPriceResult::Found(9_010)
    );
    assert_eq!(
        linear_liquidation_price_cross_ceteris_paribus(linear, 15_000, 5_000)?,
        LiquidationPriceResult::Found(9_055)
    );

    // 4. Inverse coin-margined liquidation & bankruptcy prices.
    let inv = InversePositionParams {
        notional_units: 100_000,
        entry_price_ticks: 50_000,
        is_long: true,
        coin_collateral_num: 1,
        coin_collateral_den: 2,
        maintenance_rate_num: 50,
        fee_rate_num: 5,
        rate_den: 1_000,
        tick_size: 5,
    };
    assert!(matches!(
        inverse_liquidation_price(&inv)?,
        LiquidationPriceResult::Found(_)
    ));
    assert!(matches!(
        inverse_bankruptcy_price(&inv)?,
        LiquidationPriceResult::Found(_)
    ));

    // 5. Monotone-guarded option liquidation price returns UnsupportedNonMonotone
    //    when PerPositionLinearModel cannot certify option scenario monotonicity.
    let model = standard_linear_model()?;
    let opt_pos = PositionSnapshot {
        instrument_id: 99,
        quantity_lots: -2,
        mark_price_ticks: 20,
        index_price_ticks: 50_000,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 10,
        initial_margin: 100,
        maintenance_margin: 50,
        estimated_cash_release_per_lot: 0,
        delta_notional: -100_000,
        estimated_slippage_bps: 0,
    };
    let opt_res = option_liquidation_price(
        &model,
        &healthy,
        &[opt_pos],
        &OptionLiqParams {
            instrument_id: 99,
            is_call: true,
            index_lo_ticks: 40_000,
            index_hi_ticks: 80_000,
            tick_size: 10,
            taker_fee_num: 1,
            taker_fee_den: 1_000,
            max_search_evals: 32,
        },
        |_| Ok(true),
    )?;
    assert_eq!(opt_res, LiquidationPriceResult::UnsupportedNonMonotone);

    println!("health_and_liquidation_prices: OK");
    Ok(())
}
