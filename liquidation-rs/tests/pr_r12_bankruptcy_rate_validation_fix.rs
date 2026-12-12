//! Regression tests for `joaquinbejar/liquidation-rs#145`
//! (validate bankruptcy prices using effective zero maintenance rate `m = 0`).

use liquidation_rs::{
    InversePositionParams, LinearPositionParams, LiquidationPriceResult, inverse_bankruptcy_price,
    inverse_liquidation_price, linear_bankruptcy_price, linear_liquidation_price,
};

fn base_linear(
    quantity_lots: i64,
    maintenance_rate_num: i128,
    fee_rate_num: i128,
    rate_den: i128,
) -> LinearPositionParams {
    LinearPositionParams {
        quantity_lots,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        entry_price_ticks: 100,
        allocated_collateral: 20,
        maintenance_rate_num,
        fee_rate_num,
        rate_den,
        tick_size: 1,
    }
}

fn base_inverse(
    is_long: bool,
    maintenance_rate_num: i128,
    fee_rate_num: i128,
    rate_den: i128,
) -> InversePositionParams {
    InversePositionParams {
        notional_units: 100,
        entry_price_ticks: 100,
        is_long,
        coin_collateral_num: 0,
        coin_collateral_den: 1,
        maintenance_rate_num,
        fee_rate_num,
        rate_den,
        tick_size: 1,
    }
}

#[test]
fn issue_145_reproduction_linear_and_inverse_bankruptcy_succeed_while_liquidation_fails() {
    let linear_params = base_linear(1, 99, 1, 100);
    let linear_zero_mm = base_linear(1, 0, 1, 100);

    let bp_lin = linear_bankruptcy_price(&linear_params).unwrap();
    assert_eq!(bp_lin, LiquidationPriceResult::Found(81));
    assert_eq!(bp_lin, linear_bankruptcy_price(&linear_zero_mm).unwrap());
    assert!(matches!(
        linear_liquidation_price(&linear_params).unwrap(),
        LiquidationPriceResult::InvalidParameters(_)
    ));

    let inverse_params = base_inverse(true, 99, 1, 100);
    let inverse_zero_mm = base_inverse(true, 0, 1, 100);

    let bp_inv = inverse_bankruptcy_price(&inverse_params).unwrap();
    assert_eq!(bp_inv, LiquidationPriceResult::Found(101));
    assert_eq!(bp_inv, inverse_bankruptcy_price(&inverse_zero_mm).unwrap());
    assert!(matches!(
        inverse_liquidation_price(&inverse_params).unwrap(),
        LiquidationPriceResult::InvalidParameters(_)
    ));
}

#[test]
fn bankruptcy_succeeds_when_m_plus_f_ge_rate_den_and_f_lt_rate_den() {
    let rate_cases = [
        (99_i128, 1_i128, 100_i128),
        (80, 30, 100),
        (100, 0, 100),
        (150, 1, 100),
        (i128::MAX, 1, 100),
    ];

    for (m_num, f_num, r_den) in rate_cases {
        for qty in [1_i64, -1] {
            let params = base_linear(qty, m_num, f_num, r_den);
            let zero_mm = base_linear(qty, 0, f_num, r_den);
            let bp = linear_bankruptcy_price(&params).unwrap();
            assert!(
                matches!(bp, LiquidationPriceResult::Found(_)),
                "expected linear bankruptcy price Found for qty={qty}, m={m_num}, f={f_num}, den={r_den}, got {bp:?}"
            );
            assert_eq!(bp, linear_bankruptcy_price(&zero_mm).unwrap());
            assert!(
                matches!(
                    linear_liquidation_price(&params).unwrap(),
                    LiquidationPriceResult::InvalidParameters(_)
                ),
                "expected linear liquidation price InvalidParameters for qty={qty}, m={m_num}, f={f_num}, den={r_den}"
            );
        }

        for is_long in [true, false] {
            let params = base_inverse(is_long, m_num, f_num, r_den);
            let zero_mm = base_inverse(is_long, 0, f_num, r_den);
            let bp = inverse_bankruptcy_price(&params).unwrap();
            assert!(
                matches!(bp, LiquidationPriceResult::Found(_)),
                "expected inverse bankruptcy price Found for is_long={is_long}, m={m_num}, f={f_num}, den={r_den}, got {bp:?}"
            );
            assert_eq!(bp, inverse_bankruptcy_price(&zero_mm).unwrap());
            assert!(
                matches!(
                    inverse_liquidation_price(&params).unwrap(),
                    LiquidationPriceResult::InvalidParameters(_)
                ),
                "expected inverse liquidation price InvalidParameters for is_long={is_long}, m={m_num}, f={f_num}, den={r_den}"
            );
        }
    }
}

#[test]
fn invalid_fee_or_negative_rates_still_fail_for_bankruptcy_and_liquidation() {
    let invalid_cases = [
        // f >= rate_den (1 - f <= 0)
        (0_i128, 100_i128, 100_i128),
        (0, 101, 100),
        (50, 100, 100),
        (0, i128::MAX, 100),
        // m < 0
        (-1, 1, 100),
        (i128::MIN, 0, 100),
        // f < 0
        (0, -1, 100),
        (5, i128::MIN, 100),
        // rate_den <= 0
        (0, 0, 0),
        (0, 0, -100),
    ];

    for (m_num, f_num, r_den) in invalid_cases {
        for qty in [1_i64, -1] {
            let params = base_linear(qty, m_num, f_num, r_den);
            assert!(
                matches!(
                    linear_bankruptcy_price(&params).unwrap(),
                    LiquidationPriceResult::InvalidParameters(_)
                ),
                "expected linear bankruptcy InvalidParameters for qty={qty}, m={m_num}, f={f_num}, den={r_den}"
            );
            assert!(
                matches!(
                    linear_liquidation_price(&params).unwrap(),
                    LiquidationPriceResult::InvalidParameters(_)
                ),
                "expected linear liquidation InvalidParameters for qty={qty}, m={m_num}, f={f_num}, den={r_den}"
            );
        }

        for is_long in [true, false] {
            let params = base_inverse(is_long, m_num, f_num, r_den);
            assert!(
                matches!(
                    inverse_bankruptcy_price(&params).unwrap(),
                    LiquidationPriceResult::InvalidParameters(_)
                ),
                "expected inverse bankruptcy InvalidParameters for is_long={is_long}, m={m_num}, f={f_num}, den={r_den}"
            );
            assert!(
                matches!(
                    inverse_liquidation_price(&params).unwrap(),
                    LiquidationPriceResult::InvalidParameters(_)
                ),
                "expected inverse liquidation InvalidParameters for is_long={is_long}, m={m_num}, f={f_num}, den={r_den}"
            );
        }
    }
}
