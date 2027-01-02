use super::{LiquidationError, PlanPreconditionField};

/// Canonical 1:1 mapping target to Xynthex ADR 0014 `Outcome` variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum XynthexOutcome {
    /// Account recovered to healthy.
    Recovered,
    /// Liquidation remains open (open positions or sellable spot collateral remaining).
    Open,
    /// Account flattened and covered by insurance draw.
    ClosedCovered,
    /// Account flattened and deficit absorbed completely by ADL.
    ClosedByAdl,
    /// Deficit could not be covered fully.
    Uncovered,
    /// Bounded search exhausted `max_search_evals` without finding a curing closeout.
    PlanUnavailable,
}

/// Outcome of planning a single account's Stage 2/3 closeout pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CloseoutOutcome {
    /// Account was already `Healthy` under the target; no closeout needed.
    Recovered,
    /// The projected state satisfies [`super::CloseoutTarget`]. There are no intents when the model
    /// margin already satisfied it before closeout. If the search budget (`max_search_evals`) ran out,
    /// the plan uses the smallest close already verified, which may be more than the minimum.
    TargetMet,
    /// Emitted closeout intents consumed available liquidity within bounds without yet meeting target, or
    /// the search budget ran out after orders on earlier levels were already emitted.
    PartialCloseout,
    /// Search budget (`max_search_evals`) ran out with no verified close that meets the target and no
    /// order on an earlier level; maps to [`XynthexOutcome::PlanUnavailable`].
    BudgetExhausted,
    /// Monotone bisection required where [`crate::traits::MarginModel::monotone_domain`] returned `NotGuaranteed`
    /// and non-monotone fallback search is disabled.
    UnsupportedNonMonotone,
    /// Marks are unknown (`!marks_known`) for a margin-based target (`Maintenance` or `Initial`);
    /// no intents emitted and maps to [`XynthexOutcome::PlanUnavailable`].
    MarksUnknown,
}

/// Outcome of a bounded monotone search over discrete lots or index ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SearchResult {
    /// Minimal lot count / tick satisfying the predicate.
    Found(u64),
    /// Verified monotonically at the upper endpoint that no crossing exists in the interval.
    NoCrossingProven,
    /// Exhausted `max_search_evals` before converging.
    BudgetExhausted,
}

/// Confirmed-ledger preconditions attached to every emitted plan (ADR 0001 §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PlanHeader {
    /// Unique identifier for this generated plan (used with `intent_id` for host idempotency).
    pub plan_id: u64,
    /// Account identifier this plan applies to.
    pub account_id: u64,
    /// Confirmed ledger sequence number of the input snapshot.
    pub expected_confirmed_seq: u64,
    /// Open resting order count expected at planning time.
    pub expected_open_orders: u32,
    /// Deterministic digest of open positions expected at planning time.
    pub expected_position_digest: u64,
}

impl PlanHeader {
    /// Validates that the host's confirmed sequence still matches `expected_confirmed_seq`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::StalePlan`] if `actual_confirmed_seq != self.expected_confirmed_seq`.
    #[inline]
    pub const fn validate_confirmed_seq(
        &self,
        actual_confirmed_seq: u64,
    ) -> Result<(), LiquidationError> {
        if self.expected_confirmed_seq == actual_confirmed_seq {
            Ok(())
        } else {
            Err(LiquidationError::StalePlan {
                expected_seq: self.expected_confirmed_seq,
                actual_seq: actual_confirmed_seq,
            })
        }
    }

