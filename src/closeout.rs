//! Stage-1 batch cancellation & Stage-3 deterministic closeout planning (ADR 0004).

use crate::health::assess_health;
use crate::math::{RoundingMode, U256, ceil_to_tick, floor_to_tick, mul_div_i128};
use crate::scratch::{
    BookDepthCursor, CachedProRataLeg, CloseSide, LiquidationScratch, RankedCloseCandidate,
};
use crate::traits::{
    BookLiquidityView, InstrumentMarginProfile, MarginModel, MonotonicityGuarantee,
    MonotonicityQuery, PredicateContext, ProRataLegContext, SingleLegStepCertificate,
};
use crate::types::{
    AccountHealth, AccountSnapshot, CloseTimeInForce, CloseoutOrdering, CloseoutOutcome,
    CloseoutTarget, LiquidationError, LiquidationIntent, LiquidationPhase, PlanHeader,
    PositionSnapshot, ReferencePriceMode, position_digest,
};
use crate::waterfall::{CollateralPriority, plan_collateral_waterfall};

const PRO_RATA_SCALE_BPS: u64 = 10_000;
const DUMMY_PRO_RATA_LEG_CONTEXT: ProRataLegContext<'static> = ProRataLegContext {
    instrument_id: 0,
    side_sign: 0,
    available_levels: &[],
    lot_size: 1,
};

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
    /// Maximum bounded search evaluations (`>= 1`). Exhaustion returns [`CloseoutOutcome::BudgetExhausted`].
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
    /// Number of search evaluations consumed.
    pub evals_used: u32,
}

