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
    Core(#[from] liquidation_core::types::LiquidationError),
}
