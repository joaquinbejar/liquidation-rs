//! Regression tests for `#185` and `#199`: a planner that fails leaves no partial intents and no advanced
//! intent identifier, and `u64::MAX` is a usable intent identifier.

use liquidation_rs::{
    AccountHealth, AccountSnapshot, AdlInstrumentInput, AdlPlan, AdlPolicy, Adr0014Ranking,
    BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOutcome, CloseoutPolicy,
    CollateralPriority, CounterpartyCandidate, LeftoverQuantaPolicy, LinearInstrumentRates,
    LiquidationError, LiquidationIntent, LiquidationPhase, LiquidationScratch, LiquidityLevel,
    PerPositionLinearModel, PositionSnapshot, ProfitableAccount, ReferencePriceMode,
    SocializedLossSummary, SocializedResidualPolicy, WaterfallSummary, plan_adl_with_scratch,
    plan_closeout_for_phase_with_scratch, plan_closeout_with_scratch, plan_collateral_waterfall,
    plan_socialized_loss,
};

/// Bids of 10 lots at 100 for every instrument, except `OVERFLOW_ASSET`, whose bid price does not
/// fit `i128` and makes the planner fail only once it reaches that level.
struct Bids;

const OVERFLOW_ASSET: u64 = 99;

impl BookLiquidityView for Bids {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        match (is_sell_close, instrument_id) {
            (false, _) => &[],
            (true, OVERFLOW_ASSET) => &[LiquidityLevel {
                price_ticks: u128::MAX,
                qty_lots: 10,
            }],
            (true, _) => &[LiquidityLevel {
                price_ticks: 100,
                qty_lots: 10,
            }],
        }
    }
}

fn asset(asset_id: u64) -> CollateralPriority {
    CollateralPriority {
        asset_id,
        available_lots: 10,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 100,
        mark_price_ticks: 100,
        tick_size: 1,
        credited_collateral_per_lot: 0,
        max_slippage_num: 5,
        max_slippage_den: 100,
        reference_mode: ReferencePriceMode::Index,
    }
}

fn invalid_asset(asset_id: u64) -> CollateralPriority {
    CollateralPriority {
        tick_size: 0,
        ..asset(asset_id)
    }
}

/// Intent already in the caller buffer before the call under test.
const EARLIER: LiquidationIntent = LiquidationIntent::CancelRestingOrders {
    intent_id: 7,
    account: 7,
};

fn waterfall(
    priorities: &[CollateralPriority],
    cash_shortfall: i128,
    next_id: &mut u64,
    intents: &mut Vec<LiquidationIntent>,
) -> Result<WaterfallSummary, LiquidationError> {
    plan_collateral_waterfall(
        42,
        priorities,
        &Bids,
        0,
        cash_shortfall,
        4,
        0,
        1,
        next_id,
        intents,
    )
}

fn sale_ids(intents: &[LiquidationIntent]) -> Vec<u64> {
    intents
        .iter()
        .filter_map(|intent| match *intent {
            LiquidationIntent::SubmitSpotCollateralSale { intent_id, .. } => Some(intent_id),
            _ => None,
        })
        .collect()
}

#[test]
fn waterfall_invalid_second_entry_leaves_buffer_and_id_unchanged() {
    let mut next_id = 1;
    let mut intents = vec![EARLIER];
    let res = waterfall(
        &[asset(1), invalid_asset(2)],
        2_000,
        &mut next_id,
        &mut intents,
    );
    assert!(matches!(res, Err(LiquidationError::InvalidParameters(_))));
    assert_eq!(intents, [EARLIER]);
    assert_eq!(next_id, 1);
}

#[test]
fn waterfall_error_after_first_sale_leaves_buffer_and_id_unchanged() {
    let mut next_id = 1;
    let mut intents = vec![EARLIER];
    let res = waterfall(
        &[asset(1), asset(OVERFLOW_ASSET)],
        2_000,
        &mut next_id,
        &mut intents,
    );
    assert_eq!(res, Err(LiquidationError::ArithmeticOverflow));
    assert_eq!(intents, [EARLIER]);
    assert_eq!(next_id, 1);
}

