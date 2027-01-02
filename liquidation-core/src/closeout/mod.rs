//! Stage-1 batch cancellation & Stage-3 deterministic closeout planning (ADR 0004).

mod affine;
mod pro_rata;
mod ranking;
mod search;

#[cfg(test)]
mod tests;

use crate::health::assess_health;
use crate::math::{RoundingMode, U256, ceil_to_tick, floor_to_tick, mul_div_i128};
use crate::scratch::{BookDepthCursor, CloseSide, LiquidationScratch, RankedCloseCandidate};
use crate::traits::{BookLiquidityView, MarginModel};
use crate::types::{
    AccountHealth, AccountSnapshot, CloseTimeInForce, CloseoutOrdering, CloseoutOutcome,
    CloseoutTarget, LiquidationError, LiquidationIntent, LiquidationPhase, PlanHeader,
    PositionSnapshot, ReferencePriceMode, position_digest,
};
use crate::waterfall::{CollateralPriority, plan_collateral_waterfall};

use pro_rata::run_pro_rata_portfolio;
use search::run_stepped_sweep;

/// Closeout execution policy selected for Stage 3 (ADR 0004 §1 Stage 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CloseoutPolicy {
    /// Minimum lot sweep across ranked positions until `target` is satisfied.
    SteppedBookSweep {
        /// Deterministic position ordering rule.
        ordering: CloseoutOrdering,
        /// Target health/margin condition to stop at.
        target: CloseoutTarget,
    },
    /// Liquidates 100% of open positions within slippage & level caps.
    FullFlatten,
    /// Scales every open position proportionally toward zero on its discrete lot grid.
    ProRataPortfolio {
        /// Target health/margin condition to satisfy.
        target: CloseoutTarget,
        /// Number of uniform grid steps to evaluate when `monotone_domain` returns `NotGuaranteed`
        /// and `allow_non_monotone_fallback` is `true`.
        non_monotone_grid_steps: u32,
    },
    /// Launches a stateless Dutch auction (`duration_ns > 0` validated).
    StartDutchAuction {
        /// Host-assigned auction identifier.
        auction_id: u64,
        /// Starting reserve price in ticks.
        reserve_price_ticks: u128,
        /// Auction duration in nanoseconds (`> 0`).
        duration_ns: u64,
    },
    /// Transfers a distressed portfolio to an external backstop pool.
    TransferToBackstop {
        /// Backstop pool identifier.
        backstop_pool_id: u64,
    },
}

/// Configuration for Stage-2 collateral waterfall and Stage-3 closeout planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CloseoutConfig {
    /// Selected Stage-3 closeout strategy.
    pub policy: CloseoutPolicy,
    /// Reference price used to compute inward tick-rounded slippage bounds (`Index` default).
    pub reference_mode: ReferencePriceMode,
    /// Maximum allowed slippage numerator (`max_slippage = num / den`).
    pub max_slippage_num: u128,
    /// Slippage denominator (`>= 1`, `num < den`).
    pub max_slippage_den: u128,
    /// Maximum order book price levels swept per instrument.
    pub max_levels: usize,
    /// Taker fee numerator (`>= 0`).
    pub taker_fee_num: i128,
    /// Taker fee denominator (`>= 1`).
    pub taker_fee_den: i128,
    /// Maximum bounded search evaluations (`>= 1`). When they run out before the search ends, the plan is:
    /// - [`CloseoutOutcome::TargetMet`] with the smallest close already verified to meet the target, if
    ///   there is one. It may close more lots than the minimum.
    /// - [`CloseoutOutcome::PartialCloseout`] if there is none, but orders on earlier levels were
    ///   already emitted.
    /// - [`CloseoutOutcome::BudgetExhausted`] otherwise.
    ///
    /// A `TargetMet` plan with [`CloseoutPlan::evals_used`] equal to this limit may not be minimal:
    /// plan again with a higher limit to check.
    pub max_search_evals: u32,
    /// When `false` (strict monotone mode), any `NotGuaranteed` monotonicity check returns
    /// [`CloseoutOutcome::UnsupportedNonMonotone`]; when `true`, runs a bounded non-monotone search
    /// without discarding sub-intervals.
    pub allow_non_monotone_fallback: bool,
    /// Optional time-in-force qualifier emitted on close orders (`Ioc` default).
    pub tif: CloseTimeInForce,
}

/// Immutable output summary and confirmed-ledger preconditions returned by [`plan_closeout_with_scratch`].
///
/// Contains projected post-close figures only; actual insurance draws / ADL run strictly in Phase B
/// against a confirmed post-execution snapshot (ADR 0001 §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CloseoutPlan {
    /// Stale-plan & host idempotency header.
    pub header: PlanHeader,
    /// Projected closeout outcome.
    pub outcome: CloseoutOutcome,
    /// Number of intents written into [`LiquidationScratch::intents_buf`].
    pub intents_count: usize,
    /// Projected post-close cash balance in quote quanta.
    pub projected_cash: i128,
    /// Projected post-close collateral in quote quanta.
    pub projected_collateral: i128,
    /// Projected remaining shortfall `max(0, -projected_equity)` in quote quanta (advisory only).
    pub projected_deficit: i128,
    /// Number of positions projected to remain open after emitted intents.
    pub projected_remaining_positions: usize,
    /// Number of search evaluations consumed. If it equals [`CloseoutConfig::max_search_evals`], a
    /// [`CloseoutOutcome::TargetMet`] plan may close more lots than the minimum.
    pub evals_used: u32,
}

