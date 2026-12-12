/// Reusable stack frame for the `O(log modulus)` modular-range Euclid solver
/// stored in [`super::LiquidationScratch::euclid_frames_buf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EuclidModFrame {
    pub(crate) m: u128,
    pub(crate) s: u128,
    pub(crate) l: u128,
}

/// Reusable modular-range query descriptor for the fractional-mark plateau Euclid solver
/// stored in [`super::LiquidationScratch::euclid_queries_buf`].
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
/// stored in [`super::LiquidationScratch::euclid_state`].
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
