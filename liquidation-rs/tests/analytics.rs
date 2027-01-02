//! Deterministic `analytics` integration tests (`feature = "analytics"`).

#![cfg(feature = "analytics")]
#![allow(clippy::float_arithmetic)]

use liquidation_rs::LiquidityLevel;
use liquidation_rs::analytics::{
    AlmgrenChrissParams, AnalyticsError, BookDepthModel, CascadeConfig, SimulatedAccount,
    calibrate_temporary_impact_eta, compute_optimal_schedule, simulate_cascade,
};

#[test]
fn almgren_chriss_validates_eta_tilde_and_twap_limit() {
    let invalid = AlmgrenChrissParams {
        total_shares: 1_000.0,
        total_horizon_secs: 100.0,
        steps: 10, // tau = 10s -> 0.5 * gamma * tau = 0.05 >= eta (0.04)
        permanent_impact_gamma: 0.01,
        temporary_impact_eta: 0.04,
        half_spread_epsilon: 0.0,
        volatility_sigma: 2.0,
        risk_aversion_lambda: 1e-4,
    };
    assert!(matches!(
        compute_optimal_schedule(&invalid),
        Err(AnalyticsError::InvalidImpactParams(_))
    ));

    // Zero risk aversion -> exact uniform TWAP without 0 / sinh(0) NaN.
    let twap_params = AlmgrenChrissParams {
        risk_aversion_lambda: 0.0,
        temporary_impact_eta: 0.1,
        ..invalid
    };
    let twap = compute_optimal_schedule(&twap_params).unwrap();
    assert_eq!(twap.slices.len(), 10);
    assert_eq!(twap.kappa, 0.0);
    assert_eq!(twap.half_life, None);
    let mut total_qty = 0.0;
    for slice in &twap.slices {
        assert!((slice.qty - 100.0).abs() <= 1e-12);
        total_qty += slice.qty;
    }
    assert!((total_qty - 1_000.0).abs() <= 1e-10);
    assert_eq!(twap.slices.last().unwrap().remaining_qty, 0.0);
}

#[test]
fn almgren_chriss_front_loads_with_risk_aversion_and_handles_large_kappa() {
    let base = AlmgrenChrissParams {
        total_shares: 10_000.0,
        total_horizon_secs: 60.0,
        steps: 12,
        permanent_impact_gamma: 1e-5,
        temporary_impact_eta: 5e-4,
        half_spread_epsilon: 0.01,
        volatility_sigma: 1.5,
        risk_aversion_lambda: 1e-5,
    };
    let sched_low = compute_optimal_schedule(&base).unwrap();
    let sched_high = compute_optimal_schedule(&AlmgrenChrissParams {
        risk_aversion_lambda: 1e-3,
        ..base
    })
    .unwrap();

    assert!(sched_low.kappa > 0.0);
    assert!(sched_low.half_life.is_some());
    assert!(sched_high.kappa > sched_low.kappa);

    // Monotonically decreasing slice quantities and exact mass + cost conservation.
    for s in [&sched_low, &sched_high] {
        let mut sum_qty = 0.0;
        let mut sum_cost = 0.0;
        for w in s.slices.windows(2) {
            assert!(w[0].qty > w[1].qty);
            assert!(w[0].remaining_qty > w[1].remaining_qty);
        }
        for slice in &s.slices {
            sum_qty += slice.qty;
            sum_cost += slice.expected_impact_cost;
        }
        assert!((sum_qty - base.total_shares).abs() <= 1e-9);
        assert!((sum_cost - s.expected_shortfall).abs() <= 1e-9 * s.expected_shortfall);
        assert_eq!(s.slices.last().unwrap().remaining_qty, 0.0);
    }

    // Higher risk aversion trades earlier -> lower variance, higher expected shortfall.
    assert!(sched_high.shortfall_variance < sched_low.shortfall_variance);
    assert!(sched_high.expected_shortfall > sched_low.expected_shortfall);

    // Extreme kappa * T (> 500) must remain finite via asymptotic exp path.
    let extreme = compute_optimal_schedule(&AlmgrenChrissParams {
        risk_aversion_lambda: 1e6,
        steps: 100,
        ..base
    })
    .unwrap();
    assert!(extreme.expected_shortfall.is_finite());
    assert!(extreme.shortfall_variance.is_finite());
    let total_ext: f64 = extreme.slices.iter().map(|s| s.qty).sum();
    assert!((total_ext - base.total_shares).abs() <= 1e-9);
}

