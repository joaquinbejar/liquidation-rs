//! Pure stateless account health evaluation and stateful liquidation phase tracking.

use crate::math::{RoundingMode, mul_div_i128};
use crate::types::{
    AccountHealth, AccountSnapshot, CloseOutcome, CloseoutOutcome, CloseoutTarget, InsuranceDraw,
    LiquidationError, LiquidationPhase, TimestampNs, XynthexOutcome,
};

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

/// Configuration for [`LiquidationStateTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MarginCallConfig {
    /// Optional grace window duration in nanoseconds before closeout activates (`None` escalates immediately).
    pub grace_duration_ns: Option<u64>,
    /// Target margin level required to cure out of liquidation (defaults to [`CloseoutTarget::Maintenance`]).
    pub cure_target: CloseoutTarget,
    /// Optional hard maintenance fraction in bps of `maintenance_margin` (`0..=10_000`) below which
    /// any active grace window expires immediately.
    pub hard_mm_bps: Option<u32>,
}

impl Default for MarginCallConfig {
    #[inline]
    fn default() -> Self {
        Self {
            grace_duration_ns: None,
            cure_target: CloseoutTarget::Maintenance,
            hard_mm_bps: None,
        }
    }
}

/// Stateful per-account liquidation phase machine consuming injected [`TimestampNs`] (ADR 0003 §1.B).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LiquidationStateTracker {
    config: MarginCallConfig,
    phase: LiquidationPhase,
    last_health: Option<AccountHealth>,
    last_timestamp: Option<TimestampNs>,
    last_cure_satisfied: bool,
}

impl LiquidationStateTracker {
    /// Creates a new tracker in [`LiquidationPhase::Inactive`].
    #[must_use]
    pub fn new(config: MarginCallConfig) -> Self {
        Self {
            config,
            phase: LiquidationPhase::Inactive,
            last_health: None,
            last_timestamp: None,
            last_cure_satisfied: true,
        }
    }

    /// Current operational liquidation phase.
    #[inline]
    #[must_use]
    pub const fn phase(&self) -> LiquidationPhase {
        self.phase
    }

    /// Most recently assessed [`AccountHealth`].
    #[inline]
    #[must_use]
    pub const fn last_health(&self) -> Option<AccountHealth> {
        self.last_health
    }

    /// Configured cure target.
    #[inline]
    #[must_use]
    pub const fn cure_target(&self) -> CloseoutTarget {
        self.config.cure_target
    }

    /// Updates phase given a confirmed snapshot and monotonic logical timestamp `now`.
    ///
    /// When [`MarginCallConfig::cure_target`] is [`CloseoutTarget::Flat`] and open-position counts
    /// are not supplied explicitly, this infers open positions from `initial_margin > 0 ||
    /// maintenance_margin > 0`. Prefer [`Self::on_snapshot_with_open_positions`] when exact
    /// open-position state is known.
    ///
    /// # Errors
    /// Returns [`LiquidationError::NonMonotonicTimestamp`] if `now < last_timestamp`, or
    /// [`LiquidationError::InvalidParameters`] if `hard_mm_bps > 10_000`.
    pub fn on_snapshot(
        &mut self,
        snapshot: &AccountSnapshot,
        now: TimestampNs,
    ) -> Result<LiquidationPhase, LiquidationError> {
        self.on_snapshot_inner(snapshot, now, None)
    }

    /// Updates phase given a confirmed snapshot, monotonic logical timestamp `now`, and whether
    /// the account currently has any open positions (`has_open_positions` is required to cure
    /// [`CloseoutTarget::Flat`] accurately).
    ///
    /// # Errors
    /// Returns [`LiquidationError::NonMonotonicTimestamp`] if `now < last_timestamp`, or
    /// [`LiquidationError::InvalidParameters`] if `hard_mm_bps > 10_000`.
    pub fn on_snapshot_with_open_positions(
        &mut self,
        snapshot: &AccountSnapshot,
        now: TimestampNs,
        has_open_positions: bool,
    ) -> Result<LiquidationPhase, LiquidationError> {
        self.on_snapshot_inner(snapshot, now, Some(has_open_positions))
    }

