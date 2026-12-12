use super::*;
use liquidation_core::types::{LiquidationError, TimestampNs};

#[test]
fn dutch_auction_validation_and_bounds() {
    let bad_dur = DutchAuctionConfig {
        auction_id: 1,
        account: 42,
        start_ts: TimestampNs(100),
        duration_ns: 0,
        start_discount_bps: 50,
        max_discount_bps: 500,
        tick_size: 1,
        is_sell: true,
    };
    assert!(matches!(
        bad_dur.validate(),
        Err(LiquidationError::InvalidParameters(_))
    ));

    let bad_order = DutchAuctionConfig {
        duration_ns: 1_000,
        start_discount_bps: 600,
        max_discount_bps: 500,
        ..bad_dur
    };
    assert!(matches!(
        bad_order.validate(),
        Err(LiquidationError::InvalidParameters(_))
    ));

    let cfg = DutchAuctionConfig {
        start_discount_bps: 100,
        ..bad_order
    };
    assert!(matches!(
        dutch_auction_discount_bps(&cfg, TimestampNs(99)),
        Err(LiquidationError::NonMonotonicTimestamp {
            previous_ns: 100,
            now_ns: 99
        })
    ));
}

#[test]
fn penalty_split_conserves_total_and_handles_disabled_inflows() {
    let cfg_ins = PenaltySplitConfig {
        liquidator_bps: 3_333,
        insurance_bps: 3_333,
        venue_bps: 3_334,
        insurance_inflows_enabled: true,
    };
    let split = split_liquidation_penalty(1, &cfg_ins).unwrap();
    assert_eq!(split.liquidator_quanta, 0);
    assert_eq!(split.insurance_quanta, 1);
    assert_eq!(split.venue_quanta, 0);
    assert_eq!(
        split.liquidator_quanta + split.insurance_quanta + split.venue_quanta,
        1
    );

    let cfg_no_ins = PenaltySplitConfig {
        insurance_inflows_enabled: false,
        ..cfg_ins
    };
    let split2 = split_liquidation_penalty(101, &cfg_no_ins).unwrap();
    assert_eq!(split2.insurance_quanta, 0);
    assert_eq!(split2.liquidator_quanta + split2.venue_quanta, 101);
}