#[test]
fn book_temporary_impact_calibration_monotone_in_depth() {
    let shallow_bids = [
        LiquidityLevel {
            price_ticks: 100,
            qty_lots: 10,
        },
        LiquidityLevel {
            price_ticks: 95,
            qty_lots: 10,
        },
        LiquidityLevel {
            price_ticks: 90,
            qty_lots: 10,
        },
    ];
    let deep_bids = [
        LiquidityLevel {
            price_ticks: 100,
            qty_lots: 100,
        },
        LiquidityLevel {
            price_ticks: 99,
            qty_lots: 100,
        },
        LiquidityLevel {
            price_ticks: 98,
            qty_lots: 100,
        },
    ];
    let eta_shallow = calibrate_temporary_impact_eta(&shallow_bids, 100.0, true).unwrap();
    let eta_deep = calibrate_temporary_impact_eta(&deep_bids, 100.0, true).unwrap();
    assert!(eta_shallow > eta_deep);
    assert!(eta_deep > 0.0);

    let symmetric_asks = [
        LiquidityLevel {
            price_ticks: 100,
            qty_lots: 10,
        },
        LiquidityLevel {
            price_ticks: 105,
            qty_lots: 10,
        },
        LiquidityLevel {
            price_ticks: 110,
            qty_lots: 10,
        },
    ];
    let eta_asks = calibrate_temporary_impact_eta(&symmetric_asks, 100.0, false).unwrap();
    assert!((eta_asks - eta_shallow).abs() <= 1e-12);

    assert!(matches!(
        calibrate_temporary_impact_eta(&[], 100.0, true),
        Err(AnalyticsError::InvalidDepthInput(_))
    ));
}

