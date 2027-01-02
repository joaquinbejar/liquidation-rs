"""Tests for health assessment, state tracker, exact linear model, and prices."""

import pytest

from liquidation_rs import (
    AccountHealth,
    AccountSnapshot,
    ArithmeticOverflowError,
    CloseOutcome,
    CloseoutOutcome,
    CloseoutTarget,
    DivisionByZeroError,
    InvalidParametersError,
    InversePositionParams,
    LinearInstrumentRates,
    LinearPositionParams,
    LiquidationPhase,
    LiquidationPriceStatus,
    LiquidationStateTracker,
    MarginCallConfig,
    NonMonotonicTimestampError,
    OptionLiqParams,
    PerPositionLinearModel,
    PositionSnapshot,
    RoundingMode,
    XynthexOutcome,
    assess_health,
    compute_insurance_draw,
    inverse_bankruptcy_price,
    inverse_liquidation_price,
    linear_bankruptcy_price,
    linear_liquidation_price,
    linear_liquidation_price_cross,
    linear_liquidation_price_cross_ceteris_paribus,
    mul_div_i128,
    option_liquidation_price,
    position_digest,
)


def test_assess_health_and_hysteresis() -> None:
    healthy = AccountSnapshot(1_000, 1_000, 1_000, 200, 100, marks_known=True)
    assert assess_health(healthy) == AccountHealth.Healthy

    stale = AccountSnapshot(1_000, 1_000, 1_000, 200, 100, marks_known=False)
    assert assess_health(stale) == AccountHealth.ReduceOnly

    reduce_only = AccountSnapshot(100, 80, 80, 200, 100, marks_known=True)
    assert assess_health(reduce_only) == AccountHealth.ReduceOnly

    bankrupt = AccountSnapshot(-1, 50, 50, 200, 100, marks_known=True)
    assert assess_health(bankrupt) == AccountHealth.Bankrupt

    # Hysteresis: previously bankrupt with positive cash/equity but below MM stays Bankrupt
    still_bankrupt = assess_health(reduce_only, previous=AccountHealth.Bankrupt)
    assert still_bankrupt == AccountHealth.Bankrupt

    recovered = assess_health(healthy, previous=AccountHealth.Bankrupt)
    assert recovered == AccountHealth.Healthy


def test_state_tracker_and_non_monotonic_timestamp() -> None:
    cfg = MarginCallConfig(
        grace_duration_ns=1_000_000_000,
        cure_target=CloseoutTarget.Maintenance,
        hard_mm_bps=5_000,
    )
    tracker = LiquidationStateTracker(cfg)
    assert tracker.phase == LiquidationPhase.Inactive
    assert tracker.cure_target == CloseoutTarget.Maintenance

    # Soft breach enters MarginCall
    soft_breach = AccountSnapshot(100, 90, 90, 200, 100, marks_known=True)
    phase1 = tracker.on_snapshot(soft_breach, now_ns=10_000)
    assert phase1 == LiquidationPhase.MarginCall(10_000, 1_000_010_000)
    assert phase1.since == 10_000
    assert phase1.deadline == 1_000_010_000
    assert tracker.last_health == AccountHealth.ReduceOnly

    # Non-monotonic timestamp raises typed exception with attributes
    with pytest.raises(NonMonotonicTimestampError) as exc_info:
        tracker.on_snapshot(soft_breach, now_ns=9_999)
    assert exc_info.value.previous_ns == 10_000
    assert exc_info.value.now_ns == 9_999

    # Hard breach (< 50% of MM = 50) escalates immediately to Active
    hard_breach = AccountSnapshot(40, 40, 40, 200, 100, marks_known=True)
    phase2 = tracker.on_snapshot(hard_breach, now_ns=20_000)
    assert phase2 == LiquidationPhase.Active

    assert (
        tracker.on_closeout_result(CloseoutOutcome.TargetMet, False, True)
        == XynthexOutcome.Uncovered
    )
    assert tracker.phase == LiquidationPhase.DeficitResolution
    assert tracker.on_deficit_resolved(CloseOutcome.FlatByAdl) == XynthexOutcome.ClosedByAdl
    assert tracker.phase == LiquidationPhase.Closed(CloseOutcome.FlatByAdl)


