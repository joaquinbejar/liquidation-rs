//! End-to-end demonstration of deterministic Almgren-Chriss optimal schedule
//! calibration and multi-round reflexive liquidation cascade stress-testing.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use liquidation_rs::prelude::*;

fn main() -> Result<(), AnalyticsError> {
    let book = BookDepthModel {
        bid_levels: vec![
            LiquidityLevel {
                price_ticks: 99,
                qty_lots: 500,
            },
            LiquidityLevel {
                price_ticks: 95,
                qty_lots: 500,
            },
            LiquidityLevel {
                price_ticks: 90,
                qty_lots: 1_000,
            },
        ],
        ask_levels: vec![
            LiquidityLevel {
                price_ticks: 101,
                qty_lots: 500,
            },
            LiquidityLevel {
                price_ticks: 105,
                qty_lots: 1_000,
            },
        ],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate: 0.25,
    };

    // 1. Calibrate temporary impact eta from bid depth and compute Almgren-Chriss trajectory.
    let eta = calibrate_temporary_impact_eta(&book.bid_levels, 100.0, true)?;
    let schedule = compute_optimal_schedule(&AlmgrenChrissParams {
        total_shares: 1_000.0,
        total_horizon_secs: 60.0,
        steps: 12,
        permanent_impact_gamma: 0.000_5,
        temporary_impact_eta: eta.max(0.01),
        half_spread_epsilon: 0.05,
        volatility_sigma: 0.5,
        risk_aversion_lambda: 1e-4,
    })?;
    assert_eq!(schedule.slices.len(), 12);
    assert!(schedule.expected_shortfall.is_finite());

    // 2. Run deterministic reflexive cascade simulation over leveraged accounts.
    let accounts = [
        SimulatedAccount {
            account_id: 1,
            initial_cash: 12.0,
            position_qty: 1.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        SimulatedAccount {
            account_id: 2,
            initial_cash: 25.0,
            position_qty: 1.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
    ];
    let report = simulate_cascade(
        &accounts,
        &book,
        &CascadeConfig {
            initial_mark_price: 100.0,
            initial_shock_pct: -0.15,
            permanent_impact_gamma: 0.05,
            max_unfilled_slippage_pct: 0.10,
            closeout_fee_rate: 0.001,
            initial_insurance_fund: 500.0,
            max_rounds: 16,
        },
    )?;
    assert!(report.accounts_liquidated >= 1);
    assert!(report.terminal_price.is_finite());

    println!("almgren_chriss_and_cascade_sim: OK");
    Ok(())
}
