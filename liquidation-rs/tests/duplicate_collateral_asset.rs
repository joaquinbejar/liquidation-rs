//! Regression tests for `#183`: a repeated collateral `asset_id` must not reuse the same book depth.

use liquidation_rs::{
    AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutPolicy,
    CollateralPriority, LinearInstrumentRates, LiquidationError, LiquidationIntent,
    LiquidationScratch, LiquidityLevel, PerPositionLinearModel, ReferencePriceMode,
    WaterfallSummary, plan_closeout_with_scratch, plan_collateral_waterfall,
};

/// Ten lots at price 10 for every asset.
struct FlatBook([LiquidityLevel; 1]);

impl BookLiquidityView for FlatBook {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if is_sell_close { &self.0 } else { &[] }
    }
}

const BOOK: FlatBook = FlatBook([LiquidityLevel {
    price_ticks: 10,
    qty_lots: 10,
}]);

const fn asset(asset_id: u64) -> CollateralPriority {
    CollateralPriority {
        asset_id,
        available_lots: 10,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 10,
        mark_price_ticks: 10,
        tick_size: 1,
        credited_collateral_per_lot: 0,
        max_slippage_num: 5,
        max_slippage_den: 100,
        reference_mode: ReferencePriceMode::Index,
    }
}

fn run(
    priorities: &[CollateralPriority],
    mm_shortfall: i128,
) -> (
    Result<WaterfallSummary, LiquidationError>,
    u64,
    Vec<LiquidationIntent>,
) {
    let mut next_id = 1;
    let mut intents = Vec::new();
    let result = plan_collateral_waterfall(
        7,
        priorities,
        &BOOK,
        mm_shortfall,
        0,
        5,
        0,
        1,
        &mut next_id,
        &mut intents,
    );
    (result, next_id, intents)
}

#[test]
fn waterfall_rejects_repeated_asset_without_side_effects() {
    for priorities in [vec![asset(1), asset(1)], vec![asset(1), asset(2), asset(1)]] {
        for mm_shortfall in [0, 50, 1_000] {
            let (result, next_id, intents) = run(&priorities, mm_shortfall);
            assert!(matches!(
                result,
                Err(LiquidationError::InvalidParameters(_))
            ));
            assert_eq!(next_id, 1);
            assert!(intents.is_empty());
        }
    }
}

#[test]
fn waterfall_still_sells_distinct_assets() {
    let (result, _, intents) = run(&[asset(1), asset(2)], 1_000);
    assert_eq!(result.unwrap().net_cash_proceeds, 200);
    assert_eq!(intents.len(), 2);
}

#[test]
fn closeout_rejects_repeated_asset() {
    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
    .unwrap();
    let config = CloseoutConfig {
        policy: CloseoutPolicy::FullFlatten,
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 10,
        max_slippage_den: 100,
        max_levels: 5,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 64,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    };
    let snapshot = AccountSnapshot::new(-1_000, -1_000, -1_000, 0, 0);
    let mut scratch = LiquidationScratch::with_capacity(4, 8, 4);
    let mut plan = |priorities: &[CollateralPriority]| {
        plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &snapshot,
            None,
            &[],
            priorities,
            &config,
            &model,
            &BOOK,
            &mut scratch,
        )
    };
    assert!(plan(&[asset(1), asset(2)]).is_ok());
    assert!(matches!(
        plan(&[asset(1), asset(1)]),
        Err(LiquidationError::InvalidParameters(_))
    ));
    assert!(scratch.intents_buf.is_empty());
}
