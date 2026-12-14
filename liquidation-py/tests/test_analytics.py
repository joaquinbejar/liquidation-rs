"""Tests for Almgren-Chriss, cascade simulation, GIL release, and AnalyticsError::Core."""

from concurrent.futures import ThreadPoolExecutor

import pytest

from liquidation_rs import (
    AlmgrenChrissParams,
    AnalyticsError,
    ArithmeticOverflowError,
    BookDepthModel,
    CascadeConfig,
    DivisionByZeroError,
    InvalidCascadeConfigError,
    InvalidDepthInputError,
    InvalidHorizonError,
    InvalidImpactParamsError,
    InvalidParametersError,
    LiquidityLevel,
    MarginModelError,
    NonMonotonicTimestampError,
    PlanPreconditionField,
    PlanPreconditionMismatchError,
    SimulatedAccount,
    StalePlanError,
    UnsupportedNonMonotoneError,
    calibrate_temporary_impact_eta,
    compute_optimal_schedule,
    simulate_cascade,
)
from liquidation_rs._liquidation_rs import _test_raise_analytics_core


def test_almgren_chriss_schedule_and_calibration() -> None:
    params = AlmgrenChrissParams(
        total_shares=1_000.0,
        total_horizon_secs=60.0,
        steps=10,
        permanent_impact_gamma=1e-5,
        temporary_impact_eta=1e-3,
        half_spread_epsilon=0.01,
        volatility_sigma=0.5,
        risk_aversion_lambda=1e-4,
    )
    schedule = compute_optimal_schedule(params)
    assert len(schedule.slices) == 10
    assert pytest.approx(sum(s.qty for s in schedule.slices), rel=1e-9) == 1_000.0
    assert schedule.kappa > 0.0
    assert schedule.half_life is not None

    levels = [LiquidityLevel(100, 50), LiquidityLevel(99, 50), LiquidityLevel(98, 100)]
    eta = calibrate_temporary_impact_eta(levels, reference_price=100.0, is_sell=True)
    assert eta > 0.0

    with pytest.raises(InvalidHorizonError):
        compute_optimal_schedule(
            AlmgrenChrissParams(0.0, 60.0, 10, 1e-5, 1e-3, 0.01, 0.5, 1e-4)
        )
    with pytest.raises(InvalidImpactParamsError):
        compute_optimal_schedule(
            AlmgrenChrissParams(100.0, 60.0, 10, 1.0, 1e-4, 0.01, 0.5, 1e-4)
        )
    with pytest.raises(InvalidDepthInputError):
        calibrate_temporary_impact_eta([], reference_price=100.0, is_sell=True)


def test_simulate_cascade_and_multithreaded_gil_release() -> None:
    accounts = [
        SimulatedAccount(1, 180.0, 10.0, 100.0, 0.10, 0.05),
        SimulatedAccount(2, 240.0, 10.0, 100.0, 0.10, 0.05),
    ]
    book = BookDepthModel(
        bid_levels=[LiquidityLevel(80, 5), LiquidityLevel(70, 10)],
        ask_levels=[LiquidityLevel(110, 10)],
        tick_scale=1.0,
        lot_scale=1.0,
        replenishment_rate=0.5,
    )
    cfg = CascadeConfig(
        initial_mark_price=100.0,
        initial_shock_pct=-0.16,
        permanent_impact_gamma=0.5,
        max_unfilled_slippage_pct=0.10,
        closeout_fee_rate=0.001,
        initial_insurance_fund=50.0,
        max_rounds=10,
    )
    report = simulate_cascade(accounts, book, cfg)
    assert report.accounts_liquidated >= 1
    assert report.terminal_price < 84.0
    assert report.rounds_to_converge >= 1

    with pytest.raises(InvalidCascadeConfigError):
        simulate_cascade(
            accounts,
            book,
            CascadeConfig(100.0, -1.0, 0.5, 0.10, 0.001, 50.0, 10),
        )

    # Parallel sweep across threads exercises py.detach() GIL release
    shocks = [-0.05, -0.10, -0.16, -0.25]
    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(
            pool.map(
                lambda s: simulate_cascade(
                    accounts,
                    book,
                    CascadeConfig(100.0, s, 0.5, 0.10, 0.001, 50.0, 10),
                ),
                shocks,
            )
        )
    assert [r.terminal_price for r in results] == [
        simulate_cascade(
            accounts, book, CascadeConfig(100.0, s, 0.5, 0.10, 0.001, 50.0, 10)
        ).terminal_price
        for s in shocks
    ]


def test_analytics_core_error_unwraps_exact_core_exception_subclass() -> None:
    cases = [
        ("division_by_zero", DivisionByZeroError),
        ("arithmetic_overflow", ArithmeticOverflowError),
        ("invalid_parameters", InvalidParametersError),
        ("non_monotonic_timestamp", NonMonotonicTimestampError),
        ("stale_plan", StalePlanError),
        ("precondition_mismatch", PlanPreconditionMismatchError),
        ("margin_model", MarginModelError),
        ("unsupported_non_monotone", UnsupportedNonMonotoneError),
    ]
    for kind, expected_cls in cases:
        with pytest.raises(expected_cls) as exc_info:
            _test_raise_analytics_core(kind)
        assert type(exc_info.value) is expected_cls
        assert not isinstance(exc_info.value, AnalyticsError)

    with pytest.raises(PlanPreconditionMismatchError) as prec_exc:
        _test_raise_analytics_core("precondition_mismatch")
    assert prec_exc.value.field == PlanPreconditionField.PositionDigest
    assert prec_exc.value.expected == 111
    assert prec_exc.value.actual == 222