#[test]
fn cascade_simulator_multi_round_contagion_and_bit_exact_repeatability() {
    let accounts = vec![
        // High leverage long: breaches immediately on -15% shock.
        SimulatedAccount {
            account_id: 1,
            initial_cash: 800.0,
            position_qty: 100.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        // Moderate leverage long: survives initial -15% shock, breached in round 1 after impact!
        SimulatedAccount {
            account_id: 2,
            initial_cash: 2_300.0,
            position_qty: 100.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
        // Deeply overcollateralized long: never liquidates.
        SimulatedAccount {
            account_id: 3,
            initial_cash: 8_000.0,
            position_qty: 50.0,
            entry_price: 100.0,
            initial_margin_rate: 0.10,
            maintenance_margin_rate: 0.05,
        },
    ];
    let book = BookDepthModel {
        bid_levels: vec![
            LiquidityLevel {
                price_ticks: 84,
                qty_lots: 30,
            },
            LiquidityLevel {
                price_ticks: 78,
                qty_lots: 40,
            },
            LiquidityLevel {
                price_ticks: 70,
                qty_lots: 60,
            },
        ],
        ask_levels: vec![LiquidityLevel {
            price_ticks: 101,
            qty_lots: 100,
        }],
        tick_scale: 1.0,
        lot_scale: 1.0,
        replenishment_rate: 0.25,
    };

    // Zero shock -> no liquidations.
    let calm = simulate_cascade(
        &accounts,
        &book,
        &CascadeConfig {
            initial_mark_price: 100.0,
            initial_shock_pct: 0.0,
            permanent_impact_gamma: 0.06,
            max_unfilled_slippage_pct: 0.25,
            closeout_fee_rate: 0.001,
            initial_insurance_fund: 500.0,
            max_rounds: 16,
        },
    )
    .unwrap();
    assert_eq!(calm.accounts_liquidated, 0);
    assert_eq!(calm.rounds_to_converge, 1);
    assert_eq!(calm.terminal_price, 100.0);

    // -15% shock triggers multi-round contagion, exhausts insurance, spills to ADL.
    let stress_cfg = CascadeConfig {
        initial_mark_price: 100.0,
        initial_shock_pct: -0.15,
        permanent_impact_gamma: 0.06,
        max_unfilled_slippage_pct: 0.25,
        closeout_fee_rate: 0.001,
        initial_insurance_fund: 200.0,
        max_rounds: 16,
    };
    let r1 = simulate_cascade(&accounts, &book, &stress_cfg).unwrap();
    let r2 = simulate_cascade(&accounts, &book, &stress_cfg).unwrap();

    assert_eq!(r1.accounts_liquidated, 2);
    assert!(r1.rounds_to_converge >= 3);
    assert!(r1.insurance_exhausted);
    assert!((r1.peak_insurance_draw - 200.0).abs() <= 1e-12);
    assert!(r1.total_adl_shortfall > 0.0);
    assert!(r1.terminal_price < 85.0);

    // Bit-exact repeatability.
    assert_eq!(r1.terminal_price.to_bits(), r2.terminal_price.to_bits());
    assert_eq!(
        r1.total_adl_shortfall.to_bits(),
        r2.total_adl_shortfall.to_bits()
    );
    assert_eq!(r1.per_round_trace.len(), r2.per_round_trace.len());
    for (a, b) in r1.per_round_trace.iter().zip(r2.per_round_trace.iter()) {
        assert_eq!(a.mark_price.to_bits(), b.mark_price.to_bits());
        assert_eq!(a.newly_liquidated, b.newly_liquidated);
    }
}

/// `#203`: `kappa` and `half_life` keep full precision when `kappa * tau` is small.
#[test]
fn almgren_chriss_kappa_is_exact_for_small_kappa_tau() {
    // With `eta = sigma = 1` and `gamma = 0`, `kappa` is `sqrt(lambda)` times
    // `1 - lambda * tau^2 / 24`, up to terms far below the tolerance.
    for (steps, lambda) in [
        (1_000_000, 1e-12),
        (1_000_000, 4e-14),
        (1_000_000, 1e-14),
        (86_400, 1e-15),
        (86_400, 1e-16),
        (1_000_000, 1e-30),
    ] {
        let schedule = compute_optimal_schedule(&AlmgrenChrissParams {
            total_shares: 1e4,
            total_horizon_secs: 86_400.0,
            steps,
            permanent_impact_gamma: 0.0,
            temporary_impact_eta: 1.0,
            half_spread_epsilon: 0.01,
            volatility_sigma: 1.0,
            risk_aversion_lambda: lambda,
        })
        .unwrap();
        let tau = 86_400.0 / steps as f64;
        let kappa = lambda.sqrt() * (1.0 - lambda * tau * tau / 24.0);
        let half_life = std::f64::consts::LN_2 / kappa;
        let got = schedule.half_life.expect("positive risk aversion");
        assert!(
            (schedule.kappa / kappa - 1.0).abs() < 1e-12,
            "{lambda}: {}",
            schedule.kappa
        );
        assert!((got / half_life - 1.0).abs() < 1e-12, "{lambda}: {got}");
        let total: f64 = schedule.slices.iter().map(|s| s.qty).sum();
        assert!((total - 1e4).abs() < 1e-6, "{lambda}: {total}");
    }
}

/// `#203`: the new formula gives the same `kappa` as `acosh` when `kappa * tau` is not small.
#[test]
fn almgren_chriss_kappa_matches_acosh_for_large_kappa_tau() {
    for lambda in [0.01, 1.0, 100.0, 1e6] {
        let schedule = compute_optimal_schedule(&AlmgrenChrissParams {
            total_shares: 1e4,
            total_horizon_secs: 10.0,
            steps: 10,
            permanent_impact_gamma: 0.0,
            temporary_impact_eta: 1.0,
            half_spread_epsilon: 0.01,
            volatility_sigma: 1.0,
            risk_aversion_lambda: lambda,
        })
        .unwrap();
        let expected = (1.0 + lambda / 2.0_f64).acosh();
        assert!((schedule.kappa / expected - 1.0).abs() < 1e-12, "{lambda}");
    }
}