#[test]
fn waterfall_validates_entries_the_sweep_would_not_reach() {
    let priorities = [asset(1), invalid_asset(2)];
    let mut next_id = 1;
    let mut intents = Vec::new();

    // The first entry alone covers the shortfall.
    let res = waterfall(&priorities, 1_000, &mut next_id, &mut intents);
    assert!(matches!(res, Err(LiquidationError::InvalidParameters(_))));
    assert!(intents.is_empty());
    assert_eq!(next_id, 1);

    // Without a shortfall there is nothing to plan, and entries are not inspected.
    let res = waterfall(&priorities, 0, &mut next_id, &mut intents);
    assert_eq!(res, Ok(WaterfallSummary::default()));
}

#[test]
fn waterfall_can_use_the_last_intent_id() {
    let priorities = [asset(1), asset(2)];

    let mut next_id = u64::MAX - 1;
    let mut intents = Vec::new();
    let summary = waterfall(&priorities, 2_000, &mut next_id, &mut intents).unwrap();
    assert_eq!(summary.intents_emitted, 2);
    assert_eq!(sale_ids(&intents), [u64::MAX - 1, u64::MAX]);
    assert_eq!(next_id, 0);

    // A plan that needs one more identifier fails as a whole.
    let mut next_id = u64::MAX;
    let mut intents = vec![EARLIER];
    let res = waterfall(&priorities, 2_000, &mut next_id, &mut intents);
    assert_eq!(res, Err(LiquidationError::ArithmeticOverflow));
    assert_eq!(intents, [EARLIER]);
    assert_eq!(next_id, u64::MAX);
}

/// Spreads `deficit` over accounts `1..=winner_count`, each with a profit of 50.
fn socialized(
    winner_count: u64,
    deficit: i128,
    policy: SocializedResidualPolicy,
    next_id: &mut u64,
    intents: &mut Vec<LiquidationIntent>,
) -> Result<SocializedLossSummary, LiquidationError> {
    let winners: Vec<_> = (1..=winner_count)
        .map(|account_id| ProfitableAccount {
            account_id,
            profit_quanta: 50,
        })
        .collect();
    plan_socialized_loss(deficit, &winners, policy, next_id, &mut Vec::new(), intents)
}