/// **Phase 1 ONLY**: Emits global `CancelRestingOrders` intents for all due accounts in deterministic
/// ascending `AccountId` order and returns the ordered due-account queue (`ADR 0004 §1`, `Claude L2-1`).
///
/// Phase 2 (`plan_closeout_with_scratch`) MUST be called per account sequentially by the host against
/// the real confirmed ledger and post-execution book after executing each preceding account's pass.
///
/// # Errors
/// Returns [`LiquidationError::ArithmeticOverflow`] if assigning sequential intent identifiers starting
/// at `start_intent_id` across the deduplicated due accounts overflows `u64`. When this occurs, both
/// `scratch.due_accounts_buf` and `scratch.intents_buf` are left empty.
pub fn plan_batch_with_scratch<'a>(
    due_accounts: &[u64],
    start_intent_id: u64,
    scratch: &'a mut LiquidationScratch,
) -> Result<&'a [u64], LiquidationError> {
    scratch.due_accounts_buf.clear();
    scratch.intents_buf.clear();

    scratch.due_accounts_buf.extend_from_slice(due_accounts);
    scratch.due_accounts_buf.sort_unstable();
    scratch.due_accounts_buf.dedup();

    if let Some(last_offset) = scratch.due_accounts_buf.len().checked_sub(1) {
        let overflows = u64::try_from(last_offset)
            .ok()
            .and_then(|offset| start_intent_id.checked_add(offset))
            .is_none();
        if overflows {
            scratch.due_accounts_buf.clear();
            return Err(LiquidationError::ArithmeticOverflow);
        }
    }

    for (idx, &account) in scratch.due_accounts_buf.iter().enumerate() {
        // Cannot fail: `idx <= last_offset`, which is bounded by the pre-check above.
        let intent_id = start_intent_id + idx as u64;
        scratch
            .intents_buf
            .push(LiquidationIntent::CancelRestingOrders { intent_id, account });
    }
    Ok(&scratch.due_accounts_buf)
}

