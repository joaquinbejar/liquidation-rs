use super::TimestampNs;

/// Stateful operational phase of an account undergoing margin call or closeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LiquidationPhase {
    /// No active margin call or liquidation.
    Inactive,
    /// Grace window before forced closeout starts.
    MarginCall {
        /// Timestamp when the margin call began.
        since: TimestampNs,
        /// Deadline timestamp after which closeout becomes active.
        deadline: TimestampNs,
    },
    /// Active closeout / collateral waterfall execution.
    Active,
    /// Waiting for an active Dutch auction to settle or expire.
    AuctionPending {
        /// Host-assigned auction identifier.
        auction_id: u64,
        /// Auction expiration timestamp.
        deadline: TimestampNs,
    },
    /// Awaiting confirmed-ledger residual resolution (insurance/ADL/socialized loss).
    DeficitResolution,
    /// Terminal or paused closed state with outcome.
    Closed(CloseOutcome),
}

/// Terminal closeout result recorded inside [`LiquidationPhase::Closed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CloseOutcome {
    /// Account returned to [`super::AccountHealth::Healthy`].
    Recovered,
    /// Account flattened and all deficit covered by the insurance fund.
    FlatCovered,
    /// Account flattened and shortfall covered 100% by ADL (`Y' == Y`).
    FlatByAdl,
    /// Deficit remains uncovered after exhausting available waterfalls.
    Uncovered,
}
