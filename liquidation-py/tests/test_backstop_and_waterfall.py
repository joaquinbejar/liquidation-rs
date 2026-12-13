"""Tests for InsuranceFund, residual decisions, Dutch auctions, socialized loss, and CCP waterfall."""

import pytest

from liquidation_rs import (
    AccountHealth,
    AuctionCancelReason,
    CancelAuction,
    CcpSocializedResidual,
    DefaultWaterfallPolicy,
    DrawInsurance,
    DutchAuctionConfig,
    InsuranceFund,
    InsuranceFundConfig,
    InsuranceInflowSource,
    InvalidParametersError,
    PenaltySplitConfig,
    ProfitableAccount,
    ReleaseInsuranceEarmark,
    ResidualDecision,
    SetInsuranceEarmark,
    SettleAuction,
    SocializedResidualPolicy,
    SurvivorDfMember,
    cancel_auction_intent,
    decide_residual,
    dutch_auction_clearing_price,
    dutch_auction_discount_bps,
    evaluate_ccp_waterfall,
    plan_socialized_loss,
    settle_auction_bid,
    split_liquidation_penalty,
)


def test_insurance_fund_earmarks_draws_and_inflows() -> None:
    fund = InsuranceFund(1_000, capacity=8, hash_seed=42)
    assert fund.balance == 1_000
    assert fund.hash_seed == 42

    earmark_intent = fund.set_earmark(account=1, amount=600, intent_id=1)
    assert isinstance(earmark_intent, SetInsuranceEarmark)
    assert earmark_intent.amount == 600
    assert fund.earmark_of(1) == 600
    assert fund.free_balance_for(2) == 400

    draw, draw_intent = fund.apply_draw(account=1, shortfall=700, intent_id=2)
    assert draw.drawn == 700
    assert draw.remaining_shortfall == 0
    assert isinstance(draw_intent, DrawInsurance)
    assert fund.balance == 300
    assert fund.earmark_of(1) == 0

    # Release on empty returns None
    assert fund.release_earmark(1, 3) is None

    # Default config disables inflows
    assert (
        fund.credit_inflow(9, 100, InsuranceInflowSource.LiquidationPenalty, 4)
        is None
    )

    fund_inflow = InsuranceFund(500, InsuranceFundConfig(allow_penalty_inflows=True))
    inflow = fund_inflow.credit_inflow(9, 100, InsuranceInflowSource.PositiveResidual, 5)
    assert inflow is not None
    assert fund_inflow.balance == 600

    # Releasing an active earmark emits ReleaseInsuranceEarmark
    fund_inflow.set_earmark(11, 100, 6)
    rel = fund_inflow.release_earmark(11, 7)
    assert isinstance(rel, ReleaseInsuranceEarmark)


def test_decide_residual_policies() -> None:
    assert (
        decide_residual(AccountHealth.Healthy, 500, 1_000, True, False)
        == ResidualDecision.Recovered
    )
    assert (
        decide_residual(
            AccountHealth.Bankrupt,
            500,
            1_000,
            True,
            False,
            DefaultWaterfallPolicy.XynthexAdr0014,
        )
        == ResidualDecision.OpenNoDraw
    )
    adl_dec = decide_residual(
        AccountHealth.Bankrupt,
        1_500,
        1_000,
        True,
        True,
        DefaultWaterfallPolicy.XynthexAdr0014,
    )
    assert adl_dec == ResidualDecision.RunAdl(500, True, 1_000)
    assert adl_dec.y == 500
    assert adl_dec.postpone_draw_if_sellable is True
    assert adl_dec.insurance_draw_after_adl == 1_000

    draw_first = decide_residual(
        AccountHealth.Bankrupt,
        500,
        1_000,
        True,
        False,
        DefaultWaterfallPolicy.DrawFirst,
    )
    assert draw_first == ResidualDecision.Draw(500)
    assert draw_first.amount == 500


def test_dutch_auction_and_penalty_split() -> None:
    cfg = DutchAuctionConfig(
        auction_id=7,
        account=42,
        start_ts_ns=1_000,
        duration_ns=10_000,
        start_discount_bps=100,
        max_discount_bps=1_100,
        tick_size=1,
        is_sell=True,
    )
    cfg.validate()
    assert dutch_auction_discount_bps(cfg, 6_000) == 600
    assert dutch_auction_clearing_price(cfg, 10_000, 6_000) == 9_400

    settle = settle_auction_bid(cfg, 1, 99, 10_000, 6_000)
    assert isinstance(settle, SettleAuction)
    assert settle.clearing_price_ticks == 9_400

    cancel = cancel_auction_intent(cfg, 2, AuctionCancelReason.Expired)
    assert isinstance(cancel, CancelAuction)
    assert cancel.reason == AuctionCancelReason.Expired

    split_cfg = PenaltySplitConfig(5_000, 3_000, 2_000, True)
    split = split_liquidation_penalty(1_001, split_cfg)
    assert split.liquidator_quanta + split.insurance_quanta + split.venue_quanta == 1_001

    with pytest.raises(InvalidParametersError):
        PenaltySplitConfig(5_000, 3_000, 1_000, True).validate()


def test_socialized_loss_and_ccp_waterfall() -> None:
    winners = [ProfitableAccount(2, 100), ProfitableAccount(1, 100)]
    # Deficit = 1 across 2 equal winners -> floor(1 * 100 / 200) = 0 -> emits CcpSocializedResidual
    summary, next_id, intents = plan_socialized_loss(
        y_deficit=1,
        winners=winners,
        residual_policy=SocializedResidualPolicy.CcpAbsorbs,
        next_intent_id=10,
    )
    assert summary.actual_collected == 0
    assert summary.ccp_absorbed == 1
    assert next_id == 11
    assert len(intents) == 1
    assert isinstance(intents[0], CcpSocializedResidual)
    assert not hasattr(intents[0], "account")
    assert intents[0].amount == 1

    ccp_res, debits = evaluate_ccp_waterfall(
        deficit=1_000,
        defaulter_im=200,
        defaulter_df=100,
        ccp_sitg=200,
        survivors=[SurvivorDfMember(30, 300), SurvivorDfMember(10, 700)],
    )
    assert ccp_res.defaulter_im_drawn == 200
    assert ccp_res.defaulter_df_drawn == 100
    assert ccp_res.ccp_sitg_drawn == 200
    assert ccp_res.survivors_df_drawn == 500
    assert ccp_res.remaining_uncovered == 0
    assert debits == [(10, 350), (30, 150)]


def test_insurance_fund_capacity_rejects_extreme_bounds() -> None:
    cfg = InsuranceFundConfig(allow_penalty_inflows=True)
    for cap in [1 << 23, 1 << 30, (1 << 63) - 1, (1 << 64) - 1]:
        with pytest.raises(InvalidParametersError):
            InsuranceFund(100, capacity=cap)
        with pytest.raises(InvalidParametersError):
            InsuranceFund.with_capacity(100, cap)
        with pytest.raises(InvalidParametersError):
            InsuranceFund.with_config_and_capacity(100, cfg, cap)
        with pytest.raises(InvalidParametersError):
            InsuranceFund.with_hash_seed(100, cap, 42)
        with pytest.raises(InvalidParametersError):
            InsuranceFund.with_config_capacity_and_seed(100, cfg, cap, 42)
