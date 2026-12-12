//! Minimal prelude for `liquidation-backstop`.

pub use crate::auction::{
    DutchAuctionConfig, PenaltySplit, PenaltySplitConfig, cancel_auction_intent,
    dutch_auction_clearing_price, dutch_auction_discount_bps, settle_auction_bid,
    split_liquidation_penalty,
};
pub use crate::default_waterfall::{
    CcpWaterfallResult, CcpWaterfallStage, ProfitableAccount, SocializedLossSummary,
    SocializedResidualPolicy, SurvivorDfMember, evaluate_ccp_waterfall, plan_socialized_loss,
};
pub use crate::insurance::{
    DefaultWaterfallPolicy, InsuranceFund, InsuranceFundConfig, ResidualDecision, decide_residual,
};
