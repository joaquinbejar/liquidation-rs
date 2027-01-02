"""Tests for batch planning, PlanHeader validation, closeout, waterfall, ADL, and 15 intents."""

from typing import Any

import pytest

from liquidation_rs import (
    AccountHealth,
    AccountSnapshot,
    AdlInstrumentInput,
    AdlPolicy,
    ApplySocializedHaircut,
    ArithmeticOverflowError,
    AuctionCancelReason,
    BookLiquidity,
    CancelAuction,
    CancelRestingOrders,
    CcpAdlTopUp,
    CcpSocializedResidual,
    CloseoutConfig,
    CloseoutOrdering,
    CloseoutOutcome,
    CloseoutPolicy,
    CloseoutTarget,
    CloseTimeInForce,
    CollateralPriority,
    CounterpartyCandidate,
    CreditInsurance,
    DrawInsurance,
    ExecuteAdlClose,
    InsuranceInflowSource,
    IntentKind,
    InvalidParametersError,
    LeftoverQuantaPolicy,
    LinearInstrumentRates,
    LiquidationPhase,
    LiquidationScratch,
    LiquidityLevel,
    PerPositionLinearModel,
    PlanHeader,
    PlanPreconditionField,
    PlanPreconditionMismatchError,
    PositionSnapshot,
    ReferencePriceMode,
    ReleaseInsuranceEarmark,
    SetInsuranceEarmark,
    SettleAuction,
    StalePlanError,
    StartAuction,
    SubmitCloseOrder,
    SubmitSpotCollateralSale,
    TransferToBackstop,
    plan_adl,
    plan_batch,
    plan_closeout,
    plan_closeout_for_phase,
    plan_collateral_waterfall,
    position_digest,
)


def test_plan_batch_u64_max_boundary() -> None:
    u64_max = (1 << 64) - 1
    scratch = LiquidationScratch()

    due_ok, intents_ok = plan_batch([7, 7], start_intent_id=u64_max, scratch=scratch)
    assert due_ok == [7]
    assert len(intents_ok) == 1
    assert isinstance(intents_ok[0], CancelRestingOrders)
    assert intents_ok[0].intent_id == u64_max
    assert intents_ok[0].account == 7

    with pytest.raises(ArithmeticOverflowError):
        plan_batch([7, 8], start_intent_id=u64_max, scratch=scratch)
    assert scratch.due_accounts() == []
    assert scratch.intents() == []


def test_plan_header_validate_stale_vs_precondition_mismatch() -> None:
    header = PlanHeader(
        plan_id=99,
        account_id=42,
        expected_confirmed_seq=100,
        expected_open_orders=3,
        expected_position_digest=0xDEAD_BEEF_CAFE_BABE,
    )
    header.validate_confirmed_seq(100)
    header.validate(42, 100, 3, 0xDEAD_BEEF_CAFE_BABE)

    with pytest.raises(StalePlanError) as stale_exc:
        header.validate_confirmed_seq(101)
    assert stale_exc.value.expected_seq == 100
    assert stale_exc.value.actual_seq == 101

    with pytest.raises(StalePlanError) as stale_exc2:
        header.validate(42, 101, 9, 999)
    assert stale_exc2.value.expected_seq == 100
    assert stale_exc2.value.actual_seq == 101

    with pytest.raises(PlanPreconditionMismatchError) as acct_exc:
        header.validate(43, 101, 9, 999)
    assert acct_exc.value.field == PlanPreconditionField.AccountId
    assert acct_exc.value.expected == 42
    assert acct_exc.value.actual == 43

    with pytest.raises(PlanPreconditionMismatchError) as orders_exc:
        header.validate(42, 100, 5, 999)
    assert orders_exc.value.field == PlanPreconditionField.OpenOrders
    assert orders_exc.value.expected == 3
    assert orders_exc.value.actual == 5

    with pytest.raises(PlanPreconditionMismatchError) as digest_exc:
        header.validate(42, 100, 3, 0x1234)
    assert digest_exc.value.field == PlanPreconditionField.PositionDigest
    assert digest_exc.value.expected == 0xDEAD_BEEF_CAFE_BABE
    assert digest_exc.value.actual == 0x1234