/// Evaluates Stage 2 (collateral waterfall) and Stage 3 (position closeout) for **one** account on its
/// confirmed ledger snapshot and real opposite-side book liquidity, reusing `scratch` with zero heap
/// allocations after warm-up on native [`MarginModel`]s.
///
/// This phase-free entry point treats the account as not bound to an episode phase (`phase = None`),
/// which behaves identically to [`LiquidationPhase::Inactive`]:
/// - Any [`AccountHealth::Healthy`] account with non-negative equity immediately returns
///   [`CloseoutOutcome::Recovered`] with zero intents and zero [`MarginModel::margin_for`] calls for
///   **every** target ([`CloseoutTarget::Maintenance`], [`CloseoutTarget::Initial`], and
///   [`CloseoutTarget::Flat`]).
/// - Hosts continuing an active liquidation episode down to [`CloseoutTarget::Initial`] or
///   [`CloseoutTarget::Flat`] after an account becomes [`AccountHealth::Healthy`] must call
///   [`plan_closeout_for_phase_with_scratch`] with [`LiquidationPhase::Active`].
///
/// Stage-2 spot collateral sale intents (if any) are committed before Stage 3 begins. Consequently, if
/// Stage 3 later returns [`CloseoutOutcome::UnsupportedNonMonotone`] or [`CloseoutOutcome::BudgetExhausted`]
/// (when no Stage-3 close orders were emitted before exhausting `max_search_evals`), any Stage-2 intents
/// and their projections survive in `scratch.intents_buf` and the returned [`CloseoutPlan`]. If Stage 3
/// already emitted close orders on earlier levels and exhausts `max_search_evals` during fallback on a
/// later level, those Stage-3 intents are preserved and [`CloseoutOutcome::PartialCloseout`] is returned.
///
/// # Target already met
///
/// For margin-based targets, the requirement comes from `model`, not from the margin fields of
/// `snapshot`. If the account is not [`CloseoutOutcome::Recovered`] by the rule above, but marks are
/// known, `cash >= 0`, and `collateral` covers the model requirement, the plan is
/// [`CloseoutOutcome::TargetMet`] with zero intents, whether or not `collateral_priorities` is empty.
/// [`CloseoutPolicy::StartDutchAuction`] and [`CloseoutPolicy::TransferToBackstop`] use the
/// [`CloseoutTarget::Maintenance`] requirement. [`CloseoutTarget::Flat`] is met only when no position
/// is open.
///
/// An account can be unhealthy by its snapshot and still get this result: for example, when
/// `snapshot.maintenance_margin` is above the model margin, or when `equity` is negative while
/// `collateral` is not. Planning again with the same inputs returns the same plan, so the host must
/// not replan in a loop: it should refresh the snapshot, with margins from the same model, first.
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] on invalid `CloseoutConfig` (including `duration_ns == 0`,
/// `SteppedBookSweep` with `CloseoutOrdering::ProRata`, and `ProRataPortfolio` with
/// `allow_non_monotone_fallback` enabled and `non_monotone_grid_steps > max_search_evals` for
/// non-`Flat` targets),
/// [`LiquidationError::MarginModel`] if the margin model returns a failure (never masked as `BudgetExhausted`),
/// or [`LiquidationError::ArithmeticOverflow`].
///
/// On any error `scratch.intents_buf` is left empty: neither partial intents nor intents from an earlier
/// plan remain in it.
#[allow(clippy::too_many_arguments)]
pub fn plan_closeout_with_scratch<M, B>(
    plan_id: u64,
    account_id: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    snapshot: &AccountSnapshot,
    previous_health: Option<AccountHealth>,
    positions: &[PositionSnapshot],
    collateral_priorities: &[CollateralPriority],
    config: &CloseoutConfig,
    model: &M,
    book: &B,
    scratch: &mut LiquidationScratch,
) -> Result<CloseoutPlan, LiquidationError>
where
    M: MarginModel + ?Sized,
    B: BookLiquidityView + ?Sized,
{
    plan_closeout_inner(
        plan_id,
        account_id,
        confirmed_seq,
        open_orders_count,
        snapshot,
        previous_health,
        None,
        positions,
        collateral_priorities,
        config,
        model,
        book,
        scratch,
    )
    .inspect_err(|_| scratch.intents_buf.clear())
}

/// Phase-aware variant of [`plan_closeout_with_scratch`] that honors [`LiquidationPhase`] when
/// evaluating [`AccountHealth::Healthy`] accounts with non-negative equity and stale-mark snapshots:
/// - In [`LiquidationPhase::Active`] with [`CloseoutTarget::Flat`], open positions continue to be
///   flattened even after the account becomes [`AccountHealth::Healthy`].
/// - In [`LiquidationPhase::Active`] with [`CloseoutTarget::Initial`], closeout continues sizing to
///   initial margin whenever collateral is below initial margin.
/// - In [`LiquidationPhase::Inactive`] (or any non-[`LiquidationPhase::Active`] phase, matching `None`
///   in [`plan_closeout_with_scratch`]), an [`AccountHealth::Healthy`] account with non-negative equity
///   immediately returns [`CloseoutOutcome::Recovered`] with zero intents—even for
///   [`CloseoutTarget::Initial`] when collateral is below initial margin or for [`CloseoutTarget::Flat`]
///   with open positions—so an account above maintenance that is not in an active liquidation episode
///   does not start closing.
/// - When `!snapshot.marks_known` while `cash >= 0 && equity >= 0 && collateral >= maintenance_margin`
///   and phase is not [`LiquidationPhase::Active`], returns [`CloseoutOutcome::MarksUnknown`] with zero
///   intents across all policies/targets.
///
/// An account whose margin-based target is already met by the model margin gets no intents in any
/// phase: see "Target already met" in [`plan_closeout_with_scratch`].
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] on invalid `CloseoutConfig` (including `duration_ns == 0`,
/// `SteppedBookSweep` with `CloseoutOrdering::ProRata`, and `ProRataPortfolio` with
/// `allow_non_monotone_fallback` enabled and `non_monotone_grid_steps > max_search_evals` for
/// non-`Flat` targets),
/// [`LiquidationError::MarginModel`] if the margin model returns a failure (never masked as `BudgetExhausted`),
/// or [`LiquidationError::ArithmeticOverflow`].
///
/// On any error `scratch.intents_buf` is left empty: neither partial intents nor intents from an earlier
/// plan remain in it.
#[allow(clippy::too_many_arguments)]
pub fn plan_closeout_for_phase_with_scratch<M, B>(
    plan_id: u64,
    account_id: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    snapshot: &AccountSnapshot,
    previous_health: Option<AccountHealth>,
    phase: LiquidationPhase,
    positions: &[PositionSnapshot],
    collateral_priorities: &[CollateralPriority],
    config: &CloseoutConfig,
    model: &M,
    book: &B,
    scratch: &mut LiquidationScratch,
) -> Result<CloseoutPlan, LiquidationError>
where
    M: MarginModel + ?Sized,
    B: BookLiquidityView + ?Sized,
{
    plan_closeout_inner(
        plan_id,
        account_id,
        confirmed_seq,
        open_orders_count,
        snapshot,
        previous_health,
        Some(phase),
        positions,
        collateral_priorities,
        config,
        model,
        book,
        scratch,
    )
    .inspect_err(|_| scratch.intents_buf.clear())
}

/// Shared body of both closeout entry points. May leave partial intents in `scratch.intents_buf` on
/// error: the entry points clear them.
#[allow(clippy::too_many_arguments)]
fn plan_closeout_inner<M, B>(
    plan_id: u64,
    account_id: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    snapshot: &AccountSnapshot,
    previous_health: Option<AccountHealth>,
    phase: Option<LiquidationPhase>,
    positions: &[PositionSnapshot],
    collateral_priorities: &[CollateralPriority],
    config: &CloseoutConfig,
    model: &M,
    book: &B,
    scratch: &mut LiquidationScratch,
) -> Result<CloseoutPlan, LiquidationError>
where
    M: MarginModel + ?Sized,
    B: BookLiquidityView + ?Sized,
{
    validate_config(config)?;
    scratch.positions_buf.clear();
    scratch.ranked_buf.clear();
    scratch.intents_buf.clear();
    scratch.saved_qty_buf.clear();
    init_depth_cursors(scratch);
    scratch.pro_rata_legs_buf.clear();
    scratch.pro_rata_levels_buf.clear();
    scratch.pro_rata_contexts_buf.clear();
    scratch.depth_cursors_buf.clear();

    let header = PlanHeader {
        plan_id,
        account_id,
        expected_confirmed_seq: confirmed_seq,
        expected_open_orders: open_orders_count,
        expected_position_digest: position_digest(positions),
    };

    let health = assess_health(snapshot, previous_health);
    let target = policy_target(config.policy);
    let open_count = count_open(positions);

    let active_flat_needs_closeout = matches!(phase, Some(LiquidationPhase::Active))
        && target == CloseoutTarget::Flat
        && open_count > 0;
    let initial_needs_closeout = target == CloseoutTarget::Initial
        && snapshot.collateral < snapshot.initial_margin
        && matches!(phase, Some(LiquidationPhase::Active));
    if health == AccountHealth::Healthy
        && snapshot.equity >= 0
        && !active_flat_needs_closeout
        && !initial_needs_closeout
    {
        return Ok(CloseoutPlan {
            header,
            outcome: CloseoutOutcome::Recovered,
            intents_count: 0,
            projected_cash: snapshot.cash,
            projected_collateral: snapshot.collateral,
            projected_deficit: 0,
            projected_remaining_positions: open_count,
            evals_used: 0,
        });
    }
    if !snapshot.marks_known
        && snapshot.cash >= 0
        && snapshot.equity >= 0
        && snapshot.collateral >= snapshot.maintenance_margin
        && !matches!(phase, Some(LiquidationPhase::Active))
    {
        return Ok(CloseoutPlan {
            header,
            outcome: CloseoutOutcome::MarksUnknown,
            intents_count: 0,
            projected_cash: snapshot.cash,
            projected_collateral: snapshot.collateral,
            projected_deficit: 0,
            projected_remaining_positions: open_count,
            evals_used: 0,
        });
    }
    let (init_im, init_mm) = if snapshot.marks_known && target != CloseoutTarget::Flat {
        model.margin_for(positions)?
    } else {
        (0_i128, 0_i128)
    };
    if health == AccountHealth::Healthy
        && snapshot.equity >= 0
        && target == CloseoutTarget::Initial
        && snapshot.collateral >= init_im
    {
        return Ok(CloseoutPlan {
            header,
            outcome: CloseoutOutcome::Recovered,
            intents_count: 0,
            projected_cash: snapshot.cash,
            projected_collateral: snapshot.collateral,
            projected_deficit: 0,
            projected_remaining_positions: open_count,
            evals_used: 0,
        });
    }
    let target_already_met = is_target_met(
        snapshot.cash,
        snapshot.collateral,
        init_im,
        init_mm,
        snapshot.marks_known,
        positions,
        target,
    );
    // A met margin target leaves no cash or margin gap, so neither stage has work to do. A met
    // `Flat` target can still have a cash deficit that Stage 2 covers by selling collateral.
    if target_already_met
        && (target != CloseoutTarget::Flat
            || collateral_priorities.is_empty()
            || config.max_levels == 0)
    {
        return Ok(CloseoutPlan {
            header,
            outcome: CloseoutOutcome::TargetMet,
            intents_count: 0,
            projected_cash: snapshot.cash,
            projected_collateral: snapshot.collateral,
            projected_deficit: snapshot.equity.saturating_neg().max(0),
            projected_remaining_positions: open_count,
            evals_used: 0,
        });
    }

    scratch.positions_buf.extend_from_slice(positions);

    let mut proj_cash = snapshot.cash;
    let mut proj_collateral = snapshot.collateral;
    let mut proj_equity = snapshot.equity;
    let mut next_intent_id = 1_u64;

    // Stage 2: Collateral Waterfall (spot/non-credited collateral before derivative closeouts).
    if !collateral_priorities.is_empty() && config.max_levels > 0 {
        let mm_gap = if snapshot.marks_known {
            let target_req = margin_for_target(init_im, init_mm, target);
            target_req.saturating_sub(proj_collateral).max(0)
        } else {
            0
        };
        let cash_gap = proj_cash.saturating_neg().max(0);
        let wf = plan_collateral_waterfall(
            account_id,
            collateral_priorities,
            book,
            mm_gap,
            cash_gap,
            config.max_levels,
            config.taker_fee_num,
            config.taker_fee_den,
            &mut next_intent_id,
            &mut scratch.intents_buf,
        )?;
        proj_cash = proj_cash
            .checked_add(wf.net_cash_proceeds)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        proj_collateral = proj_collateral
            .checked_add(wf.net_collateral_gain)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        proj_equity = proj_equity
            .checked_add(wf.net_collateral_gain)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        if is_target_met(
            proj_cash,
            proj_collateral,
            init_im,
            init_mm,
            snapshot.marks_known,
            &scratch.positions_buf,
            target,
        ) {
            return Ok(CloseoutPlan {
                header,
                outcome: CloseoutOutcome::TargetMet,
                intents_count: scratch.intents_buf.len(),
                projected_cash: proj_cash,
                projected_collateral: proj_collateral,
                projected_deficit: proj_equity.saturating_neg().max(0),
                projected_remaining_positions: count_open(&scratch.positions_buf),
                evals_used: 0,
            });
        }
    }

    let mut evals_used = 0_u32;
    let mut base_snap = *snapshot;
    base_snap.cash = proj_cash;
    base_snap.collateral = proj_collateral;
    base_snap.equity = proj_equity;

    let remaining_open = count_open(&scratch.positions_buf);
    let outcome = match config.policy {
        CloseoutPolicy::StartDutchAuction {
            auction_id,
            reserve_price_ticks,
            duration_ns,
        } => {
            if !snapshot.marks_known
                && !(proj_cash < 0
                    || proj_equity < 0
                    || matches!(phase, Some(LiquidationPhase::Active)))
            {
                if scratch.intents_buf.is_empty() {
                    CloseoutOutcome::MarksUnknown
                } else {
                    CloseoutOutcome::PartialCloseout
                }
            } else {
                if remaining_open > 0 {
                    scratch.intents_buf.push(LiquidationIntent::StartAuction {
                        intent_id: next_intent_id,
                        account: account_id,
                        auction_id,
                        reserve_price_ticks,
                        duration_ns,
                    });
                }
                CloseoutOutcome::PartialCloseout
            }
        }
        CloseoutPolicy::TransferToBackstop { backstop_pool_id } => {
            if !snapshot.marks_known
                && !(proj_cash < 0
                    || proj_equity < 0
                    || matches!(phase, Some(LiquidationPhase::Active)))
            {
                if scratch.intents_buf.is_empty() {
                    CloseoutOutcome::MarksUnknown
                } else {
                    CloseoutOutcome::PartialCloseout
                }
            } else {
                if remaining_open > 0 {
                    scratch
                        .intents_buf
                        .push(LiquidationIntent::TransferToBackstop {
                            intent_id: next_intent_id,
                            account: account_id,
                            backstop_pool_id,
                        });
                }
                CloseoutOutcome::PartialCloseout
            }
        }
        CloseoutPolicy::FullFlatten => run_full_flatten(
            account_id,
            config,
            book,
            &mut proj_cash,
            &mut proj_collateral,
            &mut proj_equity,
            &mut next_intent_id,
            scratch,
        )?,
        CloseoutPolicy::SteppedBookSweep { ordering, target } => {
            if !snapshot.marks_known && target != CloseoutTarget::Flat {
                if scratch.intents_buf.is_empty() {
                    CloseoutOutcome::MarksUnknown
                } else {
                    CloseoutOutcome::PartialCloseout
                }
            } else {
                run_stepped_sweep(
                    account_id,
                    ordering,
                    target,
                    init_im,
                    init_mm,
                    &base_snap,
                    config,
                    model,
                    book,
                    &mut proj_cash,
                    &mut proj_collateral,
                    &mut proj_equity,
                    &mut next_intent_id,
                    &mut evals_used,
                    scratch,
                )?
            }
        }
        CloseoutPolicy::ProRataPortfolio {
            target,
            non_monotone_grid_steps,
        } => {
            if !snapshot.marks_known && target != CloseoutTarget::Flat {
                if scratch.intents_buf.is_empty() {
                    CloseoutOutcome::MarksUnknown
                } else {
                    CloseoutOutcome::PartialCloseout
                }
            } else {
                run_pro_rata_portfolio(
                    account_id,
                    target,
                    non_monotone_grid_steps,
                    &base_snap,
                    config,
                    model,
                    book,
                    &mut proj_cash,
                    &mut proj_collateral,
                    &mut proj_equity,
                    &mut next_intent_id,
                    &mut evals_used,
                    scratch,
                )?
            }
        }
    };

    Ok(CloseoutPlan {
        header,
        outcome,
        intents_count: scratch.intents_buf.len(),
        projected_cash: proj_cash,
        projected_collateral: proj_collateral,
        projected_deficit: proj_equity.saturating_neg().max(0),
        projected_remaining_positions: count_open(&scratch.positions_buf),
        evals_used,
    })
}

const fn validate_config(cfg: &CloseoutConfig) -> Result<(), LiquidationError> {
    if cfg.max_slippage_den == 0 || cfg.max_slippage_num >= cfg.max_slippage_den {
        return Err(LiquidationError::InvalidParameters(
            "max_slippage must lie in [0, 1)",
        ));
    }
    if cfg.taker_fee_den <= 0 || cfg.taker_fee_num < 0 || cfg.taker_fee_num >= cfg.taker_fee_den {
        return Err(LiquidationError::InvalidParameters(
            "taker fee rate must lie in [0, 1)",
        ));
    }
    if cfg.max_search_evals == 0 {
        return Err(LiquidationError::InvalidParameters(
            "max_search_evals must be positive",
        ));
    }
    if let CloseoutPolicy::StartDutchAuction { duration_ns, .. } = cfg.policy
        && duration_ns == 0
    {
        return Err(LiquidationError::InvalidParameters(
            "Dutch auction duration_ns must be positive",
        ));
    }
    if let CloseoutPolicy::SteppedBookSweep {
        ordering: CloseoutOrdering::ProRata,
        ..
    } = cfg.policy
    {
        return Err(LiquidationError::InvalidParameters(
            "CloseoutOrdering::ProRata is unsupported for SteppedBookSweep; use CloseoutPolicy::ProRataPortfolio",
        ));
    }
    if let CloseoutPolicy::ProRataPortfolio {
        target,
        non_monotone_grid_steps,
    } = cfg.policy
        && cfg.allow_non_monotone_fallback
        && !matches!(target, CloseoutTarget::Flat)
    {
        let effective_steps = if non_monotone_grid_steps == 0 {
            1
        } else {
            non_monotone_grid_steps
        };
        if effective_steps > cfg.max_search_evals {
            return Err(LiquidationError::InvalidParameters(
                "non_monotone_grid_steps must not exceed max_search_evals when fallback is enabled",
            ));
        }
    }
    Ok(())
}

#[inline]
const fn policy_target(policy: CloseoutPolicy) -> CloseoutTarget {
    match policy {
        CloseoutPolicy::SteppedBookSweep { target, .. }
        | CloseoutPolicy::ProRataPortfolio { target, .. } => target,
        CloseoutPolicy::FullFlatten => CloseoutTarget::Flat,
        CloseoutPolicy::StartDutchAuction { .. } | CloseoutPolicy::TransferToBackstop { .. } => {
            CloseoutTarget::Maintenance
        }
    }
}

#[inline]
const fn margin_for_target(im: i128, mm: i128, target: CloseoutTarget) -> i128 {
    match target {
        CloseoutTarget::Maintenance => mm,
        CloseoutTarget::Initial => im,
        CloseoutTarget::Flat => 0,
    }
}

#[inline]
pub(super) fn count_open(positions: &[PositionSnapshot]) -> usize {
    positions.iter().filter(|p| p.quantity_lots != 0).count()
}

#[inline]
pub(super) fn is_target_met(
    cash: i128,
    collateral: i128,
    im: i128,
    mm: i128,
    marks_known: bool,
    positions: &[PositionSnapshot],
    target: CloseoutTarget,
) -> bool {
    match target {
        CloseoutTarget::Maintenance => marks_known && cash >= 0 && collateral >= mm,
        CloseoutTarget::Initial => marks_known && cash >= 0 && collateral >= im,
        CloseoutTarget::Flat => count_open(positions) == 0,
    }
}

pub(super) fn validate_slippage_inputs(
    pos: &PositionSnapshot,
    config: &CloseoutConfig,
) -> Result<u128, LiquidationError> {
    if pos.tick_size == 0 || pos.contract_num <= 0 || pos.contract_den <= 0 || pos.lot_size == 0 {
        return Err(LiquidationError::InvalidParameters(
            "position tick_size, lot_size, and contract multiplier must be positive",
        ));
    }
    let ref_p = match config.reference_mode {
        ReferencePriceMode::Index => pos.index_price_ticks,
        ReferencePriceMode::Mark => pos.mark_price_ticks,
    };
    if ref_p == 0 {
        return Err(LiquidationError::InvalidParameters(
            "reference price must be positive for closeout",
        ));
    }
    if pos.quantity_lots < 0 {
        config
            .max_slippage_den
            .checked_add(config.max_slippage_num)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
    }
    Ok(ref_p)
}

pub(super) fn slippage_limit_ticks(
    pos: &PositionSnapshot,
    config: &CloseoutConfig,
) -> Result<u128, LiquidationError> {
    let ref_p = validate_slippage_inputs(pos, config)?;
    let den = U256::from_u128(config.max_slippage_den);
    if pos.quantity_lots > 0 {
        // Sell close: ceil_to_tick(ref_p * (1 - max_slippage))
        let num = U256::mul_u128(ref_p, config.max_slippage_den - config.max_slippage_num);
        ceil_to_tick(num, den, pos.tick_size)
    } else {
        // Buy close: floor_to_tick(ref_p * (1 + max_slippage))
        let factor = config.max_slippage_den + config.max_slippage_num;
        let num = U256::mul_u128(ref_p, factor);
        floor_to_tick(num, den, pos.tick_size)
    }
}

/// Computes `(cash_delta, collateral_delta, remaining_qty_lots)` for closing `close_lots > 0`
/// on `pos` at `exec_price_ticks`.
fn fill_deltas_with_fee(
    pos: &PositionSnapshot,
    close_lots: u64,
    exec_price_ticks: u128,
    taker_fee_num: i128,
    taker_fee_den: i128,
) -> Result<(i128, i128, i64), LiquidationError> {
    let is_sell = pos.quantity_lots > 0;
    let close_i = i64::try_from(close_lots).map_err(|_| LiquidationError::ArithmeticOverflow)?;
    let new_qty = if is_sell {
        pos.quantity_lots - close_i
    } else {
        pos.quantity_lots + close_i
    };

    let units = i128::from(close_lots)
        .checked_mul(i128::from(pos.lot_size))
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let exec_i =
        i128::try_from(exec_price_ticks).map_err(|_| LiquidationError::ArithmeticOverflow)?;
    let mark_i =
        i128::try_from(pos.mark_price_ticks).map_err(|_| LiquidationError::ArithmeticOverflow)?;

    let exec_gross = mul_div_i128(
        units
            .checked_mul(pos.contract_num)
            .ok_or(LiquidationError::ArithmeticOverflow)?,
        exec_i,
        pos.contract_den,
        RoundingMode::TowardZero,
    )?;
    let fee = mul_div_i128(
        exec_gross.abs(),
        taker_fee_num,
        taker_fee_den,
        RoundingMode::Up,
    )?;

    // Realized cash change vs mark (for linear derivative, closing against mark settles mark difference
    // minus taker fee; collateral loses slippage against mark plus taker fee).
    let price_diff = if is_sell {
        exec_i.checked_sub(mark_i)
    } else {
        mark_i.checked_sub(exec_i)
    }
    .ok_or(LiquidationError::ArithmeticOverflow)?;
    let pnl_vs_mark = mul_div_i128(
        units
            .checked_mul(pos.contract_num)
            .ok_or(LiquidationError::ArithmeticOverflow)?,
        price_diff,
        pos.contract_den,
        RoundingMode::Floor,
    )?;
    let col_delta = pnl_vs_mark
        .checked_sub(fee)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    // Cash change adds released cash proxy for CashFirst/spot-like accounting plus pnl_vs_mark - fee.
    let released_cash = i128::from(close_lots)
        .checked_mul(pos.estimated_cash_release_per_lot)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let cash_delta = released_cash
        .checked_add(col_delta)
        .ok_or(LiquidationError::ArithmeticOverflow)?;

    Ok((cash_delta, col_delta, new_qty))
}

#[inline]
pub(super) fn fill_deltas(
    pos: &PositionSnapshot,
    close_lots: u64,
    exec_price_ticks: u128,
    config: &CloseoutConfig,
) -> Result<(i128, i128, i64), LiquidationError> {
    fill_deltas_with_fee(
        pos,
        close_lots,
        exec_price_ticks,
        config.taker_fee_num,
        config.taker_fee_den,
    )
}

#[inline]
pub(super) fn init_depth_cursors(scratch: &mut LiquidationScratch) {
    scratch.depth_cursors_buf.clear();
    for pos in &scratch.positions_buf {
        if pos.quantity_lots != 0 {
            scratch.depth_cursors_buf.push(BookDepthCursor {
                instrument_id: pos.instrument_id,
                side: CloseSide::from_is_sell(pos.quantity_lots > 0),
                next_level_idx: 0,
                used_lots_at_level: 0,
                level_start: 0,
                level_len: 0,
                is_price_ordered: false,
                limit_cache: [(0, 0); 4],
                limit_cache_len: 0,
                limit_cache_next: 0,
            });
        }
    }
    scratch
        .depth_cursors_buf
        .sort_unstable_by_key(|c| (c.instrument_id, c.side));
    scratch
        .depth_cursors_buf
        .dedup_by_key(|c| (c.instrument_id, c.side));
}

#[inline]
pub(super) fn reset_depth_cursors(scratch: &mut LiquidationScratch) {
    for cursor in &mut scratch.depth_cursors_buf {
        cursor.next_level_idx = 0;
        cursor.used_lots_at_level = 0;
    }
}

#[inline]
pub(super) fn depth_cursor_index(
    cursors: &[BookDepthCursor],
    instrument_id: u64,
    is_sell: bool,
) -> Option<usize> {
    let side = CloseSide::from_is_sell(is_sell);
    cursors
        .binary_search_by_key(&(instrument_id, side), |c| (c.instrument_id, c.side))
        .ok()
}

#[inline]
pub(super) fn advance_depth_cursor(
    cursor: &mut BookDepthCursor,
    lvl_qty_lots: u64,
    take_lots: u64,
) {
    let new_used = cursor.used_lots_at_level.saturating_add(take_lots);
    if new_used >= lvl_qty_lots {
        cursor.next_level_idx += 1;
        cursor.used_lots_at_level = 0;
    } else {
        cursor.used_lots_at_level = new_used;
    }
}

#[allow(clippy::too_many_arguments)]
fn run_full_flatten<B: BookLiquidityView + ?Sized>(
    account_id: u64,
    config: &CloseoutConfig,
    book: &B,
    proj_cash: &mut i128,
    proj_collateral: &mut i128,
    proj_equity: &mut i128,
    next_intent_id: &mut u64,
    scratch: &mut LiquidationScratch,
) -> Result<CloseoutOutcome, LiquidationError> {
    init_depth_cursors(scratch);
    scratch.ranked_buf.clear();
    for (idx, pos) in scratch.positions_buf.iter().enumerate() {
        if pos.quantity_lots != 0 {
            scratch.ranked_buf.push(RankedCloseCandidate {
                pos_index: idx,
                instrument_id: pos.instrument_id,
                sort_key: 0,
            });
        }
    }
    scratch
        .ranked_buf
        .sort_unstable_by_key(|c| (c.instrument_id, c.pos_index));

    for cand_idx in 0..scratch.ranked_buf.len() {
        let pos_idx = scratch.ranked_buf[cand_idx].pos_index;
        let pos = scratch.positions_buf[pos_idx];
        let is_sell = pos.quantity_lots > 0;
        let limit = slippage_limit_ticks(&pos, config)?;
        let levels = book.opposite_levels(pos.instrument_id, is_sell);
        let cap_levels = levels.len().min(config.max_levels);
        let Some(cursor_idx) =
            depth_cursor_index(&scratch.depth_cursors_buf, pos.instrument_id, is_sell)
        else {
            continue;
        };
        let mut rem_lots = pos.quantity_lots.unsigned_abs();

        while rem_lots > 0 {
            let cursor = scratch.depth_cursors_buf[cursor_idx];
            if cursor.next_level_idx >= cap_levels {
                break;
            }
            let lvl = levels[cursor.next_level_idx];
            if !level_within_limit(is_sell, lvl.price_ticks, limit) {
                break;
            }
            if lvl.qty_lots <= cursor.used_lots_at_level {
                scratch.depth_cursors_buf[cursor_idx].next_level_idx += 1;
                scratch.depth_cursors_buf[cursor_idx].used_lots_at_level = 0;
                continue;
            }
            let avail_lots = lvl.qty_lots - cursor.used_lots_at_level;
            let close_lots = rem_lots.min(avail_lots);
            let cur_pos = scratch.positions_buf[pos_idx];
            let (cash_d, col_d, new_qty) =
                fill_deltas(&cur_pos, close_lots, lvl.price_ticks, config)?;
            *proj_cash = proj_cash
                .checked_add(cash_d)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            *proj_collateral = proj_collateral
                .checked_add(col_d)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            *proj_equity = proj_equity
                .checked_add(col_d)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            scratch.positions_buf[pos_idx].quantity_lots = new_qty;
            rem_lots -= close_lots;
            advance_depth_cursor(
                &mut scratch.depth_cursors_buf[cursor_idx],
                lvl.qty_lots,
                close_lots,
            );

            let intent_id = *next_intent_id;
            *next_intent_id += 1;
            scratch
                .intents_buf
                .push(LiquidationIntent::SubmitCloseOrder {
                    intent_id,
                    account: account_id,
                    instrument_id: pos.instrument_id,
                    is_sell,
                    qty_lots: close_lots,
                    limit_ticks: lvl.price_ticks,
                    tif: config.tif,
                    reduce_only: true,
                });
        }
    }

    if count_open(&scratch.positions_buf) == 0 {
        Ok(CloseoutOutcome::TargetMet)
    } else {
        Ok(CloseoutOutcome::PartialCloseout)
    }
}

pub(super) struct SingleLevelEval {
    pub(super) cures: bool,
    pub(super) margin_ok: bool,
    pub(super) cash_delta: i128,
    pub(super) col_delta: i128,
    pub(super) new_qty: i64,
    pub(super) new_pos_im: i128,
    pub(super) new_pos_mm: i128,
}

pub(super) enum LevelStepCert {
    PredicateMonotone,
    MarginOnlyMonotone,
    BoundedStep {
        max_net_margin_step: i128,
        max_cash_delta_per_lot: i128,
    },
    AffineBand {
        margin_slope_num: i128,
        margin_slope_den: u128,
        margin_slack_quanta: i128,
        cash_slope_num: i128,
        cash_slope_den: u128,
        cash_slack_quanta: i128,
    },
    NotGuaranteed,
}

pub(super) enum BandSearchOutcome {
    Found(Option<u64>),
    BudgetHitNoCure,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn restore_stage3_on_abort(
    stage3_intent_start: usize,
    saved_cash: i128,
    saved_col: i128,
    saved_eq: i128,
    proj_cash: &mut i128,
    proj_collateral: &mut i128,
    proj_equity: &mut i128,
    scratch: &mut LiquidationScratch,
) {
    scratch.intents_buf.truncate(stage3_intent_start);
    *proj_cash = saved_cash;
    *proj_collateral = saved_col;
    *proj_equity = saved_eq;
    for (pos_ref, &q) in scratch
        .positions_buf
        .iter_mut()
        .zip(scratch.saved_qty_buf.iter())
    {
        pos_ref.quantity_lots = q;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn eval_single_level_k_detail<M: MarginModel + ?Sized>(
    pos_idx: usize,
    k: u64,
    price_ticks: u128,
    base_cash: i128,
    base_collateral: i128,
    marks_known: bool,
    target: CloseoutTarget,
    additive: bool,
    base_other_im: i128,
    base_other_mm: i128,
    config: &CloseoutConfig,
    model: &M,
    scratch: &mut LiquidationScratch,
) -> Result<SingleLevelEval, LiquidationError> {
    let saved = scratch.positions_buf[pos_idx];
    let (cd, cold, new_qty) = fill_deltas(&saved, k, price_ticks, config)?;
    let cand_cash = base_cash
        .checked_add(cd)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let cand_col = base_collateral
        .checked_add(cold)
        .ok_or(LiquidationError::ArithmeticOverflow)?;

    scratch.positions_buf[pos_idx].quantity_lots = new_qty;
    let eval_res = if additive {
        match target {
            CloseoutTarget::Maintenance => {
                match model.position_maintenance_margin(&scratch.positions_buf[pos_idx]) {
                    Ok(pos_mm) => match base_other_mm.checked_add(pos_mm) {
                        Some(tot_mm) => Ok((0_i128, pos_mm, 0_i128, tot_mm)),
                        None => Err(LiquidationError::ArithmeticOverflow),
                    },
                    Err(e) => Err(e),
                }
            }
            CloseoutTarget::Initial => {
                match model.position_margin(&scratch.positions_buf[pos_idx]) {
                    Ok((pos_im, pos_mm)) => {
                        match (
                            base_other_im.checked_add(pos_im),
                            base_other_mm.checked_add(pos_mm),
                        ) {
                            (Some(tot_im), Some(tot_mm)) => Ok((pos_im, pos_mm, tot_im, tot_mm)),
                            _ => Err(LiquidationError::ArithmeticOverflow),
                        }
                    }
                    Err(e) => Err(e),
                }
            }
            CloseoutTarget::Flat => Ok((0_i128, 0_i128, 0_i128, 0_i128)),
        }
    } else {
        model
            .margin_for(&scratch.positions_buf)
            .map(|(im, mm)| (0_i128, 0_i128, im, mm))
    };

    match eval_res {
        Ok((new_pos_im, new_pos_mm, tot_im, tot_mm)) => {
            let margin_ok = match target {
                CloseoutTarget::Maintenance => marks_known && cand_col >= tot_mm,
                CloseoutTarget::Initial => marks_known && cand_col >= tot_im,
                CloseoutTarget::Flat => count_open(&scratch.positions_buf) == 0,
            };
            let cash_ok = match target {
                CloseoutTarget::Flat => true,
                CloseoutTarget::Maintenance | CloseoutTarget::Initial => cand_cash >= 0,
            };
            let met = margin_ok && cash_ok;
            scratch.positions_buf[pos_idx] = saved;
            Ok(SingleLevelEval {
                cures: met,
                margin_ok,
                cash_delta: cd,
                col_delta: cold,
                new_qty,
                new_pos_im,
                new_pos_mm,
            })
        }
        Err(err) => {
            scratch.positions_buf[pos_idx] = saved;
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn eval_single_level_k_counted<M: MarginModel + ?Sized>(
    pos_idx: usize,
    k: u64,
    price_ticks: u128,
    base_cash: i128,
    base_collateral: i128,
    marks_known: bool,
    target: CloseoutTarget,
    additive: bool,
    base_other_im: i128,
    base_other_mm: i128,
    config: &CloseoutConfig,
    model: &M,
    scratch: &mut LiquidationScratch,
    evals_used: &mut u32,
) -> Result<Option<SingleLevelEval>, LiquidationError> {
    if *evals_used >= config.max_search_evals {
        return Ok(None);
    }
    *evals_used += 1;
    eval_single_level_k_detail(
        pos_idx,
        k,
        price_ticks,
        base_cash,
        base_collateral,
        marks_known,
        target,
        additive,
        base_other_im,
        base_other_mm,
        config,
        model,
        scratch,
    )
    .map(Some)
}

#[inline]
pub(super) const fn level_within_limit(
    is_sell: bool,
    price_ticks: u128,
    limit_ticks: u128,
) -> bool {
    if is_sell {
        price_ticks >= limit_ticks
    } else {
        price_ticks <= limit_ticks
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn emit_close_order(
    account_id: u64,
    instrument_id: u64,
    is_sell: bool,
    qty_lots: u64,
    limit_ticks: u128,
    tif: CloseTimeInForce,
    next_intent_id: &mut u64,
    intents_buf: &mut Vec<LiquidationIntent>,
) {
    let intent_id = *next_intent_id;
    *next_intent_id += 1;
    intents_buf.push(LiquidationIntent::SubmitCloseOrder {
        intent_id,
        account: account_id,
        instrument_id,
        is_sell,
        qty_lots,
        limit_ticks,
        tif,
        reduce_only: true,
    });
}
