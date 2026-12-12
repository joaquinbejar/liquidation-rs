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
/// [`super::LiquidationScratch::depth_cursors_buf`].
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

/// Precomputed per-position metadata and slice indices into [`super::LiquidationScratch::pro_rata_levels_buf`]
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

/// Ranked closeout candidate index referencing [`super::LiquidationScratch::positions_buf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RankedCloseCandidate {
    /// Index in `positions_buf`.
    pub pos_index: usize,
    /// Instrument identifier (or counterparty account id when reused in `GenericProRata` distribution).
    pub instrument_id: u64,
    /// Ordering-specific primary sort key (descending priority uses higher key).
    pub sort_key: i128,
}

/// Precomputed compact ADR 0014 ranking key stored in [`super::LiquidationScratch::adl_keys_buf`].
///
/// Packs the 4-factor numerator/denominator cross-multiplication terms upfront so selection and
/// sorting operate on contiguous 48-byte keys without recomputing products or indexing 160-byte
/// [`crate::adl::ValidatedAdlCandidate`] structs.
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