def test_plan_closeout_and_phase_aware_closeout() -> None:
    model = PerPositionLinearModel(
        [], LinearInstrumentRates(im_rate_num=10, mm_rate_num=5, rate_den=100)
    )
    pos = PositionSnapshot(
        instrument_id=1,
        quantity_lots=10,
        mark_price_ticks=100,
        index_price_ticks=100,
        tick_size=1,
        contract_num=1,
        contract_den=1,
        lot_size=1,
        initial_margin=100,
        maintenance_margin=50,
    )
    book = BookLiquidity.from_sides(sell_levels={1: [LiquidityLevel(100, 10)]})
    # Account is Healthy (>= MM=50), yet still has an open position while in Active Flat closeout
    healthy_snap = AccountSnapshot(60, 60, 60, 100, 50, marks_known=True)
    cfg = CloseoutConfig(
        policy=CloseoutPolicy.stepped_book_sweep(
            CloseoutOrdering.LargestMaintenance, CloseoutTarget.Flat
        ),
        max_slippage_num=500,
        max_slippage_den=10_000,
    )
    scratch = LiquidationScratch()

    phase_free = plan_closeout(
        1, 42, 10, 0, healthy_snap, None, [pos], [], cfg, model, book, scratch=scratch
    )
    assert phase_free.outcome == CloseoutOutcome.Recovered
    assert phase_free.intents_count == 0

    active_flat = plan_closeout_for_phase(
        2,
        42,
        10,
        0,
        healthy_snap,
        AccountHealth.ReduceOnly,
        LiquidationPhase.Active,
        [pos],
        [],
        cfg,
        model,
        book,
        scratch=scratch,
    )
    assert active_flat.outcome == CloseoutOutcome.TargetMet
    assert active_flat.intents_count == 1
    assert isinstance(active_flat.intents[0], SubmitCloseOrder)
    assert active_flat.intents[0].qty_lots == 10
    assert active_flat.header.expected_position_digest == position_digest([pos])


def test_plan_collateral_waterfall() -> None:
    book = {(99, True): [LiquidityLevel(100, 20)]}
    priorities = [
        CollateralPriority(
            asset_id=99,
            available_lots=10,
            min_lot=1,
            lot_size=1,
            contract_num=1,
            contract_den=1,
            index_price_ticks=100,
            mark_price_ticks=100,
            tick_size=1,
            credited_collateral_per_lot=0,
            max_slippage_num=5,
            max_slippage_den=100,
            reference_mode=ReferencePriceMode.Index,
        )
    ]
    summary, next_id, intents = plan_collateral_waterfall(
        account_id=7,
        priorities=priorities,
        book=book,
        initial_mm_shortfall=300,
        initial_cash_shortfall=0,
        max_levels=8,
        taker_fee_num=0,
        taker_fee_den=10_000,
        next_intent_id=5,
    )
    assert summary.intents_emitted == 1
    assert summary.net_cash_proceeds == 300
    assert next_id == 6
    assert len(intents) == 1
    assert isinstance(intents[0], SubmitSpotCollateralSale)
    assert intents[0].qty_lots == 3


