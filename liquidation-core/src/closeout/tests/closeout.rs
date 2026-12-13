use super::super::*;
use crate::scratch::LiquidationScratch;
use crate::traits::{
    BookLiquidityView, LinearInstrumentRates, LiquidityLevel, PerPositionLinearModel,
};
use crate::types::{
    AccountSnapshot, CloseTimeInForce, CloseoutOrdering, CloseoutOutcome, CloseoutTarget,
    LiquidationError, LiquidationIntent, PositionSnapshot, ReferencePriceMode,
};

struct BidBook {
    bids: [LiquidityLevel; 1],
}

impl BookLiquidityView for BidBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if instrument_id == 1 && is_sell_close {
            &self.bids
        } else {
            &[]
        }
    }
}

#[test]
fn batch_and_stepped_closeout_basic_flow() {
    let mut scratch = LiquidationScratch::with_capacity(4, 8, 4);
    let due = [30_u64, 10, 20, 10];
    let ordered = plan_batch_with_scratch(&due, 1, &mut scratch).unwrap();
    assert_eq!(ordered, &[10, 20, 30]);
    assert_eq!(scratch.intents_buf.len(), 3);

    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
    .unwrap();
    let book = BidBook {
        bids: [LiquidityLevel {
            price_ticks: 100,
            qty_lots: 20,
        }],
    };
    let pos = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 20,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: 200,
        maintenance_margin: 100,
        estimated_cash_release_per_lot: 0,
        delta_notional: 2_000,
        estimated_slippage_bps: 10,
    };
    let snap = AccountSnapshot::new(100, 70, 70, 200, 100);
    let cfg = CloseoutConfig {
        policy: CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 50,
        max_slippage_den: 1_000,
        max_levels: 4,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 32,
        allow_non_monotone_fallback: false,
        tif: CloseTimeInForce::Ioc,
    };

    let plan = plan_closeout_with_scratch(
        1,
        42,
        7,
        0,
        &snap,
        None,
        &[pos],
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan.intents_count, 1);
    assert!(matches!(
        scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 6,
            is_sell: true,
            reduce_only: true,
            ..
        }
    ));
}

#[test]
fn plan_batch_u64_max_dedup_succeeds_for_single_unique_account() {
    let mut scratch = LiquidationScratch::with_capacity(4, 8, 4);
    let ordered = plan_batch_with_scratch(&[7, 7], u64::MAX, &mut scratch).unwrap();
    assert_eq!(ordered, &[7]);
    assert_eq!(
        scratch.intents_buf,
        vec![LiquidationIntent::CancelRestingOrders {
            intent_id: u64::MAX,
            account: 7,
        }]
    );
}

#[test]
fn plan_batch_u64_max_overflows_for_two_unique_accounts_without_partial_intents() {
    let mut scratch = LiquidationScratch::with_capacity(4, 8, 4);
    scratch
        .intents_buf
        .push(LiquidationIntent::CancelRestingOrders {
            intent_id: 1,
            account: 99,
        });
    let err = plan_batch_with_scratch(&[7, 8], u64::MAX, &mut scratch).unwrap_err();
    assert_eq!(err, LiquidationError::ArithmeticOverflow);
    assert!(scratch.due_accounts_buf.is_empty());
    assert!(scratch.intents_buf.is_empty());
}
