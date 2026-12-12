use crate::types::{AccountHealth, AccountSnapshot, InsuranceDraw};

/// Evaluates an account's pure [`AccountHealth`] from its snapshot and previous health state.
///
/// Rules (ADR 0003 §1.A):
/// - Unknown/stale marks (`!snapshot.marks_known`) are **never** [`AccountHealth::Healthy`].
/// - Equality (`collateral == maintenance_margin`) with known marks and `cash >= 0 && equity >= 0`
///   is [`AccountHealth::Healthy`].
/// - [`AccountHealth::Bankrupt`] persists via hysteresis until `marks_known && cash >= 0 &&
///   equity >= 0 && collateral >= maintenance_margin`.
#[inline]
#[must_use]
pub const fn assess_health(
    snapshot: &AccountSnapshot,
    previous: Option<AccountHealth>,
) -> AccountHealth {
    if snapshot.cash < 0
        || snapshot.equity < 0
        || (matches!(previous, Some(AccountHealth::Bankrupt))
            && (!snapshot.marks_known || snapshot.collateral < snapshot.maintenance_margin))
    {
        AccountHealth::Bankrupt
    } else if !snapshot.marks_known || snapshot.collateral < snapshot.maintenance_margin {
        AccountHealth::ReduceOnly
    } else {
        AccountHealth::Healthy
    }
}

/// Computes how much of `shortfall` can be covered by `available_fund`.
///
/// Non-positive inputs are clamped to zero so returned amounts are always non-negative and
/// satisfy `drawn + remaining_shortfall == shortfall.max(0)`.
#[inline]
#[must_use]
pub const fn compute_insurance_draw(shortfall: i128, available_fund: i128) -> InsuranceDraw {
    let shortfall = if shortfall > 0 { shortfall } else { 0 };
    let available = if available_fund > 0 {
        available_fund
    } else {
        0
    };
    let drawn = if shortfall < available {
        shortfall
    } else {
        available
    };
    InsuranceDraw {
        drawn,
        remaining_shortfall: shortfall - drawn,
    }
}
