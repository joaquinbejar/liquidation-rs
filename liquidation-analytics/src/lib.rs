//! Deterministic quantitative analytics for optimal liquidation and
//! reflexive cascade stress-testing.
//!
//! Floating-point arithmetic is confined to this crate, avoids `f64::mul_add`
//! (FMA) and non-deterministic parallel reductions, routes transcendentals
//! through `libm`, and uses fixed-order scalar iteration.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Discrete-time Almgren-Chriss optimal liquidation schedule and temporary-impact calibration.
pub mod almgren_chriss;
/// Multi-round deterministic liquidation cascade and reflexivity simulator.
pub mod cascade;
/// Typed error enum for deterministic `analytics` computations.
pub mod error;
/// Minimal, stable prelude re-exporting analytics types and functions.
pub mod prelude;

pub use almgren_chriss::{
    AlmgrenChrissParams, MAX_SCHEDULE_STEPS, OptimalSchedule, TradeSlice,
    calibrate_temporary_impact_eta, compute_optimal_schedule,
};
pub use cascade::{
    BookDepthModel, CascadeConfig, CascadeReport, CascadeRoundSummary, SimulatedAccount,
    simulate_cascade,
};
pub use error::AnalyticsError;
