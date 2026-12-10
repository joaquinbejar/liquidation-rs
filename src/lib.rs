//! Deterministic, sans-I/O liquidation, insurance fund, and auto-deleveraging
//! (ADL) engine for exchanges and trading systems.
//!
//! `liquidation-rs` forbids `unsafe` code, performs no I/O, reads no wall
//! clocks, and uses exact integer arithmetic in its core state transitions so
//! identical inputs produce identical liquidation decisions across platforms.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Account margining mode governing liquidation scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarginMode {
    /// Margin and liquidation are isolated per position.
    Isolated,
    /// Collateral is shared across linear positions in the account.
    Cross,
    /// Risk-offset portfolio margin across correlated instruments.
    Portfolio,
}

/// Liquidation health state of an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccountHealth {
    /// Account meets maintenance margin and has non-negative cash and equity.
    Healthy,
    /// Collateral is below maintenance margin; only risk-reducing actions are permitted.
    ReduceOnly,
    /// Cash or equity is negative, or the account remains under maintenance after prior bankruptcy.
    Bankrupt,
}

/// Target health condition where a stepped liquidation closeout stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseoutTarget {
    /// Stop as soon as collateral reaches maintenance margin and cash is non-negative.
    Maintenance,
    /// Stop once collateral reaches initial margin and cash is non-negative.
    Initial,
    /// Flatten every open position in the account.
    Flat,
}

/// Ordering policy for selecting positions during stepped closeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseoutOrdering {
    /// Close positions with the largest maintenance margin requirement first.
    LargestMaintenance,
    /// Close positions that release the most cash first.
    CashFirst,
    /// Close positions with the lowest estimated execution slippage first.
    LowestSlippage,
    /// Reduce all positions proportionally.
    ProRata,
}

/// Mechanism used to absorb remaining negative equity after closeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeficitResolution {
    /// Draw from the venue insurance fund.
    InsuranceFund,
    /// Allocate remaining deficit to profitable counterparties via auto-deleveraging.
    AutoDeleveraging,
    /// Apply a proportional haircut across winning accounts.
    SocializedLoss,
}

/// Exact integer snapshot of an account's balances and margin requirements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AccountSnapshot {
    /// Cash balance in quote quanta.
    pub cash: i128,
    /// Total account equity in quote quanta.
    pub equity: i128,
    /// Collateral available for margin checks in quote quanta.
    pub collateral: i128,
    /// Total initial margin requirement in quote quanta.
    pub initial_margin: i128,
    /// Total maintenance margin requirement in quote quanta.
    pub maintenance_margin: i128,
}

/// Result of drawing from an insurance fund to cover an account shortfall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InsuranceDraw {
    /// Amount drawn from the insurance fund in quote quanta.
    pub drawn: i128,
    /// Uncovered shortfall remaining after the draw in quote quanta.
    pub remaining_shortfall: i128,
}

/// Side-effect-free action emitted by the liquidation engine for the host venue to execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiquidationIntent {
    /// Cancel all resting orders belonging to the account before closeout.
    CancelRestingOrders,
    /// Submit a privileged closeout order for `qty` units on `instrument_id`.
    ClosePosition {
        /// Target instrument identifier.
        instrument_id: u64,
        /// Quantity to close.
        qty: u64,
    },
    /// Draw `amount` quote quanta from the insurance fund.
    DrawInsurance {
        /// Amount to draw.
        amount: i128,
    },
    /// Trigger auto-deleveraging for the remaining uncovered `shortfall`.
    TriggerAdl {
        /// Remaining shortfall in quote quanta.
        shortfall: i128,
    },
}

/// Evaluates an account's [`AccountHealth`] from its snapshot and previous health state.
///
/// Equality (`collateral == maintenance_margin`) is considered [`AccountHealth::Healthy`]
/// provided `cash >= 0` and `equity >= 0`. Once in [`AccountHealth::Bankrupt`], the account
/// remains [`AccountHealth::Bankrupt`] until `cash >= 0`, `equity >= 0`, and
/// `collateral >= maintenance_margin`.
#[inline]
#[must_use]
pub const fn assess_health(
    snapshot: &AccountSnapshot,
    previous: Option<AccountHealth>,
) -> AccountHealth {
    if snapshot.cash < 0
        || snapshot.equity < 0
        || (matches!(previous, Some(AccountHealth::Bankrupt))
            && snapshot.collateral < snapshot.maintenance_margin)
    {
        AccountHealth::Bankrupt
    } else if snapshot.collateral < snapshot.maintenance_margin {
        AccountHealth::ReduceOnly
    } else {
        AccountHealth::Healthy
    }
}

/// Computes how much of `shortfall` can be covered by `available_fund`.
///
/// Non-positive inputs are clamped to zero so the returned amounts are always non-negative
/// and satisfy `drawn + remaining_shortfall == shortfall.max(0)`.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(cash: i128, equity: i128, collateral: i128, mm: i128) -> AccountSnapshot {
        AccountSnapshot {
            cash,
            equity,
            collateral,
            initial_margin: mm.saturating_mul(2),
            maintenance_margin: mm,
        }
    }

    #[test]
    fn assess_health_boundary_and_states() {
        let exact_boundary = snapshot(100, 100, 50, 50);
        assert_eq!(assess_health(&exact_boundary, None), AccountHealth::Healthy);

        let below_mm = snapshot(100, 100, 49, 50);
        assert_eq!(assess_health(&below_mm, None), AccountHealth::ReduceOnly);

        let negative_cash = snapshot(-1, 100, 100, 50);
        assert_eq!(assess_health(&negative_cash, None), AccountHealth::Bankrupt);

        let negative_equity = snapshot(100, -1, 100, 50);
        assert_eq!(
            assess_health(&negative_equity, None),
            AccountHealth::Bankrupt
        );
    }

    #[test]
    fn assess_health_bankrupt_hysteresis() {
        let still_below_mm = snapshot(0, 10, 40, 50);
        assert_eq!(
            assess_health(&still_below_mm, Some(AccountHealth::Bankrupt)),
            AccountHealth::Bankrupt
        );

        let recovered = snapshot(0, 50, 50, 50);
        assert_eq!(
            assess_health(&recovered, Some(AccountHealth::Bankrupt)),
            AccountHealth::Healthy
        );
    }

    #[test]
    fn insurance_draw_covers_full_partial_empty_and_non_positive() {
        assert_eq!(
            compute_insurance_draw(500, 1_000),
            InsuranceDraw {
                drawn: 500,
                remaining_shortfall: 0,
            }
        );
        assert_eq!(
            compute_insurance_draw(1_000, 300),
            InsuranceDraw {
                drawn: 300,
                remaining_shortfall: 700,
            }
        );
        assert_eq!(
            compute_insurance_draw(500, 0),
            InsuranceDraw {
                drawn: 0,
                remaining_shortfall: 500,
            }
        );
        assert_eq!(
            compute_insurance_draw(-50, 1_000),
            InsuranceDraw {
                drawn: 0,
                remaining_shortfall: 0,
            }
        );
        assert_eq!(
            compute_insurance_draw(500, -100),
            InsuranceDraw {
                drawn: 0,
                remaining_shortfall: 500,
            }
        );
    }
}
