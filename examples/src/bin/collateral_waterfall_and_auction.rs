//! End-to-end demonstration of Stage-2 spot collateral waterfall planning,
//! Dutch auction curve pricing/settlement, and conserved penalty splits.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use liquidation_examples::DemoOrderBook;
use liquidation_rs::prelude::*;

fn main() -> Result<(), LiquidationError> {
    let book = DemoOrderBook {
        bids: vec![
            LiquidityLevel {
                price_ticks: 100,
                qty_lots: 10,
            },
            LiquidityLevel {
                price_ticks: 96,
                qty_lots: 20,
            },
        ],
        asks: Vec::new(),
    };

    // 1. Stage-2 spot collateral waterfall raises proceeds to cover a 750 MM shortfall.
    let prios = [CollateralPriority {
        asset_id: 500,
        available_lots: 25,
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
    let mut next_intent_id = 1_u64;
    let mut intents = Vec::new();
    let wf = plan_collateral_waterfall(
        77,
        &prios,
        &book,
        750,
        0,
        4,
        1,
        1_000,
        &mut next_intent_id,
        &mut intents,
    )?;
    assert!(wf.net_cash_proceeds >= 750);
    assert_eq!(wf.intents_emitted, 1);

    // 2. Dutch auction clearing price decay and settlement intent.
    let auction_cfg = DutchAuctionConfig {
        auction_id: 9001,
        account: 77,
        start_ts: TimestampNs(1_000_000),
        duration_ns: 10_000_000,
        start_discount_bps: 50,
        max_discount_bps: 500,
        tick_size: 5,
        is_sell: true,
    };
    let mid_ts = TimestampNs(6_000_000);
    let clearing_px = dutch_auction_clearing_price(&auction_cfg, 10_000, mid_ts)?;
    assert!(clearing_px < 10_000);

    let settle = settle_auction_bid(&auction_cfg, next_intent_id, 888, 10_000, mid_ts)?;
    assert!(matches!(
        settle,
        LiquidationIntent::SettleAuction {
            auction_id: 9001,
            bidder_account: 888,
            ..
        }
    ));

    // 3. Conserved liquidation penalty split (liquidator, insurance, venue).
    let split = split_liquidation_penalty(
        10_001,
        &PenaltySplitConfig {
            liquidator_bps: 5_000,
            insurance_bps: 3_000,
            venue_bps: 2_000,
            insurance_inflows_enabled: true,
        },
    )?;
    assert_eq!(
        split.liquidator_quanta + split.insurance_quanta + split.venue_quanta,
        10_001
    );

    println!("collateral_waterfall_and_auction: OK");
    Ok(())
}
