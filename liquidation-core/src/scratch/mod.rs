//! Reusable caller-owned scratch workspace enabling zero-allocation closeout & ADL planning.

mod closeout_buf;
mod euclid;
#[cfg(test)]
mod tests;

use std::collections::TryReserveError;

use crate::adl::{PlannedAdlMatch, ValidatedAdlCandidate};
use crate::traits::{LiquidityLevel, ProRataLegContext};
use crate::types::{LiquidationIntent, PositionSnapshot};

pub use closeout_buf::{AdlRankingKey, RankedCloseCandidate};
pub(crate) use closeout_buf::{BookDepthCursor, CachedProRataLeg, CloseSide};
pub(crate) use euclid::{EuclidBlockState, EuclidModFrame, EuclidQueryEntry};

/// Reusable scratch buffers passed into batch, per-account, and ADL planners (`design/architecture.md` §4).
///
/// Internal vectors are `.clear()`ed between accounts while retaining heap capacity, delivering
/// `0` heap allocations after warm-up on native `MarginModel`s.
#[derive(Debug, Clone)]
pub struct LiquidationScratch {
    /// Scratch working copy of the account's open positions.
    pub positions_buf: Vec<PositionSnapshot>,
    /// Ranked candidates for stepped closeout or generic ADL remainder distribution.
    pub ranked_buf: Vec<RankedCloseCandidate>,
    /// Output buffer receiving ordered [`LiquidationIntent`]s.
    pub intents_buf: Vec<LiquidationIntent>,
    /// Ordered, deduplicated due account identifiers emitted by [`crate::closeout::plan_batch_with_scratch`].
    pub due_accounts_buf: Vec<u64>,
    /// Scratch buffer storing signed pre-trial quantities during multi-leg pro-rata evaluation.
    pub saved_qty_buf: Vec<i64>,
    /// Validated counterparty candidates snapshotted as the ADL step starts.
    pub adl_candidates: Vec<ValidatedAdlCandidate>,
    /// Compact 8-byte permutation indices referencing [`LiquidationScratch::adl_candidates`].
    pub adl_order_buf: Vec<usize>,
    /// Precomputed compact ranking keys used by [`crate::adl::plan_adl_with_scratch`].
    pub adl_keys_buf: Vec<AdlRankingKey>,
    /// Matched closeout pairs awaiting `N`/`N_all` shifted flow settlement in [`crate::adl::plan_adl_with_scratch`].
    pub adl_matches_buf: Vec<PlannedAdlMatch>,
    /// Reusable cached per-leg execution metadata for `ProRataPortfolio` (no 64-position cliff).
    pub(crate) pro_rata_legs_buf: Vec<CachedProRataLeg>,
    /// Flattened visible book levels referenced by [`Self::pro_rata_legs_buf`].
    pub(crate) pro_rata_levels_buf: Vec<LiquidityLevel>,
    /// Reusable leg monotonicity context buffer backing `MonotonicityQuery::ProRataPortfolio`.
    pub(crate) pro_rata_contexts_buf: Vec<ProRataLegContext<'static>>,
    /// Reusable per-`(instrument_id, CloseSide)` book depth cursors sharing liquidity across duplicate rows.
    pub(crate) depth_cursors_buf: Vec<BookDepthCursor>,
    /// Reusable frame buffer for `min_k_with_mod_in_range` (`O(log modulus)` Euclid solver).
    pub(crate) euclid_frames_buf: Vec<EuclidModFrame>,
    /// Reusable query descriptor buffer for `exact_next_cure_in_pnl_block_inner` (`#116`).
    pub(crate) euclid_queries_buf: Vec<EuclidQueryEntry>,
    /// Reusable intra-block Euclid solver state across `LowerBound` pauses (`#124`).
    pub(crate) euclid_state: EuclidBlockState,
}

/// Allocates an empty vector with room for `cap` elements, reporting failure instead of aborting.
fn try_vec<T>(cap: usize) -> Result<Vec<T>, TryReserveError> {
    let mut v = Vec::new();
    v.try_reserve_exact(cap)?;
    Ok(v)
}

