//! Auto-deleveraging (`AdlEngine`) ranking, allocation, and zero-sum CCP settlement (`ADR 0005` §3).

mod planner;
mod ranking;

#[cfg(test)]
mod tests;

pub use planner::{
    AdlInstrumentInput, AdlPlan, AdlPolicy, AdlRecord, LeftoverQuantaPolicy, PlannedAdlMatch,
    plan_adl_with_scratch,
};
pub use ranking::{AdlRankingPolicy, Adr0014Ranking, CounterpartyCandidate, ValidatedAdlCandidate};
