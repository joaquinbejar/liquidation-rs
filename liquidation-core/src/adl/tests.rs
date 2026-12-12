use super::*;
use crate::scratch::LiquidationScratch;

#[test]
fn adl_adr0014_basic_allocation() {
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
    let mut scratch = LiquidationScratch::with_capacity(4, 8, 4);
    let plan = plan_adl_with_scratch(
        1,
        99,
        1,
        0,
        &[],
        300,
        &inst,
        AdlPolicy::Adr0014 {
            max_shift_num: 1,
            max_shift_den: 2,
        },
        &Adr0014Ranking,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.record.y_prime, 300);
    assert_eq!(plan.record.actual_assigned, 300);
    assert_eq!(plan.intents_count, 1);
}
