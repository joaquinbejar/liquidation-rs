use crate::math::I256;
use crate::scratch::AdlRankingKey;
use crate::types::LiquidationError;

/// Raw counterparty candidate supplied by the host before `i64` bounds validation (`architecture.md` §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CounterpartyCandidate {
    /// Participant account identifier.
    pub account_id: u64,
    /// Signed position in lots on the deleveraged instrument (must be opposite sign to bankrupt account).
    pub position_lots: i64,
    /// Absolute mark notional value of the position in quote quanta (`N`).
    pub mark_value_quanta: i128,
    /// Signed cost basis in quote quanta (`basis`).
    pub basis_quanta: i128,
    /// Signed unrealized PnL in quote quanta (`u`).
    pub upnl_quanta: i128,
    /// Account collateral in quote quanta (`k`).
    pub collateral_quanta: i128,
    /// Total account equity in quote quanta.
    pub equity_quanta: i128,
    /// Maintenance margin requirement in quote quanta.
    pub margin_quanta: i128,
    /// Whether this counterparty is currently in liquidation (`last_resort`, ranked after healthy holders).
    pub in_liquidation: bool,
    /// Counterparty's own shortfall `X > 0` snapshotted **as the ADL step starts** (closes at mark when `> 0`).
    pub shortfall_x_quanta: i128,
}

/// Validated candidate holding `i64`-checked `(u, b, n, k)` ranking factors snapshotted as the ADL step starts.
///
/// Constructing this upfront catches any `i64` overflow before sorting so [`AdlRankingPolicy::cmp_priority`]
/// is infallible and compatible with `slice::sort_by` (`Claude L2-3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ValidatedAdlCandidate {
    /// Original host candidate fields.
    pub raw: CounterpartyCandidate,
    /// Signed uPnL factor (`i64`).
    pub u: i64,
    /// Clamped basis magnitude denominator `max(|basis|, 1)` (`i64`).
    pub b: i64,
    /// Clamped mark notional magnitude `max(|notional|, 1)` (`i64`).
    pub n: i64,
    /// Clamped collateral factor `max(collateral, 1)` (`i64`).
    pub k: i64,
}

impl ValidatedAdlCandidate {
    /// Validates `(u, b, n, k)` `i64` bounds upfront before sorting.
    ///
    /// # Errors
    /// Returns [`LiquidationError::ArithmeticOverflow`] if any ranking factor exceeds `i64` range
    /// (ECON 2.2 rule 5).
    pub fn try_from_candidate(c: CounterpartyCandidate) -> Result<Self, LiquidationError> {
        let u = i64::try_from(c.upnl_quanta).map_err(|_| LiquidationError::ArithmeticOverflow)?;
        let b = i64::try_from(c.basis_quanta.unsigned_abs().max(1))
            .map_err(|_| LiquidationError::ArithmeticOverflow)?;
        let n = i64::try_from(c.mark_value_quanta.unsigned_abs().max(1))
            .map_err(|_| LiquidationError::ArithmeticOverflow)?;
        let k = i64::try_from(c.collateral_quanta.max(1))
            .map_err(|_| LiquidationError::ArithmeticOverflow)?;
        Ok(Self { raw: c, u, b, n, k })
    }
}

/// Pure, infallible strict total ordering policy for ranking ADL counterparties.
pub trait AdlRankingPolicy {
    /// Lower [`core::cmp::Ordering::Less`] is deleveraged first.
    ///
    /// Implementations MUST partition `in_liquidation` after healthy counterparties and MUST
    /// tie-break deterministically by `a.raw.account_id.cmp(&b.raw.account_id)`.
    fn cmp_priority(
        &self,
        a: &ValidatedAdlCandidate,
        b: &ValidatedAdlCandidate,
    ) -> core::cmp::Ordering;

    /// Returns `true` when this ranking policy matches [`Adr0014Ranking`] and can rank using
    /// precomputed [`AdlRankingKey`]s directly.
    #[inline]
    fn uses_adr0014_keys(&self) -> bool {
        false
    }
}

/// Exact Xynthex ADR 0014 §5 ADL ranking rule (`last_resort` partition, `u > 0` first, exact `I256`
/// 4-factor cross-multiplication, `account_id` ascending).
#[derive(Debug, Clone, Copy, Default)]
pub struct Adr0014Ranking;

impl AdlRankingPolicy for Adr0014Ranking {
    #[inline]
    fn uses_adr0014_keys(&self) -> bool {
        true
    }