    /// Validates all confirmed-ledger preconditions recorded in this [`PlanHeader`].
    ///
    /// Checks preconditions in deterministic order: `account_id`, `expected_confirmed_seq`,
    /// `expected_open_orders`, and `expected_position_digest`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::StalePlan`] if `actual_confirmed_seq != self.expected_confirmed_seq`,
    /// or [`LiquidationError::PlanPreconditionMismatch`] if `actual_account_id`,
    /// `actual_open_orders`, or `actual_position_digest` does not match the header.
    #[inline]
    pub const fn validate(
        &self,
        actual_account_id: u64,
        actual_confirmed_seq: u64,
        actual_open_orders: u32,
        actual_position_digest: u64,
    ) -> Result<(), LiquidationError> {
        if actual_account_id != self.account_id {
            return Err(LiquidationError::PlanPreconditionMismatch {
                field: PlanPreconditionField::AccountId,
                expected: self.account_id,
                actual: actual_account_id,
            });
        }
        if actual_confirmed_seq != self.expected_confirmed_seq {
            return Err(LiquidationError::StalePlan {
                expected_seq: self.expected_confirmed_seq,
                actual_seq: actual_confirmed_seq,
            });
        }
        if actual_open_orders != self.expected_open_orders {
            return Err(LiquidationError::PlanPreconditionMismatch {
                field: PlanPreconditionField::OpenOrders,
                expected: self.expected_open_orders as u64,
                actual: actual_open_orders as u64,
            });
        }
        if actual_position_digest != self.expected_position_digest {
            return Err(LiquidationError::PlanPreconditionMismatch {
                field: PlanPreconditionField::PositionDigest,
                expected: self.expected_position_digest,
                actual: actual_position_digest,
            });
        }
        Ok(())
    }
}

/// Result of drawing from an insurance fund to cover an account shortfall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InsuranceDraw {
    /// Amount drawn from the insurance fund in quote quanta.
    pub drawn: i128,
    /// Uncovered shortfall remaining after the draw in quote quanta.
    pub remaining_shortfall: i128,
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: PlanHeader = PlanHeader {
        plan_id: 99,
        account_id: 42,
        expected_confirmed_seq: 100,
        expected_open_orders: 3,
        expected_position_digest: 0xDEAD_BEEF_CAFE_BABE,
    };

    #[test]
    fn plan_header_validate_matches_all_fields() {
        assert_eq!(HEADER.validate(42, 100, 3, 0xDEAD_BEEF_CAFE_BABE), Ok(()));
        assert_eq!(HEADER.validate_confirmed_seq(100), Ok(()));
    }

    #[test]
    fn plan_header_validate_individual_mismatches() {
        assert_eq!(
            HEADER.validate(43, 100, 3, 0xDEAD_BEEF_CAFE_BABE),
            Err(LiquidationError::PlanPreconditionMismatch {
                field: PlanPreconditionField::AccountId,
                expected: 42,
                actual: 43,
            })
        );
        assert_eq!(
            HEADER.validate(42, 101, 3, 0xDEAD_BEEF_CAFE_BABE),
            Err(LiquidationError::StalePlan {
                expected_seq: 100,
                actual_seq: 101,
            })
        );
        assert_eq!(
            HEADER.validate(42, 100, 5, 0xDEAD_BEEF_CAFE_BABE),
            Err(LiquidationError::PlanPreconditionMismatch {
                field: PlanPreconditionField::OpenOrders,
                expected: 3,
                actual: 5,
            })
        );
        assert_eq!(
            HEADER.validate(42, 100, 3, 0x1234),
            Err(LiquidationError::PlanPreconditionMismatch {
                field: PlanPreconditionField::PositionDigest,
                expected: 0xDEAD_BEEF_CAFE_BABE,
                actual: 0x1234,
            })
        );
    }

    #[test]
    fn plan_header_validate_priority_order_on_multiple_mismatches() {
        // 1. AccountId beats StalePlan, OpenOrders, and PositionDigest.
        assert_eq!(
            HEADER.validate(1, 2, 9, 999),
            Err(LiquidationError::PlanPreconditionMismatch {
                field: PlanPreconditionField::AccountId,
                expected: 42,
                actual: 1,
            })
        );
        // 2. StalePlan beats OpenOrders and PositionDigest when AccountId matches.
        assert_eq!(
            HEADER.validate(42, 2, 9, 999),
            Err(LiquidationError::StalePlan {
                expected_seq: 100,
                actual_seq: 2,
            })
        );
        // 3. OpenOrders beats PositionDigest when AccountId and confirmed_seq match.
        assert_eq!(
            HEADER.validate(42, 100, 9, 999),
            Err(LiquidationError::PlanPreconditionMismatch {
                field: PlanPreconditionField::OpenOrders,
                expected: 3,
                actual: 9,
            })
        );
    }
}