#[test]
fn socialized_loss_can_use_the_last_intent_id() {
    let mut next_id = u64::MAX - 1;
    let mut intents = Vec::new();
    let summary = socialized(
        2,
        100,
        SocializedResidualPolicy::RemainUncovered,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(summary.intents_emitted, 2);
    assert_eq!(
        intents,
        [(u64::MAX - 1, 1), (u64::MAX, 2)].map(|(intent_id, account)| {
            LiquidationIntent::ApplySocializedHaircut {
                intent_id,
                account,
                amount: 50,
                ccp_residual: 0,
            }
        })
    );
    assert_eq!(next_id, 0);

    // Both haircuts floor to zero, so the CCP residual is the only intent.
    let mut next_id = u64::MAX;
    let mut intents = Vec::new();
    socialized(
        2,
        1,
        SocializedResidualPolicy::CcpAbsorbs,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(
        intents,
        [LiquidationIntent::CcpSocializedResidual {
            intent_id: u64::MAX,
            amount: 1,
        }]
    );
    assert_eq!(next_id, 0);
}

#[test]
fn socialized_loss_id_overflow_leaves_buffer_and_id_unchanged() {
    // Two identifiers are left for three haircuts.
    let mut next_id = u64::MAX - 1;
    let mut intents = vec![EARLIER];
    let res = socialized(
        3,
        150,
        SocializedResidualPolicy::RemainUncovered,
        &mut next_id,
        &mut intents,
    );
    assert_eq!(res, Err(LiquidationError::ArithmeticOverflow));
    assert_eq!(intents, [EARLIER]);
    assert_eq!(next_id, u64::MAX - 1);
}

const FLATTEN: CloseoutConfig = CloseoutConfig {
    policy: CloseoutPolicy::FullFlatten,
    reference_mode: ReferencePriceMode::Index,
    max_slippage_num: 5,
    max_slippage_den: 100,
    max_levels: 4,
    taker_fee_num: 0,
    taker_fee_den: 1,
    max_search_evals: 64,
    allow_non_monotone_fallback: true,
    tif: CloseTimeInForce::Ioc,
};

fn long_position(index_price_ticks: u128) -> PositionSnapshot {
    PositionSnapshot {
        instrument_id: 5,
        quantity_lots: 5,
        mark_price_ticks: 100,
        index_price_ticks,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: 50,
        maintenance_margin: 25,
        estimated_cash_release_per_lot: 0,
        delta_notional: 500,
        estimated_slippage_bps: 0,
    }
}

/// Runs one closeout with `cash = -2000` through the phase-free or the phase-aware entry point.
fn closeout(
    with_phase: bool,
    config: &CloseoutConfig,
    positions: &[PositionSnapshot],
    priorities: &[CollateralPriority],
    scratch: &mut LiquidationScratch,
) -> Result<CloseoutOutcome, LiquidationError> {
    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
    .unwrap();
    let snapshot = AccountSnapshot::new(-2_000, -2_000, -2_000, 50, 25);
    let previous = Some(AccountHealth::Healthy);
    if with_phase {
        plan_closeout_for_phase_with_scratch(
            1,
            42,
            1,
            0,
            &snapshot,
            previous,
            LiquidationPhase::Inactive,
            positions,
            priorities,
            config,
            &model,
            &Bids,
            scratch,
        )
    } else {
        plan_closeout_with_scratch(
            1, 42, 1, 0, &snapshot, previous, positions, priorities, config, &model, &Bids, scratch,
        )
    }
    .map(|plan| plan.outcome)
}

#[test]
fn closeout_errors_leave_no_intents_in_scratch() {
    let invalid_config = CloseoutConfig {
        max_slippage_den: 0,
        ..FLATTEN
    };
    let good = [asset(1)];
    let second_invalid = [asset(1), invalid_asset(2)];
    let second_overflows = [asset(1), asset(OVERFLOW_ASSET)];
    let position = long_position(100);
    // Stage 3 rejects a zero reference price after Stage 2 has already planned its sale.
    let bad_position = long_position(0);

    for with_phase in [false, true] {
        for (name, config, position, priorities) in [
            ("config", &invalid_config, position, &good[..]),
            ("stage 2 entry", &FLATTEN, position, &second_invalid[..]),
            ("stage 2 level", &FLATTEN, position, &second_overflows[..]),
            ("stage 3", &FLATTEN, bad_position, &good[..]),
        ] {
            let mut scratch = LiquidationScratch::default();
            // A successful plan first: its intents must not survive the failed one either.
            closeout(
                with_phase,
                &FLATTEN,
                &[long_position(100)],
                &good,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(scratch.intents_buf.len(), 2, "{name}");

            let res = closeout(with_phase, config, &[position], priorities, &mut scratch);
            assert!(res.is_err(), "{name}: {res:?}");
            assert!(scratch.intents_buf.is_empty(), "{name}");
        }
    }
}

/// Closes a long of 10 lots against one counterparty.
fn adl(
    policy: AdlPolicy,
    contract_num: i128,
    scratch: &mut LiquidationScratch,
) -> Result<AdlPlan, LiquidationError> {
    let candidates = [CounterpartyCandidate {
        account_id: 2,
        position_lots: -10,
        mark_value_quanta: 1_000,
        basis_quanta: 1_000,
        upnl_quanta: 1,
        collateral_quanta: 1_000,
        equity_quanta: 1_000,
        margin_quanta: 10,
        in_liquidation: false,
        shortfall_x_quanta: 0,
    }];
    let instruments = [AdlInstrumentInput {
        instrument_id: 5,
        bankrupt_qty_lots: 10,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num,
        contract_den: 1,
        is_option: false,
        candidates: &candidates,
    }];
    plan_adl_with_scratch(
        1,
        42,
        1,
        0,
        &[],
        100,
        &instruments,
        policy,
        &Adr0014Ranking,
        scratch,
    )
}

#[test]
fn adl_errors_leave_no_intents_in_scratch() {
    let adr = |max_shift_num, max_shift_den| AdlPolicy::Adr0014 {
        max_shift_num,
        max_shift_den,
    };
    let generic = |max_shift_num, max_shift_den| AdlPolicy::GenericProRata {
        max_shift_num,
        max_shift_den,
        leftover_policy: LeftoverQuantaPolicy::RemainUncovered,
    };
    for (valid, invalid) in [(adr(1, 2), adr(1, 1)), (generic(1, 2), generic(1, 0))] {
        for (name, policy, contract_num) in [("policy", invalid, 1), ("instrument", valid, 0)] {
            let mut scratch = LiquidationScratch::default();
            adl(valid, 1, &mut scratch).unwrap();
            assert!(!scratch.intents_buf.is_empty(), "{name}: {policy:?}");

            let res = adl(policy, contract_num, &mut scratch);
            assert!(
                matches!(res, Err(LiquidationError::InvalidParameters(_))),
                "{name}: {res:?}"
            );
            assert!(scratch.intents_buf.is_empty(), "{name}: {policy:?}");
        }
    }
}
