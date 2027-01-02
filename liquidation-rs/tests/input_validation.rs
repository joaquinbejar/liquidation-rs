//! Regression tests for issue #189: invalid inputs are rejected on every path.

use liquidation_rs::{
    LinearInstrumentRates, LiquidationError, MarginModel, PerPositionLinearModel, PositionSnapshot,
    ProfitableAccount, SocializedResidualPolicy, SurvivorDfMember, evaluate_ccp_waterfall,
    plan_socialized_loss,
};

const RATES: LinearInstrumentRates = LinearInstrumentRates {
    im_rate_num: 10,
    mm_rate_num: 5,
    rate_den: 100,
};

const fn position(quantity_lots: i64) -> PositionSnapshot {
    PositionSnapshot {
        instrument_id: 1,
        quantity_lots,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    }
}

fn assert_invalid<T: core::fmt::Debug>(result: Result<T, LiquidationError>, case: &str) {
    assert!(
        matches!(result, Err(LiquidationError::InvalidParameters(_))),
        "{case}: {result:?}"
    );
}

#[test]
fn ccp_waterfall_rejects_negative_survivor_for_any_deficit() {
    let survivors = [
        SurvivorDfMember {
            account_id: 1,
            contribution_quanta: 100,
        },
        SurvivorDfMember {
            account_id: 2,
            contribution_quanta: -5,
        },
    ];
    for deficit in [0, 5, 10, 50] {
        // Debits left by a previous call must not survive a rejected one.
        let mut debits = vec![(9, 9)];
        assert_invalid(
            evaluate_ccp_waterfall(deficit, 10, 0, 0, &survivors, &mut Vec::new(), &mut debits),
            &format!("deficit {deficit}"),
        );
        assert!(debits.is_empty(), "deficit {deficit}");
    }
}

#[test]
fn socialized_loss_rejects_negative_profit_for_any_deficit() {
    let winners = [
        ProfitableAccount {
            account_id: 1,
            profit_quanta: 100,
        },
        ProfitableAccount {
            account_id: 2,
            profit_quanta: -5,
        },
    ];
    for deficit in [0, 1] {
        let mut next_id = 7;
        let mut intents = Vec::new();
        assert_invalid(
            plan_socialized_loss(
                deficit,
                &winners,
                SocializedResidualPolicy::RemainUncovered,
                &mut next_id,
                &mut Vec::new(),
                &mut intents,
            ),
            &format!("deficit {deficit}"),
        );
        assert_eq!(next_id, 7);
        assert!(intents.is_empty());
    }
}

#[test]
fn linear_model_rejects_duplicate_instruments() {
    let other = LinearInstrumentRates {
        im_rate_num: 20,
        ..RATES
    };
    for (case, second) in [("different rates", other), ("identical rates", RATES)] {
        // The repeated identifier is not adjacent in the input.
        assert_invalid(
            PerPositionLinearModel::new([(7, RATES), (3, RATES), (7, second)], RATES),
            case,
        );
    }
    let model = PerPositionLinearModel::new([(7, other), (3, RATES)], RATES).unwrap();
    assert_eq!(model.rates_for(7), other);
}

#[test]
fn linear_margin_rejects_non_positive_contract_terms() {
    let model = PerPositionLinearModel::new([], RATES).unwrap();
    for quantity_lots in [10, -10, 0] {
        let valid = position(quantity_lots);
        assert!(model.position_margin(&valid).is_ok());
        assert!(model.position_maintenance_margin(&valid).is_ok());

        for (case, bad) in [
            (
                "contract_num -1",
                PositionSnapshot {
                    contract_num: -1,
                    ..valid
                },
            ),
            (
                "contract_num 0",
                PositionSnapshot {
                    contract_num: 0,
                    ..valid
                },
            ),
            (
                "contract_den 0",
                PositionSnapshot {
                    contract_den: 0,
                    ..valid
                },
            ),
            (
                "lot_size 0",
                PositionSnapshot {
                    lot_size: 0,
                    ..valid
                },
            ),
        ] {
            let case = format!("{case}, quantity {quantity_lots}");
            assert_invalid(model.position_margin(&bad), &case);
            assert_invalid(model.position_maintenance_margin(&bad), &case);
            assert_invalid(model.margin_for(&[position(1), bad]), &case);
        }
    }
}