impl LiquidationScratch {
    /// Allocates an empty workspace with pre-reserved capacities.
    ///
    /// Panics or aborts if memory is exhausted; use [`Self::try_with_capacity`] for capacities that
    /// come from untrusted input.
    #[must_use]
    pub fn with_capacity(positions_cap: usize, intents_cap: usize, accounts_cap: usize) -> Self {
        Self {
            positions_buf: Vec::with_capacity(positions_cap),
            ranked_buf: Vec::with_capacity(positions_cap),
            intents_buf: Vec::with_capacity(intents_cap),
            due_accounts_buf: Vec::with_capacity(accounts_cap),
            saved_qty_buf: Vec::with_capacity(positions_cap),
            adl_candidates: Vec::with_capacity(accounts_cap),
            adl_order_buf: Vec::with_capacity(accounts_cap),
            adl_keys_buf: Vec::with_capacity(accounts_cap),
            adl_matches_buf: Vec::with_capacity(accounts_cap),
            pro_rata_legs_buf: Vec::with_capacity(positions_cap),
            pro_rata_levels_buf: Vec::with_capacity(positions_cap.saturating_mul(4)),
            pro_rata_contexts_buf: Vec::with_capacity(positions_cap),
            depth_cursors_buf: Vec::with_capacity(positions_cap),
            euclid_frames_buf: Vec::with_capacity(192),
            euclid_queries_buf: Vec::with_capacity(256),
            euclid_state: EuclidBlockState::empty(),
        }
    }

    /// Fallible [`Self::with_capacity`]: every buffer is reserved with an error path, so a request
    /// that does not fit in memory never aborts the process.
    ///
    /// # Errors
    /// Returns [`TryReserveError`] if a capacity overflows or the allocator reports a failure. The
    /// buffers reserved up to that point are freed.
    pub fn try_with_capacity(
        positions_cap: usize,
        intents_cap: usize,
        accounts_cap: usize,
    ) -> Result<Self, TryReserveError> {
        Ok(Self {
            positions_buf: try_vec(positions_cap)?,
            ranked_buf: try_vec(positions_cap)?,
            intents_buf: try_vec(intents_cap)?,
            due_accounts_buf: try_vec(accounts_cap)?,
            saved_qty_buf: try_vec(positions_cap)?,
            adl_candidates: try_vec(accounts_cap)?,
            adl_order_buf: try_vec(accounts_cap)?,
            adl_keys_buf: try_vec(accounts_cap)?,
            adl_matches_buf: try_vec(accounts_cap)?,
            pro_rata_legs_buf: try_vec(positions_cap)?,
            pro_rata_levels_buf: try_vec(positions_cap.saturating_mul(4))?,
            pro_rata_contexts_buf: try_vec(positions_cap)?,
            depth_cursors_buf: try_vec(positions_cap)?,
            euclid_frames_buf: try_vec(192)?,
            euclid_queries_buf: try_vec(256)?,
            euclid_state: EuclidBlockState::empty(),
        })
    }

    /// Clears all internal buffers while retaining allocated capacities.
    #[inline]
    pub fn clear(&mut self) {
        self.positions_buf.clear();
        self.ranked_buf.clear();
        self.intents_buf.clear();
        self.due_accounts_buf.clear();
        self.saved_qty_buf.clear();
        self.adl_candidates.clear();
        self.adl_order_buf.clear();
        self.adl_keys_buf.clear();
        self.adl_matches_buf.clear();
        self.pro_rata_legs_buf.clear();
        self.pro_rata_levels_buf.clear();
        self.pro_rata_contexts_buf.clear();
        self.depth_cursors_buf.clear();
        self.euclid_frames_buf.clear();
        self.euclid_queries_buf.clear();
        self.euclid_state.valid = false;
    }

    /// Returns the number of book depth levels currently cached in the `ProRataPortfolio` scratch buffer.
    #[must_use]
    pub fn pro_rata_levels_len(&self) -> usize {
        self.pro_rata_levels_buf.len()
    }

    /// Returns the allocated element capacity of the `ProRataPortfolio` level scratch buffer.
    #[must_use]
    pub fn pro_rata_levels_capacity(&self) -> usize {
        self.pro_rata_levels_buf.capacity()
    }
}

impl Default for LiquidationScratch {
    /// Allocates an empty workspace with the Euclid frame and query buffers pre-reserved for
    /// zero-allocation cold Euclid calls (`#112`, `#116`).
    fn default() -> Self {
        Self {
            positions_buf: Vec::new(),
            ranked_buf: Vec::new(),
            intents_buf: Vec::new(),
            due_accounts_buf: Vec::new(),
            saved_qty_buf: Vec::new(),
            adl_candidates: Vec::new(),
            adl_order_buf: Vec::new(),
            adl_keys_buf: Vec::new(),
            adl_matches_buf: Vec::new(),
            pro_rata_legs_buf: Vec::new(),
            pro_rata_levels_buf: Vec::new(),
            pro_rata_contexts_buf: Vec::new(),
            depth_cursors_buf: Vec::new(),
            euclid_frames_buf: Vec::with_capacity(192),
            euclid_queries_buf: Vec::with_capacity(256),
            euclid_state: EuclidBlockState::empty(),
        }
    }
}