    fn on_snapshot_inner(
        &mut self,
        snapshot: &AccountSnapshot,
        now: TimestampNs,
        has_open_positions: Option<bool>,
    ) -> Result<LiquidationPhase, LiquidationError> {
        if let Some(prev_ts) = self.last_timestamp
            && now < prev_ts
        {
            return Err(LiquidationError::NonMonotonicTimestamp {
                previous_ns: prev_ts.0,
                now_ns: now.0,
            });
        }
        if let Some(bps) = self.config.hard_mm_bps
            && bps > 10_000
        {
            return Err(LiquidationError::InvalidParameters(
                "hard_mm_bps must be <= 10_000",
            ));
        }
        self.last_timestamp = Some(now);

        let health = assess_health(snapshot, self.last_health);
        self.last_health = Some(health);

        let is_cured = health == AccountHealth::Healthy
            && match self.config.cure_target {
                CloseoutTarget::Maintenance => true,
                CloseoutTarget::Initial => snapshot.collateral >= snapshot.initial_margin,
                CloseoutTarget::Flat => !has_open_positions
                    .unwrap_or(snapshot.initial_margin > 0 || snapshot.maintenance_margin > 0),
            };
        self.last_cure_satisfied = is_cured;

        if is_cured {
            self.phase = LiquidationPhase::Inactive;
            return Ok(self.phase);
        }

        if health == AccountHealth::Healthy {
            self.phase = match self.phase {
                LiquidationPhase::Inactive | LiquidationPhase::Closed(_) => {
                    LiquidationPhase::Inactive
                }
                LiquidationPhase::MarginCall { since, deadline } => {
                    if now >= deadline {
                        LiquidationPhase::Active
                    } else {
                        LiquidationPhase::MarginCall { since, deadline }
                    }
                }
                LiquidationPhase::AuctionPending {
                    auction_id,
                    deadline,
                } => {
                    if now < deadline {
                        LiquidationPhase::AuctionPending {
                            auction_id,
                            deadline,
                        }
                    } else {
                        LiquidationPhase::Active
                    }
                }
                LiquidationPhase::Active => LiquidationPhase::Active,
                LiquidationPhase::DeficitResolution => LiquidationPhase::DeficitResolution,
            };
            return Ok(self.phase);
        }

        let hard_breach = self.is_hard_breach(snapshot, health)?;
        let stale_marks_only = health == AccountHealth::ReduceOnly
            && !snapshot.marks_known
            && snapshot.cash >= 0
            && snapshot.equity >= 0
            && snapshot.collateral >= snapshot.maintenance_margin;
        self.phase = match self.phase {
            LiquidationPhase::AuctionPending {
                auction_id,
                deadline,
            } if now < deadline => LiquidationPhase::AuctionPending {
                auction_id,
                deadline,
            },
            LiquidationPhase::AuctionPending { .. } | LiquidationPhase::Active => {
                LiquidationPhase::Active
            }
            LiquidationPhase::DeficitResolution => LiquidationPhase::DeficitResolution,
            LiquidationPhase::Closed(CloseOutcome::Uncovered) => {
                LiquidationPhase::Closed(CloseOutcome::Uncovered)
            }
            LiquidationPhase::MarginCall { since, deadline } => {
                if stale_marks_only {
                    LiquidationPhase::MarginCall { since, deadline }
                } else if hard_breach || now >= deadline {
                    LiquidationPhase::Active
                } else {
                    self.phase
                }
            }
            LiquidationPhase::Inactive
            | LiquidationPhase::Closed(
                CloseOutcome::Recovered | CloseOutcome::FlatCovered | CloseOutcome::FlatByAdl,
            ) => {
                if stale_marks_only {
                    LiquidationPhase::Inactive
                } else if hard_breach {
                    LiquidationPhase::Active
                } else if let Some(grace_ns) = self.config.grace_duration_ns {
                    let deadline = TimestampNs(now.0.saturating_add(grace_ns));
                    LiquidationPhase::MarginCall {
                        since: now,
                        deadline,
                    }
                } else {
                    LiquidationPhase::Active
                }
            }
        };
        Ok(self.phase)
    }