def test_adl_policy_parameterization_and_distinct_plans() -> None:
    with pytest.raises(InvalidParametersError):
        AdlPolicy.adr0014(1, 1)
    with pytest.raises(InvalidParametersError):
        AdlPolicy.adr0014(-1, 2)
    with pytest.raises(InvalidParametersError):
        AdlPolicy.adr0014(1, 0)
    with pytest.raises(InvalidParametersError):
        AdlPolicy.generic_pro_rata(-1, 2, LeftoverQuantaPolicy.RemainUncovered)

    # Counterparties with odd mark notional and different max_shift / leftover_policy
    c1 = CounterpartyCandidate(10, -3, 300, 200, 100, 500)
    c2 = CounterpartyCandidate(20, -7, 700, 500, 200, 500)
    instr = AdlInstrumentInput(
        instrument_id=1,
        bankrupt_qty_lots=10,
        mark_price_ticks=100,
        lot_size=1,
        contract_num=1,
        contract_den=1,
        is_option=False,
        candidates=[c1, c2],
    )
    pos = PositionSnapshot(1, 10, 100, 100, 1, 1, 1, 1)

    p_adr_half = AdlPolicy.adr0014(1, 2)
    p_adr_quarter = AdlPolicy.adr0014(1, 4)
    assert p_adr_half.is_adr0014
    assert p_adr_half.leftover_policy is None

    plan_half = plan_adl(1, 1, 10, 0, [pos], 400, [instr], p_adr_half)
    plan_quarter = plan_adl(2, 1, 10, 0, [pos], 400, [instr], p_adr_quarter)
    assert plan_half.record.y_prime == 400
    assert plan_quarter.record.y_prime == 250
    assert plan_half.record != plan_quarter.record
    assert plan_half.intents != plan_quarter.intents

    p_gen_uncovered = AdlPolicy.generic_pro_rata(1, 2, LeftoverQuantaPolicy.RemainUncovered)
    p_gen_ccp = AdlPolicy.generic_pro_rata(1, 2, LeftoverQuantaPolicy.CcpAbsorbs)
    p_gen_lr = AdlPolicy.generic_pro_rata(1, 2, LeftoverQuantaPolicy.LargestRemainderByAccountId)
    assert p_gen_ccp.is_generic_pro_rata
    assert p_gen_ccp.leftover_policy == LeftoverQuantaPolicy.CcpAbsorbs

    # y_requested = 5 across N = 1000 -> rounding leaves leftover quanta across (300, 700)
    plan_unc = plan_adl(3, 1, 10, 0, [pos], 5, [instr], p_gen_uncovered)
    plan_ccp = plan_adl(4, 1, 10, 0, [pos], 5, [instr], p_gen_ccp)
    plan_lr = plan_adl(5, 1, 10, 0, [pos], 5, [instr], p_gen_lr)

    assert plan_unc.record.remaining_uncovered > 0
    assert plan_unc.record.ccp_rounding_residual == 0
    assert plan_ccp.record.remaining_uncovered == 0
    assert plan_ccp.record.ccp_top_up == 1
    # Already includes the top-up: the flows assign 4.
    assert plan_ccp.record.actual_assigned == 5
    assert plan_ccp.record.ccp_rounding_residual == -1
    assert plan_lr.record.actual_assigned == 5
    assert plan_lr.record.remaining_uncovered == 0
    assert plan_lr.record.ccp_top_up == 0
    assert plan_unc.intents != plan_ccp.intents
    assert plan_ccp.intents != plan_lr.intents
    assert plan_unc.intents != plan_lr.intents


def test_structural_match_all_15_intent_subclasses() -> None:
    intents = [
        CancelRestingOrders(1, 10),
        SubmitSpotCollateralSale(2, 10, 100, 5, 250),
        SubmitCloseOrder(3, 10, 1, True, 4, 100, CloseTimeInForce.Ioc, True),
        StartAuction(4, 10, 55, 100, 60_000),
        SettleAuction(5, 10, 55, 20, 95),
        CancelAuction(6, 10, 55, AuctionCancelReason.Expired),
        TransferToBackstop(7, 10, 88),
        SetInsuranceEarmark(8, 10, 500),
        ReleaseInsuranceEarmark(9, 10),
        DrawInsurance(10, 10, 250),
        CreditInsurance(11, 10, 100, InsuranceInflowSource.LiquidationPenalty),
        ExecuteAdlClose(12, 10, 20, 1, 3, -290, 290, False),
        CcpAdlTopUp(13, 10, 1),
        ApplySocializedHaircut(14, 20, 50, 2),
        CcpSocializedResidual(15, 7),
    ]

    assert not hasattr(intents[-1], "account")

    matched_kinds: list[IntentKind] = []
    for intent in intents:
        match intent:
            case CancelRestingOrders(iid, acct):
                assert (iid, acct) == (1, 10)
            case SubmitSpotCollateralSale(iid, acct, asset, qty, limit):
                assert (iid, acct, asset, qty, limit) == (2, 10, 100, 5, 250)
            case SubmitCloseOrder(iid, acct, inst, is_sell, qty, limit, tif, reduce_only):
                assert (iid, acct, inst, is_sell, qty, limit, tif, reduce_only) == (
                    3,
                    10,
                    1,
                    True,
                    4,
                    100,
                    CloseTimeInForce.Ioc,
                    True,
                )
            case StartAuction(iid, acct, aid, res, dur):
                assert (iid, acct, aid, res, dur) == (4, 10, 55, 100, 60_000)
            case SettleAuction(iid, acct, aid, bidder, px):
                assert (iid, acct, aid, bidder, px) == (5, 10, 55, 20, 95)
            case CancelAuction(iid, acct, aid, reason):
                assert (iid, acct, aid, reason) == (6, 10, 55, AuctionCancelReason.Expired)
            case TransferToBackstop(iid, acct, pool):
                assert (iid, acct, pool) == (7, 10, 88)
            case SetInsuranceEarmark(iid, acct, amt):
                assert (iid, acct, amt) == (8, 10, 500)
            case ReleaseInsuranceEarmark(iid, acct):
                assert (iid, acct) == (9, 10)
            case DrawInsurance(iid, acct, amt):
                assert (iid, acct, amt) == (10, 10, 250)
            case CreditInsurance(iid, acct, amt, src):
                assert (iid, acct, amt, src) == (
                    11,
                    10,
                    100,
                    InsuranceInflowSource.LiquidationPenalty,
                )
            case ExecuteAdlClose(iid, b_acct, cp, inst, qty, b_cash, cp_cash, at_mark):
                assert (iid, b_acct, cp, inst, qty, b_cash, cp_cash, at_mark) == (
                    12,
                    10,
                    20,
                    1,
                    3,
                    -290,
                    290,
                    False,
                )
            case CcpAdlTopUp(iid, b_acct, amt):
                assert (iid, b_acct, amt) == (13, 10, 1)
            case ApplySocializedHaircut(iid, acct, amt, ccp_res):
                assert (iid, acct, amt, ccp_res) == (14, 20, 50, 2)
            case CcpSocializedResidual(iid, amt):
                assert (iid, amt) == (15, 7)
            case _:
                pytest.fail(f"Unmatched intent: {intent!r}")
        matched_kinds.append(intent.kind)

    assert len(matched_kinds) == 15
    assert len(set(matched_kinds)) == 15


