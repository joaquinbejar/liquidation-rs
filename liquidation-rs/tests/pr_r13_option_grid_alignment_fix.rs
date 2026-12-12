//! Regression tests for `joaquinbejar/liquidation-rs#148`
//! (align option liquidation search bounds inward to the instrument tick grid).

use core::cell::{Cell, RefCell};

use liquidation_rs::{
    AccountSnapshot, InstrumentMarginProfile, LiquidationError, LiquidationPriceResult,
    MarginModel, MonotonicityGuarantee, MonotonicityQuery, OptionLiqParams, PositionSnapshot,
    PredicateContext, option_liquidation_price,
};

struct RecordingOptionModel {
    monotone_calls: Cell<usize>,
    last_query_bounds: Cell<Option<(u128, u128)>>,
}

impl RecordingOptionModel {
    fn new() -> Self {
        Self {
            monotone_calls: Cell::new(0),
            last_query_bounds: Cell::new(None),
        }
    }
}

impl MarginModel for RecordingOptionModel {
    fn margin_for(
        &self,
        _positions: &[PositionSnapshot],
    ) -> Result<(i128, i128), LiquidationError> {
        Ok((100, 50))
    }

    fn profile(&self, _instrument_id: u64) -> InstrumentMarginProfile {
        InstrumentMarginProfile::MonotoneOption
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.monotone_calls.set(self.monotone_calls.get() + 1);
        if let MonotonicityQuery::OptionLiquidationPrice {
            index_lo_ticks,
            index_hi_ticks,
            ..
        } = ctx.query
        {
            self.last_query_bounds
                .set(Some((index_lo_ticks, index_hi_ticks)));
        }
        MonotonicityGuarantee::PredicateMonotone
    }
}

fn sample_short_option(instrument_id: u64) -> PositionSnapshot {
    PositionSnapshot {
        instrument_id,
        quantity_lots: -2,
        mark_price_ticks: 20,
        index_price_ticks: 100,
        tick_size: 10,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: 20,
        maintenance_margin: 10,
        estimated_cash_release_per_lot: 0,
        delta_notional: -200,
        estimated_slippage_bps: 10,
    }
}

fn option_params(
    is_call: bool,
    index_lo_ticks: u128,
    index_hi_ticks: u128,
    tick_size: u128,
) -> OptionLiqParams {
    OptionLiqParams {
        instrument_id: 10,
        is_call,
        index_lo_ticks,
        index_hi_ticks,
        tick_size,
        taker_fee_num: 1,
        taker_fee_den: 1_000,
        max_search_evals: 32,
    }
}

#[test]
fn issue_148_short_call_off_grid_bounds_queries_only_executable_ticks() {
    let model = RecordingOptionModel::new();
    let snap = AccountSnapshot::new(500, 500, 500, 100, 50);
    let pos = sample_short_option(10);
    let params = option_params(true, 101, 139, 10);
    let queried = RefCell::new(Vec::new());

    let res = option_liquidation_price(&model, &snap, &[pos], &params, |idx| {
        queried.borrow_mut().push(idx);
        Ok(idx >= 106)
    })
    .unwrap();

    assert_eq!(res, LiquidationPriceResult::Found(110));
    assert_eq!(model.monotone_calls.get(), 1);
    assert_eq!(model.last_query_bounds.get(), Some((101, 139)));

    let queries = queried.into_inner();
    assert!(!queries.is_empty());
    for price in queries {
        assert_eq!(price % 10, 0, "off-grid price queried: {price}");
        assert!(
            (101..=139).contains(&price),
            "out-of-bounds price queried: {price}"
        );
    }
}

#[test]
fn short_put_off_grid_bounds_queries_only_executable_ticks() {
    let model = RecordingOptionModel::new();
    let snap = AccountSnapshot::new(500, 500, 500, 100, 50);
    let pos = sample_short_option(10);
    let params = option_params(false, 101, 139, 10);
    let queried = RefCell::new(Vec::new());

    let res = option_liquidation_price(&model, &snap, &[pos], &params, |idx| {
        queried.borrow_mut().push(idx);
        Ok(idx <= 125)
    })
    .unwrap();

    assert_eq!(res, LiquidationPriceResult::Found(120));
    assert_eq!(model.monotone_calls.get(), 1);
    assert_eq!(model.last_query_bounds.get(), Some((101, 139)));

    let queries = queried.into_inner();
    assert!(!queries.is_empty());
    for price in queries {
        assert_eq!(price % 10, 0, "off-grid price queried: {price}");
        assert!(
            (101..=139).contains(&price),
            "out-of-bounds price queried: {price}"
        );
    }
}

#[test]
fn interval_with_no_executable_tick_returns_no_crossing_proven_without_predicate_calls() {
    let snap = AccountSnapshot::new(500, 500, 500, 100, 50);
    let pos = sample_short_option(10);

    let empty_ranges = [(101_u128, 109_u128), (u128::MAX - 2, u128::MAX)];
    for (lo, hi) in empty_ranges {
        for is_call in [true, false] {
            let model = RecordingOptionModel::new();
            let params = option_params(is_call, lo, hi, 10);
            let calls = Cell::new(0_usize);

            let res = option_liquidation_price(&model, &snap, &[pos], &params, |_idx| {
                calls.set(calls.get() + 1);
                Ok(true)
            })
            .unwrap();

            assert_eq!(
                res,
                LiquidationPriceResult::NoCrossingProven,
                "expected NoCrossingProven for is_call={is_call}, range={lo}..={hi}"
            );
            assert_eq!(model.monotone_calls.get(), 1);
            assert_eq!(model.last_query_bounds.get(), Some((lo, hi)));
            assert_eq!(calls.get(), 0);
        }
    }
}

#[test]
fn single_executable_tick_in_off_grid_interval_evaluates_once_on_that_tick() {
    let snap = AccountSnapshot::new(500, 500, 500, 100, 50);
    let pos = sample_short_option(10);

    for is_call in [true, false] {
        for breaching in [true, false] {
            let model = RecordingOptionModel::new();
            let params = option_params(is_call, 101, 119, 10);
            let queried = RefCell::new(Vec::new());

            let res = option_liquidation_price(&model, &snap, &[pos], &params, |idx| {
                queried.borrow_mut().push(idx);
                Ok(breaching)
            })
            .unwrap();

            let expected = if breaching {
                LiquidationPriceResult::Found(110)
            } else {
                LiquidationPriceResult::NoCrossingProven
            };
            assert_eq!(
                res, expected,
                "unexpected result for is_call={is_call}, breaching={breaching}"
            );
            assert_eq!(model.monotone_calls.get(), 1);
            assert_eq!(model.last_query_bounds.get(), Some((101, 119)));
            assert_eq!(queried.into_inner(), vec![110]);
        }
    }
}
