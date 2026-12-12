//! Minimal prelude for `liquidation-analytics`.

pub use crate::almgren_chriss::{
    AlmgrenChrissParams, MAX_SCHEDULE_STEPS, OptimalSchedule, TradeSlice,
    calibrate_temporary_impact_eta, compute_optimal_schedule,
};
pub use crate::cascade::{
    BookDepthModel, CascadeConfig, CascadeReport, CascadeRoundSummary, SimulatedAccount,
    simulate_cascade,
};
pub use crate::error::AnalyticsError;
