use super::*;
use crate::traits::{BookLiquidityView, LiquidityLevel};
use crate::types::ReferencePriceMode;

struct BidBook {
    bids: [LiquidityLevel; 2],
}

impl BookLiquidityView for BidBook {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if is_sell_close { &self.bids } else { &[] }
    }
}

#[test]
fn collateral_waterfall_raises_exact_proceeds() {
    let book = BidBook {
        bids: [
            LiquidityLevel {
                price_ticks: 100,
                qty_lots: 5,
            },
            LiquidityLevel {
                price_ticks: 98,
                qty_lots: 10,
            },
        ],
    };
    let prios = [CollateralPriority {
        asset_id: 1,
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
    }];
    let mut next_id = 1_u64;
    let mut intents = Vec::new();
    let summary = plan_collateral_waterfall(
        42,
        &prios,
        &book,
        450,
        0,
        4,
        0,
        1,
        &mut next_id,
        &mut intents,
    )
    .unwrap();
    assert_eq!(summary.net_cash_proceeds, 500);
    assert_eq!(summary.intents_emitted, 1);
    assert_eq!(intents.len(), 1);
}