    #[inline]
    fn cmp_priority(
        &self,
        a: &ValidatedAdlCandidate,
        b: &ValidatedAdlCandidate,
    ) -> core::cmp::Ordering {
        let tier_and_group = a
            .raw
            .in_liquidation
            .cmp(&b.raw.in_liquidation)
            .then_with(|| (b.u > 0).cmp(&(a.u > 0)));
        if tier_and_group != core::cmp::Ordering::Equal {
            return tier_and_group;
        }
        // Within the same (last_resort, u > 0) group, compare exact scores via I256 cross-mul.
        let (num_a, den_a, num_b, den_b) = if a.u > 0 {
            (
                i128::from(a.u) * i128::from(a.n),
                i128::from(a.b) * i128::from(a.k),
                i128::from(b.u) * i128::from(b.n),
                i128::from(b.b) * i128::from(b.k),
            )
        } else {
            (
                i128::from(a.u) * i128::from(a.k),
                i128::from(a.b) * i128::from(a.n),
                i128::from(b.u) * i128::from(b.k),
                i128::from(b.b) * i128::from(b.n),
            )
        };
        if let (Some(lhs128), Some(rhs128)) = (num_a.checked_mul(den_b), num_b.checked_mul(den_a)) {
            return rhs128
                .cmp(&lhs128)
                .then_with(|| a.raw.account_id.cmp(&b.raw.account_id));
        }
        let lhs = I256::mul_i128(num_a, den_b);
        let rhs = I256::mul_i128(num_b, den_a);
        // Descending score: compare rhs against lhs.
        rhs.cmp(&lhs)
            .then_with(|| a.raw.account_id.cmp(&b.raw.account_id))
    }
}

#[inline]
pub(crate) const fn is_eligible_counterparty(
    bankrupt_qty_lots: i64,
    bankrupt_account: u64,
    c: CounterpartyCandidate,
) -> bool {
    let opposite = (bankrupt_qty_lots > 0 && c.position_lots < 0)
        || (bankrupt_qty_lots < 0 && c.position_lots > 0);
    opposite && c.account_id != bankrupt_account
}

#[inline]
pub(crate) fn build_adr0014_key(
    c: CounterpartyCandidate,
    cand_idx: u32,
) -> Result<AdlRankingKey, LiquidationError> {
    let v = ValidatedAdlCandidate::try_from_candidate(c)?;
    let pos = v.u > 0;
    let (num, den) = if pos {
        (
            i128::from(v.u) * i128::from(v.n),
            i128::from(v.b) * i128::from(v.k),
        )
    } else {
        (
            i128::from(v.u) * i128::from(v.k),
            i128::from(v.b) * i128::from(v.n),
        )
    };
    Ok(AdlRankingKey {
        tier: (u8::from(v.raw.in_liquidation) << 1) | u8::from(!pos),
        num,
        den,
        account_id: v.raw.account_id,
        cand_idx,
    })
}

#[inline]
pub(crate) fn cmp_adr0014_key(a: &AdlRankingKey, b: &AdlRankingKey) -> core::cmp::Ordering {
    if a.tier != b.tier {
        return a.tier.cmp(&b.tier);
    }
    if let (Some(lhs128), Some(rhs128)) = (a.num.checked_mul(b.den), b.num.checked_mul(a.den)) {
        return rhs128
            .cmp(&lhs128)
            .then_with(|| a.account_id.cmp(&b.account_id));
    }
    let lhs = I256::mul_i128(a.num, b.den);
    let rhs = I256::mul_i128(b.num, a.den);
    rhs.cmp(&lhs).then_with(|| a.account_id.cmp(&b.account_id))
}

pub(crate) fn select_in_geometric_chunks<T, F, G>(
    items: &mut [T],
    mut cmp: F,
    mut on_item: G,
) -> Result<(), LiquidationError>
where
    F: FnMut(&T, &T) -> core::cmp::Ordering,
    G: FnMut(&T) -> Result<bool, LiquidationError>,
{
    let total = items.len();
    let mut cursor = 0_usize;
    let mut chunk = 64_usize;
    while cursor < total {
        let rem = total - cursor;
        let slice = &mut items[cursor..];
        if chunk >= rem / 2 {
            slice.sort_unstable_by(&mut cmp);
            for item in slice.iter() {
                if !on_item(item)? {
                    return Ok(());
                }
            }
            return Ok(());
        }
        slice.select_nth_unstable_by(chunk - 1, &mut cmp);
        slice[..chunk].sort_unstable_by(&mut cmp);
        for item in &slice[..chunk] {
            if !on_item(item)? {
                return Ok(());
            }
        }
        cursor += chunk;
        chunk = chunk.saturating_mul(2);
    }
    Ok(())
}