    fn is_hard_breach(
        &self,
        snapshot: &AccountSnapshot,
        health: AccountHealth,
    ) -> Result<bool, LiquidationError> {
        if health == AccountHealth::Bankrupt {
            return Ok(true);
        }
        if let Some(hard_bps) = self.config.hard_mm_bps {
            let hard_mm = mul_div_i128(
                snapshot.maintenance_margin,
                i128::from(hard_bps),
                10_000,
                RoundingMode::Up,
            )?;
            return Ok(snapshot.collateral < hard_mm);
        }
        Ok(false)
    }

    /// Transitions into [`LiquidationPhase::AuctionPending`].
    pub const fn on_auction_started(&mut self, auction_id: u64, deadline: TimestampNs) {
        self.phase = LiquidationPhase::AuctionPending {
            auction_id,
            deadline,
        };
    }

    /// Applies the outcome of a Stage-2/3 closeout plan and returns the corresponding Xynthex mapping.
    pub const fn on_closeout_result(
        &mut self,
        outcome: CloseoutOutcome,
        has_open_positions_or_sellable: bool,
        has_deficit: bool,
    ) -> XynthexOutcome {
        match outcome {
            CloseoutOutcome::Recovered if has_deficit => {
                self.phase = LiquidationPhase::DeficitResolution;
                XynthexOutcome::Uncovered
            }
            CloseoutOutcome::Recovered
                if matches!(self.phase, LiquidationPhase::Active)
                    && !self.last_cure_satisfied
                    && has_open_positions_or_sellable =>
            {
                XynthexOutcome::PlanUnavailable
            }
            CloseoutOutcome::Recovered => {
                self.phase = LiquidationPhase::Inactive;
                XynthexOutcome::Recovered
            }
            CloseoutOutcome::MarksUnknown => XynthexOutcome::PlanUnavailable,
            CloseoutOutcome::BudgetExhausted => {
                self.phase = LiquidationPhase::Active;
                XynthexOutcome::PlanUnavailable
            }
            CloseoutOutcome::TargetMet | CloseoutOutcome::PartialCloseout
                if has_open_positions_or_sellable =>
            {
                self.phase = LiquidationPhase::Active;
                XynthexOutcome::Open
            }
            CloseoutOutcome::TargetMet | CloseoutOutcome::PartialCloseout if has_deficit => {
                self.phase = LiquidationPhase::DeficitResolution;
                XynthexOutcome::Uncovered
            }
            CloseoutOutcome::TargetMet | CloseoutOutcome::PartialCloseout => {
                self.phase = LiquidationPhase::Closed(CloseOutcome::Recovered);
                XynthexOutcome::Recovered
            }
            CloseoutOutcome::UnsupportedNonMonotone => {
                self.phase = LiquidationPhase::Active;
                XynthexOutcome::PlanUnavailable
            }
        }
    }

    /// Records a terminal confirmed deficit resolution outcome and returns its Xynthex mapping.
    pub const fn on_deficit_resolved(&mut self, outcome: CloseOutcome) -> XynthexOutcome {
        self.phase = LiquidationPhase::Closed(outcome);
        match outcome {
            CloseOutcome::Recovered => XynthexOutcome::Recovered,
            CloseOutcome::FlatCovered => XynthexOutcome::ClosedCovered,
            CloseOutcome::FlatByAdl => XynthexOutcome::ClosedByAdl,
            CloseOutcome::Uncovered => XynthexOutcome::Uncovered,
        }
    }
}