/// **Phase 1 ONLY**: Emits global `CancelRestingOrders` intents for all due accounts in deterministic
/// ascending `AccountId` order and returns the ordered due-account queue (`ADR 0004 §1`, `Claude L2-1`).
///
/// Phase 2 (`plan_closeout_with_scratch`) MUST be called per account sequentially by the host against
/// the real confirmed ledger and post-execution book after executing each preceding account's pass.
pub fn plan_batch_with_scratch<'a>(
    due_accounts: &[u64],
    start_intent_id: u64,
    scratch: &'a mut LiquidationScratch,
) -> &'a [u64] {
    scratch.due_accounts_buf.clear();
    scratch.intents_buf.clear();

    scratch.due_accounts_buf.extend_from_slice(due_accounts);
    scratch.due_accounts_buf.sort_unstable();
    scratch.due_accounts_buf.dedup();

    for (idx, &account) in scratch.due_accounts_buf.iter().enumerate() {
        let intent_id = start_intent_id.saturating_add(idx as u64);
        scratch
            .intents_buf
            .push(LiquidationIntent::CancelRestingOrders { intent_id, account });
    }
    &scratch.due_accounts_buf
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
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] on invalid `CloseoutConfig` (including `duration_ns == 0`,
/// `SteppedBookSweep` with `CloseoutOrdering::ProRata`, and `ProRataPortfolio` with
/// `allow_non_monotone_fallback` enabled and `non_monotone_grid_steps > max_search_evals` for
/// non-`Flat` targets),
/// [`LiquidationError::MarginModel`] if the margin model returns a failure (never masked as `BudgetExhausted`),
/// or [`LiquidationError::ArithmeticOverflow`].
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
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] on invalid `CloseoutConfig` (including `duration_ns == 0`,
/// `SteppedBookSweep` with `CloseoutOrdering::ProRata`, and `ProRataPortfolio` with
/// `allow_non_monotone_fallback` enabled and `non_monotone_grid_steps > max_search_evals` for
/// non-`Flat` targets),
/// [`LiquidationError::MarginModel`] if the margin model returns a failure (never masked as `BudgetExhausted`),
/// or [`LiquidationError::ArithmeticOverflow`].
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
}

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
    let (init_im, init_mm) = if snapshot.marks_known {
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
    if open_count == 0
        && target_already_met
        && (collateral_priorities.is_empty() || config.max_levels == 0)
    {
        return Ok(CloseoutPlan {
            header,
            outcome: CloseoutOutcome::TargetMet,
            intents_count: 0,
            projected_cash: snapshot.cash,
            projected_collateral: snapshot.collateral,
            projected_deficit: snapshot.equity.saturating_neg().max(0),
            projected_remaining_positions: 0,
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
fn count_open(positions: &[PositionSnapshot]) -> usize {
    positions.iter().filter(|p| p.quantity_lots != 0).count()
}

#[inline]
fn is_target_met(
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

fn validate_slippage_inputs(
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

fn slippage_limit_ticks(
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
fn fill_deltas(
    pos: &PositionSnapshot,
    close_lots: u64,
    exec_price_ticks: u128,
    config: &CloseoutConfig,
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
        config.taker_fee_num,
        config.taker_fee_den,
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
fn init_depth_cursors(scratch: &mut LiquidationScratch) {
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
                last_limit: None,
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
fn reset_depth_cursors(scratch: &mut LiquidationScratch) {
    for cursor in &mut scratch.depth_cursors_buf {
        cursor.next_level_idx = 0;
        cursor.used_lots_at_level = 0;
    }
}

#[inline]
fn depth_cursor_index(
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
fn advance_depth_cursor(cursor: &mut BookDepthCursor, lvl_qty_lots: u64, take_lots: u64) {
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

struct SingleLevelEval {
    cures: bool,
    margin_ok: bool,
    cash_delta: i128,
    col_delta: i128,
    new_qty: i64,
    new_pos_im: i128,
    new_pos_mm: i128,
}

enum LevelStepCert {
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

enum BandSearchOutcome {
    Found(Option<u64>),
    BudgetHitNoCure,
}

#[allow(clippy::too_many_arguments)]
fn restore_stage3_on_abort(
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
fn estimate_linear_tiers_min_k(
    pos: &PositionSnapshot,
    exec_price_ticks: u128,
    base_cash: i128,
    base_col: i128,
    cur_target_margin: i128,
    target_rate_num: i128,
    rate_den: i128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    close_cap: u64,
) -> Option<u64> {
    if pos.quantity_lots == 0
        || pos.lot_size == 0
        || pos.contract_num <= 0
        || pos.contract_den <= 0
        || rate_den <= 0
        || target_rate_num < 0
        || taker_fee_den <= 0
        || taker_fee_num < 0
        || close_cap <= 1
    {
        return None;
    }
    let mark_i = i128::try_from(pos.mark_price_ticks).ok()?;
    let exec_i = i128::try_from(exec_price_ticks).ok()?;
    let units_contract = i128::from(pos.lot_size).checked_mul(pos.contract_num)?;
    let price_diff = if pos.quantity_lots > 0 {
        exec_i.checked_sub(mark_i)?
    } else {
        mark_i.checked_sub(exec_i)?
    };

    let margin_gap = cur_target_margin.checked_sub(base_col)?.max(0);
    let mut k_est = 1_u64;

    if margin_gap > 0 {
        let denom_rf = rate_den.checked_mul(taker_fee_den)?;
        let denom_common = pos.contract_den.checked_mul(denom_rf)?;
        let rel_i = mark_i
            .checked_mul(target_rate_num)?
            .checked_mul(taker_fee_den)?;
        let pnl_i = price_diff.checked_mul(denom_rf)?;
        let fee_i = exec_i.checked_mul(taker_fee_num)?.checked_mul(rate_den)?;
        let per_unit_slope = rel_i.checked_add(pnl_i)?.checked_sub(fee_i)?;
        if per_unit_slope <= 0 {
            return None;
        }
        let gap_scaled = U256::mul_u128(margin_gap.unsigned_abs(), denom_common.unsigned_abs());
        let slope_num =
            U256::mul_u128(units_contract.unsigned_abs(), per_unit_slope.unsigned_abs());
        let q = gap_scaled
            .div_round_u256(slope_num, RoundingMode::Up)
            .ok()?;
        let k_margin = if q.hi != 0 {
            close_cap
        } else {
            u64::try_from(q.lo).unwrap_or(close_cap)
        };
        k_est = k_est.max(k_margin);
    }

    if base_cash < 0 {
        let cash_gap = base_cash.saturating_neg().max(0);
        let denom_cash = pos.contract_den.checked_mul(taker_fee_den)?;
        let rel_term = pos.estimated_cash_release_per_lot.checked_mul(denom_cash)?;
        let pnl_fee_unit = price_diff
            .checked_mul(taker_fee_den)?
            .checked_sub(exec_i.checked_mul(taker_fee_num)?)?;
        let cash_slope = rel_term.checked_add(units_contract.checked_mul(pnl_fee_unit)?)?;
        if cash_slope <= 0 {
            return None;
        }
        let gap_scaled = U256::mul_u128(cash_gap.unsigned_abs(), denom_cash.unsigned_abs());
        let q = gap_scaled
            .div_round_u256(U256::from_u128(cash_slope.unsigned_abs()), RoundingMode::Up)
            .ok()?;
        let k_cash = if q.hi != 0 {
            close_cap
        } else {
            u64::try_from(q.lo).unwrap_or(close_cap)
        };
        k_est = k_est.max(k_cash);
    }

    Some(k_est.clamp(1, close_cap))
}

#[allow(clippy::too_many_arguments)]
fn run_stepped_sweep<M, B>(
    account_id: u64,
    ordering: CloseoutOrdering,
    target: CloseoutTarget,
    init_im: i128,
    init_mm: i128,
    base_snap: &AccountSnapshot,
    config: &CloseoutConfig,
    model: &M,
    book: &B,
    proj_cash: &mut i128,
    proj_collateral: &mut i128,
    proj_equity: &mut i128,
    next_intent_id: &mut u64,
    evals_used: &mut u32,
    scratch: &mut LiquidationScratch,
) -> Result<CloseoutOutcome, LiquidationError>
where
    M: MarginModel + ?Sized,
    B: BookLiquidityView + ?Sized,
{
    let stage3_intent_start = scratch.intents_buf.len();
    let saved_cash = *proj_cash;
    let saved_col = *proj_collateral;
    let saved_eq = *proj_equity;
    scratch.saved_qty_buf.clear();
    for pos in &scratch.positions_buf {
        scratch.saved_qty_buf.push(pos.quantity_lots);
    }

    scratch.ranked_buf.clear();
    for (idx, pos) in scratch.positions_buf.iter().enumerate() {
        if pos.quantity_lots == 0 {
            continue;
        }
        let sort_key = match ordering {
            CloseoutOrdering::LargestMaintenance | CloseoutOrdering::ProRata => {
                pos.maintenance_margin
            }
            CloseoutOrdering::CashFirst => pos.estimated_cash_release_per_lot,
            CloseoutOrdering::LowestSlippage => -i128::from(pos.estimated_slippage_bps),
            CloseoutOrdering::HighestDeltaRisk => pos.delta_notional.saturating_abs(),
        };
        scratch.ranked_buf.push(RankedCloseCandidate {
            pos_index: idx,
            instrument_id: pos.instrument_id,
            sort_key,
        });
    }
    if ordering == CloseoutOrdering::HighestDeltaRisk {
        scratch.ranked_buf.sort_unstable_by(|a, b| {
            scratch.positions_buf[b.pos_index]
                .delta_notional
                .unsigned_abs()
                .cmp(
                    &scratch.positions_buf[a.pos_index]
                        .delta_notional
                        .unsigned_abs(),
                )
                .then_with(|| a.instrument_id.cmp(&b.instrument_id))
                .then_with(|| a.pos_index.cmp(&b.pos_index))
        });
    } else {
        scratch.ranked_buf.sort_unstable_by(|a, b| {
            b.sort_key
                .cmp(&a.sort_key)
                .then_with(|| a.instrument_id.cmp(&b.instrument_id))
                .then_with(|| a.pos_index.cmp(&b.pos_index))
        });
    }

    let mut open_positions = scratch.ranked_buf.len();
    if target == CloseoutTarget::Flat && open_positions == 0 {
        return Ok(CloseoutOutcome::TargetMet);
    }

    init_depth_cursors(scratch);
    let additive = model.is_additive_per_position();
    let mut running_im = init_im;
    let mut running_mm = init_mm;

    for cand_idx in 0..scratch.ranked_buf.len() {
        let pos_idx = scratch.ranked_buf[cand_idx].pos_index;
        let orig = scratch.positions_buf[pos_idx];
        let is_sell = orig.quantity_lots > 0;
        let limit = slippage_limit_ticks(&orig, config)?;
        let levels = book.opposite_levels(orig.instrument_id, is_sell);
        let cap_levels = levels.len().min(config.max_levels);
        let Some(cursor_idx) =
            depth_cursor_index(&scratch.depth_cursors_buf, orig.instrument_id, is_sell)
        else {
            continue;
        };
        let mut rem_lots = orig.quantity_lots.unsigned_abs();

        let (base_other_im, base_other_mm) = if additive && target != CloseoutTarget::Flat {
            match target {
                CloseoutTarget::Maintenance => {
                    let pos_mm =
                        model.position_maintenance_margin(&scratch.positions_buf[pos_idx])?;
                    let other_mm = running_mm
                        .checked_sub(pos_mm)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    (0_i128, other_mm)
                }
                CloseoutTarget::Initial => {
                    let (pos_im, pos_mm) =
                        model.position_margin(&scratch.positions_buf[pos_idx])?;
                    let other_im = running_im
                        .checked_sub(pos_im)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    let other_mm = running_mm
                        .checked_sub(pos_mm)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    (other_im, other_mm)
                }
                CloseoutTarget::Flat => (0_i128, 0_i128),
            }
        } else {
            (0_i128, 0_i128)
        };

        let (mut pos_cert, cert_worst_px, cert_best_px) = if target == CloseoutTarget::Flat {
            (SingleLegStepCertificate::PredicateMonotone, limit, limit)
        } else {
            let start_cursor = scratch.depth_cursors_buf[cursor_idx];
            let mut first_active_px: Option<u128> = None;
            for (rel_idx, lvl) in levels
                .iter()
                .take(cap_levels)
                .skip(start_cursor.next_level_idx)
                .enumerate()
            {
                if !level_within_limit(is_sell, lvl.price_ticks, limit) {
                    break;
                }
                let avail = if rel_idx == 0 {
                    lvl.qty_lots.saturating_sub(start_cursor.used_lots_at_level)
                } else {
                    lvl.qty_lots
                };
                if avail > 0 {
                    first_active_px = Some(lvl.price_ticks);
                    break;
                }
            }
            let Some(best_px) = first_active_px else {
                continue;
            };
            let mut cur_snap = *base_snap;
            cur_snap.cash = *proj_cash;
            cur_snap.collateral = *proj_collateral;
            cur_snap.equity = *proj_equity;
            let pos_ctx = PredicateContext {
                snapshot: &cur_snap,
                positions: &scratch.positions_buf,
                target,
                taker_fee_num: config.taker_fee_num,
                taker_fee_den: config.taker_fee_den,
                query: MonotonicityQuery::SingleLegCloseAtIndex {
                    instrument_id: orig.instrument_id,
                    position_index: pos_idx,
                    price_ticks: limit,
                    level_lots: rem_lots,
                },
            };
            let mut cert =
                model.single_leg_step_certificate(&pos_ctx, pos_idx, limit, best_px, rem_lots);
            let mut worst_px = limit;
            let mut refined_best_px = best_px;
            if matches!(
                cert,
                SingleLegStepCertificate::MarginOnlyMonotone
                    | SingleLegStepCertificate::BoundedStep { .. }
                    | SingleLegStepCertificate::NotGuaranteed
            ) && cap_levels.saturating_sub(start_cursor.next_level_idx) <= 64
            {
                let mut vis_worst: Option<u128> = None;
                let mut vis_best: Option<u128> = None;
                let mut vis_lots = 0_u64;
                for (rel_idx, lvl) in levels
                    .iter()
                    .take(cap_levels)
                    .skip(start_cursor.next_level_idx)
                    .enumerate()
                {
                    if !level_within_limit(is_sell, lvl.price_ticks, limit) {
                        break;
                    }
                    let avail = if rel_idx == 0 {
                        lvl.qty_lots.saturating_sub(start_cursor.used_lots_at_level)
                    } else {
                        lvl.qty_lots
                    };
                    if avail == 0 {
                        continue;
                    }
                    vis_lots = vis_lots.saturating_add(avail);
                    vis_worst = Some(match vis_worst {
                        None => lvl.price_ticks,
                        Some(w) => {
                            if is_sell {
                                w.min(lvl.price_ticks)
                            } else {
                                w.max(lvl.price_ticks)
                            }
                        }
                    });
                    vis_best = Some(match vis_best {
                        None => lvl.price_ticks,
                        Some(b) => {
                            if is_sell {
                                b.max(lvl.price_ticks)
                            } else {
                                b.min(lvl.price_ticks)
                            }
                        }
                    });
                }
                if let (Some(vw), Some(vb)) = (vis_worst, vis_best) {
                    let eff_lots = rem_lots.min(vis_lots);
                    if vw != limit || vb != best_px || eff_lots < rem_lots {
                        worst_px = vw;
                        refined_best_px = vb;
                        let vis_ctx = PredicateContext {
                            query: MonotonicityQuery::SingleLegCloseAtIndex {
                                instrument_id: orig.instrument_id,
                                position_index: pos_idx,
                                price_ticks: vw,
                                level_lots: eff_lots,
                            },
                            ..pos_ctx
                        };
                        cert =
                            model.single_leg_step_certificate(&vis_ctx, pos_idx, vw, vb, eff_lots);
                    }
                }
            }
            (cert, worst_px, refined_best_px)
        };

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
            let close_cap = rem_lots.min(avail_lots);

            if target == CloseoutTarget::Flat {
                let cur = scratch.positions_buf[pos_idx];
                let was_open = cur.quantity_lots != 0;
                let (cd, cold, nq) = fill_deltas(&cur, close_cap, lvl.price_ticks, config)?;
                *proj_cash = proj_cash
                    .checked_add(cd)
                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                *proj_collateral = proj_collateral
                    .checked_add(cold)
                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                *proj_equity = proj_equity
                    .checked_add(cold)
                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                scratch.positions_buf[pos_idx].quantity_lots = nq;
                if was_open && nq == 0 {
                    open_positions -= 1;
                }
                rem_lots -= close_cap;
                advance_depth_cursor(
                    &mut scratch.depth_cursors_buf[cursor_idx],
                    lvl.qty_lots,
                    close_cap,
                );
                emit_close_order(
                    account_id,
                    orig.instrument_id,
                    is_sell,
                    close_cap,
                    lvl.price_ticks,
                    config.tif,
                    next_intent_id,
                    &mut scratch.intents_buf,
                );
                if open_positions == 0 {
                    return Ok(CloseoutOutcome::TargetMet);
                }
                continue;
            }

            // Check predicate monotonicity on the current projected snapshot before interpreting
            // a failed endpoint evaluation, reusing the position-wide certificate when valid.
            let in_cert_band = if is_sell {
                lvl.price_ticks >= cert_worst_px && lvl.price_ticks <= cert_best_px
            } else {
                lvl.price_ticks <= cert_worst_px && lvl.price_ticks >= cert_best_px
            };
            let level_cert = if pos_cert == SingleLegStepCertificate::Unknown {
                let mut cur_snap = *base_snap;
                cur_snap.cash = *proj_cash;
                cur_snap.collateral = *proj_collateral;
                cur_snap.equity = *proj_equity;
                let ctx = PredicateContext {
                    snapshot: &cur_snap,
                    positions: &scratch.positions_buf,
                    target,
                    taker_fee_num: config.taker_fee_num,
                    taker_fee_den: config.taker_fee_den,
                    query: MonotonicityQuery::SingleLegCloseAtIndex {
                        instrument_id: orig.instrument_id,
                        position_index: pos_idx,
                        price_ticks: lvl.price_ticks,
                        level_lots: close_cap,
                    },
                };
                let g = model.single_leg_monotone_for_position(
                    &ctx,
                    pos_idx,
                    lvl.price_ticks,
                    close_cap,
                );
                if g == MonotonicityGuarantee::PredicateMonotone {
                    LevelStepCert::PredicateMonotone
                } else if config.allow_non_monotone_fallback
                    && model.single_leg_margin_only_monotone(
                        &ctx,
                        pos_idx,
                        lvl.price_ticks,
                        close_cap,
                    )
                {
                    LevelStepCert::MarginOnlyMonotone
                } else {
                    LevelStepCert::NotGuaranteed
                }
            } else if in_cert_band && pos_cert == SingleLegStepCertificate::PredicateMonotone {
                LevelStepCert::PredicateMonotone
            } else if in_cert_band
                && config.allow_non_monotone_fallback
                && pos_cert == SingleLegStepCertificate::MarginOnlyMonotone
            {
                LevelStepCert::MarginOnlyMonotone
            } else if let (
                true,
                true,
                SingleLegStepCertificate::AffineBand {
                    margin_slope_num,
                    margin_slope_den,
                    margin_slack_quanta,
                    cash_slope_num,
                    cash_slope_den,
                    cash_slack_quanta,
                },
            ) = (in_cert_band, config.allow_non_monotone_fallback, pos_cert)
                && (cert_worst_px == cert_best_px
                    || affine_band_cannot_cure(
                        additive,
                        target,
                        base_snap.marks_known,
                        running_im,
                        running_mm,
                        *proj_collateral,
                        *proj_cash,
                        close_cap,
                        margin_slope_num,
                        margin_slope_den,
                        margin_slack_quanta,
                        cash_slope_num,
                        cash_slope_den,
                        cash_slack_quanta,
                    ))
            {
                LevelStepCert::AffineBand {
                    margin_slope_num,
                    margin_slope_den,
                    margin_slack_quanta,
                    cash_slope_num,
                    cash_slope_den,
                    cash_slack_quanta,
                }
            } else if let (
                true,
                true,
                SingleLegStepCertificate::BoundedStep {
                    max_net_margin_step,
                    max_cash_delta_per_lot,
                },
            ) = (in_cert_band, config.allow_non_monotone_fallback, pos_cert)
                && bounded_step_cannot_cure(
                    additive,
                    target,
                    base_snap.marks_known,
                    running_im,
                    running_mm,
                    *proj_collateral,
                    *proj_cash,
                    close_cap,
                    max_net_margin_step,
                    max_cash_delta_per_lot,
                )
            {
                LevelStepCert::BoundedStep {
                    max_net_margin_step,
                    max_cash_delta_per_lot,
                }
            } else {
                let mut cur_snap = *base_snap;
                cur_snap.cash = *proj_cash;
                cur_snap.collateral = *proj_collateral;
                cur_snap.equity = *proj_equity;
                let ctx = PredicateContext {
                    snapshot: &cur_snap,
                    positions: &scratch.positions_buf,
                    target,
                    taker_fee_num: config.taker_fee_num,
                    taker_fee_den: config.taker_fee_den,
                    query: MonotonicityQuery::SingleLegCloseAtIndex {
                        instrument_id: orig.instrument_id,
                        position_index: pos_idx,
                        price_ticks: lvl.price_ticks,
                        level_lots: close_cap,
                    },
                };
                match model.single_leg_step_certificate(
                    &ctx,
                    pos_idx,
                    lvl.price_ticks,
                    lvl.price_ticks,
                    close_cap,
                ) {
                    SingleLegStepCertificate::PredicateMonotone => LevelStepCert::PredicateMonotone,
                    SingleLegStepCertificate::MarginOnlyMonotone => {
                        LevelStepCert::MarginOnlyMonotone
                    }
                    SingleLegStepCertificate::BoundedStep {
                        max_net_margin_step,
                        max_cash_delta_per_lot,
                    } => LevelStepCert::BoundedStep {
                        max_net_margin_step,
                        max_cash_delta_per_lot,
                    },
                    SingleLegStepCertificate::AffineBand {
                        margin_slope_num,
                        margin_slope_den,
                        margin_slack_quanta,
                        cash_slope_num,
                        cash_slope_den,
                        cash_slack_quanta,
                    } => LevelStepCert::AffineBand {
                        margin_slope_num,
                        margin_slope_den,
                        margin_slack_quanta,
                        cash_slope_num,
                        cash_slope_den,
                        cash_slack_quanta,
                    },
                    SingleLegStepCertificate::NotGuaranteed => LevelStepCert::NotGuaranteed,
                    SingleLegStepCertificate::Unknown => {
                        pos_cert = SingleLegStepCertificate::Unknown;
                        let g = model.single_leg_monotone_for_position(
                            &ctx,
                            pos_idx,
                            lvl.price_ticks,
                            close_cap,
                        );
                        if g == MonotonicityGuarantee::PredicateMonotone {
                            LevelStepCert::PredicateMonotone
                        } else if config.allow_non_monotone_fallback
                            && model.single_leg_margin_only_monotone(
                                &ctx,
                                pos_idx,
                                lvl.price_ticks,
                                close_cap,
                            )
                        {
                            LevelStepCert::MarginOnlyMonotone
                        } else {
                            LevelStepCert::NotGuaranteed
                        }
                    }
                }
            };
            if !matches!(level_cert, LevelStepCert::PredicateMonotone)
                && !config.allow_non_monotone_fallback
            {
                restore_stage3_on_abort(
                    stage3_intent_start,
                    saved_cash,
                    saved_col,
                    saved_eq,
                    proj_cash,
                    proj_collateral,
                    proj_equity,
                    scratch,
                );
                return Ok(CloseoutOutcome::UnsupportedNonMonotone);
            }

            // Mandatory per-level endpoint check (not charged against `max_search_evals`).
            let eval_cap = eval_single_level_k_detail(
                pos_idx,
                close_cap,
                lvl.price_ticks,
                *proj_cash,
                *proj_collateral,
                base_snap.marks_known,
                target,
                additive,
                base_other_im,
                base_other_mm,
                config,
                model,
                scratch,
            )?;

            match level_cert {
                LevelStepCert::PredicateMonotone => {
                    if !eval_cap.cures {
                        // Monotonicity + !cures_at_cap proves no crossing inside 1..=close_cap.
                        *proj_cash = proj_cash
                            .checked_add(eval_cap.cash_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_collateral = proj_collateral
                            .checked_add(eval_cap.col_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_equity = proj_equity
                            .checked_add(eval_cap.col_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        scratch.positions_buf[pos_idx].quantity_lots = eval_cap.new_qty;
                        if additive {
                            match target {
                                CloseoutTarget::Maintenance => {
                                    running_mm = base_other_mm
                                        .checked_add(eval_cap.new_pos_mm)
                                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                                }
                                CloseoutTarget::Initial => {
                                    running_im = base_other_im
                                        .checked_add(eval_cap.new_pos_im)
                                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                                    running_mm = base_other_mm
                                        .checked_add(eval_cap.new_pos_mm)
                                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                                }
                                CloseoutTarget::Flat => {}
                            }
                        }
                        rem_lots -= close_cap;
                        advance_depth_cursor(
                            &mut scratch.depth_cursors_buf[cursor_idx],
                            lvl.qty_lots,
                            close_cap,
                        );
                        emit_close_order(
                            account_id,
                            orig.instrument_id,
                            is_sell,
                            close_cap,
                            lvl.price_ticks,
                            config.tif,
                            next_intent_id,
                            &mut scratch.intents_buf,
                        );
                        continue;
                    }

                    // Crossing lies in 1..=close_cap; use closed-form tight bracket for LinearTiers.
                    let chosen_k = if close_cap == 1 {
                        1_u64
                    } else {
                        let mut left = 1_u64;
                        let mut right = close_cap;
                        let mut best_verified_k = close_cap;
                        let mut exact_found: Option<u64> = None;

                        if additive
                            && let InstrumentMarginProfile::LinearTiers {
                                im_rate_num,
                                mm_rate_num,
                                rate_den,
                            } = model.profile(orig.instrument_id)
                        {
                            let (target_rate_num, cur_target_margin) = match target {
                                CloseoutTarget::Initial => (im_rate_num, running_im),
                                CloseoutTarget::Maintenance | CloseoutTarget::Flat => {
                                    (mm_rate_num, running_mm)
                                }
                            };
                            if let Some(k_est) = estimate_linear_tiers_min_k(
                                &scratch.positions_buf[pos_idx],
                                lvl.price_ticks,
                                *proj_cash,
                                *proj_collateral,
                                cur_target_margin,
                                target_rate_num,
                                rate_den,
                                config.taker_fee_num,
                                config.taker_fee_den,
                                close_cap,
                            ) {
                                match eval_single_level_k_counted(
                                    pos_idx,
                                    k_est,
                                    lvl.price_ticks,
                                    *proj_cash,
                                    *proj_collateral,
                                    base_snap.marks_known,
                                    target,
                                    additive,
                                    base_other_im,
                                    base_other_mm,
                                    config,
                                    model,
                                    scratch,
                                    evals_used,
                                )? {
                                    None => {
                                        exact_found = Some(best_verified_k);
                                    }
                                    Some(ev) if ev.cures => {
                                        right = k_est;
                                        best_verified_k = best_verified_k.min(k_est);
                                        if k_est == 1 {
                                            exact_found = Some(1);
                                        } else {
                                            match eval_single_level_k_counted(
                                                pos_idx,
                                                k_est - 1,
                                                lvl.price_ticks,
                                                *proj_cash,
                                                *proj_collateral,
                                                base_snap.marks_known,
                                                target,
                                                additive,
                                                base_other_im,
                                                base_other_mm,
                                                config,
                                                model,
                                                scratch,
                                                evals_used,
                                            )? {
                                                None => {
                                                    exact_found = Some(best_verified_k);
                                                }
                                                Some(ev_prev) if !ev_prev.cures => {
                                                    exact_found = Some(k_est);
                                                }
                                                Some(_) => {
                                                    right = k_est - 1;
                                                    best_verified_k =
                                                        best_verified_k.min(k_est - 1);
                                                    let lo_probe = k_est.saturating_sub(4).max(1);
                                                    if lo_probe < right {
                                                        match eval_single_level_k_counted(
                                                            pos_idx,
                                                            lo_probe,
                                                            lvl.price_ticks,
                                                            *proj_cash,
                                                            *proj_collateral,
                                                            base_snap.marks_known,
                                                            target,
                                                            additive,
                                                            base_other_im,
                                                            base_other_mm,
                                                            config,
                                                            model,
                                                            scratch,
                                                            evals_used,
                                                        )? {
                                                            None => {
                                                                exact_found = Some(best_verified_k);
                                                            }
                                                            Some(ev_lo) if ev_lo.cures => {
                                                                right = lo_probe;
                                                                best_verified_k =
                                                                    best_verified_k.min(lo_probe);
                                                                if right == 1 {
                                                                    exact_found = Some(1);
                                                                }
                                                            }
                                                            Some(_) => {
                                                                left = lo_probe + 1;
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    Some(_) => {
                                        left = k_est + 1;
                                        let hi_probe = (k_est + 4).min(close_cap);
                                        if hi_probe > left && hi_probe < close_cap {
                                            match eval_single_level_k_counted(
                                                pos_idx,
                                                hi_probe,
                                                lvl.price_ticks,
                                                *proj_cash,
                                                *proj_collateral,
                                                base_snap.marks_known,
                                                target,
                                                additive,
                                                base_other_im,
                                                base_other_mm,
                                                config,
                                                model,
                                                scratch,
                                                evals_used,
                                            )? {
                                                None => {
                                                    exact_found = Some(best_verified_k);
                                                }
                                                Some(ev_hi) if ev_hi.cures => {
                                                    right = hi_probe;
                                                    best_verified_k = best_verified_k.min(hi_probe);
                                                }
                                                Some(_) => {
                                                    left = hi_probe + 1;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if let Some(k) = exact_found {
                            k
                        } else {
                            while left < right {
                                let mid = left + (right - left) / 2;
                                let Some(ev) = eval_single_level_k_counted(
                                    pos_idx,
                                    mid,
                                    lvl.price_ticks,
                                    *proj_cash,
                                    *proj_collateral,
                                    base_snap.marks_known,
                                    target,
                                    additive,
                                    base_other_im,
                                    base_other_mm,
                                    config,
                                    model,
                                    scratch,
                                    evals_used,
                                )?
                                else {
                                    // Fall back to the smallest verified curing k (`best_verified_k`).
                                    left = best_verified_k;
                                    break;
                                };
                                if ev.cures {
                                    right = mid;
                                    best_verified_k = best_verified_k.min(mid);
                                } else {
                                    left = mid + 1;
                                }
                            }
                            left
                        }
                    };

                    if chosen_k == close_cap {
                        *proj_cash = proj_cash
                            .checked_add(eval_cap.cash_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_collateral = proj_collateral
                            .checked_add(eval_cap.col_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_equity = proj_equity
                            .checked_add(eval_cap.col_delta)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        scratch.positions_buf[pos_idx].quantity_lots = eval_cap.new_qty;
                    } else {
                        let cur = scratch.positions_buf[pos_idx];
                        let (cd, cold, nq) = fill_deltas(&cur, chosen_k, lvl.price_ticks, config)?;
                        *proj_cash = proj_cash
                            .checked_add(cd)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_collateral = proj_collateral
                            .checked_add(cold)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        *proj_equity = proj_equity
                            .checked_add(cold)
                            .ok_or(LiquidationError::ArithmeticOverflow)?;
                        scratch.positions_buf[pos_idx].quantity_lots = nq;
                    }
                    emit_close_order(
                        account_id,
                        orig.instrument_id,
                        is_sell,
                        chosen_k,
                        lvl.price_ticks,
                        config.tif,
                        next_intent_id,
                        &mut scratch.intents_buf,
                    );
                    return Ok(CloseoutOutcome::TargetMet);
                }
                LevelStepCert::MarginOnlyMonotone
                | LevelStepCert::BoundedStep { .. }
                | LevelStepCert::AffineBand { .. }
                | LevelStepCert::NotGuaranteed => {
                    let chosen_opt = match level_cert {
                        LevelStepCert::MarginOnlyMonotone => {
                            if !eval_cap.margin_ok {
                                // Margin leg is non-decreasing and fails at close_cap -> no k in 1..=close_cap cures.
                                None
                            } else if *proj_cash < 0 && eval_cap.cash_delta <= 0 {
                                // MarginOnlyMonotone guarantees per-lot cash delta <= 0 and eval_cap confirms
                                // cash does not improve at this level, so negative cash cannot cure.
                                None
                            } else if close_cap == 1 {
                                if eval_cap.cures { Some(1) } else { None }
                            } else {
                                // Bisect in O(log k) for a = first k with margin_ok(k), then check cash_ok(a).
                                let mut left = 1_u64;
                                let mut right = close_cap;
                                let mut right_cures = eval_cap.cures;
                                let mut best_verified_k = if eval_cap.cures {
                                    Some(close_cap)
                                } else {
                                    None
                                };
                                let mut budget_hit = false;
                                while left < right {
                                    let mid = left + (right - left) / 2;
                                    let Some(ev) = eval_single_level_k_counted(
                                        pos_idx,
                                        mid,
                                        lvl.price_ticks,
                                        *proj_cash,
                                        *proj_collateral,
                                        base_snap.marks_known,
                                        target,
                                        additive,
                                        base_other_im,
                                        base_other_mm,
                                        config,
                                        model,
                                        scratch,
                                        evals_used,
                                    )?
                                    else {
                                        budget_hit = true;
                                        break;
                                    };
                                    if ev.cures {
                                        best_verified_k =
                                            Some(best_verified_k.map_or(mid, |b| b.min(mid)));
                                    }
                                    if ev.margin_ok {
                                        right = mid;
                                        right_cures = ev.cures;
                                    } else {
                                        left = mid + 1;
                                    }
                                }
                                if budget_hit {
                                    if best_verified_k.is_some() {
                                        best_verified_k
                                    } else if scratch.intents_buf.len() > stage3_intent_start {
                                        return Ok(CloseoutOutcome::PartialCloseout);
                                    } else {
                                        restore_stage3_on_abort(
                                            stage3_intent_start,
                                            saved_cash,
                                            saved_col,
                                            saved_eq,
                                            proj_cash,
                                            proj_collateral,
                                            proj_equity,
                                            scratch,
                                        );
                                        return Ok(CloseoutOutcome::BudgetExhausted);
                                    }
                                } else if right_cures {
                                    Some(right)
                                } else {
                                    None
                                }
                            }
                        }
                        LevelStepCert::AffineBand {
                            margin_slope_num,
                            margin_slope_den,
                            margin_slack_quanta,
                            cash_slope_num,
                            cash_slope_den,
                            cash_slack_quanta,
                        } if additive
                            && target != CloseoutTarget::Flat
                            && base_snap.marks_known =>
                        {
                            match solve_affine_band_level(
                                pos_idx,
                                lvl.price_ticks,
                                target,
                                running_im,
                                running_mm,
                                *proj_collateral,
                                *proj_cash,
                                close_cap,
                                margin_slope_num,
                                margin_slope_den,
                                margin_slack_quanta,
                                cash_slope_num,
                                cash_slope_den,
                                cash_slack_quanta,
                                &eval_cap,
                                base_snap.marks_known,
                                additive,
                                base_other_im,
                                base_other_mm,
                                config,
                                model,
                                scratch,
                                evals_used,
                            )? {
                                BandSearchOutcome::Found(opt) => opt,
                                BandSearchOutcome::BudgetHitNoCure => {
                                    if scratch.intents_buf.len() > stage3_intent_start {
                                        return Ok(CloseoutOutcome::PartialCloseout);
                                    }
                                    restore_stage3_on_abort(
                                        stage3_intent_start,
                                        saved_cash,
                                        saved_col,
                                        saved_eq,
                                        proj_cash,
                                        proj_collateral,
                                        proj_equity,
                                        scratch,
                                    );
                                    return Ok(CloseoutOutcome::BudgetExhausted);
                                }
                            }
                        }
                        LevelStepCert::BoundedStep {
                            max_net_margin_step,
                            max_cash_delta_per_lot,
                        } if !eval_cap.cures
                            && bounded_step_cannot_cure(
                                additive,
                                target,
                                base_snap.marks_known,
                                running_im,
                                running_mm,
                                *proj_collateral,
                                *proj_cash,
                                close_cap,
                                max_net_margin_step,
                                max_cash_delta_per_lot,
                            ) =>
                        {
                            None
                        }
                        _ => {
                            let mut found_interior: Option<u64> = None;
                            for k in 1..close_cap {
                                let Some(ev) = eval_single_level_k_counted(
                                    pos_idx,
                                    k,
                                    lvl.price_ticks,
                                    *proj_cash,
                                    *proj_collateral,
                                    base_snap.marks_known,
                                    target,
                                    additive,
                                    base_other_im,
                                    base_other_mm,
                                    config,
                                    model,
                                    scratch,
                                    evals_used,
                                )?
                                else {
                                    if eval_cap.cures {
                                        found_interior = Some(close_cap);
                                        break;
                                    }
                                    if scratch.intents_buf.len() > stage3_intent_start {
                                        return Ok(CloseoutOutcome::PartialCloseout);
                                    }
                                    restore_stage3_on_abort(
                                        stage3_intent_start,
                                        saved_cash,
                                        saved_col,
                                        saved_eq,
                                        proj_cash,
                                        proj_collateral,
                                        proj_equity,
                                        scratch,
                                    );
                                    return Ok(CloseoutOutcome::BudgetExhausted);
                                };
                                if ev.cures {
                                    found_interior = Some(k);
                                    break;
                                }
                            }

                            if found_interior.is_some() {
                                found_interior
                            } else if eval_cap.cures {
                                Some(close_cap)
                            } else {
                                None
                            }
                        }
                    };

                    if let Some(chosen_k) = chosen_opt {
                        if chosen_k == close_cap {
                            *proj_cash = proj_cash
                                .checked_add(eval_cap.cash_delta)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            *proj_collateral = proj_collateral
                                .checked_add(eval_cap.col_delta)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            *proj_equity = proj_equity
                                .checked_add(eval_cap.col_delta)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            scratch.positions_buf[pos_idx].quantity_lots = eval_cap.new_qty;
                        } else {
                            let cur = scratch.positions_buf[pos_idx];
                            let (cd, cold, nq) =
                                fill_deltas(&cur, chosen_k, lvl.price_ticks, config)?;
                            *proj_cash = proj_cash
                                .checked_add(cd)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            *proj_collateral = proj_collateral
                                .checked_add(cold)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            *proj_equity = proj_equity
                                .checked_add(cold)
                                .ok_or(LiquidationError::ArithmeticOverflow)?;
                            scratch.positions_buf[pos_idx].quantity_lots = nq;
                        }
                        emit_close_order(
                            account_id,
                            orig.instrument_id,
                            is_sell,
                            chosen_k,
                            lvl.price_ticks,
                            config.tif,
                            next_intent_id,
                            &mut scratch.intents_buf,
                        );
                        return Ok(CloseoutOutcome::TargetMet);
                    }

                    // Verified across 1..=close_cap that no lot count cures on this level.
                    *proj_cash = proj_cash
                        .checked_add(eval_cap.cash_delta)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    *proj_collateral = proj_collateral
                        .checked_add(eval_cap.col_delta)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    *proj_equity = proj_equity
                        .checked_add(eval_cap.col_delta)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    scratch.positions_buf[pos_idx].quantity_lots = eval_cap.new_qty;
                    if additive {
                        match target {
                            CloseoutTarget::Maintenance => {
                                running_mm = base_other_mm
                                    .checked_add(eval_cap.new_pos_mm)
                                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                            }
                            CloseoutTarget::Initial => {
                                running_im = base_other_im
                                    .checked_add(eval_cap.new_pos_im)
                                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                                running_mm = base_other_mm
                                    .checked_add(eval_cap.new_pos_mm)
                                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                            }
                            CloseoutTarget::Flat => {}
                        }
                    }
                    rem_lots -= close_cap;
                    advance_depth_cursor(
                        &mut scratch.depth_cursors_buf[cursor_idx],
                        lvl.qty_lots,
                        close_cap,
                    );
                    emit_close_order(
                        account_id,
                        orig.instrument_id,
                        is_sell,
                        close_cap,
                        lvl.price_ticks,
                        config.tif,
                        next_intent_id,
                        &mut scratch.intents_buf,
                    );
                }
            }
        }
    }

    let (final_im, final_mm) = if !base_snap.marks_known || target == CloseoutTarget::Flat {
        (0_i128, 0_i128)
    } else if additive {
        (running_im, running_mm)
    } else {
        model.margin_for(&scratch.positions_buf)?
    };
    if is_target_met(
        *proj_cash,
        *proj_collateral,
        final_im,
        final_mm,
        base_snap.marks_known,
        &scratch.positions_buf,
        target,
    ) {
        Ok(CloseoutOutcome::TargetMet)
    } else {
        Ok(CloseoutOutcome::PartialCloseout)
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn bounded_step_cannot_cure(
    additive: bool,
    target: CloseoutTarget,
    marks_known: bool,
    running_im: i128,
    running_mm: i128,
    proj_collateral: i128,
    proj_cash: i128,
    close_cap: u64,
    max_net_margin_step: i128,
    max_cash_delta_per_lot: i128,
) -> bool {
    if !additive || target == CloseoutTarget::Flat {
        return false;
    }
    if !marks_known {
        return true;
    }
    let cur_target_margin = match target {
        CloseoutTarget::Initial => running_im,
        CloseoutTarget::Maintenance => running_mm,
        CloseoutTarget::Flat => return false,
    };
    let margin_gap = cur_target_margin.saturating_sub(proj_collateral).max(0);
    if margin_gap > 0
        && (max_net_margin_step <= 0
            || i128::from(close_cap)
                .checked_mul(max_net_margin_step)
                .is_some_and(|max_gain| max_gain < margin_gap))
    {
        return true;
    }
    let cash_gap = proj_cash.saturating_neg().max(0);
    cash_gap > 0
        && (max_cash_delta_per_lot <= 0
            || i128::from(close_cap)
                .checked_mul(max_cash_delta_per_lot)
                .is_some_and(|max_gain| max_gain < cash_gap))
}

#[inline]
fn ceil_mul_div_u64_opt(a: u128, b: u128, d: u128, cap: u64) -> Option<u64> {
    if d == 0 {
        return None;
    }
    if a == 0 || b == 0 {
        return Some(0);
    }
    let prod = U256::mul_u128(a, b);
    let Ok((q, r)) = prod.div_rem_u128(d) else {
        return None;
    };
    let q_ceil = if r > 0 { q.checked_add(U256::ONE)? } else { q };
    if q_ceil.hi != 0 {
        return None;
    }
    let k = u64::try_from(q_ceil.lo).ok()?;
    (k <= cap).then_some(k)
}

#[inline]
fn floor_mul_div_u64_cap(a: u128, b: u128, d: u128, cap: u64) -> u64 {
    if a == 0 || b == 0 || d == 0 {
        return 0;
    }
    let prod = U256::mul_u128(a, b);
    let Ok((q, _)) = prod.div_rem_u128(d) else {
        return 0;
    };
    if q.hi != 0 {
        cap
    } else {
        u64::try_from(q.lo).map_or(cap, |v| v.min(cap))
    }
}

struct AffineLegInterval {
    lo: u64,
    upper: u64,
    guar: Option<(u64, u64)>,
}

#[inline]
fn affine_leg_interval(
    val0: i128,
    req: i128,
    slope_num: i128,
    slope_den: u128,
    slack_quanta: i128,
    close_cap: u64,
) -> Option<AffineLegInterval> {
    if close_cap == 0 || slope_den == 0 {
        return None;
    }
    let gap = if req > val0 { req.abs_diff(val0) } else { 0 };
    let surplus = if val0 >= req { val0.abs_diff(req) } else { 0 };
    let slack_u = u128::try_from(slack_quanta.max(0)).unwrap_or(0);

    if slope_num > 0 {
        let sn = slope_num as u128;
        let lo = if val0 >= req || gap <= slack_u {
            1_u64
        } else {
            ceil_mul_div_u64_opt(gap - slack_u, slope_den, sn, close_cap)?.max(1)
        };
        let guar = if val0 >= req && surplus >= slack_u {
            Some((1_u64, close_cap))
        } else {
            let rhs = if val0 >= req {
                Some(slack_u - surplus)
            } else {
                gap.checked_add(slack_u)
            };
            rhs.and_then(|r| ceil_mul_div_u64_opt(r, slope_den, sn, close_cap))
                .map(|k| (k.max(1), close_cap))
        };
        Some(AffineLegInterval {
            lo,
            upper: close_cap,
            guar,
        })
    } else if slope_num == 0 {
        if val0 < req && gap > slack_u {
            return None;
        }
        let guar = (val0 >= req && surplus >= slack_u).then_some((1_u64, close_cap));
        Some(AffineLegInterval {
            lo: 1_u64,
            upper: close_cap,
            guar,
        })
    } else {
        let sn = slope_num.unsigned_abs();
        if val0 < req && gap > slack_u {
            return None;
        }
        let rhs_ok = if val0 >= req {
            surplus.saturating_add(slack_u)
        } else {
            slack_u - gap
        };
        let upper = floor_mul_div_u64_cap(rhs_ok, slope_den, sn, close_cap);
        if upper == 0 {
            return None;
        }
        let guar = if val0 >= req && surplus >= slack_u {
            let g_hi = floor_mul_div_u64_cap(surplus - slack_u, slope_den, sn, close_cap);
            (g_hi >= 1).then_some((1_u64, g_hi))
        } else {
            None
        };
        Some(AffineLegInterval {
            lo: 1_u64,
            upper,
            guar,
        })
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn affine_band_window(
    cur_target_margin: i128,
    proj_collateral: i128,
    proj_cash: i128,
    close_cap: u64,
    margin_slope_num: i128,
    margin_slope_den: u128,
    margin_slack_quanta: i128,
    cash_slope_num: i128,
    cash_slope_den: u128,
    cash_slack_quanta: i128,
) -> Option<(u64, u64, Option<u64>)> {
    let m = affine_leg_interval(
        proj_collateral,
        cur_target_margin,
        margin_slope_num,
        margin_slope_den,
        margin_slack_quanta,
        close_cap,
    )?;
    let c = affine_leg_interval(
        proj_cash,
        0,
        cash_slope_num,
        cash_slope_den,
        cash_slack_quanta,
        close_cap,
    )?;
    let lo = m.lo.max(c.lo);
    let upper = m.upper.min(c.upper).min(close_cap);
    if lo > upper {
        return None;
    }
    let k_cert = match (m.guar, c.guar) {
        (Some((mg_lo, mg_hi)), Some((cg_lo, cg_hi))) => {
            let cert_lo = lo.max(mg_lo).max(cg_lo);
            let cert_hi = upper.min(mg_hi).min(cg_hi);
            (cert_lo <= cert_hi).then_some(cert_lo)
        }
        _ => None,
    };
    Some((lo, upper, k_cert))
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn affine_band_cannot_cure(
    additive: bool,
    target: CloseoutTarget,
    marks_known: bool,
    running_im: i128,
    running_mm: i128,
    proj_collateral: i128,
    proj_cash: i128,
    close_cap: u64,
    margin_slope_num: i128,
    margin_slope_den: u128,
    margin_slack_quanta: i128,
    cash_slope_num: i128,
    cash_slope_den: u128,
    cash_slack_quanta: i128,
) -> bool {
    if !additive || target == CloseoutTarget::Flat {
        return false;
    }
    if !marks_known {
        return true;
    }
    let cur_target_margin = match target {
        CloseoutTarget::Initial => running_im,
        CloseoutTarget::Maintenance => running_mm,
        CloseoutTarget::Flat => return false,
    };
    affine_band_window(
        cur_target_margin,
        proj_collateral,
        proj_cash,
        close_cap,
        margin_slope_num,
        margin_slope_den,
        margin_slack_quanta,
        cash_slope_num,
        cash_slope_den,
        cash_slack_quanta,
    )
    .is_none()
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn analytic_cure_estimate_k(
    cur_target_margin: i128,
    proj_collateral: i128,
    proj_cash: i128,
    lo: u64,
    upper: u64,
    margin_slope_num: i128,
    margin_slope_den: u128,
    cash_slope_num: i128,
    cash_slope_den: u128,
) -> u64 {
    let mut k_est = lo;
    let margin_gap = cur_target_margin.saturating_sub(proj_collateral).max(0);
    if margin_gap > 0 && margin_slope_num > 0 {
        let km = ceil_mul_div_u64_opt(
            margin_gap as u128,
            margin_slope_den,
            margin_slope_num as u128,
            upper,
        )
        .unwrap_or(upper);
        k_est = k_est.max(km);
    }
    let cash_gap = proj_cash.saturating_neg().max(0);
    if cash_gap > 0 && cash_slope_num > 0 {
        let kc = ceil_mul_div_u64_opt(
            cash_gap as u128,
            cash_slope_den,
            cash_slope_num as u128,
            upper,
        )
        .unwrap_or(upper);
        k_est = k_est.max(kc);
    }
    k_est.clamp(lo, upper)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn advance_or_prune_affine_k<M: MarginModel + ?Sized>(
    ev: &SingleLevelEval,
    k: u64,
    bound_hi: u64,
    proj_cash: i128,
    adverse_or_flat_slip: bool,
    target: CloseoutTarget,
    pos: &PositionSnapshot,
    model: &M,
) -> Option<u64> {
    if k >= bound_hi {
        return None;
    }
    if adverse_or_flat_slip {
        if pos.estimated_cash_release_per_lot <= 0 && proj_cash.saturating_add(ev.cash_delta) < 0 {
            return None;
        }
        if !ev.margin_ok {
            let cur_pos_tm = match target {
                CloseoutTarget::Maintenance => ev.new_pos_mm,
                CloseoutTarget::Initial => ev.new_pos_im,
                CloseoutTarget::Flat => 0,
            };
            if cur_pos_tm <= 0 {
                return None;
            }
            if let Some(k_next) = model.next_margin_drop_k(pos, target, k, bound_hi) {
                return Some(k_next);
            }
            // Distinguish "implemented and no drop in (k..=bound_hi]" from "hook not implemented".
            let pos_q = pos.quantity_lots.unsigned_abs();
            if bound_hi >= pos_q || model.next_margin_drop_k(pos, target, k, pos_q).is_some() {
                return None;
            }
        }
    }
    Some(k + 1)
}

#[allow(clippy::too_many_arguments)]
fn bisect_verified_affine_cure<M: MarginModel + ?Sized>(
    mut left: u64,
    mut bk: u64,
    pos_idx: usize,
    price_ticks: u128,
    proj_cash: i128,
    proj_collateral: i128,
    marks_known: bool,
    target: CloseoutTarget,
    additive: bool,
    base_other_im: i128,
    base_other_mm: i128,
    adverse_or_flat_slip: bool,
    pos: &PositionSnapshot,
    config: &CloseoutConfig,
    model: &M,
    scratch: &mut LiquidationScratch,
    evals_used: &mut u32,
) -> Result<u64, LiquidationError> {
    while left < bk {
        let rem = config.max_search_evals.saturating_sub(*evals_used);
        if rem == 0 {
            break;
        }
        if bk - left <= u64::from(rem) {
            let mut scan_k = left;
            while scan_k < bk {
                let Some(ev) = eval_single_level_k_counted(
                    pos_idx,
                    scan_k,
                    price_ticks,
                    proj_cash,
                    proj_collateral,
                    marks_known,
                    target,
                    additive,
                    base_other_im,
                    base_other_mm,
                    config,
                    model,
                    scratch,
                    evals_used,
                )?
                else {
                    return Ok(bk);
                };
                if ev.cures {
                    return Ok(scan_k);
                }
                let Some(next_k) = advance_or_prune_affine_k(
                    &ev,
                    scan_k,
                    bk - 1,
                    proj_cash,
                    adverse_or_flat_slip,
                    target,
                    pos,
                    model,
                ) else {
                    return Ok(bk);
                };
                scan_k = next_k;
            }
            return Ok(bk);
        }
        let raw_mid = left + (bk - left) / 2;
        let mid = if adverse_or_flat_slip && raw_mid < bk - 1 {
            model
                .next_margin_drop_k(pos, target, raw_mid, bk - 1)
                .unwrap_or(raw_mid)
        } else {
            raw_mid
        };
        let Some(ev) = eval_single_level_k_counted(
            pos_idx,
            mid,
            price_ticks,
            proj_cash,
            proj_collateral,
            marks_known,
            target,
            additive,
            base_other_im,
            base_other_mm,
            config,
            model,
            scratch,
            evals_used,
        )?
        else {
            break;
        };
        if ev.cures {
            bk = mid;
        } else if let Some(next_k) = advance_or_prune_affine_k(
            &ev,
            mid,
            bk - 1,
            proj_cash,
            adverse_or_flat_slip,
            target,
            pos,
            model,
        ) {
            left = next_k;
        } else {
            return Ok(bk);
        }
    }
    Ok(bk)
}

#[allow(clippy::too_many_arguments)]
fn probe_affine_probes<M: MarginModel + ?Sized>(
    scan_left: &mut u64,
    upper: u64,
    close_cap: u64,
    k0: u64,
    k_cert: Option<u64>,
    best_verified_k: &mut Option<u64>,
    pos_idx: usize,
    price_ticks: u128,
    proj_cash: i128,
    proj_collateral: i128,
    marks_known: bool,
    target: CloseoutTarget,
    additive: bool,
    base_other_im: i128,
    base_other_mm: i128,
    adverse_or_flat_slip: bool,
    pos: &PositionSnapshot,
    config: &CloseoutConfig,
    model: &M,
    scratch: &mut LiquidationScratch,
    evals_used: &mut u32,
) -> Result<Option<u64>, LiquidationError> {
    if k0 >= *scan_left
        && k0 <= upper
        && k0 < close_cap
        && *evals_used < config.max_search_evals
        && let Some(ev0) = eval_single_level_k_counted(
            pos_idx,
            k0,
            price_ticks,
            proj_cash,
            proj_collateral,
            marks_known,
            target,
            additive,
            base_other_im,
            base_other_mm,
            config,
            model,
            scratch,
            evals_used,
        )?
    {
        if ev0.cures {
            if k0 == *scan_left {
                return Ok(Some(k0));
            }
            *best_verified_k = Some(best_verified_k.map_or(k0, |b| b.min(k0)));
        } else if let Some(next_k0) = advance_or_prune_affine_k(
            &ev0,
            k0,
            upper,
            proj_cash,
            adverse_or_flat_slip,
            target,
            pos,
            model,
        ) {
            if k0 == *scan_left {
                *scan_left = next_k0;
            } else if adverse_or_flat_slip
                && !ev0.margin_ok
                && next_k0 < close_cap
                && *evals_used < config.max_search_evals
                && let Some(ev0d) = eval_single_level_k_counted(
                    pos_idx,
                    next_k0,
                    price_ticks,
                    proj_cash,
                    proj_collateral,
                    marks_known,
                    target,
                    additive,
                    base_other_im,
                    base_other_mm,
                    config,
                    model,
                    scratch,
                    evals_used,
                )?
                && ev0d.cures
            {
                *best_verified_k = Some(best_verified_k.map_or(next_k0, |b| b.min(next_k0)));
            }
        } else if k0 == *scan_left {
            return Ok(Some(u64::MAX));
        }
    }

    if best_verified_k.is_none_or(|b| b == close_cap)
        && let Some(kc) = k_cert
        && kc >= *scan_left
        && kc <= upper
        && kc < close_cap
        && *evals_used < config.max_search_evals
        && let Some(evc) = eval_single_level_k_counted(
            pos_idx,
            kc,
            price_ticks,
            proj_cash,
            proj_collateral,
            marks_known,
            target,
            additive,
            base_other_im,
            base_other_mm,
            config,
            model,
            scratch,
            evals_used,
        )?
        && evc.cures
    {
        if kc == *scan_left {
            return Ok(Some(kc));
        }
        *best_verified_k = Some(best_verified_k.map_or(kc, |b| b.min(kc)));
    }

    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn solve_affine_band_level<M: MarginModel + ?Sized>(
    pos_idx: usize,
    price_ticks: u128,
    target: CloseoutTarget,
    running_im: i128,
    running_mm: i128,
    proj_collateral: i128,
    proj_cash: i128,
    close_cap: u64,
    margin_slope_num: i128,
    margin_slope_den: u128,
    margin_slack_quanta: i128,
    cash_slope_num: i128,
    cash_slope_den: u128,
    cash_slack_quanta: i128,
    eval_cap: &SingleLevelEval,
    marks_known: bool,
    additive: bool,
    base_other_im: i128,
    base_other_mm: i128,
    config: &CloseoutConfig,
    model: &M,
    scratch: &mut LiquidationScratch,
    evals_used: &mut u32,
) -> Result<BandSearchOutcome, LiquidationError> {
    if !additive || target == CloseoutTarget::Flat {
        return Ok(BandSearchOutcome::Found(
            eval_cap.cures.then_some(close_cap),
        ));
    }
    if !marks_known {
        return Ok(BandSearchOutcome::Found(None));
    }
    let cur_target_margin = match target {
        CloseoutTarget::Initial => running_im,
        CloseoutTarget::Maintenance => running_mm,
        CloseoutTarget::Flat => 0,
    };
    let base_other_req = match target {
        CloseoutTarget::Initial => base_other_im,
        CloseoutTarget::Maintenance => base_other_mm,
        CloseoutTarget::Flat => 0,
    };
    let window_opt = {
        let cur_snap = AccountSnapshot {
            cash: proj_cash,
            equity: proj_collateral,
            collateral: proj_collateral,
            initial_margin: running_im,
            maintenance_margin: running_mm,
            marks_known,
        };
        let ctx = PredicateContext {
            snapshot: &cur_snap,
            positions: &scratch.positions_buf,
            target,
            taker_fee_num: config.taker_fee_num,
            taker_fee_den: config.taker_fee_den,
            query: MonotonicityQuery::SingleLegCloseAtIndex {
                instrument_id: scratch.positions_buf[pos_idx].instrument_id,
                position_index: pos_idx,
                price_ticks,
                level_lots: close_cap,
            },
        };
        match model.exact_single_leg_cure_bounds(
            &ctx,
            pos_idx,
            price_ticks,
            close_cap,
            base_other_req,
        ) {
            Some(exact_opt) => exact_opt,
            None => affine_band_window(
                cur_target_margin,
                proj_collateral,
                proj_cash,
                close_cap,
                margin_slope_num,
                margin_slope_den,
                margin_slack_quanta,
                cash_slope_num,
                cash_slope_den,
                cash_slack_quanta,
            ),
        }
    };
    let Some((lo, upper, k_cert)) = window_opt else {
        return Ok(BandSearchOutcome::Found(
            eval_cap.cures.then_some(close_cap),
        ));
    };

    let pos = scratch.positions_buf[pos_idx];
    let adverse_or_flat_slip = if pos.quantity_lots > 0 {
        price_ticks <= pos.mark_price_ticks
    } else {
        price_ticks >= pos.mark_price_ticks
    };
    let start_budget = config.max_search_evals.saturating_sub(*evals_used);
    let window_fits_budget = (upper - lo + 1) <= u64::from(start_budget);
    let k0 = analytic_cure_estimate_k(
        cur_target_margin,
        proj_collateral,
        proj_cash,
        lo,
        upper,
        margin_slope_num,
        margin_slope_den,
        cash_slope_num,
        cash_slope_den,
    );

    let mut best_verified_k: Option<u64> = eval_cap.cures.then_some(close_cap);
    let mut k = lo;
    let mut fallback_probed = false;

    if !window_fits_budget && !adverse_or_flat_slip && start_budget > 0 {
        fallback_probed = true;
        if let Some(done_k) = probe_affine_probes(
            &mut k,
            upper,
            close_cap,
            k0,
            k_cert,
            &mut best_verified_k,
            pos_idx,
            price_ticks,
            proj_cash,
            proj_collateral,
            marks_known,
            target,
            additive,
            base_other_im,
            base_other_mm,
            adverse_or_flat_slip,
            &pos,
            config,
            model,
            scratch,
            evals_used,
        )? {
            return Ok(BandSearchOutcome::Found(if done_k == u64::MAX {
                best_verified_k
            } else {
                Some(done_k)
            }));
        }
        if let Some(bk) = best_verified_k {
            let final_bk = bisect_verified_affine_cure(
                k,
                bk,
                pos_idx,
                price_ticks,
                proj_cash,
                proj_collateral,
                marks_known,
                target,
                additive,
                base_other_im,
                base_other_mm,
                adverse_or_flat_slip,
                &pos,
                config,
                model,
                scratch,
                evals_used,
            )?;
            return Ok(BandSearchOutcome::Found(Some(final_bk)));
        }
    }

    while k <= upper {
        if k == close_cap {
            return Ok(BandSearchOutcome::Found(best_verified_k));
        }
        let rem_budget = config.max_search_evals.saturating_sub(*evals_used);
        if rem_budget == 0 {
            return Ok(match best_verified_k {
                Some(bk) => BandSearchOutcome::Found(Some(bk)),
                None => BandSearchOutcome::BudgetHitNoCure,
            });
        }
        if !fallback_probed && !window_fits_budget && (upper - k + 1) > u64::from(rem_budget) {
            let target_hi = if let Some(kc) = k_cert
                && kc >= k
                && kc <= upper
                && kc < close_cap
            {
                kc
            } else if let Some(bk) = best_verified_k {
                bk.min(upper)
            } else {
                0
            };
            let reserve = if target_hi > k {
                let span = target_hi - k;
                let bisect_evals = 64 - span.leading_zeros();
                (bisect_evals + 2).min((start_budget / 2).max(2))
            } else {
                2
            };
            if rem_budget <= reserve {
                fallback_probed = true;
                if let Some(done_k) = probe_affine_probes(
                    &mut k,
                    upper,
                    close_cap,
                    k0,
                    k_cert,
                    &mut best_verified_k,
                    pos_idx,
                    price_ticks,
                    proj_cash,
                    proj_collateral,
                    marks_known,
                    target,
                    additive,
                    base_other_im,
                    base_other_mm,
                    adverse_or_flat_slip,
                    &pos,
                    config,
                    model,
                    scratch,
                    evals_used,
                )? {
                    return Ok(BandSearchOutcome::Found(if done_k == u64::MAX {
                        best_verified_k
                    } else {
                        Some(done_k)
                    }));
                }
                if let Some(bk) = best_verified_k {
                    let final_bk = bisect_verified_affine_cure(
                        k,
                        bk,
                        pos_idx,
                        price_ticks,
                        proj_cash,
                        proj_collateral,
                        marks_known,
                        target,
                        additive,
                        base_other_im,
                        base_other_mm,
                        adverse_or_flat_slip,
                        &pos,
                        config,
                        model,
                        scratch,
                        evals_used,
                    )?;
                    return Ok(BandSearchOutcome::Found(Some(final_bk)));
                }
                continue;
            }
        }

        let Some(ev) = eval_single_level_k_counted(
            pos_idx,
            k,
            price_ticks,
            proj_cash,
            proj_collateral,
            marks_known,
            target,
            additive,
            base_other_im,
            base_other_mm,
            config,
            model,
            scratch,
            evals_used,
        )?
        else {
            return Ok(match best_verified_k {
                Some(bk) => BandSearchOutcome::Found(Some(bk)),
                None => BandSearchOutcome::BudgetHitNoCure,
            });
        };
        if ev.cures {
            return Ok(BandSearchOutcome::Found(Some(k)));
        }
        let Some(next_k) = advance_or_prune_affine_k(
            &ev,
            k,
            upper,
            proj_cash,
            adverse_or_flat_slip,
            target,
            &pos,
            model,
        ) else {
            return Ok(BandSearchOutcome::Found(best_verified_k));
        };
        k = next_k;
    }

    Ok(BandSearchOutcome::Found(best_verified_k))
}

#[allow(clippy::too_many_arguments)]
fn eval_single_level_k_detail<M: MarginModel + ?Sized>(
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
fn eval_single_level_k_counted<M: MarginModel + ?Sized>(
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

#[allow(clippy::too_many_arguments)]
fn run_pro_rata_portfolio<M, B>(
    account_id: u64,
    target: CloseoutTarget,
    non_monotone_grid_steps: u32,
    base_snap: &AccountSnapshot,
    config: &CloseoutConfig,
    model: &M,
    book: &B,
    proj_cash: &mut i128,
    proj_collateral: &mut i128,
    proj_equity: &mut i128,
    next_intent_id: &mut u64,
    evals_used: &mut u32,
    scratch: &mut LiquidationScratch,
) -> Result<CloseoutOutcome, LiquidationError>
where
    M: MarginModel + ?Sized,
    B: BookLiquidityView + ?Sized,
{
    scratch.saved_qty_buf.clear();
    for pos in &scratch.positions_buf {
        scratch.saved_qty_buf.push(pos.quantity_lots);
    }

    // Validate all open positions before snapshotting book depth once per unique
    // `(instrument_id, side)` in reusable scratch Vecs (zero allocations when warm).
    init_depth_cursors(scratch);
    for pos in &scratch.positions_buf {
        if pos.quantity_lots != 0 {
            let _ = validate_slippage_inputs(pos, config)?;
        }
    }

    scratch.pro_rata_levels_buf.clear();
    if config.max_levels > 0 {
        for cursor in &mut scratch.depth_cursors_buf {
            let is_sell = matches!(cursor.side, CloseSide::Sell);
            let levels = book.opposite_levels(cursor.instrument_id, is_sell);
            let level_start = scratch.pro_rata_levels_buf.len();
            scratch
                .pro_rata_levels_buf
                .extend(levels.iter().take(config.max_levels).copied());
            cursor.level_start = level_start;
            cursor.level_len = scratch.pro_rata_levels_buf.len() - level_start;
        }
    }

    scratch.pro_rata_legs_buf.clear();
    for (idx, pos) in scratch.positions_buf.iter().enumerate() {
        if pos.quantity_lots == 0 {
            continue;
        }
        let is_sell = pos.quantity_lots > 0;
        let limit_ticks = slippage_limit_ticks(pos, config)?;
        let Some(cursor_idx) =
            depth_cursor_index(&scratch.depth_cursors_buf, pos.instrument_id, is_sell)
        else {
            continue;
        };
        let cursor = &mut scratch.depth_cursors_buf[cursor_idx];
        let level_start = cursor.level_start;
        let level_len = if let Some((cached_limit, cached_len)) = cursor.last_limit
            && cached_limit == limit_ticks
        {
            cached_len
        } else {
            let computed_len = scratch.pro_rata_levels_buf
                [level_start..level_start + cursor.level_len]
                .iter()
                .take_while(|lvl| level_within_limit(is_sell, lvl.price_ticks, limit_ticks))
                .count();
            cursor.last_limit = Some((limit_ticks, computed_len));
            computed_len
        };
        scratch.pro_rata_legs_buf.push(CachedProRataLeg {
            pos_index: idx,
            cursor_idx,
            is_sell,
            abs_qty: pos.quantity_lots.unsigned_abs(),
            level_start,
            level_len,
        });
    }

    let (chosen_num, chosen_den) = if target == CloseoutTarget::Flat {
        (PRO_RATA_SCALE_BPS, PRO_RATA_SCALE_BPS)
    } else {
        let leg_count = scratch.pro_rata_legs_buf.len();
        scratch
            .pro_rata_contexts_buf
            .resize(leg_count, DUMMY_PRO_RATA_LEG_CONTEXT);
        let contexts_buf = core::mem::take(&mut scratch.pro_rata_contexts_buf);
        let mut leg_iter_idx = 0_usize;
        let mut contexts: Vec<ProRataLegContext<'_>> = contexts_buf
            .into_iter()
            .map(|_| {
                let leg = scratch.pro_rata_legs_buf[leg_iter_idx];
                let pos = &scratch.positions_buf[leg.pos_index];
                leg_iter_idx += 1;
                ProRataLegContext {
                    instrument_id: pos.instrument_id,
                    side_sign: if leg.is_sell { -1 } else { 1 },
                    available_levels: &scratch.pro_rata_levels_buf
                        [leg.level_start..leg.level_start + leg.level_len],
                    lot_size: pos.lot_size,
                }
            })
            .collect();
        let guarantee = {
            let ctx = PredicateContext {
                snapshot: base_snap,
                positions: &scratch.positions_buf,
                target,
                taker_fee_num: config.taker_fee_num,
                taker_fee_den: config.taker_fee_den,
                query: MonotonicityQuery::ProRataPortfolio { legs: &contexts },
            };
            model.monotone_domain(&ctx)
        };
        contexts.clear();
        scratch.pro_rata_contexts_buf = contexts
            .into_iter()
            .map(|_| DUMMY_PRO_RATA_LEG_CONTEXT)
            .collect();

        match guarantee {
            MonotonicityGuarantee::PredicateMonotone => {
                // Mandatory endpoint check at alpha = 1.0 (not charged against `max_search_evals`).
                let full_cures = eval_pro_rata_alpha(
                    PRO_RATA_SCALE_BPS,
                    PRO_RATA_SCALE_BPS,
                    *proj_cash,
                    *proj_collateral,
                    base_snap.marks_known,
                    target,
                    config,
                    model,
                    scratch,
                )?;
                if !full_cures {
                    (PRO_RATA_SCALE_BPS, PRO_RATA_SCALE_BPS)
                } else {
                    let mut left = 1_u64;
                    let mut right = PRO_RATA_SCALE_BPS;
                    while left < right {
                        let mid = left + (right - left) / 2;
                        if *evals_used >= config.max_search_evals {
                            // Fall back to the smallest verified curing alpha (`right`).
                            left = right;
                            break;
                        }
                        *evals_used += 1;
                        let cures = eval_pro_rata_alpha(
                            mid,
                            PRO_RATA_SCALE_BPS,
                            *proj_cash,
                            *proj_collateral,
                            base_snap.marks_known,
                            target,
                            config,
                            model,
                            scratch,
                        )?;
                        if cures {
                            right = mid;
                        } else {
                            left = mid + 1;
                        }
                    }
                    (left, PRO_RATA_SCALE_BPS)
                }
            }
            MonotonicityGuarantee::NotGuaranteed => {
                if !config.allow_non_monotone_fallback {
                    return Ok(CloseoutOutcome::UnsupportedNonMonotone);
                }
                let steps = u64::from(non_monotone_grid_steps.max(1));
                let mut found_step: Option<u64> = None;
                for step in 1..=steps {
                    if *evals_used >= config.max_search_evals {
                        return Ok(CloseoutOutcome::BudgetExhausted);
                    }
                    *evals_used += 1;
                    let cures = eval_pro_rata_alpha(
                        step,
                        steps,
                        *proj_cash,
                        *proj_collateral,
                        base_snap.marks_known,
                        target,
                        config,
                        model,
                        scratch,
                    )?;
                    if cures {
                        found_step = Some(step);
                        break;
                    }
                }
                (found_step.unwrap_or(steps), steps)
            }
        }
    };

    apply_pro_rata_alpha(
        account_id,
        chosen_num,
        chosen_den,
        target,
        base_snap.marks_known,
        config,
        model,
        proj_cash,
        proj_collateral,
        proj_equity,
        next_intent_id,
        scratch,
    )
}

#[allow(clippy::too_many_arguments)]
fn eval_pro_rata_alpha<M>(
    alpha_num: u64,
    alpha_den: u64,
    base_cash: i128,
    base_collateral: i128,
    marks_known: bool,
    target: CloseoutTarget,
    config: &CloseoutConfig,
    model: &M,
    scratch: &mut LiquidationScratch,
) -> Result<bool, LiquidationError>
where
    M: MarginModel + ?Sized,
{
    reset_depth_cursors(scratch);
    let mut cand_cash = base_cash;
    let mut cand_col = base_collateral;

    for leg_idx in 0..scratch.pro_rata_legs_buf.len() {
        let leg = scratch.pro_rata_legs_buf[leg_idx];
        let pos = scratch.positions_buf[leg.pos_index];
        let target_close =
            ((u128::from(leg.abs_qty) * u128::from(alpha_num)) / u128::from(alpha_den)) as u64;
        if target_close == 0 {
            continue;
        }
        let cursor_idx = leg.cursor_idx;
        let mut rem = target_close;
        let mut closed_total = 0_u64;

        while rem > 0 {
            let cursor = scratch.depth_cursors_buf[cursor_idx];
            if cursor.next_level_idx >= leg.level_len {
                break;
            }
            let lvl = scratch.pro_rata_levels_buf[leg.level_start + cursor.next_level_idx];
            if lvl.qty_lots <= cursor.used_lots_at_level {
                scratch.depth_cursors_buf[cursor_idx].next_level_idx += 1;
                scratch.depth_cursors_buf[cursor_idx].used_lots_at_level = 0;
                continue;
            }
            let avail_lots = lvl.qty_lots - cursor.used_lots_at_level;
            let take = rem.min(avail_lots);
            let (cd, cold, _) = fill_deltas(&pos, take, lvl.price_ticks, config)?;
            cand_cash = cand_cash
                .checked_add(cd)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            cand_col = cand_col
                .checked_add(cold)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            rem -= take;
            closed_total += take;
            advance_depth_cursor(
                &mut scratch.depth_cursors_buf[cursor_idx],
                lvl.qty_lots,
                take,
            );
        }
        let closed_i =
            i64::try_from(closed_total).map_err(|_| LiquidationError::ArithmeticOverflow)?;
        scratch.positions_buf[leg.pos_index].quantity_lots = if leg.is_sell {
            pos.quantity_lots - closed_i
        } else {
            pos.quantity_lots + closed_i
        };
    }

    let margin_res = model.margin_for(&scratch.positions_buf);
    let target_ok = match margin_res {
        Ok((im, mm)) => Ok(is_target_met(
            cand_cash,
            cand_col,
            im,
            mm,
            marks_known,
            &scratch.positions_buf,
            target,
        )),
        Err(err) => Err(err),
    };

    for (pos_ref, &saved_q) in scratch
        .positions_buf
        .iter_mut()
        .zip(scratch.saved_qty_buf.iter())
    {
        pos_ref.quantity_lots = saved_q;
    }

    target_ok
}

#[allow(clippy::too_many_arguments)]
fn apply_pro_rata_alpha<M>(
    account_id: u64,
    alpha_num: u64,
    alpha_den: u64,
    target: CloseoutTarget,
    marks_known: bool,
    config: &CloseoutConfig,
    model: &M,
    proj_cash: &mut i128,
    proj_collateral: &mut i128,
    proj_equity: &mut i128,
    next_intent_id: &mut u64,
    scratch: &mut LiquidationScratch,
) -> Result<CloseoutOutcome, LiquidationError>
where
    M: MarginModel + ?Sized,
{
    // Sort open positions deterministically by (instrument_id, pos_index) ascending for emitted intents.
    reset_depth_cursors(scratch);
    scratch.ranked_buf.clear();
    for (leg_idx, leg) in scratch.pro_rata_legs_buf.iter().enumerate() {
        let pos = scratch.positions_buf[leg.pos_index];
        scratch.ranked_buf.push(RankedCloseCandidate {
            pos_index: leg.pos_index,
            instrument_id: pos.instrument_id,
            sort_key: leg_idx as i128,
        });
    }
    scratch
        .ranked_buf
        .sort_unstable_by_key(|c| (c.instrument_id, c.pos_index));

    for cand_idx in 0..scratch.ranked_buf.len() {
        let cand = scratch.ranked_buf[cand_idx];
        let pos_idx = cand.pos_index;
        let pos = scratch.positions_buf[pos_idx];
        let abs_qty = pos.quantity_lots.unsigned_abs();
        let target_close =
            ((u128::from(abs_qty) * u128::from(alpha_num)) / u128::from(alpha_den)) as u64;
        if target_close == 0 {
            continue;
        }
        let leg = scratch.pro_rata_legs_buf[cand.sort_key as usize];
        let cursor_idx = leg.cursor_idx;
        let mut rem = target_close;

        while rem > 0 {
            let cursor = scratch.depth_cursors_buf[cursor_idx];
            if cursor.next_level_idx >= leg.level_len {
                break;
            }
            let lvl = scratch.pro_rata_levels_buf[leg.level_start + cursor.next_level_idx];
            if lvl.qty_lots <= cursor.used_lots_at_level {
                scratch.depth_cursors_buf[cursor_idx].next_level_idx += 1;
                scratch.depth_cursors_buf[cursor_idx].used_lots_at_level = 0;
                continue;
            }
            let avail_lots = lvl.qty_lots - cursor.used_lots_at_level;
            let take = rem.min(avail_lots);
            let cur = scratch.positions_buf[pos_idx];
            let (cd, cold, new_qty) = fill_deltas(&cur, take, lvl.price_ticks, config)?;
            *proj_cash = proj_cash
                .checked_add(cd)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            *proj_collateral = proj_collateral
                .checked_add(cold)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            *proj_equity = proj_equity
                .checked_add(cold)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            scratch.positions_buf[pos_idx].quantity_lots = new_qty;
            rem -= take;
            advance_depth_cursor(
                &mut scratch.depth_cursors_buf[cursor_idx],
                lvl.qty_lots,
                take,
            );
            emit_close_order(
                account_id,
                pos.instrument_id,
                leg.is_sell,
                take,
                lvl.price_ticks,
                config.tif,
                next_intent_id,
                &mut scratch.intents_buf,
            );
        }
    }

    let (final_im, final_mm) = if !marks_known || target == CloseoutTarget::Flat {
        (0_i128, 0_i128)
    } else {
        model.margin_for(&scratch.positions_buf)?
    };
    if is_target_met(
        *proj_cash,
        *proj_collateral,
        final_im,
        final_mm,
        marks_known,
        &scratch.positions_buf,
        target,
    ) {
        Ok(CloseoutOutcome::TargetMet)
    } else {
        Ok(CloseoutOutcome::PartialCloseout)
    }
}

#[inline]
const fn level_within_limit(is_sell: bool, price_ticks: u128, limit_ticks: u128) -> bool {
    if is_sell {
        price_ticks >= limit_ticks
    } else {
        price_ticks <= limit_ticks
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn emit_close_order(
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