def test_compute_insurance_draw_and_wide_int_mul_div() -> None:
    draw = compute_insurance_draw(1_500, 1_000)
    assert draw.drawn == 1_000
    assert draw.remaining_shortfall == 500

    # Exact 128-bit arithmetic beyond 64-bit bounds
    big = 1 << 90
    assert mul_div_i128(big, 3, 2, RoundingMode.Floor) == (big * 3) // 2

    with pytest.raises(DivisionByZeroError):
        mul_div_i128(10, 2, 0, RoundingMode.Floor)

    with pytest.raises(ArithmeticOverflowError):
        mul_div_i128(1 << 120, 1 << 20, 1, RoundingMode.Floor)


def test_per_position_linear_model_exact_rational_and_fallback() -> None:
    one_third = LinearInstrumentRates(im_rate_num=2, mm_rate_num=1, rate_den=3)
    default_rates = LinearInstrumentRates(im_rate_num=1, mm_rate_num=1, rate_den=10)
    model = PerPositionLinearModel([(101, one_third)], default_rates)

    assert model.rates_for(101) == one_third
    assert model.rates_for(999) == default_rates

    # Notional = 10 * 1 * 100 * 1 / 1 = 1000
    pos_known = PositionSnapshot(
        instrument_id=101,
        quantity_lots=10,
        mark_price_ticks=100,
        index_price_ticks=100,
        tick_size=1,
        contract_num=1,
        contract_den=1,
        lot_size=1,
    )
    im_k, mm_k = model.position_margin(pos_known)
    # ceil(1000 * 2 / 3) = 667, ceil(1000 * 1 / 3) = 334
    assert im_k == 667
    assert mm_k == 334
    assert model.position_maintenance_margin(pos_known) == 334

    # Unknown instrument falls back to default_rates (1/10 => 100)
    pos_unknown = PositionSnapshot(
        instrument_id=404,
        quantity_lots=10,
        mark_price_ticks=100,
        index_price_ticks=100,
        tick_size=1,
        contract_num=1,
        contract_den=1,
        lot_size=1,
    )
    im_u, mm_u = model.position_margin(pos_unknown)
    assert im_u == 100
    assert mm_u == 100
    assert model.margin_for([pos_known, pos_unknown]) == (767, 434)

    with pytest.raises(InvalidParametersError):
        PerPositionLinearModel([], LinearInstrumentRates(1, 2, 10))


def test_linear_inverse_cross_and_option_prices() -> None:
    lin = LinearPositionParams(
        quantity_lots=10,
        lot_size=1,
        contract_num=1,
        contract_den=1,
        entry_price_ticks=1_000,
        allocated_collateral=2_000,
        maintenance_rate_num=5,
        fee_rate_num=1,
        rate_den=100,
        tick_size=1,
    )
    liq = linear_liquidation_price(lin)
    bkp = linear_bankruptcy_price(lin)
    assert liq.is_found and bkp.is_found
    assert liq.unwrap() > bkp.unwrap()

    cross = linear_liquidation_price_cross(lin, 15_000)
    assert cross.status == LiquidationPriceStatus.Unliquidatable
    assert cross.is_unliquidatable

    ceteris = linear_liquidation_price_cross_ceteris_paribus(lin, 5_000, 3_000)
    assert ceteris == liq

    inv = InversePositionParams(
        notional_units=10_000,
        entry_price_ticks=50_000,
        is_long=True,
        coin_collateral_num=1,
        coin_collateral_den=10,
        maintenance_rate_num=5,
        fee_rate_num=1,
        rate_den=100,
        tick_size=1,
    )
    inv_liq = inverse_liquidation_price(inv)
    inv_bkp = inverse_bankruptcy_price(inv)
    assert inv_liq.is_found and inv_bkp.is_found
    assert inv_liq.unwrap() > inv_bkp.unwrap()

    # PerPositionLinearModel does not certify non-linear option shocks -> UnsupportedNonMonotone
    model = PerPositionLinearModel([], LinearInstrumentRates(1, 1, 10))
    snap = AccountSnapshot(500, 500, 500, 100, 50)
    opt_pos = PositionSnapshot(77, -1, 100, 100, 1, 1, 1, 1)
    opt_params = OptionLiqParams(77, True, 50, 200, 1, 1, 1_000, 16)
    opt_res = option_liquidation_price(model, snap, [opt_pos], opt_params, lambda px: px >= 120)
    assert opt_res.is_unsupported_non_monotone
    assert position_digest([opt_pos]) != 0


def test_margin_call_config_rejects_invalid_hard_mm_bps():
    assert MarginCallConfig(hard_mm_bps=10_000).hard_mm_bps == 10_000
    with pytest.raises(InvalidParametersError):
        MarginCallConfig(hard_mm_bps=10_001)
