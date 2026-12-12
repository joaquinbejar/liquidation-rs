use super::super::*;
use crate::scratch::LiquidationScratch;
use crate::traits::{
    BookLiquidityView, LinearInstrumentRates, LiquidityLevel, PerPositionLinearModel,
};
use crate::types::{
    AccountSnapshot, CloseTimeInForce, CloseoutOutcome, CloseoutTarget, PositionSnapshot,
    ReferencePriceMode,
};

struct TwoSideBook {
    bids: [LiquidityLevel; 1],
}

impl BookLiquidityView for TwoSideBook {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if is_sell_close { &self.bids } else { &[] }
    }
}

#[test]
fn pro_rata_portfolio_flat_closes_all_legs() {
    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
    .unwrap();
    let book = TwoSideBook {
        bids: [LiquidityLevel {
            price_ticks: 100,
            qty_lots: 100,
        }],
    };
    let positions = [
        PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 10,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1,
            lot_size: 1,
            initial_margin: 100,
            maintenance_margin: 50,
            estimated_cash_release_per_lot: 0,
            delta_notional: 1_000,
            estimated_slippage_bps: 0,
        },
        PositionSnapshot {
            instrument_id: 2,
            quantity_lots: 10,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1,
            lot_size: 1,
            initial_margin: 100,
            maintenance_margin: 50,
            estimated_cash_release_per_lot: 0,
            delta_notional: 1_000,
            estimated_slippage_bps: 0,
        },
    ];
    let snap = AccountSnapshot::new(100, 50, 50, 200, 100);
    let cfg = CloseoutConfig {
        policy: CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 10,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 5,
        max_slippage_den: 100,
        max_levels: 4,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 32,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    };
    let mut scratch = LiquidationScratch::with_capacity(4, 8, 4);
    let plan = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &snap,
        None,
        &positions,
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan.projected_remaining_positions, 0);
}
