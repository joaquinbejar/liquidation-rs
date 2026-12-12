//! Insurance fund state, concurrent per-account earmarks, optional inflows, and
//! pure post-closeout residual decision logic (`ADR 0005` §1–§2).

mod config;
mod decision;
mod earmark;
mod fund;

#[cfg(test)]
mod tests;

pub use config::InsuranceFundConfig;
pub use decision::{DefaultWaterfallPolicy, ResidualDecision, decide_residual};
pub use fund::InsuranceFund;
