//! Deterministic quantitative analytics for optimal liquidation and
//! reflexive cascade stress-testing (`feature = "analytics"`).
//!
//! Floating-point arithmetic is confined to this module, avoids `f64::mul_add`
//! (FMA) and non-deterministic parallel reductions, routes transcendentals
//! through `libm`, and uses fixed-order scalar iteration.

#![allow(clippy::float_arithmetic)]

pub mod almgren_chriss;
pub mod cascade;

pub use almgren_chriss::{
    AlmgrenChrissParams, OptimalSchedule, TradeSlice, calibrate_temporary_impact_eta,
    compute_optimal_schedule,
};
pub use cascade::{
    BookDepthModel, CascadeConfig, CascadeReport, CascadeRoundSummary, SimulatedAccount,
    simulate_cascade,
};

use thiserror::Error;

/// Errors returned by deterministic `analytics` computations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AnalyticsError {
    /// Market impact parameters violate `eta_tilde = eta - 0.5 * gamma * tau > 0`
    /// or contain invalid signs / non-finite values.
    #[error("invalid market impact parameters: {0}")]
    InvalidImpactParams(&'static str),

    /// Time horizon, step count, or share count is invalid.
    #[error("invalid execution horizon or size: {0}")]
    InvalidHorizon(&'static str),

    /// Order-book depth input is empty, zero-depth, or otherwise invalid.
    #[error("invalid order book depth input: {0}")]
    InvalidDepthInput(&'static str),

    /// Cascade simulation configuration is invalid.
    #[error("invalid cascade configuration: {0}")]
    InvalidCascadeConfig(&'static str),

    /// Intermediate or final calculation produced non-finite (`NaN` or `Inf`) values.
    #[error("non-finite analytics result: {0}")]
    NonFiniteResult(&'static str),

    /// Core integer engine returned an error during simulation.
    #[error("core liquidation error: {0}")]
    Core(#[from] crate::types::LiquidationError),
}
