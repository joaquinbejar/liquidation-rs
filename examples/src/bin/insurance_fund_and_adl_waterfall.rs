//! End-to-end demonstration of insurance fund earmarking/draws, ADR 0014 residual
//! decisions, ADL planning, socialized loss haircuts, and 4-stage CCP default waterfall.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use liquidation_rs::prelude::*;

fn main() -> Result<(), LiquidationError> {
    let mut fund = InsuranceFund::with_capacity(500, 16)?;
    let mut tracker = LiquidationStateTracker::new(MarginCallConfig::default());

    // 1. Confirmed shortfall X = 800 exceeds free insurance (500) -> ADL for Y = 300.
    let decision = decide_residual(
        AccountHealth::Bankrupt,
        800,
        fund.free_balance_for(99),
        true,
        false,
        DefaultWaterfallPolicy::XynthexAdr0014,
    );
    assert_eq!(
        decision,
        ResidualDecision::RunAdl {
            y: 300,
            postpone_draw_if_sellable: false,
            insurance_draw_after_adl: 500,
        }
    );

    // 2. ADR 0014 ADL across profitable counterparties.
    let candidates = [CounterpartyCandidate {
        account_id: 7,
        position_lots: -10,
        mark_value_quanta: 1_000,
        basis_quanta: 500,
        upnl_quanta: 500,
        collateral_quanta: 500,
        equity_quanta: 1_000,
        margin_quanta: 100,
        in_liquidation: false,
        shortfall_x_quanta: 0,
    }];
    let inst = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: 10,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &candidates,
    }];
    let bankrupt_positions = [liquidation_examples::sample_position(1, 10, 100)];
    let mut scratch = LiquidationScratch::with_capacity(4, 8, 4);
    let adl_plan = plan_adl_with_scratch(
        2,
        99,
        8,
        0,
        &bankrupt_positions,
        300,
        &inst,
        AdlPolicy::Adr0014 {
            max_shift_num: 1,
            max_shift_den: 2,
        },
        &Adr0014Ranking,
        &mut scratch,
    )?;
    assert_eq!(
        adl_plan.header.expected_position_digest,
        position_digest(&bankrupt_positions)
    );
    assert_eq!(adl_plan.record.y_prime, 300);
    assert_eq!(adl_plan.record.actual_assigned, 300);

    // 3. Host confirms ADL settlement on the ledger before drawing insurance.
    let mut confirmed_equity: i128 = -800;
    let mut confirmed_position_lots: i64 = bankrupt_positions[0].quantity_lots;
    for intent in &scratch.intents_buf[..adl_plan.intents_count] {
        match *intent {
            LiquidationIntent::ExecuteAdlClose {
                qty_lots,
                bankrupt_cash_quanta,
                ..
            } => {
                // Closing `qty_lots` of the bankrupt long position replaces its mark value
                // (`qty_lots * mark_price`) with the settled `bankrupt_cash_quanta`.
                let closed_mark_value = i128::from(qty_lots)
                    * i128::try_from(bankrupt_positions[0].mark_price_ticks)
                        .map_err(|_| LiquidationError::ArithmeticOverflow)?;
                confirmed_equity += bankrupt_cash_quanta - closed_mark_value;
                confirmed_position_lots -=
                    i64::try_from(qty_lots).map_err(|_| LiquidationError::ArithmeticOverflow)?;
            }
            LiquidationIntent::CcpAdlTopUp { amount, .. } => {
                confirmed_equity += amount;
            }
            _ => {}
        }
    }
    let confirmed_shortfall = (-confirmed_equity).max(0);
    assert_eq!(confirmed_shortfall, 500);
    assert_eq!(confirmed_position_lots, 0);

    let (draw, _intent) = fund.apply_draw(99, confirmed_shortfall, 1);
    assert_eq!(draw.drawn, 500);
    assert_eq!(draw.remaining_shortfall, 0);
    let close_outcome = if confirmed_position_lots == 0 && draw.remaining_shortfall == 0 {
        CloseOutcome::FlatCovered
    } else {
        CloseOutcome::Uncovered
    };
    assert_eq!(
        tracker.on_deficit_resolved(close_outcome),
        XynthexOutcome::ClosedCovered
    );

    // 4. TradFi 4-stage CCP waterfall & floored socialized loss fallback.
    let survivors = [
        SurvivorDfMember {
            account_id: 10,
            contribution_quanta: 1_000,
        },
        SurvivorDfMember {
            account_id: 20,
            contribution_quanta: 1_000,
        },
    ];
    let mut surv_scratch = Vec::new();
    let mut debits = Vec::new();
    let ccp = evaluate_ccp_waterfall(
        2_500,
        500,
        500,
        500,
        &survivors,
        &mut surv_scratch,
        &mut debits,
    )?;
    assert_eq!(ccp.survivors_df_drawn, 1_000);
    assert_eq!(ccp.remaining_uncovered, 0);

    let winners = [
        ProfitableAccount {
            account_id: 1,
            profit_quanta: 300,
        },
        ProfitableAccount {
            account_id: 2,
            profit_quanta: 700,
        },
    ];
    let mut win_scratch = Vec::new();
    let mut sl_intents = Vec::new();
    let mut next_id = 1_u64;
    let sl = plan_socialized_loss(
        101,
        &winners,
        SocializedResidualPolicy::CcpAbsorbs,
        &mut next_id,
        &mut win_scratch,
        &mut sl_intents,
    )?;
    assert_eq!(sl.actual_collected + sl.ccp_absorbed, 101);

    println!("insurance_fund_and_adl_waterfall: OK");
    Ok(())
}
