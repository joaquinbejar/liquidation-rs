//! Reusable caller-owned scratch workspace enabling zero-allocation closeout planning.

use crate::types::{LiquidationIntent, PositionSnapshot};

/// Ranked closeout candidate index referencing [`LiquidationScratch::positions_buf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RankedCloseCandidate {
    /// Index in `positions_buf`.
    pub pos_index: usize,
    /// Instrument identifier (used as deterministic tie-breaker).
    pub instrument_id: u64,
    /// Ordering-specific primary sort key (descending priority uses higher key).
    pub sort_key: i128,
}

/// Reusable scratch buffers passed into batch and per-account planners (`design/architecture.md` §4).
///
/// Internal vectors are `.clear()`ed between accounts while retaining heap capacity, delivering
/// `0` heap allocations after warm-up on native `MarginModel`s.
#[derive(Debug, Clone, Default)]
pub struct LiquidationScratch {
    /// Scratch working copy of the account's open positions.
    pub positions_buf: Vec<PositionSnapshot>,
    /// Ranked position candidates for stepped closeout.
    pub ranked_buf: Vec<RankedCloseCandidate>,
    /// Output buffer receiving ordered [`LiquidationIntent`]s.
    pub intents_buf: Vec<LiquidationIntent>,
    /// Ordered, deduplicated due account identifiers emitted by [`crate::closeout::plan_batch_with_scratch`].
    pub due_accounts_buf: Vec<u64>,
    /// Scratch buffer storing signed pre-trial quantities during multi-leg pro-rata evaluation.
    pub saved_qty_buf: Vec<i64>,
}

impl LiquidationScratch {
    /// Allocates an empty workspace with pre-reserved capacities.
    #[must_use]
    pub fn with_capacity(positions_cap: usize, intents_cap: usize, accounts_cap: usize) -> Self {
        Self {
            positions_buf: Vec::with_capacity(positions_cap),
            ranked_buf: Vec::with_capacity(positions_cap),
            intents_buf: Vec::with_capacity(intents_cap),
            due_accounts_buf: Vec::with_capacity(accounts_cap),
            saved_qty_buf: Vec::with_capacity(positions_cap),
        }
    }

    /// Clears all internal buffers while retaining allocated capacities.
    #[inline]
    pub fn clear(&mut self) {
        self.positions_buf.clear();
        self.ranked_buf.clear();
        self.intents_buf.clear();
        self.due_accounts_buf.clear();
        self.saved_qty_buf.clear();
    }
}
