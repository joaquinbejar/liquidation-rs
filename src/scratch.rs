//! Reusable caller-owned scratch workspace enabling zero-allocation closeout & ADL planning.

use crate::adl::{PlannedAdlMatch, ValidatedAdlCandidate};
use crate::traits::{LiquidityLevel, ProRataLegContext};
use crate::types::{LiquidationIntent, PositionSnapshot};

/// Close execution book side (`Sell` hits bids when closing longs; `Buy` lifts asks when closing shorts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum CloseSide {
    Buy,
    Sell,
}

impl CloseSide {
    #[inline]
    pub(crate) const fn from_is_sell(is_sell: bool) -> Self {
        if is_sell { Self::Sell } else { Self::Buy }
    }
}

/// Reusable per-`(instrument_id, CloseSide)` book depth cursor stored in
/// [`LiquidationScratch::depth_cursors_buf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BookDepthCursor {
    pub(crate) instrument_id: u64,
    pub(crate) side: CloseSide,
    pub(crate) next_level_idx: usize,
    pub(crate) used_lots_at_level: u64,
    pub(crate) level_start: usize,
    pub(crate) level_len: usize,
    pub(crate) is_price_ordered: bool,
    pub(crate) limit_cache: [(u128, usize); 4],
    pub(crate) limit_cache_len: u8,
    pub(crate) limit_cache_next: u8,
}

/// Precomputed per-position metadata and slice indices into [`LiquidationScratch::pro_rata_levels_buf`]
/// for [`crate::closeout::CloseoutPolicy::ProRataPortfolio`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CachedProRataLeg {
    pub(crate) pos_index: usize,
    pub(crate) cursor_idx: usize,
    pub(crate) is_sell: bool,
    pub(crate) abs_qty: u64,
    pub(crate) level_start: usize,
    pub(crate) level_len: usize,
}

/// Ranked closeout candidate index referencing [`LiquidationScratch::positions_buf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RankedCloseCandidate {
    /// Index in `positions_buf`.
    pub pos_index: usize,
    /// Instrument identifier (or counterparty account id when reused in `GenericProRata` distribution).
    pub instrument_id: u64,
    /// Ordering-specific primary sort key (descending priority uses higher key).
    pub sort_key: i128,
}

/// Precomputed compact ADR 0014 ranking key stored in [`LiquidationScratch::adl_keys_buf`].
///
/// Packs the 4-factor numerator/denominator cross-multiplication terms upfront so selection and
/// sorting operate on contiguous 48-byte keys without recomputing products or indexing 160-byte
/// [`ValidatedAdlCandidate`] structs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdlRankingKey {
    /// Partition tier: `(in_liquidation << 1) | u8::from(u <= 0)` (`0` = healthy positive uPnL).
    pub tier: u8,
    /// Precomputed numerator (`u * n` for `u > 0`, `u * k` for `u <= 0`).
    pub num: i128,
    /// Precomputed positive denominator (`b * k` for `u > 0`, `b * n` for `u <= 0`).
    pub den: i128,
    /// Counterparty account identifier for deterministic ascending tie-breaking.
    pub account_id: u64,
    /// Original index into the instrument's candidate slice.
    pub cand_idx: u32,
}

/// Reusable stack frame for the `O(log modulus)` modular-range Euclid solver
/// stored in [`LiquidationScratch::euclid_frames_buf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EuclidModFrame {
    pub(crate) m: u128,
    pub(crate) s: u128,
    pub(crate) l: u128,
}

/// Reusable modular-range query descriptor for the fractional-mark plateau Euclid solver
/// stored in [`LiquidationScratch::euclid_queries_buf`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct EuclidQueryEntry {
    pub(crate) lo_mod: u128,
    pub(crate) hi_mod: u128,
    pub(crate) y_offset: u128,
    pub(crate) base_r_lo: u128,
    pub(crate) base_r_hi: u128,
    pub(crate) k_lo: u64,
    pub(crate) k_hi: u64,
    pub(crate) win_k_hi: u64,
    pub(crate) cached_hit: u64,
    pub(crate) solved_from: u64,
    pub(crate) mod_kind: u8,
    pub(crate) is_borrow: bool,
}

/// Reusable intra-block state across `LowerBound` pauses in the fractional-mark Euclid solver,
/// stored in [`LiquidationScratch::euclid_state`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct EuclidBlockState {
    pub(crate) valid: bool,
    pub(crate) dir: u8,
    pub(crate) c_pnl: u128,
    pub(crate) target_u: u128,
    pub(crate) block_end: u64,
    pub(crate) escalated: bool,
    pub(crate) has_superset: bool,
    pub(crate) z_rejects: u32,
    pub(crate) chunk_idx: usize,
    pub(crate) total_chunks: usize,
    pub(crate) chunk_search_lo: u64,
    pub(crate) chunk_search_hi: u64,
    pub(crate) chunk_best_cure: Option<u64>,
    pub(crate) cur_lo: u64,
    pub(crate) borrow_lo: u64,
    pub(crate) m_mod: u128,
    pub(crate) step_w: u128,
    pub(crate) step_z: u128,
}

impl EuclidBlockState {
    #[inline]
    pub(crate) const fn empty() -> Self {
        Self {
            valid: false,
            dir: 0,
            c_pnl: 0,
            target_u: 0,
            block_end: 0,
            escalated: false,
            has_superset: false,
            z_rejects: 0,
            chunk_idx: 0,
            total_chunks: 0,
            chunk_search_lo: 0,
            chunk_search_hi: 0,
            chunk_best_cure: None,
            cur_lo: 0,
            borrow_lo: 0,
            m_mod: 0,
            step_w: 0,
            step_z: 0,
        }
    }
}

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
