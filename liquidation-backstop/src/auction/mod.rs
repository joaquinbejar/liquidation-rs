//! Pure integer Dutch auction curve pricing and liquidation penalty split.
//!
//! All timestamps, tick prices, discounts, and quanta splits use exact wide
//! integer arithmetic with zero floating-point operations or wall clocks.

mod dutch;
mod penalty;

#[cfg(test)]
mod tests;

pub use dutch::{
    DutchAuctionConfig, cancel_auction_intent, dutch_auction_clearing_price,
    dutch_auction_discount_bps, settle_auction_bid,
};
pub use penalty::{PenaltySplit, PenaltySplitConfig, split_liquidation_penalty};
