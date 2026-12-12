//! Socialized loss haircut planning (`floor` per account) and TradFi 4-stage CCP default waterfall (`ADR 0005` §4).

mod ccp;
mod socialized;

#[cfg(test)]
mod tests;

pub use ccp::{CcpWaterfallResult, CcpWaterfallStage, SurvivorDfMember, evaluate_ccp_waterfall};
pub use socialized::{
    ProfitableAccount, SocializedLossSummary, SocializedResidualPolicy, plan_socialized_loss,
};
