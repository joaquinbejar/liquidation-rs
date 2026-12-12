use thiserror::Error;

/// Typed errors returned by `liquidation-rs`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LiquidationError {
    /// Division by zero in exact integer or rational arithmetic.
    #[error("division by zero")]
    DivisionByZero,
    /// Checked integer arithmetic overflowed representable bounds.
    #[error("arithmetic overflow")]
    ArithmeticOverflow,
    /// Invalid configuration or input parameters.
    #[error("invalid parameters: {0}")]
    InvalidParameters(&'static str),
    /// Timestamp decreased strictly below the previously observed monotonic timestamp.
    #[error("non-monotonic timestamp: prev={previous_ns}, now={now_ns}")]
    NonMonotonicTimestamp {
        /// Previous observed timestamp in nanoseconds.
        previous_ns: u64,
        /// Newly supplied timestamp in nanoseconds.
        now_ns: u64,
    },
    /// Plan preconditions no longer match the host's confirmed ledger state.
    #[error("stale plan: expected confirmed seq {expected_seq}, actual {actual_seq}")]
    StalePlan {
        /// Confirmed sequence captured in [`super::PlanHeader`].
        expected_seq: u64,
        /// Current authoritative confirmed sequence.
        actual_seq: u64,
    },
    /// Failure returned by a [`crate::traits::MarginModel`] implementation (propagated typed; never masked).
    #[error("margin model failure: {0}")]
    MarginModel(String),
    /// Bisection requested on a non-monotone interval or multi-leg portfolio when fallback search is disabled.
    #[error("non-monotone predicate does not permit bisection")]
    UnsupportedNonMonotone,
}
