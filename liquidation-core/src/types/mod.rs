//! Core domain types, closed intent set, confirmed-ledger preconditions, and typed errors.

mod error;
mod intent;
mod outcome;
mod phase;
mod snapshot;

pub use error::{LiquidationError, PlanPreconditionField};
pub use intent::{
    AuctionCancelReason, CloseTimeInForce, CloseoutOrdering, CloseoutTarget, DeficitResolution,
    InsuranceInflowSource, LiquidationIntent, ReferencePriceMode,
};
pub use outcome::{CloseoutOutcome, InsuranceDraw, PlanHeader, SearchResult, XynthexOutcome};
pub use phase::{CloseOutcome, LiquidationPhase};
pub use snapshot::{
    AccountHealth, AccountSnapshot, MarginMode, PositionSnapshot, TimestampNs, position_digest,
};
