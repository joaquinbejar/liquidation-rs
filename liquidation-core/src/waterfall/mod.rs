//! Stage-2 multi-asset spot collateral waterfall (ADR 0004 §1 Stage 2).

mod collateral;

#[cfg(test)]
mod tests;

pub use collateral::{
    CollateralPriority, WaterfallSummary, first_collateral_crossing_with_budget, level_proceeds,
    plan_collateral_waterfall,
};
