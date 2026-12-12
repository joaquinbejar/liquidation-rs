//! Regression tests for `joaquinbejar/liquidation-rs#138` (reject negative taker fees in option liquidation price searches).

use core::cell::Cell;

use liquidation_rs::{
    AccountSnapshot, InstrumentMarginProfile, LiquidationError, LiquidationPriceResult,
    MarginModel, MonotonicityGuarantee, OptionLiqParams, PositionSnapshot, PredicateContext,
    option_liquidation_price,
};

struct CountingOptionModel {
    monotone_calls: Cell<usize>,
    margin_calls: Cell<usize>,
    last_fee: Cell<Option<(i128, i128)>>,
}

impl CountingOptionModel {
    fn new() -> Self {
        Self {
            monotone_calls: Cell::new(0),
            margin_calls: Cell::new(0),
            last_fee: Cell::new(None),
        }
    }
}

impl MarginModel for CountingOptionModel {
    fn margin_for(
        &self,
        _positions: &[PositionSnapshot],
    ) -> Result<(i128, i128), LiquidationError> {
        self.margin_calls.set(self.margin_calls.get() + 1);
        Ok((100, 50))
    }

    fn profile(&self, _instrument_id: u64) -> InstrumentMarginProfile {
        InstrumentMarginProfile::MonotoneOption
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.monotone_calls.set(self.monotone_calls.get() + 1);
        self.last_fee
            .set(Some((ctx.taker_fee_num, ctx.taker_fee_den)));
        MonotonicityGuarantee::PredicateMonotone
    }
}

fn sample_option_pos(instrument_id: u64, quantity_lots: i64) -> PositionSnapshot {
    PositionSnapshot {
        instrument_id,
        quantity_lots,
        mark_price_ticks: 20,
        index_price_ticks: 100,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: 20,
        maintenance_margin: 10,
        estimated_cash_release_per_lot: 0,
        delta_notional: i128::from(quantity_lots) * 100,
        estimated_slippage_bps: 10,
    }
}

fn base_params(is_call: bool, taker_fee_num: i128, taker_fee_den: i128) -> OptionLiqParams {
    OptionLiqParams {
        instrument_id: 10,
        is_call,
        index_lo_ticks: 50,
        index_hi_ticks: 200,
        tick_size: 1,
        taker_fee_num,
        taker_fee_den,
        max_search_evals: 32,
    }
}

#[test]
fn rejects_negative_taker_fee_in_call_option_search_before_model_or_callback() {
    let model = CountingOptionModel::new();
    let snap = AccountSnapshot::new(500, 500, 500, 100, 50);
    let pos = sample_option_pos(10, -2);
    let params = base_params(true, -1, 1_000);
    let cb_calls = Cell::new(0_usize);

    let res = option_liquidation_price(&model, &snap, &[pos], &params, |idx| {
        cb_calls.set(cb_calls.get() + 1);
        if idx >= 123 {
            panic!("callback must not be invoked when taker_fee_num is negative (idx={idx})");
        }
        panic!("callback must not be invoked when taker_fee_num is negative (idx={idx})");
    });

    assert!(
        matches!(res, Ok(LiquidationPriceResult::InvalidParameters(_))),
        "expected InvalidParameters for negative taker_fee_num, got {res:?}"
    );
    assert_eq!(model.monotone_calls.get(), 0);
    assert_eq!(model.margin_calls.get(), 0);
    assert_eq!(cb_calls.get(), 0);
}

#[test]
fn rejects_negative_taker_fee_in_put_option_search_before_model_or_callback() {
    let snap = AccountSnapshot::new(500, 500, 500, 100, 50);
    let pos = sample_option_pos(10, -2);

    for bad_num in [-1_i128, i128::MIN] {
        let model = CountingOptionModel::new();
        let params = base_params(false, bad_num, 1_000);
        let cb_calls = Cell::new(0_usize);

        let res = option_liquidation_price(&model, &snap, &[pos], &params, |idx| {
            cb_calls.set(cb_calls.get() + 1);
            Ok(idx <= 123)
        });

        assert!(
            matches!(res, Ok(LiquidationPriceResult::InvalidParameters(_))),
            "expected InvalidParameters for taker_fee_num={bad_num}, got {res:?}"
        );
        assert_eq!(model.monotone_calls.get(), 0);
        assert_eq!(model.margin_calls.get(), 0);
        assert_eq!(cb_calls.get(), 0);
    }
}

#[test]
fn negative_taker_fee_takes_precedence_over_positions_check() {
    let snap = AccountSnapshot::new(500, 500, 500, 100, 50);
    let long_pos = sample_option_pos(10, 2);
    let wrong_id_pos = sample_option_pos(99, -2);
    let short_10 = sample_option_pos(10, -2);
    let short_11 = sample_option_pos(11, -2);

    let invalid_position_sets: [&[PositionSnapshot]; 4] = [
        &[],
        core::slice::from_ref(&long_pos),
        core::slice::from_ref(&wrong_id_pos),
        &[short_10, short_11],
    ];

    for is_call in [true, false] {
        let params = base_params(is_call, -1, 1_000);
        for positions in invalid_position_sets {
            let model = CountingOptionModel::new();
            let cb_calls = Cell::new(0_usize);

            let res = option_liquidation_price(&model, &snap, positions, &params, |_| {
                cb_calls.set(cb_calls.get() + 1);
                Ok(true)
            });

            assert!(
                matches!(res, Ok(LiquidationPriceResult::InvalidParameters(_))),
                "expected InvalidParameters (not UnsupportedNonMonotone) for is_call={is_call}, len={}, got {res:?}",
                positions.len()
            );
            assert_eq!(model.monotone_calls.get(), 0);
            assert_eq!(model.margin_calls.get(), 0);
            assert_eq!(cb_calls.get(), 0);
        }
    }
}

#[test]
fn allows_zero_and_positive_taker_fees_in_call_and_put_modes_and_forwards_predicate_context() {
    let snap = AccountSnapshot::new(500, 500, 500, 100, 50);
    let pos = sample_option_pos(10, -2);

    for (fee_num, fee_den) in [(0_i128, 1_000_i128), (5, 1_000), (1_000, 1_000)] {
        for is_call in [true, false] {
            let model = CountingOptionModel::new();
            let params = base_params(is_call, fee_num, fee_den);
            let cb_calls = Cell::new(0_usize);

            let res = option_liquidation_price(&model, &snap, &[pos], &params, |idx| {
                cb_calls.set(cb_calls.get() + 1);
                if is_call {
                    Ok(idx >= 123)
                } else {
                    Ok(idx <= 123)
                }
            });

            assert_eq!(
                res.unwrap(),
                LiquidationPriceResult::Found(123),
                "expected Found(123) for is_call={is_call}, fee=({fee_num}, {fee_den})"
            );
            assert_eq!(model.monotone_calls.get(), 1);
            assert_eq!(model.margin_calls.get(), 0);
            assert_eq!(model.last_fee.get(), Some((fee_num, fee_den)));
            assert!(cb_calls.get() > 0);
        }
    }
}
