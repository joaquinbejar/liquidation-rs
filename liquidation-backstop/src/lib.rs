//! Deterministic insurance fund, residual waterfall, CCP default waterfall, and Dutch auction engine.
//!
//! `liquidation-backstop` layers cleanly above `liquidation-core`, forbids `unsafe`
//! code, performs no I/O, reads no wall clocks, and enforces integer-only
//! arithmetic (`float_arithmetic = "deny"`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Pure integer Dutch auction curve pricing and liquidation penalty split.
pub mod auction;
/// Socialized loss haircut planning and TradFi 4-stage CCP default waterfall.
pub mod default_waterfall;
/// Insurance fund state, concurrent per-account earmarks, and pure residual decision logic.
pub mod insurance;
/// Minimal, stable prelude re-exporting backstop types and functions.
pub mod prelude;

pub use auction::{
    DutchAuctionConfig, PenaltySplit, PenaltySplitConfig, cancel_auction_intent,
    dutch_auction_clearing_price, dutch_auction_discount_bps, settle_auction_bid,
    split_liquidation_penalty,
};
pub use default_waterfall::{
    CcpWaterfallResult, CcpWaterfallStage, ProfitableAccount, SocializedLossSummary,
    SocializedResidualPolicy, SurvivorDfMember, evaluate_ccp_waterfall, plan_socialized_loss,
};
pub use insurance::{
    DefaultWaterfallPolicy, InsuranceFund, InsuranceFundConfig, ResidualDecision, decide_residual,
};