def test_book_liquidity_rejects_unsorted_levels_and_duplicate_instrument_ids() -> None:
    unsorted_bids = [LiquidityLevel(90, 10), LiquidityLevel(100, 10)]
    unsorted_asks = [LiquidityLevel(110, 10), LiquidityLevel(100, 10)]
    sorted_bids = [LiquidityLevel(100, 10), LiquidityLevel(100, 5), LiquidityLevel(90, 10)]
    sorted_asks = [LiquidityLevel(100, 10), LiquidityLevel(100, 5), LiquidityLevel(110, 10)]

    # 1. BookLiquidity constructor
    with pytest.raises(InvalidParametersError):
        BookLiquidity({(1, True): unsorted_bids})
    with pytest.raises(InvalidParametersError):
        BookLiquidity({(1, False): unsorted_asks})

    # 2. BookLiquidity.from_sides
    with pytest.raises(InvalidParametersError):
        BookLiquidity.from_sides(sell_levels={1: unsorted_bids})
    with pytest.raises(InvalidParametersError):
        BookLiquidity.from_sides(buy_levels={1: unsorted_asks})

    # 3. Duplicate instrument_id / side keys via distinct __index__ objects
    class InstrumentKey:
        def __init__(self, val: int) -> None:
            self._val = val

        def __index__(self) -> int:
            return self._val

    dup_sides: dict[Any, list[LiquidityLevel]] = {
        InstrumentKey(1): [LiquidityLevel(100, 10)],
        InstrumentKey(1): [LiquidityLevel(90, 10)],
    }
    with pytest.raises(InvalidParametersError):
        BookLiquidity.from_sides(sell_levels=dup_sides)
    with pytest.raises(InvalidParametersError):
        BookLiquidity.from_sides(buy_levels=dup_sides)

    dup_pairs: dict[Any, list[LiquidityLevel]] = {
        (InstrumentKey(1), True): [LiquidityLevel(100, 10)],
        (InstrumentKey(1), True): [LiquidityLevel(90, 10)],
    }
    with pytest.raises(InvalidParametersError):
        BookLiquidity(dup_pairs)

    # 4. Properly ordered levels (including equal prices) succeed across both sides
    valid_book = BookLiquidity.from_sides(sell_levels={1: sorted_bids}, buy_levels={1: sorted_asks})
    assert valid_book.levels(1, True) == sorted_bids
    assert valid_book.levels(1, False) == sorted_asks

    # 5. Dict input to plan_closeout, plan_closeout_for_phase, and plan_collateral_waterfall
    model = PerPositionLinearModel(
        [], LinearInstrumentRates(im_rate_num=10, mm_rate_num=5, rate_den=100)
    )
    long_pos = PositionSnapshot(
        instrument_id=1,
        quantity_lots=10,
        mark_price_ticks=100,
        index_price_ticks=100,
        tick_size=1,
        contract_num=1,
        contract_den=1,
        lot_size=1,
        initial_margin=100,
        maintenance_margin=50,
    )
    short_pos = PositionSnapshot(
        instrument_id=1,
        quantity_lots=-10,
        mark_price_ticks=100,
        index_price_ticks=100,
        tick_size=1,
        contract_num=1,
        contract_den=1,
        lot_size=1,
        initial_margin=100,
        maintenance_margin=50,
    )
    snap = AccountSnapshot(60, 60, 60, 100, 50, marks_known=True)
    cfg = CloseoutConfig(
        policy=CloseoutPolicy.stepped_book_sweep(
            CloseoutOrdering.LargestMaintenance, CloseoutTarget.Flat
        ),
        max_slippage_num=500,
        max_slippage_den=10_000,
    )

    with pytest.raises(InvalidParametersError):
        plan_closeout_for_phase(
            2,
            42,
            10,
            0,
            snap,
            AccountHealth.ReduceOnly,
            LiquidationPhase.Active,
            [long_pos],
            [],
            cfg,
            model,
            {(1, True): unsorted_bids},
        )
    with pytest.raises(InvalidParametersError):
        plan_closeout(
            2,
            42,
            10,
            0,
            snap,
            None,
            [short_pos],
            [],
            cfg,
            model,
            {(1, False): unsorted_asks},
        )

    plan_long = plan_closeout_for_phase(
        2,
        42,
        10,
        0,
        snap,
        AccountHealth.ReduceOnly,
        LiquidationPhase.Active,
        [long_pos],
        [],
        cfg,
        model,
        BookLiquidity.from_sides(sell_levels={1: [LiquidityLevel(100, 10), LiquidityLevel(90, 10)]}),
    )
    assert plan_long.outcome == CloseoutOutcome.TargetMet
    assert plan_long.intents_count == 1

    plan_short = plan_closeout_for_phase(
        3,
        42,
        10,
        0,
        snap,
        AccountHealth.ReduceOnly,
        LiquidationPhase.Active,
        [short_pos],
        [],
        cfg,
        model,
        BookLiquidity.from_sides(buy_levels={1: [LiquidityLevel(100, 10), LiquidityLevel(110, 10)]}),
    )
    assert plan_short.outcome == CloseoutOutcome.TargetMet
    assert plan_short.intents_count == 1

    priorities = [
        CollateralPriority(
            asset_id=99,
            available_lots=10,
            min_lot=1,
            lot_size=1,
            contract_num=1,
            contract_den=1,
            index_price_ticks=100,
            mark_price_ticks=100,
            tick_size=1,
            credited_collateral_per_lot=0,
            max_slippage_num=5,
            max_slippage_den=100,
            reference_mode=ReferencePriceMode.Index,
        )
    ]
    with pytest.raises(InvalidParametersError):
        plan_collateral_waterfall(
            account_id=7,
            priorities=priorities,
            book={(99, True): unsorted_bids},
            initial_mm_shortfall=300,
            initial_cash_shortfall=0,
            max_levels=8,
            taker_fee_num=0,
            taker_fee_den=10_000,
        )


def test_liquidation_scratch_with_capacity_rejects_extreme_bounds() -> None:
    s = LiquidationScratch.with_capacity(4, 16, 4)
    assert s.intents_count == 0
    assert s.pro_rata_levels_capacity() >= 16

    extreme_values = [1 << 23, 1 << 30, (1 << 63) - 1, (1 << 64) - 1]
    for cap in extreme_values:
        for args in [(cap, 1, 1), (1, cap, 1), (1, 1, cap)]:
            with pytest.raises(InvalidParametersError) as exc_info:
                LiquidationScratch.with_capacity(*args)
            assert isinstance(exc_info.value, Exception)

    # Combined capacities exceeding total byte budget
    with pytest.raises(InvalidParametersError):
        LiquidationScratch.with_capacity(1 << 21, 1 << 21, 1 << 21)

    # Out-of-range for usize raises OverflowError (an Exception, not PanicException)
    for bad in [-1, 1 << 64]:
        with pytest.raises(OverflowError):
            LiquidationScratch.with_capacity(bad, 1, 1)
