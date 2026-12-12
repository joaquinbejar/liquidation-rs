use super::LiquidationError;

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
    /// Emitted closeout intents satisfy [`super::CloseoutTarget`] on the projected state.
    TargetMet,
    /// Emitted closeout intents consumed available liquidity within bounds without yet meeting target.
    PartialCloseout,
    /// Bounded search budget (`max_search_evals`) reached; maps to [`XynthexOutcome::PlanUnavailable`].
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
