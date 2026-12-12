use liquidation_core::types::LiquidationError;

/// Configuration for [`super::InsuranceFund`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InsuranceFundConfig {
    /// Whether liquidation penalties or positive residuals flow into the fund.
    /// Defaults to `false` (Xynthex v1 has no inflows after initial endowment).
    pub allow_penalty_inflows: bool,
}

pub(super) const BUCKET_SLOTS: usize = 8;
pub(super) const MIN_TABLE_CAPACITY: usize = 16;
pub(super) const DEFAULT_HASH_SEED: u64 = 0;
pub(super) const NULL_NODE: usize = usize::MAX;
pub(super) const MAX_AVL_HEIGHT: usize = 96;

#[inline]
pub(super) const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
pub(super) const fn hash_account(account: u64, seed: u64) -> u64 {
    let h1 = splitmix64(account ^ seed);
    splitmix64(h1 ^ seed.rotate_left(31) ^ 0x517c_c1b7_2722_0a95)
}

#[inline]
pub(super) const fn bucket_pair(account: u64, seed: u64, bucket_mask: usize) -> (usize, usize) {
    let h = hash_account(account, seed);
    let b1 = (h as usize) & bucket_mask;
    let b2_raw = ((h >> 32) as usize) & bucket_mask;
    let b2 = if b2_raw == b1 && bucket_mask != 0 {
        (b1 + 1) & bucket_mask
    } else {
        b2_raw
    };
    (b1, b2)
}

#[inline]
pub(super) const fn max_load(table_len: usize) -> usize {
    table_len - (table_len >> 2)
}

pub(super) fn table_len_for_capacity(capacity: usize) -> Result<usize, LiquidationError> {
    if capacity == 0 {
        return Ok(0);
    }
    let min_slots_u128 = u128::try_from(capacity)
        .map_or(u128::MAX, |c| c.saturating_mul(4))
        .div_ceil(3);
    let min_slots = usize::try_from(min_slots_u128)
        .map_err(|_| LiquidationError::InvalidParameters("earmark capacity overflow"))?;
    let table_len = min_slots
        .max(MIN_TABLE_CAPACITY)
        .checked_next_power_of_two()
        .ok_or(LiquidationError::InvalidParameters(
            "earmark capacity overflow",
        ))?;
    let bucket_count = table_len / BUCKET_SLOTS;
    let max_byte_buckets = (isize::MAX as usize) / core::mem::size_of::<super::earmark::Bucket>();
    if bucket_count > max_byte_buckets {
        return Err(LiquidationError::InvalidParameters(
            "earmark capacity exceeds addressable memory",
        ));
    }
    Ok(table_len)
}
