//! Stage-1 batch cancellation & Stage-3 deterministic closeout planning (ADR 0004).

use crate::health::assess_health;
use crate::math::{RoundingMode, U256, ceil_to_tick, floor_to_tick, mul_div_i128};
use crate::scratch::{
    BookDepthCursor, CachedProRataLeg, CloseSide, EuclidBlockState, EuclidModFrame,
    EuclidQueryEntry, LiquidationScratch, RankedCloseCandidate,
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
fn fill_deltas(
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
    let additive = target != CloseoutTarget::Flat && model.is_additive_per_position();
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
                                // Deterministic analytic probe (LinearTiers estimate, or 1) before
                                // bisection so small-budget runs find exact early cures immediately.
                                let probe_k = if additive
                                    && target != CloseoutTarget::Flat
                                    && base_snap.marks_known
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
                                    estimate_linear_tiers_min_k(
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
                                    )
                                    .unwrap_or(1)
                                } else {
                                    1
                                };
                                if probe_k < close_cap {
                                    match eval_single_level_k_counted(
                                        pos_idx,
                                        probe_k,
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
                                            budget_hit = true;
                                        }
                                        Some(ev_probe) => {
                                            if ev_probe.cures {
                                                best_verified_k = Some(
                                                    best_verified_k
                                                        .map_or(probe_k, |b| b.min(probe_k)),
                                                );
                                            }
                                            if ev_probe.margin_ok {
                                                right = probe_k;
                                                right_cures = ev_probe.cures;
                                                if probe_k > 1 {
                                                    match eval_single_level_k_counted(
                                                        pos_idx,
                                                        probe_k - 1,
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
                                                            budget_hit = true;
                                                        }
                                                        Some(ev_prev) => {
                                                            if ev_prev.cures {
                                                                best_verified_k =
                                                                    Some(best_verified_k.map_or(
                                                                        probe_k - 1,
                                                                        |b| b.min(probe_k - 1),
                                                                    ));
                                                            }
                                                            if ev_prev.margin_ok {
                                                                right = probe_k - 1;
                                                                right_cures = ev_prev.cures;
                                                            } else {
                                                                left = probe_k;
                                                            }
                                                        }
                                                    }
                                                }
                                            } else {
                                                left = probe_k + 1;
                                            }
                                        }
                                    }
                                } else {
                                    // `probe_k == close_cap` and `eval_cap.margin_ok` is already true:
                                    // probe `close_cap - 1` so an exact boundary stops in 1 eval.
                                    match eval_single_level_k_counted(
                                        pos_idx,
                                        close_cap - 1,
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
                                            budget_hit = true;
                                        }
                                        Some(ev_prev) => {
                                            if ev_prev.cures {
                                                best_verified_k = Some(
                                                    best_verified_k.map_or(close_cap - 1, |b| {
                                                        b.min(close_cap - 1)
                                                    }),
                                                );
                                            }
                                            if ev_prev.margin_ok {
                                                right = close_cap - 1;
                                                right_cures = ev_prev.cures;
                                            } else {
                                                left = close_cap;
                                            }
                                        }
                                    }
                                }
                                while !budget_hit && left < right {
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

#[inline]
const fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

#[inline]
fn gcd_u256_u128(a: U256, b: u128) -> u128 {
    if b == 0 {
        return 0;
    }
    let Ok((_, r)) = a.div_rem_u128(b) else {
        return 1;
    };
    gcd_u128(b, r)
}

/// Computes the modular multiplicative inverse `a^{-1} mod m` (`0 <= x < m`) via the iterative
/// extended Euclidean algorithm using `U256` products so `u128` cannot overflow.
#[inline]
fn mod_inv_u128(a: u128, m: u128) -> Option<u128> {
    if m == 0 {
        return None;
    }
    if m == 1 {
        return Some(0);
    }
    let a_red = a % m;
    if a_red == 0 {
        return None;
    }
    let mut t = 0_u128;
    let mut new_t = 1_u128;
    let mut r = m;
    let mut new_r = a_red;
    while new_r != 0 {
        let q = r / new_r;
        let rem = r % new_r;
        r = new_r;
        new_r = rem;
        let (_, q_nt_mod) = U256::mul_u128(q, new_t).div_rem_u128(m).ok()?;
        let next_t = if t >= q_nt_mod {
            t - q_nt_mod
        } else {
            m - (q_nt_mod - t)
        };
        t = new_t;
        new_t = next_t;
    }
    if r != 1 {
        return None;
    }
    Some(t)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PnlDirection {
    Favorable,
    AtMark,
    Adverse,
}

#[derive(Clone, Copy)]
enum PnlStepCtx {
    AtMark,
    Adverse {
        a: U256,
        c_d: u128,
        a_ge_cd: bool,
    },
    Favorable {
        a: U256,
        c_d: u128,
        a_mod: u128,
        a_ge_cd: bool,
        cur_k: u64,
        cur_rem: u128,
    },
    Overflow {
        favorable: bool,
    },
}

#[derive(Clone, Copy)]
struct LinearMarginCtx {
    r_n: u128,
    r_d: u128,
    c_d: u128,
    e_u256: U256,
    mm_drop_per_lot_ge_one: bool,
}

#[derive(Clone, Copy)]
struct AffineBreakContext {
    pnl_step: PnlStepCtx,
    supports_margin_drop: bool,
    linear_margin: Option<LinearMarginCtx>,
}

impl AffineBreakContext {
    #[inline]
    fn new<M: MarginModel + ?Sized>(
        pos: &PositionSnapshot,
        price_ticks: u128,
        target: CloseoutTarget,
        model: &M,
        k_init: u64,
    ) -> Self {
        let is_sell = pos.quantity_lots > 0;
        let pnl_step = if price_ticks == pos.mark_price_ticks {
            PnlStepCtx::AtMark
        } else {
            let favorable = (is_sell && price_ticks > pos.mark_price_ticks)
                || (!is_sell && price_ticks < pos.mark_price_ticks);
            if let (Ok(c_n), Ok(c_d)) = (
                u128::try_from(pos.contract_num),
                u128::try_from(pos.contract_den),
            ) && pos.lot_size > 0
                && c_n > 0
                && c_d > 0
                && let Some(a) = U256::mul_u128(u128::from(pos.lot_size), c_n)
                    .mul_u256_u128(price_ticks.abs_diff(pos.mark_price_ticks))
            {
                if favorable {
                    if let Ok((_, a_mod)) = a.div_rem_u128(c_d)
                        && let Ok((_, cur_rem)) =
                            U256::mul_u128(u128::from(k_init), a_mod).div_rem_u128(c_d)
                    {
                        PnlStepCtx::Favorable {
                            a,
                            c_d,
                            a_mod,
                            a_ge_cd: a >= U256::from_u128(c_d),
                            cur_k: k_init,
                            cur_rem,
                        }
                    } else {
                        PnlStepCtx::Overflow { favorable: true }
                    }
                } else {
                    PnlStepCtx::Adverse {
                        a,
                        c_d,
                        a_ge_cd: a >= U256::from_u128(c_d),
                    }
                }
            } else {
                PnlStepCtx::Overflow { favorable }
            }
        };

        let supports_margin_drop = model.supports_next_margin_drop();
        let linear_margin = if supports_margin_drop
            && pos.lot_size > 0
            && pos.contract_num > 0
            && pos.contract_den > 0
            && pos.mark_price_ticks > 0
            && let Some((r_n, r_d)) = model.single_leg_linear_margin_rate(pos.instrument_id, target)
            && r_n > 0
            && r_d > 0
            && let Ok(c_n) = u128::try_from(pos.contract_num)
            && let Ok(c_d) = u128::try_from(pos.contract_den)
            && let Some(e_u256) =
                U256::mul_u128(u128::from(pos.lot_size), c_n).mul_u256_u128(pos.mark_price_ticks)
            && let Ok((e_div_cd, _e_mod_cd)) = e_u256.div_rem_u128(c_d)
        {
            let mm_drop_per_lot_ge_one = if e_div_cd.hi != 0 {
                true
            } else {
                U256::mul_u128(e_div_cd.lo, r_n) >= U256::from_u128(r_d)
            };
            Some(LinearMarginCtx {
                r_n,
                r_d,
                c_d,
                e_u256,
                mm_drop_per_lot_ge_one,
            })
        } else {
            None
        };

        Self {
            pnl_step,
            supports_margin_drop,
            linear_margin,
        }
    }
}

#[inline]
fn pnl_k_rem_ctx(
    k: u64,
    a_mod: u128,
    c_d: u128,
    cur_k: &mut u64,
    cur_rem: &mut u128,
) -> Option<u128> {
    if k == *cur_k {
        return Some(*cur_rem);
    }
    let rem = if let Some(dk) = k.checked_sub(*cur_k) {
        if dk == 1 {
            match cur_rem.checked_add(a_mod) {
                Some(sum) => {
                    if sum >= c_d {
                        sum - c_d
                    } else {
                        sum
                    }
                }
                None => {
                    let (_, r) = U256::mul_u128(u128::from(k), a_mod)
                        .div_rem_u128(c_d)
                        .ok()?;
                    r
                }
            }
        } else if let Some(prod) = u128::from(dk).checked_mul(a_mod)
            && let Some(sum) = cur_rem.checked_add(prod)
        {
            sum % c_d
        } else {
            let (_, r) = U256::mul_u128(u128::from(k), a_mod)
                .div_rem_u128(c_d)
                .ok()?;
            r
        }
    } else {
        let (_, r) = U256::mul_u128(u128::from(k), a_mod)
            .div_rem_u128(c_d)
            .ok()?;
        r
    };
    *cur_k = k;
    *cur_rem = rem;
    Some(rem)
}

#[inline]
fn next_pnl_increase_k_ctx(pnl_step: &mut PnlStepCtx, k: u64, bound_hi: u64) -> Option<u64> {
    if k >= bound_hi {
        return None;
    }
    match pnl_step {
        PnlStepCtx::AtMark
        | PnlStepCtx::Adverse { .. }
        | PnlStepCtx::Overflow { favorable: false } => None,
        PnlStepCtx::Overflow { favorable: true } => Some(k + 1),
        PnlStepCtx::Favorable {
            a,
            c_d,
            a_mod,
            a_ge_cd,
            cur_k,
            cur_rem,
        } => {
            if *a_ge_cd {
                return Some(k + 1);
            }
            let Some(rem) = pnl_k_rem_ctx(k, *a_mod, *c_d, cur_k, cur_rem) else {
                return Some(k + 1);
            };
            let need = *c_d - rem;
            let delta_k = need.div_ceil(a.lo);
            let rem_span = u128::from(bound_hi - k);
            (delta_k <= rem_span).then_some(k + delta_k as u64)
        }
    }
}

/// Finds the smallest `k` in `k_lo..=k_hi` such that `(k * step) % modulus` lies in
/// `target_lo..=target_hi` in `O(log modulus)` steps with zero heap allocations on warm scratch.
fn min_k_with_mod_in_range(
    k_lo: u64,
    k_hi: u64,
    step: u128,
    modulus: u128,
    target_lo: u128,
    target_hi: u128,
    frames: &mut Vec<EuclidModFrame>,
) -> Option<u64> {
    if k_lo > k_hi || modulus == 0 || target_lo > target_hi || target_hi >= modulus {
        return None;
    }
    let s_init = step % modulus;
    let (_, rem0) = U256::mul_u128(u128::from(k_lo), s_init)
        .div_rem_u128(modulus)
        .ok()?;
    if target_lo <= rem0 && rem0 <= target_hi {
        return Some(k_lo);
    }
    if s_init == 0 || k_lo == k_hi {
        return None;
    }
    let t_max = k_hi - k_lo;
    let (l_init, r_init) = if rem0 < target_lo {
        (target_lo - rem0, target_hi - rem0)
    } else {
        (modulus - rem0 + target_lo, modulus - rem0 + target_hi)
    };

    frames.clear();
    if frames.capacity() < 192 {
        frames.reserve_exact(192);
    }
    let mut m = modulus;
    let mut s = s_init;
    let mut l = l_init;
    let mut r = r_init;
    let mut ans_u128: Option<u128> = None;

    for _ in 0..192 {
        let q0 = l / s;
        let r_l = l % s;
        if r_l == 0 || (s - r_l) <= (r - l) {
            let t1 = q0 + u128::from(r_l != 0);
            ans_u128 = Some(t1);
            break;
        }
        let s_next = m % s;
        if s_next == 0 || frames.len() >= 192 {
            return None;
        }
        frames.push(EuclidModFrame { m, s, l });

        let r_r = r % s;
        let l_next = s - r_r;
        let r_next = s - r_l;
        m = s;
        s = s_next;
        l = l_next;
        r = r_next;
    }

    let mut ans = ans_u128?;
    if ans > u128::from(t_max) {
        return None;
    }
    for frame in frames.iter().rev() {
        let num = U256::mul_u128(ans, frame.m).checked_add(U256::from_u128(frame.l))?;
        let (q_res, rem) = num.div_rem_u128(frame.s).ok()?;
        let t_u256 = if rem > 0 {
            q_res.checked_add(U256::ONE)?
        } else {
            q_res
        };
        if t_u256.hi != 0 || t_u256.lo > u128::from(t_max) {
            return None;
        }
        ans = t_u256.lo;
    }
    Some(k_lo + ans as u64)
}

enum EuclidBlockStep {
    Exact(Option<u64>),
    LowerBound(u64),
    LowerBoundHasCure(u64),
    Unsupported,
}

const _: () = assert!(core::mem::size_of::<EuclidBlockStep>() <= 16);

#[inline]
fn compute_mod_intervals(
    need: i128,
    rem1: u128,
    rem2: u128,
    d_raw: u128,
    b: u128,
) -> ([(u128, u128); 2], usize) {
    let mut intervals = [(0_u128, 0_u128); 2];
    let mut n_intervals = 0_usize;
    match need {
        n if n < 0 => {}
        0 => {
            if rem1 == 0 && rem2 == 0 {
                intervals[0] = (0, 0);
                n_intervals = 1;
            }
        }
        1 => {
            if rem2 == 0 {
                if rem1 <= 1 {
                    intervals[0] = (0, d_raw - 1);
                    n_intervals = 1;
                } else {
                    intervals[0] = (0, 0);
                    intervals[1] = (rem1, d_raw - 1);
                    n_intervals = 2;
                }
            } else if rem1 <= b {
                intervals[0] = (rem1, b);
                n_intervals = 1;
            }
        }
        2 => {
            if rem2 == 0 || b + 1 >= rem1 {
                intervals[0] = (0, d_raw - 1);
                n_intervals = 1;
            } else {
                intervals[0] = (0, b);
                intervals[1] = (rem1, d_raw - 1);
                n_intervals = 2;
            }
        }
        _ => {
            intervals[0] = (0, d_raw - 1);
            n_intervals = 1;
        }
    }
    (intervals, n_intervals)
}

#[inline]
fn subtract_intervals(
    base: &[(u128, u128)],
    n_base: usize,
    sub: &[(u128, u128)],
    n_sub: usize,
) -> ([(u128, u128); 4], usize) {
    let mut out = [(0_u128, 0_u128); 4];
    let mut n_out = n_base.min(4);
    out[..n_out].copy_from_slice(&base[..n_out]);
    for &(sl, sr) in &sub[..n_sub] {
        let mut next = [(0_u128, 0_u128); 4];
        let mut n_next = 0_usize;
        for &(bl, br) in &out[..n_out] {
            if sr < bl || sl > br {
                if n_next < 4 {
                    next[n_next] = (bl, br);
                    n_next += 1;
                }
            } else {
                if bl < sl && n_next < 4 {
                    next[n_next] = (bl, sl - 1);
                    n_next += 1;
                }
                if sr < br && n_next < 4 {
                    next[n_next] = (sr + 1, br);
                    n_next += 1;
                }
            }
        }
        out = next;
        n_out = n_next;
    }
    (out, n_out)
}

#[derive(Clone, Copy)]
struct RegimeCaseSpec {
    ivs: [(u128, u128); 4],
    n_ivs: usize,
    r_lo: u128,
    r_hi: u128,
    k_lo: u64,
    k_hi: u64,
    is_borrow: bool,
}

enum LinearScanResult {
    Found(u64),
    Exhausted,
    Paused(u64),
    Unsupported,
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn plateau_k_cures_eval(
    kp: u64,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
) -> Option<bool> {
    let rem_kp = u128::from(q - kp);
    let notional_m = e_u256
        .mul_u256_u128(rem_kp)?
        .div_round_u128(c_d, RoundingMode::Up)
        .ok()?;
    let req_kp = U256::mul_u128(notional_m, r_n)
        .div_round_u128(r_d, RoundingMode::Up)
        .ok()?;
    let kp_e = e_u256.mul_u256_u128(u128::from(kp))?;
    let exec_gross_num = match dir {
        PnlDirection::AtMark => kp_e,
        PnlDirection::Favorable => {
            let kp_a = U256::mul_u128(u128::from(kp), a);
            if is_sell {
                kp_e.checked_add(kp_a)?
            } else {
                kp_e.checked_sub(kp_a)?
            }
        }
        PnlDirection::Adverse => {
            let kp_a = U256::mul_u128(u128::from(kp), a);
            if is_sell {
                kp_e.checked_sub(kp_a)?
            } else {
                kp_e.checked_add(kp_a)?
            }
        }
    };
    let (eg_kp, _) = exec_gross_num.div_rem_u128(c_d).ok()?;
    let fee_kp = eg_kp
        .mul_u256_u128(f_n)?
        .div_round_u128(f_d, RoundingMode::Up)
        .ok()?;
    let total = req_kp.checked_add(fee_kp)?;
    Some(total <= target_u)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn linear_plateau_scan(
    scan_lo: u64,
    scan_hi: u64,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    evals_used: &mut u32,
    eval_limit: u32,
) -> LinearScanResult {
    const LINEAR_SCAN_PER_EVAL: u32 = 8;
    if scan_lo > scan_hi {
        return LinearScanResult::Exhausted;
    }
    let mut rejects = 0_u32;
    for kp in scan_lo..=scan_hi {
        if *evals_used >= eval_limit {
            return LinearScanResult::Paused(kp);
        }
        let Some(cures) = plateau_k_cures_eval(
            kp, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
        ) else {
            return LinearScanResult::Unsupported;
        };
        if cures {
            return LinearScanResult::Found(kp);
        }
        rejects += 1;
        if rejects >= LINEAR_SCAN_PER_EVAL {
            rejects = 0;
            *evals_used += 1;
            if *evals_used >= eval_limit {
                return if kp >= scan_hi {
                    LinearScanResult::Exhausted
                } else {
                    LinearScanResult::Paused(kp + 1)
                };
            }
        }
    }
    LinearScanResult::Exhausted
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn build_exact_y_eager(
    specs: &[RegimeCaseSpec],
    inv_rn: u128,
    c_d: u128,
    d_raw: u128,
    queries: &mut Vec<EuclidQueryEntry>,
) -> bool {
    queries.clear();
    for spec in specs {
        for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
            if lx == 0 && rx == d_raw - 1 {
                if queries.len() >= MAX_EXACT_Y_QUERIES {
                    return false;
                }
                queries.push(EuclidQueryEntry {
                    lo_mod: spec.r_lo,
                    hi_mod: spec.r_hi,
                    y_offset: 0,
                    base_r_lo: spec.r_lo,
                    base_r_hi: spec.r_hi,
                    k_lo: spec.k_lo,
                    k_hi: spec.k_hi,
                    win_k_hi: 0,
                    cached_hit: 0,
                    solved_from: 0,
                    mod_kind: 0,
                    is_borrow: spec.is_borrow,
                });
            } else {
                for x in lx..=rx {
                    if queries.len() >= MAX_EXACT_Y_QUERIES {
                        return false;
                    }
                    let Ok((_, y)) = U256::mul_u128(x, inv_rn).div_rem_u128(d_raw) else {
                        return false;
                    };
                    let y_offset = y * c_d;
                    queries.push(EuclidQueryEntry {
                        lo_mod: y_offset + spec.r_lo,
                        hi_mod: y_offset + spec.r_hi,
                        y_offset,
                        base_r_lo: spec.r_lo,
                        base_r_hi: spec.r_hi,
                        k_lo: spec.k_lo,
                        k_hi: spec.k_hi,
                        win_k_hi: 0,
                        cached_hit: 0,
                        solved_from: 0,
                        mod_kind: 1,
                        is_borrow: spec.is_borrow,
                    });
                }
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn build_exact_y_chunk(
    specs: &[RegimeCaseSpec],
    chunk_idx: usize,
    search_lo: u64,
    search_hi: u64,
    inv_rn: u128,
    c_d: u128,
    d_raw: u128,
    max_queries: usize,
    queries: &mut Vec<EuclidQueryEntry>,
) -> bool {
    queries.clear();
    let start_entry = (chunk_idx as u128) * (max_queries as u128);
    let end_entry = start_entry + (max_queries as u128);
    let mut pos_entry = 0_u128;
    for spec in specs {
        let spec_alive = spec.k_lo <= search_hi && spec.k_hi >= search_lo;
        for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
            let count = if lx == 0 && rx == d_raw - 1 {
                1_u128
            } else {
                rx - lx + 1
            };
            let next_pos = pos_entry + count;
            if next_pos <= start_entry || pos_entry >= end_entry {
                pos_entry = next_pos;
                continue;
            }
            if spec_alive {
                if lx == 0 && rx == d_raw - 1 {
                    if queries.len() < max_queries {
                        queries.push(EuclidQueryEntry {
                            lo_mod: spec.r_lo,
                            hi_mod: spec.r_hi,
                            y_offset: 0,
                            base_r_lo: spec.r_lo,
                            base_r_hi: spec.r_hi,
                            k_lo: spec.k_lo,
                            k_hi: spec.k_hi,
                            win_k_hi: 0,
                            cached_hit: 0,
                            solved_from: 0,
                            mod_kind: 0,
                            is_borrow: spec.is_borrow,
                        });
                    }
                } else {
                    let skip = start_entry.saturating_sub(pos_entry);
                    let take_end = (end_entry - pos_entry).min(count);
                    for offset in skip..take_end {
                        if queries.len() >= max_queries {
                            break;
                        }
                        let x = lx + offset;
                        let Ok((_, y)) = U256::mul_u128(x, inv_rn).div_rem_u128(d_raw) else {
                            return false;
                        };
                        let y_offset = y * c_d;
                        queries.push(EuclidQueryEntry {
                            lo_mod: y_offset + spec.r_lo,
                            hi_mod: y_offset + spec.r_hi,
                            y_offset,
                            base_r_lo: spec.r_lo,
                            base_r_hi: spec.r_hi,
                            k_lo: spec.k_lo,
                            k_hi: spec.k_hi,
                            win_k_hi: 0,
                            cached_hit: 0,
                            solved_from: 0,
                            mod_kind: 1,
                            is_borrow: spec.is_borrow,
                        });
                    }
                }
            }
            pos_entry = next_pos;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn build_z_lift(
    specs: &[RegimeCaseSpec],
    e_u256: U256,
    rn_red: u128,
    c_d: u128,
    d_raw: u128,
    max_queries: usize,
    queries: &mut Vec<EuclidQueryEntry>,
) -> Option<(u128, u128, bool)> {
    let m_mod = c_d.checked_mul(d_raw)?;
    let e_rn = e_u256.mul_u256_u128(rn_red)?;
    let (_, step_z) = e_rn.div_rem_u128(m_mod).ok()?;
    queries.clear();
    let mut has_superset = false;
    for spec in specs {
        for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
            if lx == 0 && rx == d_raw - 1 {
                if queries.len() >= max_queries {
                    return None;
                }
                queries.push(EuclidQueryEntry {
                    lo_mod: spec.r_lo,
                    hi_mod: spec.r_hi,
                    y_offset: 0,
                    base_r_lo: spec.r_lo,
                    base_r_hi: spec.r_hi,
                    k_lo: spec.k_lo,
                    k_hi: spec.k_hi,
                    win_k_hi: 0,
                    cached_hit: 0,
                    solved_from: 0,
                    mod_kind: 0,
                    is_borrow: spec.is_borrow,
                });
            } else {
                let lo_z = lx
                    .checked_mul(c_d)
                    .and_then(|v| v.checked_add(spec.r_lo.checked_mul(rn_red)?));
                let hi_z = rx
                    .checked_mul(c_d)
                    .and_then(|v| v.checked_add(spec.r_hi.checked_mul(rn_red)?));
                let use_z = if let (Some(lz), Some(hz)) = (lo_z, hi_z) {
                    let z_span = hz - lz;
                    let cd_span = (spec.r_hi - spec.r_lo).saturating_mul(d_raw);
                    z_span < m_mod - 1 && z_span <= cd_span
                } else {
                    false
                };
                if use_z {
                    has_superset = true;
                    let lo_mod = lo_z.unwrap() % m_mod;
                    let hi_mod = hi_z.unwrap() % m_mod;
                    if lo_mod <= hi_mod {
                        if queries.len() >= max_queries {
                            return None;
                        }
                        queries.push(EuclidQueryEntry {
                            lo_mod,
                            hi_mod,
                            y_offset: 0,
                            base_r_lo: spec.r_lo,
                            base_r_hi: spec.r_hi,
                            k_lo: spec.k_lo,
                            k_hi: spec.k_hi,
                            win_k_hi: 0,
                            cached_hit: 0,
                            solved_from: 0,
                            mod_kind: 2,
                            is_borrow: spec.is_borrow,
                        });
                    } else {
                        if queries.len() + 2 > max_queries {
                            return None;
                        }
                        queries.push(EuclidQueryEntry {
                            lo_mod,
                            hi_mod: m_mod - 1,
                            y_offset: 0,
                            base_r_lo: spec.r_lo,
                            base_r_hi: spec.r_hi,
                            k_lo: spec.k_lo,
                            k_hi: spec.k_hi,
                            win_k_hi: 0,
                            cached_hit: 0,
                            solved_from: 0,
                            mod_kind: 2,
                            is_borrow: spec.is_borrow,
                        });
                        queries.push(EuclidQueryEntry {
                            lo_mod: 0,
                            hi_mod,
                            y_offset: 0,
                            base_r_lo: spec.r_lo,
                            base_r_hi: spec.r_hi,
                            k_lo: spec.k_lo,
                            k_hi: spec.k_hi,
                            win_k_hi: 0,
                            cached_hit: 0,
                            solved_from: 0,
                            mod_kind: 2,
                            is_borrow: spec.is_borrow,
                        });
                    }
                } else {
                    has_superset = true;
                    if queries.len() >= max_queries {
                        return None;
                    }
                    queries.push(EuclidQueryEntry {
                        lo_mod: spec.r_lo,
                        hi_mod: spec.r_hi,
                        y_offset: 0,
                        base_r_lo: spec.r_lo,
                        base_r_hi: spec.r_hi,
                        k_lo: spec.k_lo,
                        k_hi: spec.k_hi,
                        win_k_hi: 0,
                        cached_hit: 0,
                        solved_from: 0,
                        mod_kind: 0,
                        is_borrow: spec.is_borrow,
                    });
                }
            }
        }
    }
    Some((m_mod, step_z, has_superset))
}

#[cold]
#[inline(never)]
fn count_alive_entries_from(
    specs: &[RegimeCaseSpec],
    from_chunk_idx: usize,
    search_lo: u64,
    search_hi: u64,
    d_raw: u128,
    max_chunk_queries: usize,
) -> (u128, u128) {
    let start_entry = (from_chunk_idx as u128) * (max_chunk_queries as u128);
    let next_chunk_end = start_entry + (max_chunk_queries as u128);
    let mut rem_all = 0_u128;
    let mut next_chunk_alive = 0_u128;
    let mut pos_entry = 0_u128;
    for spec in specs {
        let spec_alive = spec.k_lo <= search_hi && spec.k_hi >= search_lo;
        for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
            let count = if lx == 0 && rx == d_raw - 1 {
                1_u128
            } else {
                rx - lx + 1
            };
            let next_pos = pos_entry + count;
            if spec_alive && next_pos > start_entry {
                let overlap_all = next_pos - pos_entry.max(start_entry);
                rem_all = rem_all.saturating_add(overlap_all);
                if pos_entry < next_chunk_end {
                    let overlap_next = next_pos.min(next_chunk_end) - pos_entry.max(start_entry);
                    next_chunk_alive = next_chunk_alive.saturating_add(overlap_next);
                }
            }
            pos_entry = next_pos;
        }
    }
    (rem_all, next_chunk_alive)
}

#[cold]
#[inline(never)]
fn count_uncached_queries(
    queries: &[EuclidQueryEntry],
    cur_lo: u64,
    borrow_lo: u64,
    search_hi: u64,
    dir: PnlDirection,
    is_sell: bool,
) -> u128 {
    let mut uncached = 0_u128;
    for q_entry in queries {
        let eff_k_hi = q_entry.k_hi.min(search_hi);
        let eff_lo = if q_entry.is_borrow {
            cur_lo.max(borrow_lo).max(q_entry.k_lo)
        } else {
            cur_lo.max(q_entry.k_lo)
        };
        if eff_lo > eff_k_hi {
            continue;
        }
        let is_windowed_borrow = q_entry.is_borrow
            && q_entry.mod_kind != 2
            && ((dir == PnlDirection::Favorable && !is_sell)
                || (dir == PnlDirection::Adverse && is_sell));
        let cache_valid = if is_windowed_borrow {
            q_entry.solved_from != 0
                && q_entry.solved_from <= eff_lo
                && eff_lo <= q_entry.win_k_hi
                && ((q_entry.cached_hit != 0 && q_entry.cached_hit >= eff_lo)
                    || (q_entry.cached_hit == 0 && q_entry.win_k_hi >= eff_k_hi))
        } else {
            q_entry.solved_from != 0
                && q_entry.solved_from <= eff_lo
                && (q_entry.cached_hit == 0 || q_entry.cached_hit >= eff_lo)
        };
        if !cache_valid {
            uncached += 1;
        }
    }
    uncached
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn write_euclid_state_and_pause(
    state: &mut EuclidBlockState,
    dir: u8,
    c_pnl: u128,
    target_u: u128,
    block_end: u64,
    escalated: bool,
    has_superset: bool,
    z_rejects: u32,
    chunk_idx: usize,
    total_chunks: usize,
    chunk_search_lo: u64,
    chunk_search_hi: u64,
    chunk_best_cure: Option<u64>,
    cur_lo: u64,
    borrow_lo: u64,
    m_mod: u128,
    step_w: u128,
    step_z: u128,
    k_pnl: Option<u64>,
) -> EuclidBlockStep {
    if total_chunks <= 1 && cur_lo > block_end {
        if state.valid {
            state.valid = false;
        }
        return EuclidBlockStep::Exact(chunk_best_cure.or(k_pnl));
    }
    debug_assert!(!escalated || step_w != 0 || m_mod == 0);
    *state = EuclidBlockState {
        valid: true,
        dir,
        c_pnl,
        target_u,
        block_end,
        escalated,
        has_superset,
        z_rejects,
        chunk_idx,
        total_chunks,
        chunk_search_lo,
        chunk_search_hi,
        chunk_best_cure,
        cur_lo,
        borrow_lo,
        m_mod,
        step_w,
        step_z,
    };
    let next_k = if total_chunks <= 1 {
        cur_lo
    } else {
        chunk_search_lo
    };
    if chunk_best_cure.is_some() {
        EuclidBlockStep::LowerBoundHasCure(next_k)
    } else {
        EuclidBlockStep::LowerBound(next_k)
    }
}

const MAX_EXACT_Y_QUERIES: usize = 256;
const EAGER_EXACT_Y_QUERIES: u128 = 32;
const MAX_Z_LIFT_QUERIES: usize = 32;
const SHORT_SPAN_LINEAR_LIMIT: u128 = 64;
const EUCLID_OPS_PER_EVAL: u32 = 16;

struct LocalEuclidVars {
    escalated: bool,
    has_superset: bool,
    z_rejects: u32,
    chunk_idx: usize,
    total_chunks: usize,
    chunk_search_lo: u64,
    chunk_search_hi: u64,
    chunk_best_cure: Option<u64>,
    cur_lo: u64,
    borrow_lo: u64,
    m_mod: u128,
    step_w: u128,
    step_z: u128,
}

struct EuclidProblemCtx<'a> {
    specs: &'a [RegimeCaseSpec],
    q: u64,
    k_pnl: Option<u64>,
    block_end: u64,
    dir: PnlDirection,
    dir_code: u8,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    c_pnl: u128,
    rn_red: u128,
    d_raw: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    expanded_x_total: u128,
    total_exact_entries: u128,
    total_chunks_all: usize,
}

#[inline]
fn compute_ylift_params(
    expanded_x_total: u128,
    c_d: u128,
    d_raw: u128,
    e_u256: U256,
    rn_red: u128,
) -> Option<(u128, u128, u128)> {
    if expanded_x_total > 0 {
        let m = c_d.checked_mul(d_raw)?;
        let (_, step_w) = e_u256.div_rem_u128(m).ok()?;
        let inv_rn = mod_inv_u128(rn_red, d_raw)?;
        Some((m, step_w, inv_rn))
    } else {
        Some((0_u128, 0_u128, 0_u128))
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn run_linear_with_state(
    scan_lo: u64,
    scan_hi: u64,
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> EuclidBlockStep {
    match linear_plateau_scan(
        scan_lo,
        scan_hi,
        ctx.q,
        ctx.dir,
        ctx.is_sell,
        ctx.e_u256,
        ctx.a,
        ctx.c_d,
        ctx.r_n,
        ctx.r_d,
        ctx.f_n,
        ctx.f_d,
        ctx.target_u,
        evals_used,
        eval_limit,
    ) {
        LinearScanResult::Found(kp) => {
            if state.valid {
                state.valid = false;
            }
            EuclidBlockStep::Exact(Some(kp))
        }
        LinearScanResult::Exhausted => {
            if state.valid {
                state.valid = false;
            }
            EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl))
        }
        LinearScanResult::Paused(next_k) => {
            if lv.chunk_best_cure.is_none() {
                if state.valid {
                    state.valid = false;
                }
                return EuclidBlockStep::LowerBound(next_k);
            }
            if lv.escalated {
                euclid_queries.clear();
            }
            write_euclid_state_and_pause(
                state,
                ctx.dir_code,
                ctx.c_pnl,
                ctx.target_u,
                ctx.block_end,
                lv.escalated,
                false,
                lv.z_rejects,
                lv.chunk_idx,
                lv.total_chunks,
                next_k,
                lv.chunk_search_hi,
                lv.chunk_best_cure,
                next_k,
                next_k,
                lv.m_mod,
                lv.step_w,
                lv.step_z,
                ctx.k_pnl,
            )
        }
        LinearScanResult::Unsupported => {
            if state.valid {
                state.valid = false;
            }
            EuclidBlockStep::Unsupported
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn resume_euclid_state(
    k: u64,
    ctx: &EuclidProblemCtx<'_>,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Result<LocalEuclidVars, EuclidBlockStep> {
    let mut lv = LocalEuclidVars {
        escalated: state.escalated,
        has_superset: state.has_superset,
        z_rejects: state.z_rejects,
        chunk_idx: state.chunk_idx,
        total_chunks: state.total_chunks,
        chunk_search_lo: state.chunk_search_lo.max(k + 1),
        chunk_search_hi: state.chunk_search_hi.min(ctx.block_end),
        chunk_best_cure: state.chunk_best_cure,
        cur_lo: state.cur_lo,
        borrow_lo: state.borrow_lo,
        m_mod: state.m_mod,
        step_w: state.step_w,
        step_z: state.step_z,
    };

    if lv
        .chunk_best_cure
        .is_some_and(|bc| bc < lv.chunk_search_lo || bc > ctx.block_end)
    {
        lv.chunk_best_cure = None;
        lv.chunk_search_hi = ctx.block_end;
        lv.chunk_idx = 0;
        lv.cur_lo = k + 1;
        lv.borrow_lo = k + 1;
        lv.chunk_search_lo = k + 1;
        if lv.escalated {
            euclid_queries.clear();
        }
    } else if lv.total_chunks <= 1 {
        lv.cur_lo = state.cur_lo.max(k + 1);
        lv.borrow_lo = state.borrow_lo.max(k + 1);
        lv.chunk_search_lo = lv.cur_lo;
    } else {
        lv.cur_lo = state.cur_lo.max(lv.chunk_search_lo);
        lv.borrow_lo = state.borrow_lo.max(lv.chunk_search_lo);
    }

    let mut active_lo = if lv.total_chunks <= 1 {
        lv.cur_lo
    } else {
        lv.chunk_search_lo
    };
    if active_lo > lv.chunk_search_hi {
        if let Some(bc) = lv.chunk_best_cure
            && bc == k + 1
            && bc <= ctx.block_end
        {
            state.valid = false;
            return Err(EuclidBlockStep::Exact(Some(bc)));
        }
        if lv.chunk_best_cure.is_none() && lv.chunk_search_hi == ctx.block_end {
            state.valid = false;
            return Err(EuclidBlockStep::Exact(ctx.k_pnl));
        }
        lv.chunk_best_cure = None;
        lv.chunk_search_hi = ctx.block_end;
        lv.chunk_idx = 0;
        lv.cur_lo = k + 1;
        lv.borrow_lo = k + 1;
        lv.chunk_search_lo = k + 1;
        active_lo = k + 1;
        if lv.escalated {
            euclid_queries.clear();
        }
    }
    if (lv.chunk_best_cure.is_some() || ctx.block_end < state.block_end)
        && range_cannot_cure(
            active_lo,
            lv.chunk_search_hi,
            ctx.q,
            ctx.dir,
            ctx.is_sell,
            ctx.e_u256,
            ctx.a,
            ctx.c_d,
            ctx.r_n,
            ctx.r_d,
            ctx.f_n,
            ctx.f_d,
            ctx.target_u,
        )
    {
        state.valid = false;
        return Err(EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl)));
    }
    let remaining_span = u128::from(lv.chunk_search_hi - active_lo).saturating_add(1);

    let mut short_prefix_probed = false;
    if lv.escalated {
        let (should_linear, cur_uncached) = if euclid_queries.is_empty() {
            let rem_entries = count_alive_entries_from(
                ctx.specs,
                lv.chunk_idx,
                active_lo,
                lv.chunk_search_hi,
                ctx.d_raw,
                MAX_EXACT_Y_QUERIES,
            )
            .0;
            (remaining_span <= 8 || remaining_span <= rem_entries, 0_u128)
        } else {
            let cur_uncached = count_uncached_queries(
                euclid_queries,
                lv.cur_lo,
                lv.borrow_lo,
                lv.chunk_search_hi,
                ctx.dir,
                ctx.is_sell,
            );
            if cur_uncached == 0 {
                (false, 0_u128)
            } else {
                let later = if lv.chunk_idx + 1 < lv.total_chunks {
                    count_alive_entries_from(
                        ctx.specs,
                        lv.chunk_idx + 1,
                        lv.chunk_search_lo,
                        lv.chunk_search_hi,
                        ctx.d_raw,
                        MAX_EXACT_Y_QUERIES,
                    )
                    .0
                } else {
                    0
                };
                let rem_entries = cur_uncached.saturating_add(later);
                let chunk_evals = cur_uncached.div_ceil(u128::from(EUCLID_OPS_PER_EVAL));
                let linear_evals = remaining_span.div_ceil(8);
                (
                    remaining_span <= 8
                        || (chunk_evals >= linear_evals && remaining_span <= rem_entries),
                    cur_uncached,
                )
            }
        };

        if should_linear {
            return Err(run_linear_with_state(
                active_lo,
                lv.chunk_search_hi,
                ctx,
                &mut lv,
                evals_used,
                eval_limit,
                euclid_queries,
                state,
            ));
        }

        if euclid_queries.is_empty() {
            if *evals_used < eval_limit && remaining_span <= SHORT_SPAN_LINEAR_LIMIT {
                short_prefix_probed = true;
                if let Some(step) = probe_short_chunk_prefix(ctx, &mut lv, state) {
                    return Err(step);
                }
            }
            let Some((_, _, inv_rn)) = compute_ylift_params(
                ctx.expanded_x_total,
                ctx.c_d,
                ctx.d_raw,
                ctx.e_u256,
                ctx.rn_red,
            ) else {
                state.valid = false;
                return Err(EuclidBlockStep::Unsupported);
            };
            if !build_exact_y_chunk(
                ctx.specs,
                lv.chunk_idx,
                lv.chunk_search_lo,
                lv.chunk_search_hi,
                inv_rn,
                ctx.c_d,
                ctx.d_raw,
                MAX_EXACT_Y_QUERIES,
                euclid_queries,
            ) {
                state.valid = false;
                return Err(EuclidBlockStep::Unsupported);
            }
            if euclid_queries.is_empty()
                && let Some(step) = advance_euclid_chunk_inner(
                    ctx,
                    &mut lv,
                    evals_used,
                    eval_limit,
                    euclid_queries,
                    state,
                    !short_prefix_probed,
                )
            {
                return Err(step);
            }
        } else if cur_uncached > 0
            && (lv.chunk_idx > 0 || lv.chunk_best_cure.is_some())
            && *evals_used < eval_limit
            && remaining_span <= SHORT_SPAN_LINEAR_LIMIT
            && let Some(step) = probe_short_chunk_prefix_from(active_lo, ctx, &mut lv, state)
        {
            return Err(step);
        }
    } else if remaining_span <= 8 {
        return Err(run_linear_with_state(
            active_lo,
            lv.chunk_search_hi,
            ctx,
            &mut lv,
            evals_used,
            eval_limit,
            euclid_queries,
            state,
        ));
    }
    Ok(lv)
}

#[cold]
#[inline(never)]
fn initial_ylift_fallback(
    k: u64,
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Option<EuclidBlockStep> {
    debug_assert!(*evals_used < eval_limit);
    let Some((m_mod, step_w, inv_rn)) = compute_ylift_params(
        ctx.expanded_x_total,
        ctx.c_d,
        ctx.d_raw,
        ctx.e_u256,
        ctx.rn_red,
    ) else {
        if state.valid {
            state.valid = false;
        }
        return Some(EuclidBlockStep::Unsupported);
    };
    let remaining_span = u128::from(ctx.block_end - k);
    if remaining_span <= 8
        || (remaining_span <= SHORT_SPAN_LINEAR_LIMIT
            && ctx.total_exact_entries > EAGER_EXACT_Y_QUERIES)
        || (remaining_span.saturating_mul(2) <= ctx.total_exact_entries && remaining_span <= 128)
    {
        return Some(run_linear_with_state(
            k + 1,
            ctx.block_end,
            ctx,
            lv,
            evals_used,
            eval_limit,
            euclid_queries,
            state,
        ));
    }
    lv.escalated = true;
    lv.has_superset = false;
    lv.total_chunks = ctx.total_chunks_all;
    lv.m_mod = m_mod;
    lv.step_w = step_w;
    lv.step_z = 0;
    if !build_exact_y_chunk(
        ctx.specs,
        0,
        lv.chunk_search_lo,
        lv.chunk_search_hi,
        inv_rn,
        ctx.c_d,
        ctx.d_raw,
        MAX_EXACT_Y_QUERIES,
        euclid_queries,
    ) {
        if state.valid {
            state.valid = false;
        }
        return Some(EuclidBlockStep::Unsupported);
    }
    None
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn advance_euclid_chunk_scalar(
    specs: &[RegimeCaseSpec],
    q: u64,
    k_pnl: Option<u64>,
    block_end: u64,
    dir: PnlDirection,
    dir_code: u8,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    c_pnl: u128,
    rn_red: u128,
    d_raw: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    expanded_x_total: u128,
    total_exact_entries: u128,
    total_chunks_all: usize,
    mut lv: LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Result<LocalEuclidVars, EuclidBlockStep> {
    let ctx = EuclidProblemCtx {
        specs,
        q,
        k_pnl,
        block_end,
        dir,
        dir_code,
        is_sell,
        e_u256,
        a,
        c_d,
        c_pnl,
        rn_red,
        d_raw,
        r_n,
        r_d,
        f_n,
        f_d,
        target_u,
        expanded_x_total,
        total_exact_entries,
        total_chunks_all,
    };
    match advance_euclid_chunk(&ctx, &mut lv, evals_used, eval_limit, euclid_queries, state) {
        Some(step) => Err(step),
        None => Ok(lv),
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn escalate_or_linear_scalar(
    specs: &[RegimeCaseSpec],
    q: u64,
    k_pnl: Option<u64>,
    block_end: u64,
    dir: PnlDirection,
    dir_code: u8,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    c_pnl: u128,
    rn_red: u128,
    d_raw: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    expanded_x_total: u128,
    total_exact_entries: u128,
    total_chunks_all: usize,
    mut lv: LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Result<Option<LocalEuclidVars>, EuclidBlockStep> {
    let ctx = EuclidProblemCtx {
        specs,
        q,
        k_pnl,
        block_end,
        dir,
        dir_code,
        is_sell,
        e_u256,
        a,
        c_d,
        c_pnl,
        rn_red,
        d_raw,
        r_n,
        r_d,
        f_n,
        f_d,
        target_u,
        expanded_x_total,
        total_exact_entries,
        total_chunks_all,
    };
    match escalate_or_linear_on_z_reject(
        &ctx,
        &mut lv,
        evals_used,
        eval_limit,
        euclid_queries,
        state,
    ) {
        Ok(true) => Ok(Some(lv)),
        Ok(false) => Ok(None),
        Err(step) => Err(step),
    }
}

/// Probes at most 7 leading lots (`< LINEAR_SCAN_PER_EVAL = 8`, 0 charged evals) starting at
/// `start_lo` within a short chunk window before running Euclid queries. On a hit or unsupported
/// overflow, clears `state.valid` and returns the terminal `EuclidBlockStep`. On a miss, narrows
/// `lv.chunk_search_lo`, `lv.cur_lo`, and `lv.borrow_lo` past the probed prefix and returns `None`.
#[cold]
#[inline(never)]
fn probe_short_chunk_prefix_from(
    start_lo: u64,
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    state: &mut EuclidBlockState,
) -> Option<EuclidBlockStep> {
    const SHORT_CHUNK_PREFIX_LOTS: u64 = 7;
    let lo = start_lo;
    let hi = lv.chunk_search_hi;
    if lo > hi {
        if state.valid {
            state.valid = false;
        }
        return Some(EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl)));
    }
    let probe_hi = lo.saturating_add(SHORT_CHUNK_PREFIX_LOTS - 1).min(hi);
    for kp in lo..=probe_hi {
        match plateau_k_cures_eval(
            kp,
            ctx.q,
            ctx.dir,
            ctx.is_sell,
            ctx.e_u256,
            ctx.a,
            ctx.c_d,
            ctx.r_n,
            ctx.r_d,
            ctx.f_n,
            ctx.f_d,
            ctx.target_u,
        ) {
            Some(true) => {
                if state.valid {
                    state.valid = false;
                }
                return Some(EuclidBlockStep::Exact(Some(kp)));
            }
            Some(false) => {}
            None => {
                if state.valid {
                    state.valid = false;
                }
                return Some(EuclidBlockStep::Unsupported);
            }
        }
    }
    if probe_hi >= hi {
        if state.valid {
            state.valid = false;
        }
        return Some(EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl)));
    }
    let next_lo = probe_hi + 1;
    lv.chunk_search_lo = lv.chunk_search_lo.max(next_lo);
    lv.cur_lo = lv.cur_lo.max(next_lo);
    lv.borrow_lo = lv.borrow_lo.max(next_lo);
    None
}

#[cold]
#[inline(never)]
fn probe_short_chunk_prefix(
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    state: &mut EuclidBlockState,
) -> Option<EuclidBlockStep> {
    probe_short_chunk_prefix_from(lv.chunk_search_lo, ctx, lv, state)
}

#[cold]
#[inline(never)]
fn advance_euclid_chunk(
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Option<EuclidBlockStep> {
    advance_euclid_chunk_inner(ctx, lv, evals_used, eval_limit, euclid_queries, state, true)
}

#[cold]
#[inline(never)]
fn advance_euclid_chunk_inner(
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
    mut allow_short_probe: bool,
) -> Option<EuclidBlockStep> {
    let span = u128::from(lv.chunk_search_hi.saturating_sub(lv.chunk_search_lo)).saturating_add(1);
    if lv.escalated
        && lv.chunk_idx == 0
        && lv.total_chunks > 1
        && lv.chunk_best_cure == Some(ctx.block_end)
        && u128::from(lv.z_rejects) < ctx.total_exact_entries
        && span <= ctx.total_exact_entries.saturating_mul(64)
        && ctx.total_exact_entries > EAGER_EXACT_Y_QUERIES
        && let Some((m_mod, step_z, has_superset)) = build_z_lift(
            ctx.specs,
            ctx.e_u256,
            ctx.rn_red,
            ctx.c_d,
            ctx.d_raw,
            MAX_Z_LIFT_QUERIES,
            euclid_queries,
        )
    {
        lv.escalated = false;
        lv.total_chunks = 1;
        lv.chunk_idx = 0;
        lv.cur_lo = lv.chunk_search_lo;
        lv.borrow_lo = lv.chunk_search_lo;
        lv.m_mod = m_mod;
        lv.step_w = 0;
        lv.step_z = step_z;
        lv.has_superset = has_superset;
        return None;
    }
    while lv.chunk_idx + 1 < lv.total_chunks {
        lv.chunk_idx += 1;
        let (rem_entries, next_chunk_entries) = count_alive_entries_from(
            ctx.specs,
            lv.chunk_idx,
            lv.chunk_search_lo,
            lv.chunk_search_hi,
            ctx.d_raw,
            MAX_EXACT_Y_QUERIES,
        );
        if rem_entries == 0 {
            if state.valid {
                state.valid = false;
            }
            return Some(EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl)));
        }
        if next_chunk_entries == 0 {
            continue;
        }
        lv.cur_lo = lv.chunk_search_lo;
        lv.borrow_lo = lv.chunk_search_lo;
        let remaining_span =
            u128::from(lv.chunk_search_hi.saturating_sub(lv.chunk_search_lo)).saturating_add(1);
        if remaining_span <= 8 || remaining_span <= rem_entries {
            return Some(run_linear_with_state(
                lv.chunk_search_lo,
                lv.chunk_search_hi,
                ctx,
                lv,
                evals_used,
                eval_limit,
                euclid_queries,
                state,
            ));
        }
        if *evals_used >= eval_limit {
            euclid_queries.clear();
            return Some(write_euclid_state_and_pause(
                state,
                ctx.dir_code,
                ctx.c_pnl,
                ctx.target_u,
                ctx.block_end,
                lv.escalated,
                lv.has_superset,
                lv.z_rejects,
                lv.chunk_idx,
                lv.total_chunks,
                lv.chunk_search_lo,
                lv.chunk_search_hi,
                lv.chunk_best_cure,
                lv.cur_lo,
                lv.borrow_lo,
                lv.m_mod,
                lv.step_w,
                lv.step_z,
                ctx.k_pnl,
            ));
        }
        if allow_short_probe && remaining_span <= SHORT_SPAN_LINEAR_LIMIT {
            allow_short_probe = false;
            if let Some(step) = probe_short_chunk_prefix(ctx, lv, state) {
                return Some(step);
            }
        }
        let Some((_, _, inv_rn)) = compute_ylift_params(
            ctx.expanded_x_total,
            ctx.c_d,
            ctx.d_raw,
            ctx.e_u256,
            ctx.rn_red,
        ) else {
            if state.valid {
                state.valid = false;
            }
            return Some(EuclidBlockStep::Unsupported);
        };
        if !build_exact_y_chunk(
            ctx.specs,
            lv.chunk_idx,
            lv.chunk_search_lo,
            lv.chunk_search_hi,
            inv_rn,
            ctx.c_d,
            ctx.d_raw,
            MAX_EXACT_Y_QUERIES,
            euclid_queries,
        ) {
            if state.valid {
                state.valid = false;
            }
            return Some(EuclidBlockStep::Unsupported);
        }
        if euclid_queries.is_empty() {
            continue;
        }
        return None;
    }
    if state.valid {
        state.valid = false;
    }
    Some(EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl)))
}

#[cold]
#[inline(never)]
fn escalate_or_linear_on_z_reject(
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Result<bool, EuclidBlockStep> {
    let remaining_span = u128::from(lv.chunk_search_hi - lv.cur_lo).saturating_add(1);
    if remaining_span <= 8
        || (remaining_span <= SHORT_SPAN_LINEAR_LIMIT
            && ctx.total_exact_entries > EAGER_EXACT_Y_QUERIES)
        || (remaining_span.saturating_mul(2) <= ctx.total_exact_entries && remaining_span <= 128)
    {
        return Err(run_linear_with_state(
            lv.cur_lo,
            lv.chunk_search_hi,
            ctx,
            lv,
            evals_used,
            eval_limit,
            euclid_queries,
            state,
        ));
    }
    if remaining_span <= ctx.total_exact_entries.saturating_mul(2)
        && remaining_span > SHORT_SPAN_LINEAR_LIMIT
    {
        return Ok(false);
    }
    let y_worth_it = remaining_span > ctx.total_exact_entries.saturating_mul(64)
        || u128::from(lv.z_rejects) >= ctx.total_exact_entries
        || (lv.chunk_best_cure.is_none()
            && u128::from(lv.z_rejects)
                >= ctx.total_exact_entries.min(MAX_EXACT_Y_QUERIES as u128));
    if y_worth_it
        && let Some((m_mod, step_w, inv_rn)) = compute_ylift_params(
            ctx.expanded_x_total,
            ctx.c_d,
            ctx.d_raw,
            ctx.e_u256,
            ctx.rn_red,
        )
    {
        lv.escalated = true;
        lv.has_superset = false;
        lv.chunk_search_lo = lv.cur_lo;
        lv.chunk_idx = 0;
        lv.total_chunks = ctx.total_chunks_all;
        lv.m_mod = m_mod;
        lv.step_w = step_w;
        lv.step_z = 0;
        lv.borrow_lo = lv.chunk_search_lo;
        if !build_exact_y_chunk(
            ctx.specs,
            0,
            lv.chunk_search_lo,
            lv.chunk_search_hi,
            inv_rn,
            ctx.c_d,
            ctx.d_raw,
            MAX_EXACT_Y_QUERIES,
            euclid_queries,
        ) {
            if state.valid {
                state.valid = false;
            }
            return Err(EuclidBlockStep::Unsupported);
        }
        return Ok(true);
    }
    Ok(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeBoxBound {
    CannotCureAll,
    OnlyHiCanCure,
    MayCureInterior,
}

#[inline]
fn req_min_at_rem_q(
    rem_q: u64,
    e_u256: U256,
    c_d: u128,
    r_n: u128,
    r_d: u128,
) -> Option<(U256, u128)> {
    if rem_q == 0 {
        return Some((U256::ZERO, 0_u128));
    }
    let req_min_n = e_u256.mul_u256_u128(u128::from(rem_q))?;
    let notional_min = req_min_n.div_round_u128(c_d, RoundingMode::Up).ok()?;
    let req_min = U256::mul_u128(notional_min, r_n)
        .div_round_u128(r_d, RoundingMode::Up)
        .ok()?;
    Some((req_min_n, req_min))
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn fee_min_at_lo(
    lo: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    f_n: u128,
    f_d: u128,
) -> Option<u128> {
    let lo_e = e_u256.mul_u256_u128(u128::from(lo))?;
    let eg_num_min = match dir {
        PnlDirection::AtMark => Some(lo_e),
        PnlDirection::Favorable => {
            let lo_a = U256::mul_u128(u128::from(lo), a);
            if is_sell {
                lo_e.checked_add(lo_a)
            } else {
                lo_e.checked_sub(lo_a)
            }
        }
        PnlDirection::Adverse => {
            let lo_a = U256::mul_u128(u128::from(lo), a);
            if is_sell {
                lo_e.checked_sub(lo_a)
            } else {
                lo_e.checked_add(lo_a)
            }
        }
    }?;
    let (eg_min, _) = eg_num_min.div_rem_u128(c_d).ok()?;
    let fee_num_min = eg_min.mul_u256_u128(f_n)?;
    fee_num_min.div_round_u128(f_d, RoundingMode::Up).ok()
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn range_cannot_cure(
    lo: u64,
    hi: u64,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
) -> bool {
    if lo > hi {
        return true;
    }
    if e_u256 < U256::from_u128(a) {
        return false;
    }
    let Some(rem_q) = q.checked_sub(hi) else {
        return false;
    };
    let Some((_, req_min)) = req_min_at_rem_q(rem_q, e_u256, c_d, r_n, r_d) else {
        return false;
    };
    let Some(fee_min) = fee_min_at_lo(lo, dir, is_sell, e_u256, a, c_d, f_n, f_d) else {
        return false;
    };
    req_min.saturating_add(fee_min) > target_u
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn range_box_bound(
    lo: u64,
    hi: u64,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
) -> RangeBoxBound {
    let e_ceil = e_u256.div_round_u128(c_d, RoundingMode::Up).ok();
    range_box_bound_with_e_ceil(
        lo, hi, q, dir, is_sell, e_u256, e_ceil, a, c_d, r_n, r_d, r_n, r_d, f_n, f_d, target_u,
    )
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn range_box_bound_only_hi_slow(
    req_min_n: U256,
    e_u256: U256,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    fee_min: u128,
    target_u: u128,
    slack: u128,
) -> RangeBoxBound {
    if slack > 0
        && let Some(e_plus) = e_u256.checked_add(U256::from_u128(c_d - 1))
        && let Some(lhs) = e_plus.mul_u256_u128(r_n)
        && let Some(rhs) = U256::mul_u128(slack, r_d).mul_u256_u128(c_d)
        && lhs <= rhs
    {
        return RangeBoxBound::MayCureInterior;
    }
    let Some(req_prev_n) = req_min_n.checked_add(e_u256) else {
        return RangeBoxBound::MayCureInterior;
    };
    let Ok(notional_prev) = req_prev_n.div_round_u128(c_d, RoundingMode::Up) else {
        return RangeBoxBound::MayCureInterior;
    };
    let Ok(req_prev) = U256::mul_u128(notional_prev, r_n).div_round_u128(r_d, RoundingMode::Up)
    else {
        return RangeBoxBound::MayCureInterior;
    };
    if req_prev.saturating_add(fee_min) > target_u {
        RangeBoxBound::OnlyHiCanCure
    } else {
        RangeBoxBound::MayCureInterior
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn range_box_bound_with_e_ceil(
    lo: u64,
    hi: u64,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    e_ceil: Option<u128>,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    rn_red: u128,
    d_raw: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
) -> RangeBoxBound {
    if lo > hi {
        return RangeBoxBound::CannotCureAll;
    }
    if e_u256 < U256::from_u128(a) {
        return RangeBoxBound::MayCureInterior;
    }
    let Some(rem_q) = q.checked_sub(hi) else {
        return RangeBoxBound::MayCureInterior;
    };
    let Some((req_min_n, req_min)) = req_min_at_rem_q(rem_q, e_u256, c_d, r_n, r_d) else {
        return RangeBoxBound::MayCureInterior;
    };
    let Some(fee_min) = fee_min_at_lo(lo, dir, is_sell, e_u256, a, c_d, f_n, f_d) else {
        return RangeBoxBound::MayCureInterior;
    };
    let sum_hi = req_min.saturating_add(fee_min);
    if sum_hi > target_u {
        return RangeBoxBound::CannotCureAll;
    }
    if hi <= lo {
        return RangeBoxBound::MayCureInterior;
    }
    let slack = target_u - sum_hi;
    if slack > 0
        && let Some(ec) = e_ceil
        && let Some(lhs) = ec.checked_mul(rn_red)
        && let Some(rhs) = slack.checked_mul(d_raw)
        && lhs <= rhs
    {
        return RangeBoxBound::MayCureInterior;
    }
    range_box_bound_only_hi_slow(req_min_n, e_u256, c_d, r_n, r_d, fee_min, target_u, slack)
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn eval_only_hi_can_cure(
    hi: u64,
    k_pnl: Option<u64>,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    state: &mut EuclidBlockState,
) -> EuclidBlockStep {
    if state.valid {
        state.valid = false;
    }
    match plateau_k_cures_eval(
        hi, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
    ) {
        Some(true) => EuclidBlockStep::Exact(Some(hi)),
        Some(false) => EuclidBlockStep::Exact(k_pnl),
        None => EuclidBlockStep::Unsupported,
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn zero_room_box_or_linear_probe(
    k: u64,
    block_end: u64,
    k_pnl: Option<u64>,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    e_ceil: Option<u128>,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    rn_red: u128,
    d_raw: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    evals_used: u32,
    state: &mut EuclidBlockState,
) -> Option<EuclidBlockStep> {
    match range_box_bound_with_e_ceil(
        k + 1,
        block_end,
        q,
        dir,
        is_sell,
        e_u256,
        e_ceil,
        a,
        c_d,
        r_n,
        r_d,
        rn_red,
        d_raw,
        f_n,
        f_d,
        target_u,
    ) {
        RangeBoxBound::CannotCureAll => {
            if state.valid {
                state.valid = false;
            }
            return Some(EuclidBlockStep::Exact(k_pnl));
        }
        RangeBoxBound::OnlyHiCanCure => {
            return Some(eval_only_hi_can_cure(
                block_end, k_pnl, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
                state,
            ));
        }
        RangeBoxBound::MayCureInterior => {}
    }
    let span = u128::from(block_end - k);
    if span <= 8 {
        let scan_hi = if span == 8 { k + 7 } else { block_end };
        let mut probe_evals = evals_used;
        let probe_limit = probe_evals.saturating_add(1);
        let step = match linear_plateau_scan(
            k + 1,
            scan_hi,
            q,
            dir,
            is_sell,
            e_u256,
            a,
            c_d,
            r_n,
            r_d,
            f_n,
            f_d,
            target_u,
            &mut probe_evals,
            probe_limit,
        ) {
            LinearScanResult::Found(kp) => EuclidBlockStep::Exact(Some(kp)),
            LinearScanResult::Exhausted if span < 8 => EuclidBlockStep::Exact(k_pnl),
            LinearScanResult::Exhausted => match plateau_k_cures_eval(
                block_end, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
            ) {
                Some(true) => EuclidBlockStep::Exact(Some(block_end)),
                Some(false) => EuclidBlockStep::LowerBound(block_end),
                None => EuclidBlockStep::Unsupported,
            },
            LinearScanResult::Paused(next_k) => EuclidBlockStep::LowerBound(next_k),
            LinearScanResult::Unsupported => EuclidBlockStep::Unsupported,
        };
        if state.valid {
            state.valid = false;
        }
        return Some(step);
    }
    None
}

#[cold]
#[inline(never)]
fn zero_room_specs_exceed_budget(
    specs: &[RegimeCaseSpec],
    lo: u64,
    hi: u64,
    d_raw: u128,
    total_exact_entries: u128,
    expanded_x_total: u128,
    win_max_val: u128,
) -> bool {
    if total_exact_entries <= EAGER_EXACT_Y_QUERIES {
        if expanded_x_total > 0 && win_max_val > 4_096 {
            return true;
        }
        let mut alive_exact = 0_u128;
        for spec in specs {
            if lo.max(spec.k_lo) <= spec.k_hi.min(hi) {
                for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
                    let cnt = if lx == 0 && rx == d_raw - 1 {
                        1
                    } else {
                        rx - lx + 1
                    };
                    alive_exact = alive_exact.saturating_add(cnt);
                    if alive_exact >= u128::from(EUCLID_OPS_PER_EVAL) {
                        return true;
                    }
                }
            }
        }
        false
    } else {
        if hi.saturating_sub(lo) >= 64 && total_exact_entries > 64 {
            return true;
        }
        let mut total_ivs = 0_usize;
        let mut alive_ivs = 0_u32;
        for spec in specs {
            total_ivs += spec.n_ivs;
            if total_ivs > MAX_Z_LIFT_QUERIES {
                return true;
            }
            if lo.max(spec.k_lo) <= spec.k_hi.min(hi) {
                alive_ivs = alive_ivs.saturating_add(spec.n_ivs as u32);
                if alive_ivs >= EUCLID_OPS_PER_EVAL {
                    return true;
                }
            }
        }
        false
    }
}

#[cold]
#[inline(never)]
fn zero_room_alive_queries_exceed_budget(
    euclid_queries: &[EuclidQueryEntry],
    lo: u64,
    hi: u64,
) -> bool {
    let mut alive_queries = 0_u32;
    for qe in euclid_queries {
        let eff_lo = lo.max(qe.k_lo);
        let eff_hi = qe.k_hi.min(hi);
        if eff_lo <= eff_hi {
            alive_queries += 1;
            if alive_queries >= EUCLID_OPS_PER_EVAL {
                return true;
            }
        }
    }
    false
}

#[cold]
#[inline(never)]
fn zero_room_uncached_exceed_budget(
    euclid_queries: &[EuclidQueryEntry],
    cur_lo: u64,
    borrow_lo: u64,
    search_hi: u64,
    euclid_ops: u32,
) -> bool {
    let mut need = 0_u32;
    for qe in euclid_queries {
        let eff_hi = qe.k_hi.min(search_hi);
        let eff_lo = if qe.is_borrow {
            cur_lo.max(borrow_lo).max(qe.k_lo)
        } else {
            cur_lo.max(qe.k_lo)
        };
        if eff_lo <= eff_hi
            && !(qe.solved_from != 0
                && qe.solved_from <= eff_lo
                && (qe.cached_hit == 0 || qe.cached_hit >= eff_lo))
        {
            need += 1;
            if euclid_ops + need >= EUCLID_OPS_PER_EVAL {
                return true;
            }
        }
    }
    false
}

/// Solves for the smallest `k' in (k + 1)..=block_end` satisfying the margin leg inside a
/// constant-PnL plateau (`Favorable` with `a < c_d`, `AtMark` with `a = 0`, or `Adverse`
/// with `a < c_d` plus global `U256` lower-bound pruning), or jumps straight to `k_pnl` / `None`
/// when no point in the plateau / remaining level satisfies the margin leg.
///
/// Charges `+1` to `*evals_used` for every failed candidate verification (`plateau_k_cures` or
/// periodic scan lot) up to `eval_limit`, stopping immediately and returning
/// `EuclidBlockStep::LowerBound(next_k)` as soon as `*evals_used >= eval_limit`.
#[allow(clippy::too_many_arguments)]
fn exact_next_cure_in_pnl_block_inner(
    pos: &PositionSnapshot,
    k: u64,
    block_end: u64,
    k_pnl: Option<u64>,
    e_u256: U256,
    dir: PnlDirection,
    a_u256: U256,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    proj_collateral: i128,
    base_other_req: i128,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_frames: &mut Vec<EuclidModFrame>,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
) -> EuclidBlockStep {
    let mut local_state = EuclidBlockState::empty();
    exact_next_cure_in_pnl_block_with_state(
        pos,
        k,
        block_end,
        k_pnl,
        e_u256,
        dir,
        a_u256,
        c_d,
        r_n,
        r_d,
        taker_fee_num,
        taker_fee_den,
        proj_collateral,
        base_other_req,
        evals_used,
        eval_limit,
        euclid_frames,
        euclid_queries,
        &mut local_state,
    )
}

#[allow(clippy::too_many_arguments)]
fn exact_next_cure_in_pnl_block_with_state(
    pos: &PositionSnapshot,
    k: u64,
    block_end: u64,
    k_pnl: Option<u64>,
    e_u256: U256,
    dir: PnlDirection,
    a_u256: U256,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    proj_collateral: i128,
    base_other_req: i128,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_frames: &mut Vec<EuclidModFrame>,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> EuclidBlockStep {
    if block_end <= k || e_u256.is_zero() || c_d == 0 || r_n == 0 || r_d == 0 {
        return EuclidBlockStep::Unsupported;
    }
    let Ok(f_n) = u128::try_from(taker_fee_num) else {
        return EuclidBlockStep::Unsupported;
    };
    let Ok(f_d) = u128::try_from(taker_fee_den) else {
        return EuclidBlockStep::Unsupported;
    };
    if f_d == 0 {
        return EuclidBlockStep::Unsupported;
    }
    let q = pos.quantity_lots.unsigned_abs();
    if block_end > q {
        return EuclidBlockStep::Unsupported;
    }
    if dir != PnlDirection::AtMark && a_u256.is_zero() {
        return EuclidBlockStep::Unsupported;
    }
    let is_sell = pos.quantity_lots > 0;
    let lhs_rate = U256::mul_u128(r_n, f_d);
    let rhs_rate = U256::mul_u128(f_n, r_d);

    // Global U256 continuous lower-bound prune for Adverse (`a > 0`, even when `a >= c_d`).
    if dir == PnlDirection::Adverse {
        let Some(col_headroom) = proj_collateral.checked_sub(base_other_req) else {
            return EuclidBlockStep::Unsupported;
        };
        if col_headroom < 0 {
            return EuclidBlockStep::Exact(None);
        }
        let headroom_u = col_headroom as u128;
        if lhs_rate <= rhs_rate && (!is_sell || f_n < f_d) {
            let k1 = k + 1;
            let rem_k1 = u128::from(q - k1);
            if let Some(k1_e) = e_u256.mul_u256_u128(u128::from(k1))
                && let Some(k1_a) = a_u256.mul_u256_u128(u128::from(k1))
                && let Some(k1_e_exec) = if is_sell {
                    k1_e.checked_sub(k1_a)
                } else {
                    k1_e.checked_add(k1_a)
                }
                && k1_e_exec >= U256::from_u128(c_d - 1)
                && let Some(eg_min) = k1_e_exec.checked_sub(U256::from_u128(c_d - 1))
                && let Some(term_m) = e_u256
                    .mul_u256_u128(rem_k1)
                    .and_then(|v| v.mul_u256_u128(r_n))
                    .and_then(|v| v.mul_u256_u128(f_d))
                && let Some(term_f) = eg_min.mul_u256_u128(f_n).and_then(|v| v.mul_u256_u128(r_d))
                && let Some(term_p) = k1_a.mul_u256_u128(r_d).and_then(|v| v.mul_u256_u128(f_d))
                && let Some(sum_num) = term_m
                    .checked_add(term_f)
                    .and_then(|v| v.checked_add(term_p))
                && let Some(rhs_cap) = U256::mul_u128(r_d, f_d)
                    .mul_u256_u128(c_d)
                    .and_then(|v| v.mul_u256_u128(headroom_u))
                && sum_num > rhs_cap
            {
                return EuclidBlockStep::Exact(None);
            }
        }
    }

    if a_u256 >= U256::from_u128(c_d) {
        return EuclidBlockStep::Unsupported;
    }
    let a = match dir {
        PnlDirection::AtMark => 0_u128,
        PnlDirection::Favorable | PnlDirection::Adverse => a_u256.lo,
    };

    let (c_pnl, pnl_vs_mark_i, eg_off_base, exact_no_cure_k) = match dir {
        PnlDirection::AtMark => (0_u128, 0_i128, 0_i128, None),
        PnlDirection::Favorable => {
            let Ok((c_pnl_u256, _)) = U256::mul_u128(u128::from(k), a).div_rem_u128(c_d) else {
                return EuclidBlockStep::Unsupported;
            };
            if c_pnl_u256.hi != 0 {
                return EuclidBlockStep::Unsupported;
            }
            let c_p = c_pnl_u256.lo;
            let Ok(c_p_i) = i128::try_from(c_p) else {
                return EuclidBlockStep::Unsupported;
            };
            let off = if is_sell {
                c_p_i
            } else {
                let Some(neg_off) = c_p_i.checked_add(1).and_then(|v| v.checked_neg()) else {
                    return EuclidBlockStep::Unsupported;
                };
                neg_off
            };
            (c_p, c_p_i, off, k_pnl)
        }
        PnlDirection::Adverse => {
            let k1 = k + 1;
            let Ok(c_adv) = U256::mul_u128(u128::from(k1), a).div_round_u128(c_d, RoundingMode::Up)
            else {
                return EuclidBlockStep::Unsupported;
            };
            let Ok(c_adv_i) = i128::try_from(c_adv) else {
                return EuclidBlockStep::Unsupported;
            };
            let Some(neg_pnl) = c_adv_i.checked_neg() else {
                return EuclidBlockStep::Unsupported;
            };
            let off = if is_sell { neg_pnl } else { c_adv_i - 1 };
            (c_adv, neg_pnl, off, None)
        }
    };

    let Some(target_s) = proj_collateral
        .checked_sub(base_other_req)
        .and_then(|v| v.checked_add(pnl_vs_mark_i))
    else {
        return EuclidBlockStep::Unsupported;
    };
    if target_s < 0 {
        return EuclidBlockStep::Exact(exact_no_cure_k);
    }
    let Ok(target_u) = u128::try_from(target_s) else {
        return EuclidBlockStep::Unsupported;
    };

    let Ok((e_div_cd, e_mod_cd)) = e_u256.div_rem_u128(c_d) else {
        return EuclidBlockStep::Unsupported;
    };

    if e_mod_cd == 0 {
        if e_div_cd.hi != 0 || e_div_cd.lo == 0 {
            return EuclidBlockStep::Unsupported;
        }
        let e_q = e_div_cd.lo;

        // For short adverse with e_mod_cd == 0, `kp * a == c_adv * c_d` at `block_end` raises
        // `exec_gross` by 1 vs `(c_adv - 1)`. Handle 1-lot blocks with exact `+c_adv`, or narrow
        // multi-lot blocks to `block_end - 1` with `k_pnl = Some(block_end)` so every point in
        // `(k + 1)..=eff_block_end` has exact offset `+(c_adv - 1)`.
        let (eff_block_end, eff_k_pnl, eg_off) = if dir == PnlDirection::Adverse && !is_sell {
            let be_a = U256::mul_u128(u128::from(block_end), a);
            let target_prod = U256::mul_u128(c_pnl, c_d);
            if be_a == target_prod {
                if block_end == k + 1 {
                    (block_end, k_pnl, eg_off_base + 1)
                } else {
                    (block_end - 1, Some(block_end), eg_off_base)
                }
            } else {
                (block_end, k_pnl, eg_off_base)
            }
        } else {
            (block_end, k_pnl, eg_off_base)
        };

        if lhs_rate == rhs_rate {
            let g_r = gcd_u128(r_n, r_d);
            let rn_red = r_n / g_r;
            let d_raw = r_d / g_r;

            let n_slope = U256::mul_u128(e_q, rn_red);
            let Ok((_, step)) = n_slope.div_rem_u128(d_raw) else {
                return EuclidBlockStep::Unsupported;
            };

            let q_eq = U256::mul_u128(u128::from(q), e_q);
            let Some(n1) = q_eq.mul_u256_u128(rn_red) else {
                return EuclidBlockStep::Unsupported;
            };
            let Ok((q1_u256, rem1)) = n1.div_rem_u128(d_raw) else {
                return EuclidBlockStep::Unsupported;
            };
            if q1_u256.hi != 0 {
                return EuclidBlockStep::Unsupported;
            }
            let Ok(q1) = i128::try_from(q1_u256.lo) else {
                return EuclidBlockStep::Unsupported;
            };

            let (q2, rem2) = if eg_off >= 0 {
                let n2 = U256::mul_u128(eg_off as u128, rn_red);
                let Ok((q2_u256, r2)) = n2.div_rem_u128(d_raw) else {
                    return EuclidBlockStep::Unsupported;
                };
                if q2_u256.hi != 0 {
                    return EuclidBlockStep::Unsupported;
                }
                let Ok(q2_i) = i128::try_from(q2_u256.lo) else {
                    return EuclidBlockStep::Unsupported;
                };
                (q2_i, r2)
            } else {
                let abs_off = eg_off.unsigned_abs();
                let n2_abs = U256::mul_u128(abs_off, rn_red);
                let Ok((q_abs_u256, rem_abs)) = n2_abs.div_rem_u128(d_raw) else {
                    return EuclidBlockStep::Unsupported;
                };
                if q_abs_u256.hi != 0 {
                    return EuclidBlockStep::Unsupported;
                }
                let Ok(q_abs) = i128::try_from(q_abs_u256.lo) else {
                    return EuclidBlockStep::Unsupported;
                };
                if rem_abs == 0 {
                    (-q_abs, 0_u128)
                } else {
                    let Some(q_neg) = q_abs.checked_add(1) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    (-q_neg, d_raw - rem_abs)
                }
            };

            let Some(need) = q1.checked_add(q2).and_then(|b| target_s.checked_sub(b)) else {
                return EuclidBlockStep::Unsupported;
            };
            if need < 0 {
                return EuclidBlockStep::Exact(exact_no_cure_k);
            }
            if need >= 3 {
                return EuclidBlockStep::Exact(Some(k + 1));
            }

            let b = if rem2 == 0 { d_raw } else { d_raw - rem2 };
            let mut best: Option<u64> = None;
            let mut consider = |lo_r: u128, hi_r: u128| {
                if let Some(hit) = min_k_with_mod_in_range(
                    k + 1,
                    eff_block_end,
                    step,
                    d_raw,
                    lo_r,
                    hi_r,
                    euclid_frames,
                ) {
                    best = Some(best.map_or(hit, |prev| prev.min(hit)));
                }
            };

            match need {
                0 => {
                    if rem1 == 0 && rem2 == 0 {
                        consider(0, 0);
                    }
                }
                1 => {
                    if rem2 == 0 {
                        if rem1 <= 1 {
                            consider(0, d_raw - 1);
                        } else {
                            consider(0, 0);
                            consider(rem1, d_raw - 1);
                        }
                    } else if rem1 <= b {
                        consider(rem1, b);
                    }
                }
                2 => {
                    if rem2 == 0 || b + 1 >= rem1 {
                        consider(0, d_raw - 1);
                    } else {
                        consider(0, b);
                        consider(rem1, d_raw - 1);
                    }
                }
                _ => unreachable!(),
            }

            return EuclidBlockStep::Exact(best.or(eff_k_pnl));
        }

        if lhs_rate < rhs_rate {
            let k1 = k + 1;
            let rem_k1 = u128::from(q - k1);
            let k1_eq = match u128::from(k1).checked_mul(e_q) {
                Some(v) => v,
                None => return EuclidBlockStep::Unsupported,
            };
            let eg_k1 = if eg_off >= 0 {
                let Some(v) = k1_eq.checked_add(eg_off as u128) else {
                    return EuclidBlockStep::Unsupported;
                };
                v
            } else {
                let Some(v) = k1_eq.checked_sub(eg_off.unsigned_abs()) else {
                    return EuclidBlockStep::Unsupported;
                };
                v
            };
            let rd_fd = U256::mul_u128(r_d, f_d);
            let Some(term_m) = U256::mul_u128(rem_k1, e_q)
                .mul_u256_u128(r_n)
                .and_then(|v| v.mul_u256_u128(f_d))
            else {
                return EuclidBlockStep::Unsupported;
            };
            let Some(term_f) = U256::mul_u128(eg_k1, f_n).mul_u256_u128(r_d) else {
                return EuclidBlockStep::Unsupported;
            };
            let Some(sum_num) = term_m.checked_add(term_f) else {
                return EuclidBlockStep::Unsupported;
            };
            let Some(rhs_cap) = rd_fd.mul_u256_u128(target_u) else {
                return EuclidBlockStep::Unsupported;
            };
            if sum_num > rhs_cap {
                return EuclidBlockStep::Exact(eff_k_pnl);
            }

            let eq_rn = U256::mul_u128(e_q, r_n);
            let eq_fn = U256::mul_u128(e_q, f_n);
            let p_m = r_d / gcd_u256_u128(eq_rn, r_d);
            let p_f = f_d / gcd_u256_u128(eq_fn, f_d);
            let g_p = gcd_u128(p_m, p_f);
            let Some(period) = (p_m / g_p).checked_mul(p_f) else {
                return EuclidBlockStep::Unsupported;
            };
            const LINEAR_SCAN_PER_EVAL: u32 = 8;
            if period <= 64 {
                let scan_hi = eff_block_end.min(k.saturating_add(period as u64));
                let mut rejects = 0_u32;
                for kp in k1..=scan_hi {
                    if *evals_used >= eval_limit {
                        return EuclidBlockStep::LowerBound(kp);
                    }
                    let rem_kp = u128::from(q - kp);
                    let Some(req_num) = U256::mul_u128(rem_kp, e_q).mul_u256_u128(r_n) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    let Ok(req_kp) = req_num.div_round_u128(r_d, RoundingMode::Up) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    let Some(kp_eq) = u128::from(kp).checked_mul(e_q) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    let eg_kp = if eg_off >= 0 {
                        let Some(v) = kp_eq.checked_add(eg_off as u128) else {
                            return EuclidBlockStep::Unsupported;
                        };
                        v
                    } else {
                        let Some(v) = kp_eq.checked_sub(eg_off.unsigned_abs()) else {
                            return EuclidBlockStep::Unsupported;
                        };
                        v
                    };
                    let Ok(fee_kp) =
                        U256::mul_u128(eg_kp, f_n).div_round_u128(f_d, RoundingMode::Up)
                    else {
                        return EuclidBlockStep::Unsupported;
                    };
                    let Some(total) = req_kp.checked_add(fee_kp) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    if total <= target_u {
                        return EuclidBlockStep::Exact(Some(kp));
                    }
                    rejects += 1;
                    if rejects >= LINEAR_SCAN_PER_EVAL {
                        rejects = 0;
                        *evals_used += 1;
                        if *evals_used >= eval_limit {
                            return if kp >= scan_hi {
                                EuclidBlockStep::Exact(eff_k_pnl)
                            } else {
                                EuclidBlockStep::LowerBound(kp + 1)
                            };
                        }
                    }
                }
                return EuclidBlockStep::Exact(eff_k_pnl);
            }
        }

        return EuclidBlockStep::Unsupported;
    }

    // General fractional-mark case (`e_mod_cd != 0`).
    if lhs_rate == rhs_rate {
        let g_r = gcd_u128(r_n, r_d);
        let rn_red = r_n / g_r;
        let d_raw = r_d / g_r;
        if rn_red >= d_raw {
            return EuclidBlockStep::Unsupported;
        }
        let e_ceil = if e_div_cd.hi == 0 {
            e_div_cd.lo.checked_add(1)
        } else {
            None
        };

        let Some(q_e) = e_u256.mul_u256_u128(u128::from(q)) else {
            return EuclidBlockStep::Unsupported;
        };
        let Ok((m_q_u256, r_q)) = q_e.div_rem_u128(c_d) else {
            return EuclidBlockStep::Unsupported;
        };
        if m_q_u256.hi != 0 {
            return EuclidBlockStep::Unsupported;
        }
        let m_q = m_q_u256.lo;

        let n1 = U256::mul_u128(m_q, rn_red);
        let Ok((q1_u256, rem1)) = n1.div_rem_u128(d_raw) else {
            return EuclidBlockStep::Unsupported;
        };
        if q1_u256.hi != 0 {
            return EuclidBlockStep::Unsupported;
        }
        let Ok(q1) = i128::try_from(q1_u256.lo) else {
            return EuclidBlockStep::Unsupported;
        };

        let (q1_hi, rem1_hi) = if r_q > 0 {
            let Some(m_q_hi) = m_q.checked_add(1) else {
                return EuclidBlockStep::Unsupported;
            };
            let n1_hi = U256::mul_u128(m_q_hi, rn_red);
            let Ok((q1_hi_u256, rem1_hi)) = n1_hi.div_rem_u128(d_raw) else {
                return EuclidBlockStep::Unsupported;
            };
            if q1_hi_u256.hi != 0 {
                return EuclidBlockStep::Unsupported;
            }
            let Ok(q1_hi) = i128::try_from(q1_hi_u256.lo) else {
                return EuclidBlockStep::Unsupported;
            };
            (q1_hi, rem1_hi)
        } else {
            (0_i128, 0_u128)
        };

        let compute_q2_rem2 = |off: i128| -> Option<(i128, u128)> {
            if off >= 0 {
                let n2 = U256::mul_u128(off as u128, rn_red);
                let (q2_u256, r2) = n2.div_rem_u128(d_raw).ok()?;
                if q2_u256.hi != 0 {
                    return None;
                }
                Some((i128::try_from(q2_u256.lo).ok()?, r2))
            } else {
                let n2_abs = U256::mul_u128(off.unsigned_abs(), rn_red);
                let (q_abs_u256, rem_abs) = n2_abs.div_rem_u128(d_raw).ok()?;
                if q_abs_u256.hi != 0 {
                    return None;
                }
                let q_abs = i128::try_from(q_abs_u256.lo).ok()?;
                if rem_abs == 0 {
                    Some((-q_abs, 0_u128))
                } else {
                    let q_neg = q_abs.checked_add(1)?;
                    Some((-q_neg, d_raw - rem_abs))
                }
            }
        };

        // Split exec_gross into `eg_off_main` (conservative upper bound, always a cure) and
        // optional `eg_off_borrow` (1 unit smaller, conditional on `(r_k, r_a)` / `rem_neg`).
        let (eg_off_main, eg_off_borrow, r_a_lo, r_a_hi, rem_neg_min, rem_neg_max) = match dir {
            PnlDirection::AtMark => (0_i128, None, 0_u128, 0_u128, 0_u128, 0_u128),
            PnlDirection::Favorable => {
                let c_pnl_cd = U256::mul_u128(c_pnl, c_d);
                let Some(r_a_lo_u) = U256::mul_u128(u128::from(k + 1), a).checked_sub(c_pnl_cd)
                else {
                    return EuclidBlockStep::Unsupported;
                };
                let Some(r_a_hi_u) = U256::mul_u128(u128::from(block_end), a).checked_sub(c_pnl_cd)
                else {
                    return EuclidBlockStep::Unsupported;
                };
                if r_a_lo_u.hi != 0 || r_a_lo_u.lo >= c_d || r_a_hi_u.hi != 0 || r_a_hi_u.lo >= c_d
                {
                    return EuclidBlockStep::Unsupported;
                }
                if is_sell {
                    let Some(main_off) = pnl_vs_mark_i.checked_add(1) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    (
                        main_off,
                        Some(pnl_vs_mark_i),
                        r_a_lo_u.lo,
                        r_a_hi_u.lo,
                        0,
                        0,
                    )
                } else {
                    let Some(main_off) = pnl_vs_mark_i.checked_neg() else {
                        return EuclidBlockStep::Unsupported;
                    };
                    let Some(borrow_off) =
                        pnl_vs_mark_i.checked_add(1).and_then(|v| v.checked_neg())
                    else {
                        return EuclidBlockStep::Unsupported;
                    };
                    (main_off, Some(borrow_off), r_a_lo_u.lo, r_a_hi_u.lo, 0, 0)
                }
            }
            PnlDirection::Adverse => {
                let c_adv_cd = U256::mul_u128(c_pnl, c_d);
                let Some(rem_neg_max_u) =
                    c_adv_cd.checked_sub(U256::mul_u128(u128::from(k + 1), a))
                else {
                    return EuclidBlockStep::Unsupported;
                };
                let Some(rem_neg_min_u) =
                    c_adv_cd.checked_sub(U256::mul_u128(u128::from(block_end), a))
                else {
                    return EuclidBlockStep::Unsupported;
                };
                if rem_neg_max_u.hi != 0
                    || rem_neg_max_u.lo >= c_d
                    || rem_neg_min_u.hi != 0
                    || rem_neg_min_u.lo >= c_d
                {
                    return EuclidBlockStep::Unsupported;
                }
                if is_sell {
                    let Some(main_off) = pnl_vs_mark_i.checked_add(1) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    (
                        main_off,
                        Some(pnl_vs_mark_i),
                        0,
                        0,
                        rem_neg_min_u.lo,
                        rem_neg_max_u.lo,
                    )
                } else {
                    let Some(main_off) = pnl_vs_mark_i.checked_neg() else {
                        return EuclidBlockStep::Unsupported;
                    };
                    (
                        main_off,
                        Some(main_off - 1),
                        0,
                        0,
                        rem_neg_min_u.lo,
                        rem_neg_max_u.lo,
                    )
                }
            }
        };

        let Some((q2_main, rem2_main)) = compute_q2_rem2(eg_off_main) else {
            return EuclidBlockStep::Unsupported;
        };
        let Some(need_main_a) = q1
            .checked_add(q2_main)
            .and_then(|b| target_s.checked_sub(b))
        else {
            return EuclidBlockStep::Unsupported;
        };
        let need_main_b = if r_q > 0 {
            let Some(n) = q1_hi
                .checked_add(q2_main)
                .and_then(|b| target_s.checked_sub(b))
            else {
                return EuclidBlockStep::Unsupported;
            };
            n
        } else {
            -1
        };

        if (r_q == 0 && need_main_a >= 3) || (r_q > 0 && need_main_a >= 3 && need_main_b >= 3) {
            return EuclidBlockStep::Exact(Some(k + 1));
        }

        let mut specs = [RegimeCaseSpec {
            ivs: [(0, 0); 4],
            n_ivs: 0,
            r_lo: 0,
            r_hi: 0,
            k_lo: 0,
            k_hi: 0,
            is_borrow: false,
        }; 4];
        let mut n_specs = 0_usize;

        let b_main = if rem2_main == 0 {
            d_raw
        } else {
            d_raw - rem2_main
        };
        let (ivs_ma, n_ma) = compute_mod_intervals(need_main_a, rem1, rem2_main, d_raw, b_main);
        if n_ma > 0 {
            let mut ivs4 = [(0_u128, 0_u128); 4];
            ivs4[..n_ma].copy_from_slice(&ivs_ma[..n_ma]);
            specs[n_specs] = RegimeCaseSpec {
                ivs: ivs4,
                n_ivs: n_ma,
                r_lo: r_q,
                r_hi: c_d - 1,
                k_lo: k + 1,
                k_hi: block_end,
                is_borrow: false,
            };
            n_specs += 1;
        }
        let (ivs_mb, n_mb) = if r_q > 0 {
            compute_mod_intervals(need_main_b, rem1_hi, rem2_main, d_raw, b_main)
        } else {
            ([(0, 0); 2], 0)
        };
        if n_mb > 0 {
            let mut ivs4 = [(0_u128, 0_u128); 4];
            ivs4[..n_mb].copy_from_slice(&ivs_mb[..n_mb]);
            specs[n_specs] = RegimeCaseSpec {
                ivs: ivs4,
                n_ivs: n_mb,
                r_lo: 0,
                r_hi: r_q - 1,
                k_lo: k + 1,
                k_hi: block_end,
                is_borrow: false,
            };
            n_specs += 1;
        }

        if let Some(off_b) = eg_off_borrow {
            let Some((q2_borrow, rem2_borrow)) = compute_q2_rem2(off_b) else {
                return EuclidBlockStep::Unsupported;
            };
            let b_borrow = if rem2_borrow == 0 {
                d_raw
            } else {
                d_raw - rem2_borrow
            };
            let intersect_borrow =
                |base_r_lo: u128, base_r_hi: u128| -> Option<(u128, u128, u64, u64)> {
                    match (dir, is_sell) {
                        (PnlDirection::AtMark, _) => None,
                        (PnlDirection::Favorable, false) => {
                            if r_a_hi == 0 {
                                return None;
                            }
                            let eff_r_lo = base_r_lo;
                            let eff_r_hi = base_r_hi.min(r_a_hi - 1);
                            if eff_r_lo > eff_r_hi {
                                return None;
                            }
                            let k_lo_b = if eff_r_lo > 0 {
                                let num = U256::mul_u128(c_pnl, c_d)
                                    .checked_add(U256::from_u128(eff_r_lo))?
                                    .checked_add(U256::ONE)?;
                                let min_kp = num.div_round_u128(a, RoundingMode::Up).ok()?;
                                u64::try_from(min_kp).ok()?.max(k + 1)
                            } else {
                                k + 1
                            };
                            (k_lo_b <= block_end).then_some((eff_r_lo, eff_r_hi, k_lo_b, block_end))
                        }
                        (PnlDirection::Favorable, true) => {
                            let eff_r_lo = base_r_lo;
                            let eff_r_hi = base_r_hi.min(c_d - 1 - r_a_lo);
                            if eff_r_lo > eff_r_hi {
                                return None;
                            }
                            let num = U256::mul_u128(c_pnl, c_d)
                                .checked_add(U256::from_u128(c_d))?
                                .checked_sub(U256::from_u128(eff_r_lo))?
                                .checked_sub(U256::ONE)?;
                            let (max_kp_u, _) = num.div_rem_u128(a).ok()?;
                            let k_hi_b = if max_kp_u.hi == 0 {
                                u64::try_from(max_kp_u.lo).map_or(block_end, |v| v.min(block_end))
                            } else {
                                block_end
                            };
                            (k < k_hi_b).then_some((eff_r_lo, eff_r_hi, k + 1, k_hi_b))
                        }
                        (PnlDirection::Adverse, false) => {
                            if rem_neg_max == 0 {
                                return None;
                            }
                            let eff_r_lo = base_r_lo;
                            let eff_r_hi = base_r_hi.min(rem_neg_max - 1);
                            if eff_r_lo > eff_r_hi {
                                return None;
                            }
                            let num = U256::mul_u128(c_pnl, c_d)
                                .checked_sub(U256::from_u128(eff_r_lo))?
                                .checked_sub(U256::ONE)?;
                            let (max_kp_u, _) = num.div_rem_u128(a).ok()?;
                            let k_hi_b = if max_kp_u.hi == 0 {
                                u64::try_from(max_kp_u.lo).map_or(block_end, |v| v.min(block_end))
                            } else {
                                block_end
                            };
                            (k < k_hi_b).then_some((eff_r_lo, eff_r_hi, k + 1, k_hi_b))
                        }
                        (PnlDirection::Adverse, true) => {
                            let eff_r_lo = base_r_lo;
                            let eff_r_hi = base_r_hi.min(c_d - 1 - rem_neg_min);
                            if eff_r_lo > eff_r_hi {
                                return None;
                            }
                            let k_lo_b = if eff_r_lo > 0 {
                                let num = U256::mul_u128(c_pnl - 1, c_d)
                                    .checked_add(U256::from_u128(eff_r_lo))?
                                    .checked_add(U256::ONE)?;
                                let min_kp = num.div_round_u128(a, RoundingMode::Up).ok()?;
                                u64::try_from(min_kp).ok()?.max(k + 1)
                            } else {
                                k + 1
                            };
                            (k_lo_b <= block_end).then_some((eff_r_lo, eff_r_hi, k_lo_b, block_end))
                        }
                    }
                };

            let Some(need_borrow_a) = q1
                .checked_add(q2_borrow)
                .and_then(|b| target_s.checked_sub(b))
            else {
                return EuclidBlockStep::Unsupported;
            };
            let (ivs_ba_raw, n_ba_raw) =
                compute_mod_intervals(need_borrow_a, rem1, rem2_borrow, d_raw, b_borrow);
            let (ivs_ba, n_ba) = subtract_intervals(&ivs_ba_raw, n_ba_raw, &ivs_ma, n_ma);
            if n_ba > 0
                && let Some((eff_r_lo, eff_r_hi, k_lo_b, k_hi_b)) = intersect_borrow(r_q, c_d - 1)
            {
                specs[n_specs] = RegimeCaseSpec {
                    ivs: ivs_ba,
                    n_ivs: n_ba,
                    r_lo: eff_r_lo,
                    r_hi: eff_r_hi,
                    k_lo: k_lo_b,
                    k_hi: k_hi_b,
                    is_borrow: true,
                };
                n_specs += 1;
            }
            if r_q > 0 {
                let Some(need_borrow_b) = q1_hi
                    .checked_add(q2_borrow)
                    .and_then(|b| target_s.checked_sub(b))
                else {
                    return EuclidBlockStep::Unsupported;
                };
                let (ivs_bb_raw, n_bb_raw) =
                    compute_mod_intervals(need_borrow_b, rem1_hi, rem2_borrow, d_raw, b_borrow);
                let (ivs_bb, n_bb) = subtract_intervals(&ivs_bb_raw, n_bb_raw, &ivs_mb, n_mb);
                if n_bb > 0
                    && let Some((eff_r_lo, eff_r_hi, k_lo_b, k_hi_b)) = intersect_borrow(0, r_q - 1)
                {
                    specs[n_specs] = RegimeCaseSpec {
                        ivs: ivs_bb,
                        n_ivs: n_bb,
                        r_lo: eff_r_lo,
                        r_hi: eff_r_hi,
                        k_lo: k_lo_b,
                        k_hi: k_hi_b,
                        is_borrow: true,
                    };
                    n_specs += 1;
                }
            }
        }

        if n_specs == 0 {
            if state.valid {
                state.valid = false;
            }
            return EuclidBlockStep::Exact(k_pnl);
        }
        let mut zero_room_box_checked = false;
        if !state.valid && *evals_used >= eval_limit {
            if let Some(step) = zero_room_box_or_linear_probe(
                k,
                block_end,
                k_pnl,
                q,
                dir,
                is_sell,
                e_u256,
                e_ceil,
                a,
                c_d,
                r_n,
                r_d,
                rn_red,
                d_raw,
                f_n,
                f_d,
                target_u,
                *evals_used,
                state,
            ) {
                return step;
            }
            zero_room_box_checked = true;
        }

        let mut n_full_cd = 0_usize;
        let mut expanded_x_total = 0_u128;
        for spec in &specs[..n_specs] {
            for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
                if lx == 0 && rx == d_raw - 1 {
                    n_full_cd += 1;
                } else {
                    expanded_x_total = expanded_x_total.saturating_add(rx - lx + 1);
                }
            }
        }
        let total_exact_entries = (n_full_cd as u128).saturating_add(expanded_x_total);

        let dir_code: u8 = match dir {
            PnlDirection::Favorable => 0,
            PnlDirection::AtMark => 1,
            PnlDirection::Adverse => 2,
        };
        let total_chunks_all = if total_exact_entries == 0 {
            1_usize
        } else {
            let chunks_u128 = 1_u128 + (total_exact_entries - 1) / (MAX_EXACT_Y_QUERIES as u128);
            usize::try_from(chunks_u128).unwrap_or(usize::MAX)
        };
        let z_escalate_threshold: u128 = (total_exact_entries / 32).max(5);

        macro_rules! make_prob_ctx {
            () => {
                EuclidProblemCtx {
                    specs: &specs[..n_specs],
                    q,
                    k_pnl,
                    block_end,
                    dir,
                    dir_code,
                    is_sell,
                    e_u256,
                    a,
                    c_d,
                    c_pnl,
                    rn_red,
                    d_raw,
                    r_n,
                    r_d,
                    f_n,
                    f_d,
                    target_u,
                    expanded_x_total,
                    total_exact_entries,
                    total_chunks_all,
                }
            };
        }

        let mut st_escalated;
        let mut st_has_superset;
        let mut st_z_rejects = 0_u32;
        let mut st_chunk_idx = 0_usize;
        let mut st_total_chunks;
        let mut st_chunk_search_lo = k + 1;
        let mut st_chunk_search_hi = block_end;
        let mut st_chunk_best_cure: Option<u64> = None;
        let mut st_cur_lo = k + 1;
        let mut st_borrow_lo = k + 1;
        let mut st_m_mod;
        let mut st_step_w;
        let mut st_step_z;

        macro_rules! pack_lv {
            () => {
                LocalEuclidVars {
                    escalated: st_escalated,
                    has_superset: st_has_superset,
                    z_rejects: st_z_rejects,
                    chunk_idx: st_chunk_idx,
                    total_chunks: st_total_chunks,
                    chunk_search_lo: st_chunk_search_lo,
                    chunk_search_hi: st_chunk_search_hi,
                    chunk_best_cure: st_chunk_best_cure,
                    cur_lo: st_cur_lo,
                    borrow_lo: st_borrow_lo,
                    m_mod: st_m_mod,
                    step_w: st_step_w,
                    step_z: st_step_z,
                }
            };
        }
        macro_rules! unpack_lv {
            ($lv:expr) => {{
                let lv = $lv;
                st_escalated = lv.escalated;
                st_has_superset = lv.has_superset;
                st_z_rejects = lv.z_rejects;
                st_chunk_idx = lv.chunk_idx;
                st_total_chunks = lv.total_chunks;
                st_chunk_search_lo = lv.chunk_search_lo;
                st_chunk_search_hi = lv.chunk_search_hi;
                st_chunk_best_cure = lv.chunk_best_cure;
                st_cur_lo = lv.cur_lo;
                st_borrow_lo = lv.borrow_lo;
                st_m_mod = lv.m_mod;
                st_step_w = lv.step_w;
                st_step_z = lv.step_z;
            }};
        }

        if euclid_queries.capacity() < MAX_EXACT_Y_QUERIES {
            euclid_queries.reserve_exact(MAX_EXACT_Y_QUERIES);
        }
        let cache_matches = state.valid
            && state.dir == dir_code
            && state.c_pnl == c_pnl
            && state.target_u == target_u
            && block_end <= state.block_end
            && (k + 1) >= state.chunk_search_lo
            && !state
                .chunk_best_cure
                .is_some_and(|bc| k >= bc || bc > block_end)
            && (k < state.chunk_search_hi
                || state
                    .chunk_best_cure
                    .is_some_and(|bc| bc == k + 1 && bc <= block_end))
            && (state.escalated || !euclid_queries.is_empty());

        let mut effective_eval_limit = eval_limit;
        let mut zero_room_probe_saved_evals: Option<u32> = None;
        if cache_matches {
            let prob_ctx = make_prob_ctx!();
            match resume_euclid_state(k, &prob_ctx, evals_used, eval_limit, euclid_queries, state) {
                Ok(lv) => unpack_lv!(lv),
                Err(step) => return step,
            }
        } else {
            let mut box_checked = zero_room_box_checked;
            if *evals_used >= eval_limit {
                if !box_checked {
                    if let Some(step) = zero_room_box_or_linear_probe(
                        k,
                        block_end,
                        k_pnl,
                        q,
                        dir,
                        is_sell,
                        e_u256,
                        e_ceil,
                        a,
                        c_d,
                        r_n,
                        r_d,
                        rn_red,
                        d_raw,
                        f_n,
                        f_d,
                        target_u,
                        *evals_used,
                        state,
                    ) {
                        return step;
                    }
                    box_checked = true;
                }
                if *evals_used == u32::MAX {
                    if state.valid {
                        state.valid = false;
                    }
                    return EuclidBlockStep::LowerBound(k + 1);
                }
                zero_room_probe_saved_evals = Some(*evals_used);
                effective_eval_limit = *evals_used + 1;
            }
            let remaining_span = u128::from(block_end - k);
            if zero_room_probe_saved_evals.is_none() && remaining_span <= 8 {
                if range_cannot_cure(
                    k + 1,
                    block_end,
                    q,
                    dir,
                    is_sell,
                    e_u256,
                    a,
                    c_d,
                    r_n,
                    r_d,
                    f_n,
                    f_d,
                    target_u,
                ) {
                    if state.valid {
                        state.valid = false;
                    }
                    return EuclidBlockStep::Exact(k_pnl);
                }
                let prob_ctx = make_prob_ctx!();
                st_escalated = false;
                st_has_superset = false;
                st_total_chunks = 1;
                st_m_mod = 0;
                st_step_w = 0;
                st_step_z = 0;
                let mut lv = pack_lv!();
                return run_linear_with_state(
                    k + 1,
                    block_end,
                    &prob_ctx,
                    &mut lv,
                    evals_used,
                    eval_limit,
                    euclid_queries,
                    state,
                );
            }
            if !box_checked {
                match range_box_bound_with_e_ceil(
                    k + 1,
                    block_end,
                    q,
                    dir,
                    is_sell,
                    e_u256,
                    e_ceil,
                    a,
                    c_d,
                    r_n,
                    r_d,
                    rn_red,
                    d_raw,
                    f_n,
                    f_d,
                    target_u,
                ) {
                    RangeBoxBound::CannotCureAll => {
                        if state.valid {
                            state.valid = false;
                        }
                        return EuclidBlockStep::Exact(k_pnl);
                    }
                    RangeBoxBound::OnlyHiCanCure => {
                        return eval_only_hi_can_cure(
                            block_end, k_pnl, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d,
                            target_u, state,
                        );
                    }
                    RangeBoxBound::MayCureInterior => {}
                }
            }

            let win_max_val_pre = if dir == PnlDirection::Favorable && !is_sell {
                r_a_hi
            } else if dir == PnlDirection::Adverse && is_sell {
                c_d - rem_neg_min
            } else {
                0_u128
            };
            if zero_room_probe_saved_evals.is_some()
                && zero_room_specs_exceed_budget(
                    &specs[..n_specs],
                    k + 1,
                    block_end,
                    d_raw,
                    total_exact_entries,
                    expanded_x_total,
                    win_max_val_pre,
                )
            {
                if state.valid {
                    state.valid = false;
                }
                return EuclidBlockStep::LowerBound(k + 1);
            }

            if total_exact_entries <= EAGER_EXACT_Y_QUERIES
                && let Some((m_mod, step_w, inv_rn)) =
                    compute_ylift_params(expanded_x_total, c_d, d_raw, e_u256, rn_red)
            {
                st_escalated = true;
                st_has_superset = false;
                st_total_chunks = 1;
                st_m_mod = m_mod;
                st_step_w = step_w;
                st_step_z = 0;
                if !build_exact_y_eager(&specs[..n_specs], inv_rn, c_d, d_raw, euclid_queries) {
                    if state.valid {
                        state.valid = false;
                    }
                    return EuclidBlockStep::Unsupported;
                }
            } else if let Some((m_mod, step_z, has_superset)) = build_z_lift(
                &specs[..n_specs],
                e_u256,
                rn_red,
                c_d,
                d_raw,
                MAX_Z_LIFT_QUERIES,
                euclid_queries,
            ) {
                st_escalated = false;
                st_has_superset = has_superset;
                st_total_chunks = 1;
                st_m_mod = m_mod;
                st_step_w = 0;
                st_step_z = step_z;
            } else if zero_room_probe_saved_evals.is_some() {
                if state.valid {
                    state.valid = false;
                }
                return EuclidBlockStep::LowerBound(k + 1);
            } else {
                let prob_ctx = make_prob_ctx!();
                st_escalated = false;
                st_has_superset = false;
                st_total_chunks = 1;
                st_m_mod = 0;
                st_step_w = 0;
                st_step_z = 0;
                let mut lv = pack_lv!();
                if let Some(step) = initial_ylift_fallback(
                    k,
                    &prob_ctx,
                    &mut lv,
                    evals_used,
                    eval_limit,
                    euclid_queries,
                    state,
                ) {
                    return step;
                }
                unpack_lv!(lv);
            }
            if zero_room_probe_saved_evals.is_some()
                && zero_room_alive_queries_exceed_budget(euclid_queries, k + 1, block_end)
            {
                if state.valid {
                    state.valid = false;
                }
                return EuclidBlockStep::LowerBound(k + 1);
            }
        }

        let eval_limit = effective_eval_limit;
        let step = 'fresh: {
            let c_pnl_cd = U256::mul_u128(c_pnl, c_d);
            let (win_base, win_max_val) = if dir == PnlDirection::Favorable && !is_sell {
                (c_pnl_cd, r_a_hi)
            } else if dir == PnlDirection::Adverse && is_sell {
                (U256::mul_u128(c_pnl - 1, c_d), c_d - rem_neg_min)
            } else {
                (U256::ZERO, 0_u128)
            };
            let mut euclid_ops = 0_u32;

            macro_rules! pause_lb {
                () => {
                    write_euclid_state_and_pause(
                        state,
                        dir_code,
                        c_pnl,
                        target_u,
                        block_end,
                        st_escalated,
                        st_has_superset,
                        st_z_rejects,
                        st_chunk_idx,
                        st_total_chunks,
                        st_chunk_search_lo,
                        st_chunk_search_hi,
                        st_chunk_best_cure,
                        st_cur_lo,
                        st_borrow_lo,
                        st_m_mod,
                        st_step_w,
                        st_step_z,
                        k_pnl,
                    )
                };
            }

            for _ in 0..65_536_u32 {
                let active_hi = st_chunk_search_hi;
                let n_queries = euclid_queries.len();
                if n_queries == 0 || st_cur_lo > active_hi {
                    if st_escalated && st_chunk_idx + 1 < st_total_chunks {
                        match advance_euclid_chunk_scalar(
                            &specs[..n_specs],
                            q,
                            k_pnl,
                            block_end,
                            dir,
                            dir_code,
                            is_sell,
                            e_u256,
                            a,
                            c_d,
                            c_pnl,
                            rn_red,
                            d_raw,
                            r_n,
                            r_d,
                            f_n,
                            f_d,
                            target_u,
                            expanded_x_total,
                            total_exact_entries,
                            total_chunks_all,
                            pack_lv!(),
                            evals_used,
                            eval_limit,
                            euclid_queries,
                            state,
                        ) {
                            Ok(lv) => unpack_lv!(lv),
                            Err(step) => break 'fresh step,
                        }
                        continue;
                    }
                    if state.valid {
                        state.valid = false;
                    }
                    break 'fresh EuclidBlockStep::Exact(st_chunk_best_cure.or(k_pnl));
                }

                let has_main = euclid_queries.iter().any(|q_entry| !q_entry.is_borrow);
                let mut best: Option<u64> = None;
                let mut any_main_alive = false;
                let mut idx = 0_usize;
                while idx < n_queries {
                    let q_entry = &mut euclid_queries[idx];
                    let eff_k_hi = q_entry.k_hi.min(active_hi);
                    let eff_lo = if q_entry.is_borrow {
                        st_cur_lo.max(st_borrow_lo).max(q_entry.k_lo)
                    } else {
                        st_cur_lo.max(q_entry.k_lo)
                    };
                    if eff_lo > eff_k_hi {
                        idx += 1;
                        continue;
                    }
                    if let Some(b) = best
                        && eff_lo >= b
                    {
                        if !q_entry.is_borrow {
                            any_main_alive = true;
                        }
                        idx += 1;
                        continue;
                    }
                    let is_windowed_borrow = q_entry.is_borrow
                        && q_entry.mod_kind != 2
                        && ((dir == PnlDirection::Favorable && !is_sell)
                            || (dir == PnlDirection::Adverse && is_sell));
                    let is_tight_adv_borrow = q_entry.is_borrow
                        && q_entry.mod_kind != 2
                        && dir == PnlDirection::Adverse
                        && !is_sell;
                    let cache_valid = if is_windowed_borrow {
                        q_entry.solved_from != 0
                            && q_entry.solved_from <= eff_lo
                            && eff_lo <= q_entry.win_k_hi
                            && ((q_entry.cached_hit != 0 && q_entry.cached_hit >= eff_lo)
                                || (q_entry.cached_hit == 0 && q_entry.win_k_hi >= eff_k_hi))
                    } else {
                        q_entry.solved_from != 0
                            && q_entry.solved_from <= eff_lo
                            && (q_entry.cached_hit == 0 || q_entry.cached_hit >= eff_lo)
                    };
                    let hit = if cache_valid {
                        (q_entry.cached_hit != 0 && q_entry.cached_hit <= eff_k_hi)
                            .then_some(q_entry.cached_hit)
                    } else {
                        let (modulus, step) = match q_entry.mod_kind {
                            0 => (c_d, e_mod_cd),
                            1 => (st_m_mod, st_step_w),
                            _ => (st_m_mod, st_step_z),
                        };
                        if is_windowed_borrow {
                            let mut w_lo = if q_entry.solved_from != 0
                                && q_entry.solved_from <= eff_lo
                                && q_entry.cached_hit == 0
                                && eff_lo <= q_entry.win_k_hi
                            {
                                q_entry.win_k_hi + 1
                            } else {
                                eff_lo
                            };
                            let solved_start = if w_lo == eff_lo {
                                eff_lo
                            } else {
                                q_entry.solved_from
                            };
                            let mut hit_found: Option<u64> = None;
                            let mut handled_full = false;
                            // For mod_kind == 1 (exact y-lift modulo c_d * d_raw), each query covers
                            // only 1/d_raw of residues; probe [w_lo, eff_k_hi] once first so sparse
                            // empty queries finish in 1 Euclid call instead of O(log c_d) windows,
                            // falling back to span-doubling from h+1 only on a false borrow hit.
                            if q_entry.mod_kind == 1 && q_entry.win_k_hi == 0 && w_lo <= eff_k_hi {
                                if *evals_used >= eval_limit {
                                    break 'fresh pause_lb!();
                                }
                                let h_full = min_k_with_mod_in_range(
                                    w_lo,
                                    eff_k_hi,
                                    step,
                                    modulus,
                                    q_entry.lo_mod,
                                    q_entry.hi_mod,
                                    euclid_frames,
                                );
                                match h_full {
                                    None => {
                                        q_entry.win_k_hi = eff_k_hi;
                                        q_entry.solved_from = solved_start;
                                        q_entry.cached_hit = 0;
                                        handled_full = true;
                                    }
                                    Some(h) => {
                                        let is_genuine = U256::mul_u128(u128::from(h), e_mod_cd)
                                            .div_rem_u128(c_d)
                                            .ok()
                                            .zip(
                                                U256::mul_u128(u128::from(h), a)
                                                    .checked_sub(win_base),
                                            )
                                            .is_some_and(|((_, rk_h), val_h)| {
                                                val_h.hi == 0 && rk_h < val_h.lo
                                            });
                                        if is_genuine {
                                            q_entry.win_k_hi = eff_k_hi;
                                            q_entry.solved_from = solved_start;
                                            q_entry.cached_hit = h;
                                            hit_found = Some(h);
                                            handled_full = true;
                                        } else {
                                            q_entry.win_k_hi = h;
                                            q_entry.solved_from = solved_start;
                                            q_entry.cached_hit = 0;
                                            w_lo = h.saturating_add(1);
                                        }
                                    }
                                }
                                euclid_ops += 1;
                                if euclid_ops >= EUCLID_OPS_PER_EVAL {
                                    euclid_ops = 0;
                                    *evals_used += 1;
                                    if *evals_used >= eval_limit
                                        && (!handled_full || hit_found.is_none())
                                    {
                                        break 'fresh pause_lb!();
                                    }
                                }
                            }
                            if !handled_full {
                                if zero_room_probe_saved_evals.is_some() && win_max_val > 4_096 {
                                    break 'fresh pause_lb!();
                                }
                                loop {
                                    if w_lo > eff_k_hi || best.is_some_and(|b| w_lo >= b) {
                                        break;
                                    }
                                    if *evals_used >= eval_limit {
                                        break 'fresh pause_lb!();
                                    }
                                    let val_s_u =
                                        U256::mul_u128(u128::from(w_lo), a).checked_sub(win_base);
                                    let span = match val_s_u {
                                        Some(v) if v.hi == 0 && v.lo > q_entry.base_r_lo => {
                                            v.lo - q_entry.base_r_lo
                                        }
                                        _ => 1,
                                    };
                                    let val_cap = q_entry
                                        .base_r_lo
                                        .saturating_add(
                                            span.saturating_mul(2).max(span.saturating_add(a)),
                                        )
                                        .min(win_max_val);
                                    let new_wkhi = win_base
                                        .checked_add(U256::from_u128(val_cap))
                                        .and_then(|num| num.div_rem_u128(a).ok())
                                        .map_or(eff_k_hi, |(q_u, _)| {
                                            if q_u.hi == 0 {
                                                u64::try_from(q_u.lo)
                                                    .map_or(eff_k_hi, |v| v.clamp(w_lo, eff_k_hi))
                                            } else {
                                                eff_k_hi
                                            }
                                        });
                                    let win_r_hi = q_entry.base_r_hi.min(val_cap.saturating_sub(1));
                                    let (lo_m, hi_m) = if win_r_hi >= q_entry.base_r_lo {
                                        (
                                            q_entry.y_offset + q_entry.base_r_lo,
                                            q_entry.y_offset + win_r_hi,
                                        )
                                    } else {
                                        (q_entry.lo_mod, q_entry.hi_mod)
                                    };
                                    let hit_w = min_k_with_mod_in_range(
                                        w_lo,
                                        new_wkhi,
                                        step,
                                        modulus,
                                        lo_m,
                                        hi_m,
                                        euclid_frames,
                                    );
                                    q_entry.win_k_hi = new_wkhi;
                                    q_entry.solved_from = solved_start;
                                    q_entry.cached_hit = hit_w.unwrap_or(0);
                                    euclid_ops += 1;
                                    if euclid_ops >= EUCLID_OPS_PER_EVAL {
                                        euclid_ops = 0;
                                        *evals_used += 1;
                                        if *evals_used >= eval_limit {
                                            break 'fresh pause_lb!();
                                        }
                                    }
                                    if let Some(h) = hit_w {
                                        hit_found = Some(h);
                                        break;
                                    }
                                    if new_wkhi >= eff_k_hi {
                                        break;
                                    }
                                    w_lo = new_wkhi + 1;
                                }
                            }
                            hit_found
                        } else if is_tight_adv_borrow {
                            let rem_neg_eff_u =
                                c_pnl_cd.checked_sub(U256::mul_u128(u128::from(eff_lo), a));
                            match rem_neg_eff_u {
                                Some(rn) if rn.hi == 0 && rn.lo <= q_entry.base_r_lo => {
                                    q_entry.solved_from = eff_lo;
                                    q_entry.cached_hit = 0;
                                    None
                                }
                                Some(rn) if rn.hi == 0 => {
                                    if *evals_used >= eval_limit {
                                        break 'fresh pause_lb!();
                                    }
                                    let win_r_hi = q_entry.base_r_hi.min(rn.lo - 1);
                                    let lo_m = q_entry.y_offset + q_entry.base_r_lo;
                                    let hi_m = q_entry.y_offset + win_r_hi;
                                    let h = min_k_with_mod_in_range(
                                        eff_lo,
                                        eff_k_hi,
                                        step,
                                        modulus,
                                        lo_m,
                                        hi_m,
                                        euclid_frames,
                                    );
                                    q_entry.solved_from = eff_lo;
                                    q_entry.cached_hit = h.unwrap_or(0);
                                    euclid_ops += 1;
                                    if euclid_ops >= EUCLID_OPS_PER_EVAL {
                                        euclid_ops = 0;
                                        *evals_used += 1;
                                        if *evals_used >= eval_limit {
                                            break 'fresh pause_lb!();
                                        }
                                    }
                                    h
                                }
                                _ => {
                                    if *evals_used >= eval_limit {
                                        break 'fresh pause_lb!();
                                    }
                                    let h = min_k_with_mod_in_range(
                                        eff_lo,
                                        eff_k_hi,
                                        step,
                                        modulus,
                                        q_entry.lo_mod,
                                        q_entry.hi_mod,
                                        euclid_frames,
                                    );
                                    q_entry.solved_from = eff_lo;
                                    q_entry.cached_hit = h.unwrap_or(0);
                                    euclid_ops += 1;
                                    if euclid_ops >= EUCLID_OPS_PER_EVAL {
                                        euclid_ops = 0;
                                        *evals_used += 1;
                                        if *evals_used >= eval_limit {
                                            break 'fresh pause_lb!();
                                        }
                                    }
                                    h
                                }
                            }
                        } else {
                            if *evals_used >= eval_limit {
                                break 'fresh pause_lb!();
                            }
                            let h = min_k_with_mod_in_range(
                                eff_lo,
                                eff_k_hi,
                                step,
                                modulus,
                                q_entry.lo_mod,
                                q_entry.hi_mod,
                                euclid_frames,
                            );
                            q_entry.solved_from = eff_lo;
                            q_entry.cached_hit = h.unwrap_or(0);
                            euclid_ops += 1;
                            if euclid_ops >= EUCLID_OPS_PER_EVAL {
                                euclid_ops = 0;
                                *evals_used += 1;
                                if *evals_used >= eval_limit {
                                    break 'fresh pause_lb!();
                                }
                            }
                            h
                        }
                    };
                    let is_borrow = q_entry.is_borrow;
                    if let Some(h) = hit {
                        if !is_borrow {
                            any_main_alive = true;
                        }
                        best = Some(best.map_or(h, |p| p.min(h)));
                        if best == Some(st_cur_lo) {
                            if !is_borrow
                                || euclid_queries[(idx + 1)..n_queries]
                                    .iter()
                                    .any(|q| !q.is_borrow)
                            {
                                any_main_alive = true;
                            }
                            break;
                        }
                    }
                    idx += 1;
                }
                let Some(cand) = best else {
                    if st_escalated && st_chunk_idx + 1 < st_total_chunks {
                        match advance_euclid_chunk_scalar(
                            &specs[..n_specs],
                            q,
                            k_pnl,
                            block_end,
                            dir,
                            dir_code,
                            is_sell,
                            e_u256,
                            a,
                            c_d,
                            c_pnl,
                            rn_red,
                            d_raw,
                            r_n,
                            r_d,
                            f_n,
                            f_d,
                            target_u,
                            expanded_x_total,
                            total_exact_entries,
                            total_chunks_all,
                            pack_lv!(),
                            evals_used,
                            eval_limit,
                            euclid_queries,
                            state,
                        ) {
                            Ok(lv) => unpack_lv!(lv),
                            Err(step) => break 'fresh step,
                        }
                        continue;
                    }
                    if state.valid {
                        state.valid = false;
                    }
                    break 'fresh EuclidBlockStep::Exact(st_chunk_best_cure.or(k_pnl));
                };
                let Some(cures) = plateau_k_cures_eval(
                    cand, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
                ) else {
                    if state.valid {
                        state.valid = false;
                    }
                    break 'fresh EuclidBlockStep::Unsupported;
                };
                if cures {
                    if st_total_chunks <= 1 {
                        if state.valid {
                            state.valid = false;
                        }
                        break 'fresh EuclidBlockStep::Exact(Some(cand));
                    }
                    st_chunk_best_cure = Some(st_chunk_best_cure.map_or(cand, |b| b.min(cand)));
                    if cand <= st_chunk_search_lo {
                        if state.valid {
                            state.valid = false;
                        }
                        break 'fresh EuclidBlockStep::Exact(Some(cand));
                    }
                    st_chunk_search_hi = st_chunk_search_hi.min(cand - 1);
                    if range_cannot_cure(
                        st_chunk_search_lo,
                        st_chunk_search_hi,
                        q,
                        dir,
                        is_sell,
                        e_u256,
                        a,
                        c_d,
                        r_n,
                        r_d,
                        f_n,
                        f_d,
                        target_u,
                    ) {
                        if state.valid {
                            state.valid = false;
                        }
                        break 'fresh EuclidBlockStep::Exact(st_chunk_best_cure);
                    }
                    if st_chunk_idx + 1 < st_total_chunks {
                        match advance_euclid_chunk_scalar(
                            &specs[..n_specs],
                            q,
                            k_pnl,
                            block_end,
                            dir,
                            dir_code,
                            is_sell,
                            e_u256,
                            a,
                            c_d,
                            c_pnl,
                            rn_red,
                            d_raw,
                            r_n,
                            r_d,
                            f_n,
                            f_d,
                            target_u,
                            expanded_x_total,
                            total_exact_entries,
                            total_chunks_all,
                            pack_lv!(),
                            evals_used,
                            eval_limit,
                            euclid_queries,
                            state,
                        ) {
                            Ok(lv) => unpack_lv!(lv),
                            Err(step) => break 'fresh step,
                        }
                        continue;
                    }
                    if state.valid {
                        state.valid = false;
                    }
                    break 'fresh EuclidBlockStep::Exact(st_chunk_best_cure);
                }
                euclid_ops += 1;
                if euclid_ops >= EUCLID_OPS_PER_EVAL {
                    euclid_ops = 0;
                    *evals_used += 1;
                }
                if ((dir == PnlDirection::Favorable) || (dir == PnlDirection::Adverse && is_sell))
                    && let Ok((_, r_k_c)) =
                        U256::mul_u128(u128::from(cand), e_mod_cd).div_rem_u128(c_d)
                {
                    if dir == PnlDirection::Favorable && is_sell {
                        if let Some(r_a_c_u) =
                            U256::mul_u128(u128::from(cand), a).checked_sub(c_pnl_cd)
                            && r_a_c_u.hi == 0
                            && r_a_c_u.lo < c_d
                            && r_k_c + r_a_c_u.lo >= c_d
                            && e_mod_cd > 0
                        {
                            let dt = (c_d - r_k_c).div_ceil(e_mod_cd);
                            st_borrow_lo = st_borrow_lo
                                .max(cand.saturating_add(u64::try_from(dt).unwrap_or(u64::MAX)));
                        }
                    } else if let Some(val_c_u) =
                        U256::mul_u128(u128::from(cand), a).checked_sub(win_base)
                        && val_c_u.hi == 0
                        && val_c_u.lo <= c_d
                        && r_k_c >= val_c_u.lo
                    {
                        let val_c = val_c_u.lo;
                        if e_mod_cd >= a && e_mod_cd > 0 {
                            let dt = (c_d - r_k_c).div_ceil(e_mod_cd);
                            st_borrow_lo = st_borrow_lo
                                .max(cand.saturating_add(u64::try_from(dt).unwrap_or(u64::MAX)));
                        } else if e_mod_cd < a {
                            let dt1 = (r_k_c - val_c) / (a - e_mod_cd) + 1;
                            let dt = if e_mod_cd > 0 {
                                dt1.min((c_d - r_k_c).div_ceil(e_mod_cd))
                            } else {
                                dt1
                            };
                            st_borrow_lo = st_borrow_lo
                                .max(cand.saturating_add(u64::try_from(dt).unwrap_or(u64::MAX)));
                        }
                    }
                }
                st_cur_lo = cand + 1;
                if !has_main || !any_main_alive {
                    st_cur_lo = st_cur_lo.max(st_borrow_lo);
                }
                if !st_escalated && st_has_superset {
                    st_z_rejects += 1;
                    if st_cur_lo > st_chunk_search_hi {
                        if state.valid {
                            state.valid = false;
                        }
                        break 'fresh EuclidBlockStep::Exact(st_chunk_best_cure.or(k_pnl));
                    }
                    if u128::from(st_z_rejects) >= z_escalate_threshold {
                        if zero_room_probe_saved_evals.is_some() {
                            break 'fresh pause_lb!();
                        }
                        match escalate_or_linear_scalar(
                            &specs[..n_specs],
                            q,
                            k_pnl,
                            block_end,
                            dir,
                            dir_code,
                            is_sell,
                            e_u256,
                            a,
                            c_d,
                            c_pnl,
                            rn_red,
                            d_raw,
                            r_n,
                            r_d,
                            f_n,
                            f_d,
                            target_u,
                            expanded_x_total,
                            total_exact_entries,
                            total_chunks_all,
                            pack_lv!(),
                            evals_used,
                            eval_limit,
                            euclid_queries,
                            state,
                        ) {
                            Ok(Some(lv)) => {
                                unpack_lv!(lv);
                                if *evals_used >= eval_limit {
                                    break 'fresh pause_lb!();
                                }
                                continue;
                            }
                            Ok(None) => {}
                            Err(step) => break 'fresh step,
                        }
                    }
                }
                if zero_room_probe_saved_evals.is_some()
                    && zero_room_uncached_exceed_budget(
                        euclid_queries,
                        st_cur_lo,
                        st_borrow_lo,
                        st_chunk_search_hi,
                        euclid_ops,
                    )
                {
                    break 'fresh pause_lb!();
                }
                if *evals_used >= eval_limit {
                    break 'fresh pause_lb!();
                }
            }
            pause_lb!()
        };
        if let Some(saved) = zero_room_probe_saved_evals
            && (*evals_used > saved
                || matches!(
                    step,
                    EuclidBlockStep::LowerBound(_) | EuclidBlockStep::LowerBoundHasCure(_)
                ))
        {
            *evals_used = saved;
            if state.valid {
                state.valid = false;
            }
            return EuclidBlockStep::LowerBound(k + 1);
        }
        return step;
    }

    if lhs_rate < rhs_rate {
        let eg_off = eg_off_base;
        let k1 = k + 1;
        let rem_k1 = u128::from(q - k1);
        let Some(term_m) = e_u256
            .mul_u256_u128(rem_k1)
            .and_then(|v| v.mul_u256_u128(r_n))
            .and_then(|v| v.mul_u256_u128(f_d))
        else {
            return EuclidBlockStep::Unsupported;
        };
        let Some(k1_e) = e_u256.mul_u256_u128(u128::from(k1)) else {
            return EuclidBlockStep::Unsupported;
        };
        let eg_num_opt = if eg_off >= 0 {
            k1_e.checked_add(U256::mul_u128(eg_off as u128, c_d))
                .and_then(|v| v.checked_sub(U256::from_u128(c_d - 1)))
        } else {
            U256::mul_u128(eg_off.unsigned_abs(), c_d)
                .checked_add(U256::from_u128(c_d - 1))
                .and_then(|s| k1_e.checked_sub(s))
        };
        if let Some(eg_num_min) = eg_num_opt
            && let Some(term_f) = eg_num_min
                .mul_u256_u128(f_n)
                .and_then(|v| v.mul_u256_u128(r_d))
            && let Some(sum_num) = term_m.checked_add(term_f)
            && let Some(rhs_cap) = U256::mul_u128(r_d, f_d)
                .mul_u256_u128(c_d)
                .and_then(|v| v.mul_u256_u128(target_u))
            && sum_num > rhs_cap
        {
            return EuclidBlockStep::Exact(k_pnl);
        }
    }

    EuclidBlockStep::Unsupported
}

/// Solves for the smallest `k' in (k + 1)..=block_end` satisfying the margin leg inside a
/// constant-PnL plateau, or jumps straight to `k_pnl` when no point in the plateau satisfies
/// the margin leg.
///
/// Returns `None` when the solver cannot apply cleanly (caller falls back to standard step).
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn exact_next_cure_in_pnl_block(
    pos: &PositionSnapshot,
    k: u64,
    block_end: u64,
    k_pnl: Option<u64>,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    proj_collateral: i128,
    base_other_req: i128,
) -> Option<Option<u64>> {
    let mut evals_used = 0_u32;
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);
    match exact_next_cure_in_pnl_block_inner(
        pos,
        k,
        block_end,
        k_pnl,
        e_u256,
        PnlDirection::Favorable,
        U256::from_u128(a),
        c_d,
        r_n,
        r_d,
        taker_fee_num,
        taker_fee_den,
        proj_collateral,
        base_other_req,
        &mut evals_used,
        u32::MAX,
        &mut frames,
        &mut queries,
    ) {
        EuclidBlockStep::Exact(res) => Some(res),
        EuclidBlockStep::LowerBound(_)
        | EuclidBlockStep::LowerBoundHasCure(_)
        | EuclidBlockStep::Unsupported => None,
    }
}

#[inline]
const fn min_some(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x < y { x } else { y }),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[inline]
fn u256_ceil_div_delta_k(num: U256, den: U256, max_delta: u64) -> Option<u64> {
    if den.is_zero() || num.is_zero() {
        return Some(1);
    }
    let Ok((q, r)) = num.div_rem_u256(den) else {
        return Some(1);
    };
    let q_ceil = if !r.is_zero() {
        q.checked_add(U256::ONE)?
    } else {
        q
    };
    if q_ceil.hi != 0 {
        return None;
    }
    let dk = u64::try_from(q_ceil.lo).ok()?;
    (dk <= max_delta).then_some(dk.max(1))
}

#[cold]
#[inline(never)]
fn verified_cure_if_cash_ok(
    pos: &PositionSnapshot,
    vc: u64,
    price_ticks: u128,
    proj_cash: i128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    target: CloseoutTarget,
) -> Option<u64> {
    if target != CloseoutTarget::Flat
        && fill_deltas_with_fee(pos, vc, price_ticks, taker_fee_num, taker_fee_den)
            .ok()
            .and_then(|(cd, _, _)| proj_cash.checked_add(cd))
            .is_some_and(|cand_cash| cand_cash >= 0)
    {
        Some(vc)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn advance_or_prune_affine_k<M: MarginModel + ?Sized>(
    ctx: &mut AffineBreakContext,
    ev: &SingleLevelEval,
    k: u64,
    bound_hi: u64,
    price_ticks: u128,
    proj_cash: i128,
    proj_collateral: i128,
    base_other_req: i128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    target: CloseoutTarget,
    pos: &PositionSnapshot,
    model: &M,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_frames: &mut Vec<EuclidModFrame>,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    euclid_state: &mut EuclidBlockState,
) -> Option<(u64, Option<u64>)> {
    if k >= bound_hi {
        return None;
    }

    let mut euclid_verified_cure: Option<u64> = None;
    let k_margin_req = if !ev.margin_ok {
        if ctx.supports_margin_drop {
            let mut handled_by_euclid = false;
            let mut euclid_next: Option<u64> = None;

            if let Some(lm) = ctx.linear_margin
                && !lm.e_u256.is_zero()
                && let Ok(f_n) = u128::try_from(taker_fee_num)
                && let Ok(f_d) = u128::try_from(taker_fee_den)
                && f_d > 0
                && (U256::mul_u128(lm.r_n, f_d) <= U256::mul_u128(f_n, lm.r_d)
                    || (matches!(ctx.pnl_step, PnlStepCtx::Adverse { .. })
                        && proj_collateral < base_other_req))
            {
                match &mut ctx.pnl_step {
                    PnlStepCtx::Favorable {
                        a,
                        c_d,
                        a_mod,
                        a_ge_cd: false,
                        cur_k,
                        cur_rem,
                    } if lm.c_d == *c_d => {
                        if let Some(rem) = pnl_k_rem_ctx(k, *a_mod, *c_d, cur_k, cur_rem) {
                            let need = *c_d - rem;
                            let delta_k = need.div_ceil(a.lo);
                            let rem_span = u128::from(bound_hi - k);
                            let k_pnl = (delta_k <= rem_span).then_some(k + delta_k as u64);
                            let block_end = k_pnl.map_or(bound_hi, |kp| kp - 1);
                            if block_end > k {
                                match exact_next_cure_in_pnl_block_with_state(
                                    pos,
                                    k,
                                    block_end,
                                    k_pnl,
                                    lm.e_u256,
                                    PnlDirection::Favorable,
                                    *a,
                                    *c_d,
                                    lm.r_n,
                                    lm.r_d,
                                    taker_fee_num,
                                    taker_fee_den,
                                    proj_collateral,
                                    base_other_req,
                                    evals_used,
                                    eval_limit,
                                    euclid_frames,
                                    euclid_queries,
                                    euclid_state,
                                ) {
                                    EuclidBlockStep::Exact(res) => {
                                        handled_by_euclid = true;
                                        euclid_next = res;
                                    }
                                    EuclidBlockStep::LowerBound(next_k) => {
                                        handled_by_euclid = true;
                                        euclid_next = Some(next_k);
                                    }
                                    EuclidBlockStep::LowerBoundHasCure(next_k) => {
                                        handled_by_euclid = true;
                                        euclid_next = Some(next_k);
                                        euclid_verified_cure = euclid_state.chunk_best_cure;
                                    }
                                    EuclidBlockStep::Unsupported => {}
                                }
                            }
                        }
                    }
                    PnlStepCtx::AtMark => {
                        match exact_next_cure_in_pnl_block_with_state(
                            pos,
                            k,
                            bound_hi,
                            None,
                            lm.e_u256,
                            PnlDirection::AtMark,
                            U256::ZERO,
                            lm.c_d,
                            lm.r_n,
                            lm.r_d,
                            taker_fee_num,
                            taker_fee_den,
                            proj_collateral,
                            base_other_req,
                            evals_used,
                            eval_limit,
                            euclid_frames,
                            euclid_queries,
                            euclid_state,
                        ) {
                            EuclidBlockStep::Exact(res) => {
                                handled_by_euclid = true;
                                euclid_next = res;
                            }
                            EuclidBlockStep::LowerBound(next_k) => {
                                handled_by_euclid = true;
                                euclid_next = Some(next_k);
                            }
                            EuclidBlockStep::LowerBoundHasCure(next_k) => {
                                handled_by_euclid = true;
                                euclid_next = Some(next_k);
                                euclid_verified_cure = euclid_state.chunk_best_cure;
                            }
                            EuclidBlockStep::Unsupported => {}
                        }
                    }
                    PnlStepCtx::Adverse { a, c_d, a_ge_cd } if lm.c_d == *c_d => {
                        let (block_end, k_pnl) = if !*a_ge_cd {
                            let k1 = k + 1;
                            if let Ok(c_adv) = U256::mul_u128(u128::from(k1), a.lo)
                                .div_round_u128(*c_d, RoundingMode::Up)
                                && let Ok((end_u256, _)) =
                                    U256::mul_u128(c_adv, *c_d).div_rem_u128(a.lo)
                            {
                                if end_u256.hi != 0 || end_u256.lo >= u128::from(bound_hi) {
                                    (bound_hi, None)
                                } else {
                                    let be = end_u256.lo as u64;
                                    (be, Some(be + 1))
                                }
                            } else {
                                (bound_hi, None)
                            }
                        } else {
                            (bound_hi, None)
                        };
                        if block_end > k {
                            match exact_next_cure_in_pnl_block_with_state(
                                pos,
                                k,
                                block_end,
                                k_pnl,
                                lm.e_u256,
                                PnlDirection::Adverse,
                                *a,
                                *c_d,
                                lm.r_n,
                                lm.r_d,
                                taker_fee_num,
                                taker_fee_den,
                                proj_collateral,
                                base_other_req,
                                evals_used,
                                eval_limit,
                                euclid_frames,
                                euclid_queries,
                                euclid_state,
                            ) {
                                EuclidBlockStep::Exact(res) => {
                                    handled_by_euclid = true;
                                    euclid_next = res;
                                }
                                EuclidBlockStep::LowerBound(next_k) => {
                                    handled_by_euclid = true;
                                    euclid_next = Some(next_k);
                                }
                                EuclidBlockStep::LowerBoundHasCure(next_k) => {
                                    handled_by_euclid = true;
                                    euclid_next = Some(next_k);
                                    euclid_verified_cure = euclid_state.chunk_best_cure;
                                }
                                EuclidBlockStep::Unsupported => {}
                            }
                        }
                    }
                    _ => {}
                }
            }

            if handled_by_euclid {
                Some(euclid_next?)
            } else if let Some(lm) = ctx.linear_margin
                && lm.mm_drop_per_lot_ge_one
            {
                const LINEAR_SCAN_PER_EVAL: u32 = 8;
                let scan_next = if *evals_used >= eval_limit {
                    Some(k + 1)
                } else if let Ok(f_n) = u128::try_from(taker_fee_num)
                    && let Ok(f_d) = u128::try_from(taker_fee_den)
                    && f_d > 0
                    && let Ok(c_n) = u128::try_from(pos.contract_num)
                    && c_n > 0
                    && pos.lot_size > 0
                    && let Some(lot_cn) = u128::from(pos.lot_size).checked_mul(c_n)
                {
                    let exec_per_lot = U256::mul_u128(lot_cn, price_ticks);
                    let q = pos.quantity_lots.unsigned_abs();
                    let is_sell = pos.quantity_lots > 0;
                    let diff = price_ticks.abs_diff(pos.mark_price_ticks);
                    let favorable = (is_sell && price_ticks > pos.mark_price_ticks)
                        || (!is_sell && price_ticks < pos.mark_price_ticks);
                    let a_u256 = U256::mul_u128(lot_cn, diff);
                    let scan_hi = bound_hi.min(k.saturating_add(64));
                    let mut rejects = 0_u32;
                    let mut found: Option<u64> = None;
                    let mut stop_at: Option<u64> = None;
                    for kp in (k + 1)..=scan_hi {
                        let eval_opt = (|| -> Option<bool> {
                            let kp_i = i128::from(kp);
                            let units_kp = kp_i.checked_mul(i128::from(pos.lot_size))?;
                            let _units_cn = units_kp.checked_mul(pos.contract_num)?;
                            let rem_kp = u128::from(q - kp);
                            if rem_kp > 0 {
                                let rem_i = i128::try_from(rem_kp).ok()?;
                                let qty_units = rem_i.checked_mul(i128::from(pos.lot_size))?;
                                let mark_i = i128::try_from(pos.mark_price_ticks).ok()?;
                                let _qty_mark = qty_units.checked_mul(mark_i)?;
                            }
                            let notional_kp = lm
                                .e_u256
                                .mul_u256_u128(rem_kp)?
                                .div_round_u128(lm.c_d, RoundingMode::Up)
                                .ok()?;
                            let pos_req_kp = U256::mul_u128(notional_kp, lm.r_n)
                                .div_round_u128(lm.r_d, RoundingMode::Up)
                                .ok()?;
                            let tot_req =
                                base_other_req.checked_add(i128::try_from(pos_req_kp).ok()?)?;

                            let (eg_u256, _) = exec_per_lot
                                .mul_u256_u128(u128::from(kp))?
                                .div_rem_u128(lm.c_d)
                                .ok()?;
                            if eg_u256.hi != 0 || i128::try_from(eg_u256.lo).is_err() {
                                return None;
                            }
                            let fee_kp = eg_u256
                                .mul_u256_u128(f_n)?
                                .div_round_u128(f_d, RoundingMode::Up)
                                .ok()?;
                            let fee_i = i128::try_from(fee_kp).ok()?;
                            let pnl_vs_mark = if diff == 0 {
                                0_i128
                            } else if favorable {
                                let (q_pnl, _) = a_u256
                                    .mul_u256_u128(u128::from(kp))?
                                    .div_rem_u128(lm.c_d)
                                    .ok()?;
                                if q_pnl.hi != 0 {
                                    return None;
                                }
                                i128::try_from(q_pnl.lo).ok()?
                            } else {
                                let q_pnl = a_u256
                                    .mul_u256_u128(u128::from(kp))?
                                    .div_round_u128(lm.c_d, RoundingMode::Up)
                                    .ok()?;
                                i128::try_from(q_pnl).ok()?.checked_neg()?
                            };
                            let col_delta = pnl_vs_mark.checked_sub(fee_i)?;
                            let cand_col = proj_collateral.checked_add(col_delta)?;
                            let margin_ok = cand_col >= tot_req;
                            let released_cash =
                                kp_i.checked_mul(pos.estimated_cash_release_per_lot)?;
                            let cash_delta = released_cash.checked_add(col_delta)?;
                            let cand_cash = proj_cash.checked_add(cash_delta)?;
                            let cash_ok = cand_cash >= 0;
                            Some(margin_ok && cash_ok)
                        })();
                        match eval_opt {
                            Some(true) | None => {
                                found = Some(kp);
                                break;
                            }
                            Some(false) => {
                                rejects += 1;
                                if rejects >= LINEAR_SCAN_PER_EVAL {
                                    rejects = 0;
                                    *evals_used += 1;
                                    if *evals_used >= eval_limit {
                                        stop_at = (kp < bound_hi).then_some(kp + 1);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if let Some(hit) = found {
                        Some(hit)
                    } else if *evals_used >= eval_limit {
                        stop_at
                    } else {
                        (scan_hi < bound_hi).then_some(scan_hi + 1)
                    }
                } else {
                    Some(k + 1)
                };
                Some(scan_next?)
            } else {
                let k_mm = model
                    .next_margin_drop_k(pos, target, k, bound_hi)
                    .map(|km| km.max(k + 1));
                let k_pnl = next_pnl_increase_k_ctx(&mut ctx.pnl_step, k, bound_hi);
                Some(min_some(k_mm, k_pnl)?)
            }
        } else {
            Some(k + 1)
        }
    } else {
        None
    };

    let k_cash_req = match proj_cash.checked_add(ev.cash_delta) {
        Some(cash_after) if cash_after < 0 => {
            let def = cash_after.unsigned_abs();
            let rel = pos.estimated_cash_release_per_lot;
            let max_delta = bound_hi - k;
            match &mut ctx.pnl_step {
                PnlStepCtx::AtMark
                | PnlStepCtx::Adverse { .. }
                | PnlStepCtx::Overflow { favorable: false } => {
                    if rel <= 0 {
                        return None;
                    }
                    let rel_u = rel as u128;
                    let dk = def.div_ceil(rel_u);
                    if dk > u128::from(max_delta) {
                        return None;
                    }
                    Some(k + (dk as u64).max(1))
                }
                PnlStepCtx::Overflow { favorable: true } => Some(k + 1),
                PnlStepCtx::Favorable {
                    a,
                    c_d,
                    a_mod,
                    cur_k,
                    cur_rem,
                    ..
                } => {
                    let rel_u = if rel > 0 { rel as u128 } else { 0_u128 };
                    let Some(rem) = pnl_k_rem_ctx(k, *a_mod, *c_d, cur_k, cur_rem) else {
                        return Some((k_margin_req.unwrap_or(k + 1), None));
                    };
                    let Some(need) = U256::mul_u128(def, *c_d).checked_sub(U256::from_u128(rem))
                    else {
                        return Some((k_margin_req.unwrap_or(k + 1), None));
                    };
                    let Some(slope_den) = a.checked_add(U256::mul_u128(rel_u, *c_d)) else {
                        return Some((k_margin_req.unwrap_or(k + 1), None));
                    };
                    let dk = u256_ceil_div_delta_k(need, slope_den, max_delta)?;
                    Some(k + dk)
                }
            }
        }
        _ => None,
    };

    let verified_cure = euclid_verified_cure.and_then(|vc| {
        verified_cure_if_cash_ok(
            pos,
            vc,
            price_ticks,
            proj_cash,
            taker_fee_num,
            taker_fee_den,
            target,
        )
    });

    let next_k = match (k_margin_req, k_cash_req) {
        (Some(km), Some(kc)) => km.max(kc),
        (Some(km), None) => km,
        (None, Some(kc)) => kc,
        (None, None) => k + 1,
    };
    Some((next_k, verified_cure))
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
    let Some((lo, mut upper, k_cert)) = window_opt else {
        return Ok(BandSearchOutcome::Found(
            eval_cap.cures.then_some(close_cap),
        ));
    };

    let pos = scratch.positions_buf[pos_idx];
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
    if lo >= close_cap || lo > upper {
        return Ok(BandSearchOutcome::Found(best_verified_k));
    }

    let Some(ev_lo) = eval_single_level_k_counted(
        pos_idx,
        lo,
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
    if ev_lo.cures {
        return Ok(BandSearchOutcome::Found(Some(lo)));
    }

    let mut break_ctx = AffineBreakContext::new(&pos, price_ticks, target, model, lo);
    scratch.euclid_state.valid = false;
    let pre_limit_lo = *evals_used;
    let Some((mut k, vc_lo)) = advance_or_prune_affine_k(
        &mut break_ctx,
        &ev_lo,
        lo,
        upper,
        price_ticks,
        proj_cash,
        proj_collateral,
        base_other_req,
        config.taker_fee_num,
        config.taker_fee_den,
        target,
        &pos,
        model,
        evals_used,
        pre_limit_lo,
        &mut scratch.euclid_frames_buf,
        &mut scratch.euclid_queries_buf,
        &mut scratch.euclid_state,
    ) else {
        return Ok(BandSearchOutcome::Found(best_verified_k));
    };
    if marks_known && let Some(vc) = vc_lo {
        best_verified_k = Some(best_verified_k.map_or(vc, |bk| bk.min(vc)));
        upper = upper.min(vc.saturating_sub(1));
    }

    // Probe k0 / k_cert up front right after lo fails (while we have no interior cure better
    // than close_cap) so budget exhaustion returns a near-minimal verified cure instead of
    // falling back to whole-level close_cap. Never bisect non-monotone intervals.
    let rem_budget = config.max_search_evals.saturating_sub(*evals_used);
    let probe_hi = upper.min(close_cap.saturating_sub(1));
    let mut k0_failed = false;
    if rem_budget > 0 && best_verified_k.is_none_or(|bk| bk == close_cap) && k <= probe_hi {
        let kc_in = k_cert.filter(|&kc| kc >= k && kc <= probe_hi);
        let k0_in = (k0 >= k && k0 <= probe_hi && Some(k0) != kc_in).then_some(k0);
        let (first, second) = match (k0_in, kc_in) {
            (Some(a), Some(b)) => {
                if best_verified_k.is_none() && rem_budget == 1 {
                    (Some(b), None)
                } else if a <= b {
                    (Some(a), Some(b))
                } else {
                    (Some(b), Some(a))
                }
            }
            (Some(a), None) => (Some(a), None),
            (None, Some(b)) => (Some(b), None),
            (None, None) => (None, None),
        };

        if let Some(p1) = first
            && let Some(ev1) = eval_single_level_k_counted(
                pos_idx,
                p1,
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
            if ev1.cures {
                best_verified_k = Some(best_verified_k.map_or(p1, |bk| bk.min(p1)));
                upper = upper.min(p1.saturating_sub(1));
            } else {
                if p1 == k0 {
                    k0_failed = true;
                }
                if p1 == k {
                    let pre_limit_p1 = *evals_used;
                    let Some((next_k, vc_p1)) = advance_or_prune_affine_k(
                        &mut break_ctx,
                        &ev1,
                        k,
                        upper,
                        price_ticks,
                        proj_cash,
                        proj_collateral,
                        base_other_req,
                        config.taker_fee_num,
                        config.taker_fee_den,
                        target,
                        &pos,
                        model,
                        evals_used,
                        pre_limit_p1,
                        &mut scratch.euclid_frames_buf,
                        &mut scratch.euclid_queries_buf,
                        &mut scratch.euclid_state,
                    ) else {
                        return Ok(BandSearchOutcome::Found(best_verified_k));
                    };
                    if marks_known && let Some(vc) = vc_p1 {
                        best_verified_k = Some(best_verified_k.map_or(vc, |bk| bk.min(vc)));
                        upper = upper.min(vc.saturating_sub(1));
                    }
                    k = next_k;
                }
                if let Some(p2) = second
                    && p2 >= k
                    && p2 <= upper.min(close_cap.saturating_sub(1))
                    && *evals_used < config.max_search_evals
                    && let Some(ev2) = eval_single_level_k_counted(
                        pos_idx,
                        p2,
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
                    if ev2.cures {
                        best_verified_k = Some(best_verified_k.map_or(p2, |bk| bk.min(p2)));
                        upper = upper.min(p2.saturating_sub(1));
                    } else {
                        if p2 == k0 {
                            k0_failed = true;
                        }
                        if p2 == k {
                            let pre_limit_p2 = *evals_used;
                            let Some((next_k, vc_p2)) = advance_or_prune_affine_k(
                                &mut break_ctx,
                                &ev2,
                                k,
                                upper,
                                price_ticks,
                                proj_cash,
                                proj_collateral,
                                base_other_req,
                                config.taker_fee_num,
                                config.taker_fee_den,
                                target,
                                &pos,
                                model,
                                evals_used,
                                pre_limit_p2,
                                &mut scratch.euclid_frames_buf,
                                &mut scratch.euclid_queries_buf,
                                &mut scratch.euclid_state,
                            ) else {
                                return Ok(BandSearchOutcome::Found(best_verified_k));
                            };
                            if marks_known && let Some(vc) = vc_p2 {
                                best_verified_k = Some(best_verified_k.map_or(vc, |bk| bk.min(vc)));
                                upper = upper.min(vc.saturating_sub(1));
                            }
                            k = next_k;
                        }
                    }
                }
            }
        }
    }

    let k_start = k;
    let rem = config.max_search_evals.saturating_sub(*evals_used);
    let snap_adverse = !matches!(
        break_ctx.pnl_step,
        PnlStepCtx::Favorable { .. } | PnlStepCtx::Overflow { favorable: true }
    ) && break_ctx.supports_margin_drop
        && !break_ctx
            .linear_margin
            .is_some_and(|lm| lm.mm_drop_per_lot_ge_one);

    if let Some(mut bk) = best_verified_k {
        if k > upper || k == close_cap {
            return Ok(BandSearchOutcome::Found(Some(bk)));
        }
        let left_init = if k0_failed && k0 >= k_start && k0 < bk {
            k0
        } else {
            k_start
        };
        let span = bk.saturating_sub(left_init);
        let log_span: u32 = if span <= 1 {
            0
        } else {
            64 - (span - 1).leading_zeros()
        };
        let shrink_reserve = (rem / 2).min(log_span.saturating_add(u32::from(log_span >= 4)));
        let walk_budget = rem.saturating_sub(shrink_reserve);

        let mut walk_eval_limit = (*evals_used).saturating_add(walk_budget);
        while k <= upper {
            let rem_left = config.max_search_evals.saturating_sub(*evals_used);
            if rem_left == 0 {
                break;
            }
            if u128::from(bk.saturating_sub(k)) <= u128::from(rem_left) {
                walk_eval_limit = config.max_search_evals;
            }
            if *evals_used >= walk_eval_limit {
                break;
            }
            if k == close_cap {
                return Ok(BandSearchOutcome::Found(Some(bk)));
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
                return Ok(BandSearchOutcome::Found(Some(bk)));
            };
            if ev.cures {
                return Ok(BandSearchOutcome::Found(Some(k.min(bk))));
            }
            let Some((next_k, vc_opt)) = advance_or_prune_affine_k(
                &mut break_ctx,
                &ev,
                k,
                upper,
                price_ticks,
                proj_cash,
                proj_collateral,
                base_other_req,
                config.taker_fee_num,
                config.taker_fee_den,
                target,
                &pos,
                model,
                evals_used,
                walk_eval_limit,
                &mut scratch.euclid_frames_buf,
                &mut scratch.euclid_queries_buf,
                &mut scratch.euclid_state,
            ) else {
                return Ok(BandSearchOutcome::Found(Some(bk)));
            };
            if marks_known && let Some(vc) = vc_opt {
                bk = bk.min(vc);
                upper = upper.min(vc.saturating_sub(1));
            }
            k = next_k;
        }
        if k > upper || k == close_cap {
            return Ok(BandSearchOutcome::Found(Some(bk)));
        }

        // Phase 2: budget-monotone reserved shrink-only bisection on [left_init, bk].
        let k_reached = k.saturating_sub(1);
        let mut left_probe = left_init;
        let mut bisect_step = 0_u32;
        while *evals_used < config.max_search_evals && left_probe + 1 < bk {
            let div = if bisect_step < 2 { 3 } else { 2 };
            bisect_step += 1;
            let raw_mid = left_probe + ((bk - left_probe) / div).max(1);
            let mut mid = if snap_adverse && raw_mid < bk - 1 {
                model
                    .next_margin_drop_k(&pos, target, raw_mid, bk - 1)
                    .unwrap_or(raw_mid)
            } else {
                raw_mid
            };
            if mid < raw_mid || mid >= bk {
                mid = raw_mid;
            }
            if mid <= k_reached {
                left_probe = mid;
                continue;
            }
            let Some(ev_mid) = eval_single_level_k_counted(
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
            if ev_mid.cures {
                bk = mid;
            } else {
                left_probe = mid;
            }
        }
        if left_probe + 1 >= bk && *evals_used < config.max_search_evals {
            let mut walk_hi = upper.min(bk.saturating_sub(1));
            while k <= walk_hi && *evals_used < config.max_search_evals {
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
                    break;
                };
                if ev.cures {
                    return Ok(BandSearchOutcome::Found(Some(k.min(bk))));
                }
                let Some((next_k, vc_opt)) = advance_or_prune_affine_k(
                    &mut break_ctx,
                    &ev,
                    k,
                    walk_hi,
                    price_ticks,
                    proj_cash,
                    proj_collateral,
                    base_other_req,
                    config.taker_fee_num,
                    config.taker_fee_den,
                    target,
                    &pos,
                    model,
                    evals_used,
                    config.max_search_evals,
                    &mut scratch.euclid_frames_buf,
                    &mut scratch.euclid_queries_buf,
                    &mut scratch.euclid_state,
                ) else {
                    return Ok(BandSearchOutcome::Found(Some(bk)));
                };
                if marks_known && let Some(vc) = vc_opt {
                    bk = bk.min(vc);
                    upper = upper.min(vc.saturating_sub(1));
                    walk_hi = upper.min(bk.saturating_sub(1));
                }
                k = next_k;
            }
        }
        return Ok(BandSearchOutcome::Found(Some(bk)));
    }

    // No verified cure yet (`best_verified_k.is_none()`): when the feasible window reaches
    // `close_cap` (`upper == close_cap`) yet `eval_cap` did not cure (rounding at cap /
    // interior non-monotone cure window), reserve up to 8 evals for deterministic
    // upper-window dyadic sampling using a fixed `[k_start, hi]` grid and non-decreasing
    // reserve `(rem / 4).min(8)`. When `upper < close_cap`, walk with the full remaining budget.
    if k > upper || k == close_cap {
        return Ok(BandSearchOutcome::Found(None));
    }
    let sample_reserve = if upper == close_cap {
        (rem / 4).min(8)
    } else {
        0
    };
    let walk_budget = rem.saturating_sub(sample_reserve);
    let hi = upper.min(close_cap.saturating_sub(1));

    const SAMPLE_FRACS: [(u128, u128); 8] = [
        (1, 1),
        (1, 2),
        (3, 4),
        (7, 8),
        (15, 16),
        (31, 32),
        (63, 64),
        (1, 4),
    ];
    let mut grid = [0_u64; 8];
    let mut grid_len = 0_usize;
    if upper == close_cap && k_start < hi {
        let span = hi - k_start;
        for &(num, den) in &SAMPLE_FRACS {
            let raw = k_start + ((u128::from(span) * num) / den) as u64;
            let mut s = raw.clamp(k_start + 1, hi);
            if snap_adverse
                && s < hi
                && let Some(next_s) = model.next_margin_drop_k(&pos, target, s, hi)
                && next_s > s
                && next_s <= hi
            {
                s = next_s;
            }
            if !grid[..grid_len].contains(&s) {
                grid[grid_len] = s;
                grid_len += 1;
            }
        }
    }

    let walk_eval_limit = (*evals_used).saturating_add(walk_budget);
    let mut found_vc: Option<u64> = None;
    while k <= upper && *evals_used < walk_eval_limit {
        if k == close_cap {
            return Ok(BandSearchOutcome::Found(found_vc));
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
            return Ok(found_vc.map_or(BandSearchOutcome::BudgetHitNoCure, |vc| {
                BandSearchOutcome::Found(Some(vc))
            }));
        };
        if ev.cures {
            return Ok(BandSearchOutcome::Found(Some(
                found_vc.map_or(k, |vc| vc.min(k)),
            )));
        }
        let Some((next_k, vc_opt)) = advance_or_prune_affine_k(
            &mut break_ctx,
            &ev,
            k,
            upper,
            price_ticks,
            proj_cash,
            proj_collateral,
            base_other_req,
            config.taker_fee_num,
            config.taker_fee_den,
            target,
            &pos,
            model,
            evals_used,
            walk_eval_limit,
            &mut scratch.euclid_frames_buf,
            &mut scratch.euclid_queries_buf,
            &mut scratch.euclid_state,
        ) else {
            return Ok(BandSearchOutcome::Found(found_vc));
        };
        if marks_known && let Some(vc) = vc_opt {
            found_vc = Some(found_vc.map_or(vc, |b| b.min(vc)));
            upper = upper.min(vc.saturating_sub(1));
        }
        k = next_k;
    }
    if k > upper || k == close_cap {
        return Ok(BandSearchOutcome::Found(found_vc));
    }

    let k_reached = k.saturating_sub(1);
    if k_reached >= hi
        || (found_vc.is_none() && sample_reserve == 0)
        || *evals_used >= config.max_search_evals
    {
        return Ok(found_vc.map_or(BandSearchOutcome::BudgetHitNoCure, |vc| {
            BandSearchOutcome::Found(Some(vc))
        }));
    }

    let sample_count = (sample_reserve as usize).min(grid_len);
    let mut found_bk: Option<u64> = found_vc;
    for &s in &grid[..sample_count] {
        if s <= k_reached || found_bk.is_some_and(|bk| s >= bk) {
            continue;
        }
        let Some(ev_s) = eval_single_level_k_counted(
            pos_idx,
            s,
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
        if ev_s.cures {
            found_bk = Some(s);
            break;
        }
    }

    let Some(mut bk) = found_bk else {
        return Ok(BandSearchOutcome::BudgetHitNoCure);
    };

    let mut left_probe = k_start;
    while *evals_used < config.max_search_evals && left_probe + 1 < bk {
        let raw_mid = left_probe + (bk - left_probe) / 2;
        let mut mid = if snap_adverse && raw_mid < bk - 1 {
            model
                .next_margin_drop_k(&pos, target, raw_mid, bk - 1)
                .unwrap_or(raw_mid)
        } else {
            raw_mid
        };
        if mid < raw_mid || mid >= bk {
            mid = raw_mid;
        }
        if mid <= k_reached {
            left_probe = mid;
            continue;
        }
        let Some(ev_mid) = eval_single_level_k_counted(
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
        if ev_mid.cures {
            bk = mid;
        } else {
            left_probe = mid;
        }
    }

    if left_probe + 1 >= bk && *evals_used < config.max_search_evals {
        let mut walk_hi = upper.min(bk.saturating_sub(1));
        while k <= walk_hi && *evals_used < config.max_search_evals {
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
                break;
            };
            if ev.cures {
                return Ok(BandSearchOutcome::Found(Some(k.min(bk))));
            }
            let Some((next_k, vc_opt)) = advance_or_prune_affine_k(
                &mut break_ctx,
                &ev,
                k,
                walk_hi,
                price_ticks,
                proj_cash,
                proj_collateral,
                base_other_req,
                config.taker_fee_num,
                config.taker_fee_den,
                target,
                &pos,
                model,
                evals_used,
                config.max_search_evals,
                &mut scratch.euclid_frames_buf,
                &mut scratch.euclid_queries_buf,
                &mut scratch.euclid_state,
            ) else {
                return Ok(BandSearchOutcome::Found(Some(bk)));
            };
            if marks_known && let Some(vc) = vc_opt {
                bk = bk.min(vc);
                upper = upper.min(vc.saturating_sub(1));
                walk_hi = upper.min(bk.saturating_sub(1));
            }
            k = next_k;
        }
    }

    Ok(BandSearchOutcome::Found(Some(bk)))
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
            let level_len = scratch.pro_rata_levels_buf.len() - level_start;
            let copied = &scratch.pro_rata_levels_buf[level_start..level_start + level_len];
            cursor.level_start = level_start;
            cursor.level_len = level_len;
            cursor.is_price_ordered = copied.windows(2).all(|w| {
                if is_sell {
                    w[0].price_ticks >= w[1].price_ticks
                } else {
                    w[0].price_ticks <= w[1].price_ticks
                }
            });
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
        let cache_len = cursor.limit_cache_len as usize;
        let level_len = if let Some((_, cached_len)) = cursor.limit_cache[..cache_len]
            .iter()
            .find(|&&(cached_limit, _)| cached_limit == limit_ticks)
        {
            *cached_len
        } else {
            let shared_slice =
                &scratch.pro_rata_levels_buf[level_start..level_start + cursor.level_len];
            let computed_len = if cursor.is_price_ordered {
                shared_slice.partition_point(|lvl| {
                    level_within_limit(is_sell, lvl.price_ticks, limit_ticks)
                })
            } else {
                shared_slice
                    .iter()
                    .take_while(|lvl| level_within_limit(is_sell, lvl.price_ticks, limit_ticks))
                    .count()
            };
            if cache_len < cursor.limit_cache.len() {
                cursor.limit_cache[cache_len] = (limit_ticks, computed_len);
                cursor.limit_cache_len += 1;
            } else {
                let slot = (cursor.limit_cache_next as usize) & 3;
                cursor.limit_cache[slot] = (limit_ticks, computed_len);
                cursor.limit_cache_next = (cursor.limit_cache_next + 1) & 3;
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::mul_div_i128;

    #[test]
    fn min_k_with_mod_in_range_matches_brute_force_exhaustively() {
        let mut frames = Vec::with_capacity(192);
        for modulus in 1_u128..=29 {
            for step in [0_u128, 1, 2, 3, 5, 7, 11, 13, modulus, modulus + 4] {
                for k_lo in [1_u64, 2, 7, 19] {
                    for span in [0_u64, 1, 5, 17, 40] {
                        let k_hi = k_lo + span;
                        for lo_r in 0..modulus {
                            for hi_r in lo_r..modulus {
                                let got = min_k_with_mod_in_range(
                                    k_lo,
                                    k_hi,
                                    step,
                                    modulus,
                                    lo_r,
                                    hi_r,
                                    &mut frames,
                                );
                                let expected = (k_lo..=k_hi).find(|&k| {
                                    let r = (u128::from(k) * step) % modulus;
                                    lo_r <= r && r <= hi_r
                                });
                                assert_eq!(
                                    got, expected,
                                    "m={modulus} s={step} [{k_lo}..={k_hi}] [{lo_r}..={hi_r}]"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn min_k_with_mod_in_range_large_u128_modulus_no_overflow() {
        // Large modulus > 2^64, ensures no u128 multiplication overflow in t1*S or unwinding.
        let modulus = 1_000_000_000_000_000_000_007_u128; // > 2^66
        let step = 314_159_265_358_979_323_846_u128;
        let k_lo = 1_u64;
        let k_hi = 10_000_000_u64;
        // Target around a known k = 123_456
        let k_target = 123_456_u64;
        let rem = U256::mul_u128(u128::from(k_target), step)
            .div_rem_u128(modulus)
            .unwrap()
            .1;
        let mut frames = Vec::with_capacity(192);
        let got = min_k_with_mod_in_range(
            k_lo,
            k_hi,
            step,
            modulus,
            rem.saturating_sub(5),
            (rem + 5).min(modulus - 1),
            &mut frames,
        );
        assert!(got.is_some());
        let k_found = got.unwrap();
        assert!(k_found <= k_target);
        let r_found = U256::mul_u128(u128::from(k_found), step)
            .div_rem_u128(modulus)
            .unwrap()
            .1;
        assert!(r_found >= rem.saturating_sub(5) && r_found <= (rem + 5).min(modulus - 1));
    }

    #[test]
    fn exact_next_cure_in_pnl_block_matches_brute_force_across_cases() {
        for is_sell in [true, false] {
            for (r_n, r_d, f_n, f_d) in [
                (27_u128, 10_000_u128, 27_i128, 10_000_i128),
                (1, 100, 1, 100),
                (1, 7, 1, 7),
                (1, 10, 2, 10),
                (1, 8, 3, 16),
            ] {
                for e_q in [1_u128, 3, 10, 100] {
                    for (a, c_d) in [(1_u128, 100_u128), (7, 100), (1, 1_000)] {
                        let q = 350_u64;
                        let mark = e_q * c_d;
                        let dp = a; // lot_size = 1, contract_num = 1, contract_den = c_d
                        if !is_sell && dp >= mark {
                            continue;
                        }
                        let price_ticks = if is_sell { mark + dp } else { mark - dp };
                        let pos = PositionSnapshot {
                            instrument_id: 1,
                            quantity_lots: if is_sell { q as i64 } else { -(q as i64) },
                            mark_price_ticks: mark,
                            index_price_ticks: mark,
                            tick_size: 1,
                            contract_num: 1,
                            contract_den: c_d as i128,
                            lot_size: 1,
                            initial_margin: 0,
                            maintenance_margin: 0,
                            estimated_cash_release_per_lot: 0,
                            delta_notional: 0,
                            estimated_slippage_bps: 0,
                        };
                        let req_fn = |kp: u64| -> i128 {
                            let rem = i128::from(q - kp);
                            let notional =
                                mul_div_i128(rem, mark as i128, c_d as i128, RoundingMode::Up)
                                    .unwrap();
                            mul_div_i128(notional, r_n as i128, r_d as i128, RoundingMode::Up)
                                .unwrap()
                        };
                        let fee_fn = |kp: u64| -> i128 {
                            let eg = mul_div_i128(
                                i128::from(kp),
                                price_ticks as i128,
                                c_d as i128,
                                RoundingMode::TowardZero,
                            )
                            .unwrap();
                            mul_div_i128(eg, f_n, f_d, RoundingMode::Up).unwrap()
                        };
                        let pnl_fn = |kp: u64| -> i128 {
                            mul_div_i128(
                                i128::from(kp),
                                dp as i128,
                                c_d as i128,
                                RoundingMode::Floor,
                            )
                            .unwrap()
                        };

                        let k = 1_u64;
                        let c_pnl = pnl_fn(k);
                        let k_pnl = ((k + 1)..=q).find(|&kp| pnl_fn(kp) > c_pnl);
                        let block_end = k_pnl.map_or(q, |kp| kp - 1);
                        if block_end <= k {
                            continue;
                        }
                        let req0 = req_fn(0);
                        for gap in [0_i128, 1, 2, 3, 4] {
                            let proj_col = req0 - gap;
                            let got = exact_next_cure_in_pnl_block(
                                &pos,
                                k,
                                block_end,
                                k_pnl,
                                U256::from_u128(e_q * c_d),
                                a,
                                c_d,
                                r_n,
                                r_d,
                                f_n,
                                f_d,
                                proj_col,
                                0,
                            );
                            if let Some(got_opt) = got {
                                let expected_in_block = ((k + 1)..=block_end)
                                    .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= req_fn(kp));
                                assert_eq!(
                                    got_opt,
                                    expected_in_block.or(k_pnl),
                                    "sell={is_sell} r={r_n}/{r_d} f={f_n}/{f_d} eq={e_q} a={a}/{c_d} gap={gap}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn exact_next_cure_in_pnl_block_fractional_mark_differential_fuzz() {
        let mut rng_state = 0x9E09_1337_CAFE_0001_u64;
        let mut next_u64 = || -> u64 {
            let mut x = rng_state;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            rng_state = x;
            x
        };

        let mut exact_checked = 0_u64;
        let mut lower_bound_checked = 0_u64;
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);
        for _ in 0..40_000 {
            let is_sell = next_u64() % 2 == 0;
            let rates = [
                (27_u128, 10_000_u128),
                (1, 100),
                (1, 7),
                (3, 16),
                (5, 10_000),
                (1, 3),
                (13, 1_000),
            ];
            let (f_n, f_d) = rates[(next_u64() % rates.len() as u64) as usize];
            let (r_n, r_d) = if next_u64() % 4 != 0 {
                let mult = [1_u128, 2, 3, 5][(next_u64() % 4) as usize];
                (f_n * mult, f_d * mult)
            } else {
                let mult = [2_u128, 10, 50][(next_u64() % 3) as usize];
                let rn = (f_n * mult).saturating_sub(1 + (next_u64() % 3) as u128);
                if rn == 0 {
                    continue;
                }
                (rn, f_d * mult)
            };

            let c_d = [3_u128, 7, 10, 97, 100, 1_000, 10_007][(next_u64() % 7) as usize];
            let lot_size = [1_u64, 3, 7][(next_u64() % 3) as usize];
            let c_n = [1_u128, 2, 3][(next_u64() % 3) as usize];
            let max_dp = (c_d / (u128::from(lot_size) * c_n)).max(1);
            let dp = 1 + (next_u64() as u128 % max_dp);
            let a = u128::from(lot_size) * c_n * dp;
            if a >= c_d {
                continue;
            }
            let e_rem = 1 + (next_u64() as u128 % (c_d - 1));
            let mark_base = [0_u128, 1, 5, 100, 1_000][(next_u64() % 5) as usize] * c_d;
            let mark = mark_base + e_rem;
            if !is_sell && dp >= mark {
                continue;
            }
            let price_ticks = if is_sell { mark + dp } else { mark - dp };
            let e_u256 = U256::mul_u128(u128::from(lot_size) * c_n, mark);
            if e_u256.div_rem_u128(c_d).unwrap().1 == 0 {
                continue;
            }

            let q = 3 + (next_u64() % 2_000);
            let k = 1 + (next_u64() % (q - 1));
            let pnl_fn = |kp: u64| -> i128 {
                mul_div_i128(
                    i128::from(kp) * i128::from(lot_size) * c_n as i128,
                    dp as i128,
                    c_d as i128,
                    RoundingMode::Floor,
                )
                .unwrap()
            };
            let c_pnl = pnl_fn(k);
            let k_pnl = ((k + 1)..=q).find(|&kp| pnl_fn(kp) > c_pnl);
            let block_end = k_pnl.map_or(q, |kp| kp - 1);
            if block_end <= k {
                continue;
            }

            let req_fn = |kp: u64| -> i128 {
                let rem = i128::from(q - kp);
                let notional = mul_div_i128(
                    rem * i128::from(lot_size) * c_n as i128,
                    mark as i128,
                    c_d as i128,
                    RoundingMode::Up,
                )
                .unwrap();
                mul_div_i128(notional, r_n as i128, r_d as i128, RoundingMode::Up).unwrap()
            };
            let fee_fn = |kp: u64| -> i128 {
                let eg = mul_div_i128(
                    i128::from(kp) * i128::from(lot_size) * c_n as i128,
                    price_ticks as i128,
                    c_d as i128,
                    RoundingMode::TowardZero,
                )
                .unwrap();
                mul_div_i128(eg, f_n as i128, f_d as i128, RoundingMode::Up).unwrap()
            };
            let tot_fn = |kp: u64| -> i128 { req_fn(kp) + fee_fn(kp) - pnl_fn(kp) };
            let probe_kp = k + 1 + (next_u64() % (block_end - k));
            let base_other_req = (next_u64() % 50) as i128;
            let proj_col = tot_fn(probe_kp) + (next_u64() % 7) as i128 - 3 + base_other_req;
            if proj_col + pnl_fn(k) - fee_fn(k) >= base_other_req + req_fn(k) {
                continue;
            }

            let pos = PositionSnapshot {
                instrument_id: 1,
                quantity_lots: if is_sell { q as i64 } else { -(q as i64) },
                mark_price_ticks: mark,
                index_price_ticks: mark,
                tick_size: 1,
                contract_num: c_n as i128,
                contract_den: c_d as i128,
                lot_size,
                initial_margin: 0,
                maintenance_margin: 0,
                estimated_cash_release_per_lot: 0,
                delta_notional: 0,
                estimated_slippage_bps: 0,
            };

            let expected_in_block = ((k + 1)..=block_end)
                .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= base_other_req + req_fn(kp));
            let expected = expected_in_block.or(k_pnl);

            let mut evals_used = 0_u32;
            match exact_next_cure_in_pnl_block_inner(
                &pos,
                k,
                block_end,
                k_pnl,
                e_u256,
                PnlDirection::Favorable,
                U256::from_u128(a),
                c_d,
                r_n,
                r_d,
                f_n as i128,
                f_d as i128,
                proj_col,
                base_other_req,
                &mut evals_used,
                u32::MAX,
                &mut frames,
                &mut queries,
            ) {
                EuclidBlockStep::Exact(got_opt) => {
                    assert_eq!(
                        got_opt, expected,
                        "sell={is_sell} r={r_n}/{r_d} f={f_n}/{f_d} mark={mark} a={a}/{c_d} q={q} k={k}"
                    );
                    exact_checked += 1;
                }
                EuclidBlockStep::LowerBound(next_k)
                | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                    assert!(next_k > k && next_k <= block_end);
                    if let Some(exp_k) = expected {
                        assert!(next_k <= exp_k, "LowerBound {next_k} skipped cure {exp_k}");
                    }
                    lower_bound_checked += 1;
                }
                EuclidBlockStep::Unsupported => {}
            }
        }
        assert!(exact_checked >= 5_000, "exact_checked={exact_checked}");
        let _ = lower_bound_checked;
    }

    #[test]
    fn exact_next_cure_in_pnl_block_favorable_atmark_adverse_differential_fuzz() {
        let mut rng_state = 0x9E10_4242_BEEF_0007_u64;
        let mut next_u64 = || -> u64 {
            let mut x = rng_state;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            rng_state = x;
            x
        };

        let mut checked_by_dir = [0_u64; 3];
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);
        for _ in 0..75_000 {
            let dir_idx = (next_u64() % 3) as usize;
            let dir = match dir_idx {
                0 => PnlDirection::Favorable,
                1 => PnlDirection::AtMark,
                _ => PnlDirection::Adverse,
            };
            let is_sell = next_u64() % 2 == 0;
            let rates = [
                (27_u128, 10_000_u128),
                (1, 100),
                (1, 7),
                (3, 16),
                (5, 10_000),
                (1, 3),
                (7, 300),
            ];
            let (f_n, f_d) = rates[(next_u64() % rates.len() as u64) as usize];
            let (r_n, r_d) = if next_u64() % 4 != 0 {
                let mult = [1_u128, 2, 3][(next_u64() % 3) as usize];
                (f_n * mult, f_d * mult)
            } else {
                let mult = [2_u128, 10][(next_u64() % 2) as usize];
                let rn = (f_n * mult).saturating_sub(1 + (next_u64() % 2) as u128);
                if rn == 0 {
                    continue;
                }
                (rn, f_d * mult)
            };

            let c_d = [3_u128, 7, 10, 97, 100, 1_000, 10_007][(next_u64() % 7) as usize];
            let lot_size = [1_u64, 3, 7][(next_u64() % 3) as usize];
            let c_n = [1_u128, 2, 3][(next_u64() % 3) as usize];
            let dp = if dir == PnlDirection::AtMark {
                0_u128
            } else {
                let max_dp = (c_d / (u128::from(lot_size) * c_n)).max(1);
                1 + (next_u64() as u128 % max_dp)
            };
            let a = u128::from(lot_size) * c_n * dp;
            if dir != PnlDirection::AtMark && a >= c_d {
                continue;
            }
            let e_rem = if next_u64() % 5 == 0 {
                0
            } else {
                1 + (next_u64() as u128 % (c_d - 1))
            };
            let mark_base = [1_u128, 5, 100, 1_000][(next_u64() % 4) as usize] * c_d;
            let mark = mark_base + e_rem;
            let price_ticks = match dir {
                PnlDirection::AtMark => mark,
                PnlDirection::Favorable => {
                    if is_sell {
                        mark + dp
                    } else {
                        if dp >= mark {
                            continue;
                        }
                        mark - dp
                    }
                }
                PnlDirection::Adverse => {
                    if is_sell {
                        if dp >= mark {
                            continue;
                        }
                        mark - dp
                    } else {
                        mark + dp
                    }
                }
            };
            let e_u256 = U256::mul_u128(u128::from(lot_size) * c_n, mark);

            let q = 3 + (next_u64() % 1_000);
            let k = 1 + (next_u64() % (q - 1));
            let signed_diff = if dir == PnlDirection::Adverse {
                -(dp as i128)
            } else {
                dp as i128
            };
            let pnl_fn = |kp: u64| -> i128 {
                mul_div_i128(
                    i128::from(kp) * i128::from(lot_size) * c_n as i128,
                    signed_diff,
                    c_d as i128,
                    RoundingMode::Floor,
                )
                .unwrap()
            };
            let (block_end, k_pnl) = match dir {
                PnlDirection::AtMark => (q, None),
                PnlDirection::Favorable => {
                    let c_p = pnl_fn(k);
                    let kp_next = ((k + 1)..=q).find(|&kp| pnl_fn(kp) > c_p);
                    (kp_next.map_or(q, |kp| kp - 1), kp_next)
                }
                PnlDirection::Adverse => {
                    let c_p = pnl_fn(k + 1);
                    let kp_next = ((k + 1)..=q).find(|&kp| pnl_fn(kp) < c_p);
                    (kp_next.map_or(q, |kp| kp - 1), kp_next)
                }
            };
            if block_end <= k {
                continue;
            }

            let req_fn = |kp: u64| -> i128 {
                let rem = i128::from(q - kp);
                let notional = mul_div_i128(
                    rem * i128::from(lot_size) * c_n as i128,
                    mark as i128,
                    c_d as i128,
                    RoundingMode::Up,
                )
                .unwrap();
                mul_div_i128(notional, r_n as i128, r_d as i128, RoundingMode::Up).unwrap()
            };
            let fee_fn = |kp: u64| -> i128 {
                let eg = mul_div_i128(
                    i128::from(kp) * i128::from(lot_size) * c_n as i128,
                    price_ticks as i128,
                    c_d as i128,
                    RoundingMode::TowardZero,
                )
                .unwrap();
                mul_div_i128(eg, f_n as i128, f_d as i128, RoundingMode::Up).unwrap()
            };
            let tot_fn = |kp: u64| -> i128 { req_fn(kp) + fee_fn(kp) - pnl_fn(kp) };
            let probe_kp = k + 1 + (next_u64() % (block_end - k));
            let base_other_req = (next_u64() % 50) as i128;
            let proj_col = tot_fn(probe_kp) + (next_u64() % 7) as i128 - 3 + base_other_req;
            if proj_col + pnl_fn(k) - fee_fn(k) >= base_other_req + req_fn(k) {
                continue;
            }

            let pos = PositionSnapshot {
                instrument_id: 1,
                quantity_lots: if is_sell { q as i64 } else { -(q as i64) },
                mark_price_ticks: mark,
                index_price_ticks: mark,
                tick_size: 1,
                contract_num: c_n as i128,
                contract_den: c_d as i128,
                lot_size,
                initial_margin: 0,
                maintenance_margin: 0,
                estimated_cash_release_per_lot: 0,
                delta_notional: 0,
                estimated_slippage_bps: 0,
            };

            let expected_in_block = ((k + 1)..=block_end)
                .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= base_other_req + req_fn(kp));
            let expected_level = ((k + 1)..=q)
                .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= base_other_req + req_fn(kp));

            let mut evals_used = 0_u32;
            match exact_next_cure_in_pnl_block_inner(
                &pos,
                k,
                block_end,
                k_pnl,
                e_u256,
                dir,
                U256::from_u128(a),
                c_d,
                r_n,
                r_d,
                f_n as i128,
                f_d as i128,
                proj_col,
                base_other_req,
                &mut evals_used,
                u32::MAX,
                &mut frames,
                &mut queries,
            ) {
                EuclidBlockStep::Exact(got_opt) => {
                    match got_opt {
                        None => {
                            assert_eq!(
                                expected_level, None,
                                "dir={dir_idx} sell={is_sell} Exact(None) skipped level cure {expected_level:?}"
                            );
                        }
                        Some(got_k) => {
                            if let Some(exp_b) = expected_in_block {
                                assert_eq!(
                                    got_k, exp_b,
                                    "dir={dir_idx} sell={is_sell} mismatch in block"
                                );
                            } else {
                                let valid_endpoint_jump = dir == PnlDirection::Adverse
                                    && !is_sell
                                    && e_u256.div_rem_u128(c_d).unwrap().1 == 0
                                    && got_k == block_end;
                                assert!(
                                    (got_k > block_end || valid_endpoint_jump)
                                        && got_k <= expected_level.unwrap_or(q),
                                    "dir={dir_idx} sell={is_sell} jumped past cure: got={got_k} block_end={block_end} exp={expected_level:?}"
                                );
                            }
                        }
                    }
                    checked_by_dir[dir_idx] += 1;
                }
                EuclidBlockStep::LowerBound(next_k)
                | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                    assert!(next_k > k && next_k <= block_end);
                    if let Some(exp_k) = expected_level {
                        assert!(next_k <= exp_k, "LowerBound {next_k} skipped cure {exp_k}");
                    }
                }
                EuclidBlockStep::Unsupported => {}
            }
        }
        assert!(
            checked_by_dir[0] >= 3_000 && checked_by_dir[1] >= 3_000 && checked_by_dir[2] >= 3_000,
            "checked_by_dir={checked_by_dir:?}"
        );
    }

    #[test]
    fn mod_inv_u128_exhaustive_and_large_modulus() {
        assert_eq!(mod_inv_u128(1, 0), None);
        assert_eq!(mod_inv_u128(5, 1), Some(0));
        assert_eq!(mod_inv_u128(6, 9), None);
        for m in 2_u128..=40 {
            for a in 0..=m * 2 {
                let g = gcd_u128(a, m);
                let inv = mod_inv_u128(a, m);
                if g == 1 {
                    let x = inv.expect("coprime must have inverse");
                    assert!(x < m);
                    assert_eq!((a * x) % m, 1, "a={a} m={m} x={x}");
                } else {
                    assert_eq!(inv, None, "non-coprime a={a} m={m}");
                }
            }
        }
        // Large u128 modulus (> 2^66) without overflow.
        let m_big = 1_000_000_000_000_000_000_007_u128;
        let a_big = 27_000_000_000_000_000_001_u128;
        let inv = mod_inv_u128(a_big, m_big).unwrap();
        let (_, check) = U256::mul_u128(a_big, inv).div_rem_u128(m_big).unwrap();
        assert_eq!(check, 1);
    }

    #[test]
    fn issue_112_default_scratch_and_small_frame_buffer_capacity() {
        let default_scratch = LiquidationScratch::default();
        assert!(default_scratch.euclid_frames_buf.capacity() >= 192);
        assert!(default_scratch.euclid_queries_buf.capacity() >= 256);

        let with_cap_scratch = LiquidationScratch::with_capacity(4, 16, 4);
        assert!(with_cap_scratch.euclid_frames_buf.capacity() >= 192);
        assert!(with_cap_scratch.euclid_queries_buf.capacity() >= 256);

        let mut small_frames = Vec::with_capacity(4);
        assert_eq!(small_frames.capacity(), 4);
        let hit = min_k_with_mod_in_range(1, 500_000, 7, 1_000_003, 1, 2, &mut small_frames);
        assert_eq!(hit, Some(428_573));
        assert!(
            small_frames.capacity() >= 192,
            "cap={}",
            small_frames.capacity()
        );
    }

    #[test]
    fn issue_115_borrow_span_doubling_and_tight_adverse_rem_neg() {
        use crate::traits::{LinearInstrumentRates, PerPositionLinearModel};

        // 1. Favorable short buy c_d = 1e9 (s5 2/33): resolves exact 230_532 in <= 8 evals
        //    and grows a small euclid_queries buffer to capacity >= 256.
        let model = PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 4,
                mm_rate_num: 2,
                rate_den: 33,
            },
        )
        .unwrap();
        let mut pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: -37_211_951_833,
            mark_price_ticks: 1_263_673_316_503,
            index_price_ticks: 1_263_673_316_503,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let (im, mm) = model.position_margin(&pos).unwrap();
        pos.initial_margin = im;
        pos.maintenance_margin = mm;
        let mut evals_used = 0_u32;
        let mut frames = Vec::with_capacity(192);
        let mut small_queries = Vec::with_capacity(4);
        let step = exact_next_cure_in_pnl_block_inner(
            &pos,
            1,
            999_999_999,
            Some(1_000_000_000),
            U256::from_u128(1_263_673_316_503),
            PnlDirection::Favorable,
            U256::from_u128(1),
            1_000_000_000,
            2,
            33,
            2,
            33,
            mm - 1,
            0,
            &mut evals_used,
            64,
            &mut frames,
            &mut small_queries,
        );
        assert!(matches!(step, EuclidBlockStep::Exact(Some(230_532))));
        assert!(evals_used <= 8, "evals_used={evals_used}");
        assert!(small_queries.capacity() >= 256);

        // 2. Adverse short buy with tight rem_neg_eff (c_adv * c_d - eff_lo * a) across c_d = 1e6.
        let m_1_3 = PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 2,
                mm_rate_num: 1,
                rate_den: 3,
            },
        )
        .unwrap();
        let mut pos_adv = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: -1_000_000,
            mark_price_ticks: 1_000_003,
            index_price_ticks: 1_000_003,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let (im_a, mm_a) = m_1_3.position_margin(&pos_adv).unwrap();
        pos_adv.initial_margin = im_a;
        pos_adv.maintenance_margin = mm_a;
        let mut adv_evals = 0_u32;
        let adv_step = exact_next_cure_in_pnl_block_inner(
            &pos_adv,
            500_000,
            999_999,
            Some(1_000_000),
            U256::from_u128(1_000_003),
            PnlDirection::Adverse,
            U256::from_u128(1),
            1_000_000,
            1,
            3,
            1,
            3,
            mm_a - 1,
            0,
            &mut adv_evals,
            64,
            &mut frames,
            &mut small_queries,
        );
        assert!(matches!(adv_step, EuclidBlockStep::Exact(_)));
        assert!(adv_evals <= 8, "adv_evals={adv_evals}");
    }

    #[test]
    fn issue_114_adverse_high_rate_n_specs_zero_advances_to_k_pnl() {
        let pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 2_121,
            mark_price_ticks: 1_159,
            index_price_ticks: 1_159,
            tick_size: 1,
            contract_num: 1,
            contract_den: 997,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let mut evals_used = 0_u32;
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);
        let step = exact_next_cure_in_pnl_block_inner(
            &pos,
            1_342,
            1_343,
            Some(1_344),
            U256::from_u128(1_159),
            PnlDirection::Adverse,
            U256::from_u128(888),
            997,
            9,
            10,
            9,
            10,
            2_369,
            30,
            &mut evals_used,
            u32::MAX,
            &mut frames,
            &mut queries,
        );
        assert!(matches!(step, EuclidBlockStep::Exact(Some(1_344))));
    }

    #[test]
    fn exact_next_cure_in_pnl_block_adverse_high_equal_rates_differential_fuzz() {
        let mut rng_state = 0x1140_C0DE_5EED_CAFE_u64;
        let mut next_u64 = || -> u64 {
            let mut x = rng_state;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            rng_state = x;
            x
        };

        let rates = [
            (2_u128, 3_u128),
            (5, 7),
            (3, 5),
            (4, 7),
            (6, 7),
            (7, 9),
            (5, 8),
            (9, 10),
        ];
        let mut exact_checked = 0_u64;
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);

        for _ in 0..80_000 {
            let is_sell = next_u64() % 2 == 0;
            let (r_n, r_d) = rates[(next_u64() % rates.len() as u64) as usize];
            let (f_n, f_d) = (r_n, r_d);
            let c_d = [3_u128, 7, 10, 13, 97, 100, 997, 1_000][(next_u64() % 8) as usize];
            let lot_size = [1_u64, 2, 3, 7][(next_u64() % 4) as usize];
            let c_n = [1_u128, 2, 3][(next_u64() % 3) as usize];
            let max_dp = (c_d / (u128::from(lot_size) * c_n)).max(1);
            let dp = 1 + (next_u64() as u128 % max_dp);
            let a = u128::from(lot_size) * c_n * dp;
            if a >= c_d {
                continue;
            }
            let e_rem = if next_u64() % 5 == 0 {
                0
            } else {
                1 + (next_u64() as u128 % (c_d - 1))
            };
            let mark_base = [1_u128, 2, 5, 50, 200][(next_u64() % 5) as usize] * c_d;
            let mark = mark_base + e_rem;
            if is_sell && dp >= mark {
                continue;
            }
            let price_ticks = if is_sell { mark - dp } else { mark + dp };
            let e_u256 = U256::mul_u128(u128::from(lot_size) * c_n, mark);

            let q = 3 + (next_u64() % 2_500);
            let k = 1 + (next_u64() % (q - 1));
            let pnl_fn = |kp: u64| -> i128 {
                mul_div_i128(
                    i128::from(kp) * i128::from(lot_size) * c_n as i128,
                    -(dp as i128),
                    c_d as i128,
                    RoundingMode::Floor,
                )
                .unwrap()
            };
            let c_p = pnl_fn(k + 1);
            let k_pnl = ((k + 1)..=q).find(|&kp| pnl_fn(kp) < c_p);
            let block_end = k_pnl.map_or(q, |kp| kp - 1);
            if block_end <= k {
                continue;
            }

            let req_fn = |kp: u64| -> i128 {
                let rem = i128::from(q - kp);
                let notional = mul_div_i128(
                    rem * i128::from(lot_size) * c_n as i128,
                    mark as i128,
                    c_d as i128,
                    RoundingMode::Up,
                )
                .unwrap();
                mul_div_i128(notional, r_n as i128, r_d as i128, RoundingMode::Up).unwrap()
            };
            let fee_fn = |kp: u64| -> i128 {
                let eg = mul_div_i128(
                    i128::from(kp) * i128::from(lot_size) * c_n as i128,
                    price_ticks as i128,
                    c_d as i128,
                    RoundingMode::TowardZero,
                )
                .unwrap();
                mul_div_i128(eg, f_n as i128, f_d as i128, RoundingMode::Up).unwrap()
            };
            let tot_fn = |kp: u64| -> i128 { req_fn(kp) + fee_fn(kp) - pnl_fn(kp) };
            let probe_kp = if next_u64() % 3 == 0 {
                k + 1 + (next_u64() % (q - k))
            } else {
                k + 1 + (next_u64() % (block_end - k))
            };
            let base_other_req = (next_u64() % 50) as i128;
            let proj_col = tot_fn(probe_kp) + (next_u64() % 7) as i128 - 3 + base_other_req;
            if proj_col + pnl_fn(k) - fee_fn(k) >= base_other_req + req_fn(k) {
                continue;
            }

            let pos = PositionSnapshot {
                instrument_id: 1,
                quantity_lots: if is_sell { q as i64 } else { -(q as i64) },
                mark_price_ticks: mark,
                index_price_ticks: mark,
                tick_size: 1,
                contract_num: c_n as i128,
                contract_den: c_d as i128,
                lot_size,
                initial_margin: 0,
                maintenance_margin: 0,
                estimated_cash_release_per_lot: 0,
                delta_notional: 0,
                estimated_slippage_bps: 0,
            };

            let expected_in_block = ((k + 1)..=block_end)
                .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= base_other_req + req_fn(kp));
            let expected_level = ((k + 1)..=q)
                .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= base_other_req + req_fn(kp));

            let mut evals_used = 0_u32;
            match exact_next_cure_in_pnl_block_inner(
                &pos,
                k,
                block_end,
                k_pnl,
                e_u256,
                PnlDirection::Adverse,
                U256::from_u128(a),
                c_d,
                r_n,
                r_d,
                f_n as i128,
                f_d as i128,
                proj_col,
                base_other_req,
                &mut evals_used,
                u32::MAX,
                &mut frames,
                &mut queries,
            ) {
                EuclidBlockStep::Exact(got_opt) => {
                    match got_opt {
                        None => {
                            assert_eq!(
                                expected_level, None,
                                "sell={is_sell} r={r_n}/{r_d} mark={mark} a={a}/{c_d} q={q} k={k} Exact(None) skipped level cure {expected_level:?}"
                            );
                        }
                        Some(got_k) => {
                            if let Some(exp_b) = expected_in_block {
                                assert_eq!(
                                    got_k, exp_b,
                                    "sell={is_sell} r={r_n}/{r_d} mismatch in block"
                                );
                            } else {
                                let valid_endpoint_jump = !is_sell
                                    && e_u256.div_rem_u128(c_d).unwrap().1 == 0
                                    && got_k == block_end;
                                assert!(
                                    (got_k > block_end || valid_endpoint_jump)
                                        && got_k <= expected_level.unwrap_or(q),
                                    "sell={is_sell} r={r_n}/{r_d} jumped past cure: got={got_k} block_end={block_end} exp={expected_level:?}"
                                );
                            }
                        }
                    }
                    exact_checked += 1;
                }
                EuclidBlockStep::LowerBound(next_k)
                | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                    assert!(next_k > k && next_k <= block_end);
                    if let Some(exp_k) = expected_level {
                        assert!(next_k <= exp_k, "LowerBound {next_k} skipped cure {exp_k}");
                    }
                }
                EuclidBlockStep::Unsupported => {}
            }
        }
        assert!(exact_checked >= 5_000, "exact_checked={exact_checked}");
    }

    #[test]
    fn issue_120_adverse_sell_borrow_span_doubling_and_chunked_ylift_bounds() {
        use crate::traits::{LinearInstrumentRates, PerPositionLinearModel};

        // 1. R13-3 LAS 6/7 c_d = 1e9: must solve exact 364_848_772 in <= 16 evals.
        let model = PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 12,
                mm_rate_num: 6,
                rate_den: 7,
            },
        )
        .unwrap();
        let mut pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 1_269_423_061,
            mark_price_ticks: 963_550_374_867,
            index_price_ticks: 963_550_374_867,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let (im, mm) = model.position_margin(&pos).unwrap();
        pos.initial_margin = im;
        pos.maintenance_margin = mm;
        let mut evals_used = 0_u32;
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);
        let step = exact_next_cure_in_pnl_block_inner(
            &pos,
            0,
            999_999_999,
            Some(1_000_000_000),
            U256::from_u128(963_550_374_867),
            PnlDirection::Adverse,
            U256::from_u128(1),
            1_000_000_000,
            6,
            7,
            6,
            7,
            mm - 1,
            0,
            &mut evals_used,
            64,
            &mut frames,
            &mut queries,
        );
        assert!(
            matches!(step, EuclidBlockStep::Exact(Some(364_848_772))),
            "unexpected step"
        );
        assert!(evals_used <= 16, "evals_used={evals_used}");

        // 2. Chunked exact y-lift (> 256 x-entries) soundness across tight eval_limits.
        let m_77 = PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 154,
                mm_rate_num: 77,
                rate_den: 10_000,
            },
        )
        .unwrap();
        let mut pos_77 = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: -18_570_000,
            mark_price_ticks: 1_000_000_007,
            index_price_ticks: 1_000_000_007,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let (im77, mm77) = m_77.position_margin(&pos_77).unwrap();
        pos_77.initial_margin = im77;
        pos_77.maintenance_margin = mm77;
        for limit in [1_u32, 2, 4, 8, 16, 32, 64, 128] {
            let mut ev = 0_u32;
            let mut state = EuclidBlockState::empty();
            let got = exact_next_cure_in_pnl_block_with_state(
                &pos_77,
                1_000_000,
                1_999_999,
                Some(2_000_000),
                U256::from_u128(1_000_000_007),
                PnlDirection::Favorable,
                U256::from_u128(1),
                1_000_000,
                77,
                10_000,
                77,
                10_000,
                mm77 - 2,
                0,
                &mut ev,
                limit,
                &mut frames,
                &mut queries,
                &mut state,
            );
            assert!(ev <= limit, "limit={limit} ev={ev}");
            match got {
                EuclidBlockStep::Exact(res) => assert_eq!(res, Some(1_998_577)),
                EuclidBlockStep::LowerBound(lb) | EuclidBlockStep::LowerBoundHasCure(lb) => {
                    assert!(lb > 1_000_000 && lb <= 1_998_577, "lb={lb}");
                }
                EuclidBlockStep::Unsupported => panic!("unexpected Unsupported"),
            }
        }
    }

    #[test]
    fn issue_122_123_short_span_linear_scan_and_stateful_pause_resumption() {
        use crate::traits::{LinearInstrumentRates, PerPositionLinearModel};

        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);

        // 1. #123 lo trace 1: 55-lot block 1779..=1833 (favorable sell, 27/1e4, c_d=1000, lot=3, cn=3, dp=2, mark=532, q=2136, fc=1827).
        let pos_lo = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 2_136,
            mark_price_ticks: 532,
            index_price_ticks: 532,
            tick_size: 1,
            contract_num: 3,
            contract_den: 1_000,
            lot_size: 3,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let e_lo = U256::from_u128(3 * 3 * 532);
        let a_lo = U256::from_u128(3 * 3 * 2);
        let mut ev_unlim = 0_u32;
        let mut state_unlim = EuclidBlockState::empty();
        let step_unlim = exact_next_cure_in_pnl_block_with_state(
            &pos_lo,
            1_778,
            1_833,
            Some(1_834),
            e_lo,
            PnlDirection::Favorable,
            a_lo,
            1_000,
            27,
            10_000,
            27,
            10_000,
            96,
            100,
            &mut ev_unlim,
            10_000,
            &mut frames,
            &mut queries,
            &mut state_unlim,
        );
        assert!(matches!(step_unlim, EuclidBlockStep::Exact(Some(1_827))));
        assert!(ev_unlim <= 7, "lo trace 1 unlimited evals={ev_unlim}");
        assert!(!state_unlim.valid);

        // Paused-room stateful sequence on lo trace 1 (room=1 per call, including k=1822): <= 7 evals total.
        let mut cur_k = 1_778_u64;
        let mut total_stateful_lo = 0_u32;
        let mut state_lo = EuclidBlockState::empty();
        loop {
            let mut ev = 0_u32;
            match exact_next_cure_in_pnl_block_with_state(
                &pos_lo,
                cur_k,
                1_833,
                Some(1_834),
                e_lo,
                PnlDirection::Favorable,
                a_lo,
                1_000,
                27,
                10_000,
                27,
                10_000,
                96,
                100,
                &mut ev,
                1,
                &mut frames,
                &mut queries,
                &mut state_lo,
            ) {
                EuclidBlockStep::Exact(ans) => {
                    total_stateful_lo += ev;
                    assert_eq!(ans, Some(1_827));
                    assert!(!state_lo.valid);
                    break;
                }
                EuclidBlockStep::LowerBound(next_k)
                | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                    assert!(next_k > cur_k && next_k <= 1_827, "next_k={next_k}");
                    total_stateful_lo += ev;
                    cur_k = next_k;
                }
                EuclidBlockStep::Unsupported => panic!("unexpected Unsupported"),
            }
        }
        assert!(
            total_stateful_lo <= 7,
            "lo trace 1 stateful paused evals={total_stateful_lo}"
        );

        // 2. #123 bigd trace: Favorable buy, 27/1e4, c_d=100_003, dp=2.
        //    Verify stateful paused-room schedule (41-eval room) <= fresh-state total evals,
        //    never spins 1 lot per call, and burns 0 room if escalated with insufficient room.
        let m_27 = PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 54,
                mm_rate_num: 27,
                rate_den: 10_000,
            },
        )
        .unwrap();
        let mut pos_bigd = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: -10_000_000,
            mark_price_ticks: 100_010,
            index_price_ticks: 100_010,
            tick_size: 1,
            contract_num: 1,
            contract_den: 100_003,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let (im_b, mm_b) = m_27.position_margin(&pos_bigd).unwrap();
        pos_bigd.initial_margin = im_b;
        pos_bigd.maintenance_margin = mm_b;
        let mut run_bigd_schedule = |stateful: bool| -> (u64, u32) {
            let mut k_cur = 0_u64;
            let mut total_ev = 0_u32;
            let mut st = EuclidBlockState::empty();
            for step_idx in 0..64_u32 {
                if !stateful {
                    st.valid = false;
                }
                let mut ev = 0_u32;
                let room = 41_u32;
                match exact_next_cure_in_pnl_block_with_state(
                    &pos_bigd,
                    k_cur,
                    50_001,
                    Some(50_002),
                    U256::from_u128(100_010),
                    PnlDirection::Favorable,
                    U256::from_u128(2),
                    100_003,
                    27,
                    10_000,
                    27,
                    10_000,
                    mm_b - 2,
                    0,
                    &mut ev,
                    room,
                    &mut frames,
                    &mut queries,
                    &mut st,
                ) {
                    EuclidBlockStep::Exact(Some(ans)) => {
                        total_ev += ev;
                        return (ans, total_ev);
                    }
                    EuclidBlockStep::Exact(None) => panic!("unexpected Exact(None)"),
                    EuclidBlockStep::LowerBound(next_k)
                    | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                        assert!(
                            next_k > k_cur + 1 || step_idx == 0,
                            "step {step_idx} advanced only 1 lot: {k_cur} -> {next_k}"
                        );
                        total_ev += ev;
                        k_cur = next_k;
                    }
                    EuclidBlockStep::Unsupported => panic!("unexpected Unsupported"),
                }
            }
            panic!("bigd schedule did not finish in 64 steps");
        };
        let (ans_fresh, ev_fresh) = run_bigd_schedule(false);
        let (ans_stateful, ev_stateful) = run_bigd_schedule(true);
        assert_eq!(ans_stateful, ans_fresh);
        assert!(
            ev_stateful <= ev_fresh,
            "stateful={ev_stateful} > fresh={ev_fresh}"
        );

        // 3. Explicit multi-chunk escalated state resumed with rem_room < rem_y_evals:
        //    must either de-escalate cleanly or return LowerBound with 0 evals burned.
        let mut sim_state = EuclidBlockState {
            valid: true,
            dir: 0,
            c_pnl: 0,
            target_u: (mm_b - 2) as u128,
            block_end: 50_001,
            escalated: true,
            has_superset: false,
            z_rejects: 0,
            chunk_idx: 1,
            total_chunks: 4,
            chunk_search_lo: 50,
            chunk_search_hi: 50_001,
            chunk_best_cure: None,
            cur_lo: 50,
            borrow_lo: 50,
            m_mod: 100_003 * 10_000,
            step_w: 100_010,
            step_z: 0,
        };
        queries.clear();
        let mut ev_resumed = 0_u32;
        let step_resumed = exact_next_cure_in_pnl_block_with_state(
            &pos_bigd,
            49,
            50_001,
            Some(50_002),
            U256::from_u128(100_010),
            PnlDirection::Favorable,
            U256::from_u128(2),
            100_003,
            27,
            10_000,
            27,
            10_000,
            mm_b - 2,
            0,
            &mut ev_resumed,
            5,
            &mut frames,
            &mut queries,
            &mut sim_state,
        );
        // Should de-escalate to z-lift and either solve or advance well past 50 within 5 evals!
        assert!(ev_resumed <= 5);
        match step_resumed {
            EuclidBlockStep::Exact(Some(ans)) => assert_eq!(ans, ans_fresh),
            EuclidBlockStep::LowerBound(lb) | EuclidBlockStep::LowerBoundHasCure(lb) => {
                assert!(lb > 50, "did not advance past chunk_search_lo: {lb}");
                assert!(!sim_state.escalated, "should have de-escalated to z-lift");
            }
            _ => panic!("unexpected step"),
        }
    }

    #[test]
    fn issue_128_r15_2_resume_past_best_cure_and_r15_3_deesc_persist() {
        // R15-2 exact scenario from #128 (Adverse, short):
        // is_sell=true, r=198/20_000 (99/1e4), fee=99/1e4, mark=2_358_064, dp=2,
        // lot=1, c_n=1, c_d=1e9, q=381_634, col=12, other=2.
        let pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 381_634,
            mark_price_ticks: 2_358_064,
            index_price_ticks: 2_358_064,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let e = U256::from_u128(2_358_064);
        let a = U256::from_u128(2);
        let c_d = 1_000_000_000_u128;
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);

        let mut ev1 = 0_u32;
        let mut state = EuclidBlockState::empty();
        let step1 = exact_next_cure_in_pnl_block_with_state(
            &pos,
            192_964,
            381_634,
            None,
            e,
            PnlDirection::Adverse,
            a,
            c_d,
            198,
            20_000,
            99,
            10_000,
            12,
            2,
            &mut ev1,
            133,
            &mut frames,
            &mut queries,
            &mut state,
        );
        // #131 (R16-5): with range_cannot_cure re-applied after finding chunk_best_cure = 210_308,
        // room=133 now finishes Exact(Some(210_308)) in <= 24 evals instead of scanning later chunks.
        assert!(
            matches!(step1, EuclidBlockStep::Exact(Some(210_308))),
            "expected Exact(Some(210_308)) via #131 prune"
        );
        assert!(ev1 <= 24, "ev1={ev1} > 24");

        // R15-2 resume past best cure: pause before range_cannot_cure prunes (or when chunk_best_cure is held).
        let mut ev_p0 = 0_u32;
        let mut st_p0 = EuclidBlockState::empty();
        queries.clear();
        for probe_room in [12_u32, 15, 18, 20, 22] {
            ev_p0 = 0;
            st_p0 = EuclidBlockState::empty();
            queries.clear();
            let s = exact_next_cure_in_pnl_block_with_state(
                &pos,
                192_964,
                381_634,
                None,
                e,
                PnlDirection::Adverse,
                a,
                c_d,
                198,
                20_000,
                99,
                10_000,
                12,
                2,
                &mut ev_p0,
                probe_room,
                &mut frames,
                &mut queries,
                &mut st_p0,
            );
            if matches!(s, EuclidBlockStep::LowerBoundHasCure(_)) {
                break;
            }
        }
        if !st_p0.valid || st_p0.chunk_best_cure.is_none() {
            // If room=12..22 paused before chunk 0 found a cure and ev=24 pruned immediately upon
            // finding 210_308, build a valid multi-chunk paused state holding chunk_best_cure = 210_308
            // (with chunk_idx = 1 so it represents chunk 0 having found 210_308 before a pause).
            ev_p0 = 8;
            queries.clear();
            st_p0 = EuclidBlockState {
                valid: true,
                dir: 2,
                c_pnl: 1,
                target_u: 9,
                block_end: 381_634,
                escalated: true,
                has_superset: false,
                z_rejects: 0,
                chunk_idx: 1,
                total_chunks: 8,
                chunk_search_lo: 193_795,
                chunk_search_hi: 210_307,
                chunk_best_cure: Some(210_308),
                cur_lo: 193_795,
                borrow_lo: 193_795,
                m_mod: c_d * 10_000,
                step_w: 2_358_064,
                step_z: 0,
            };
        }
        assert!(st_p0.valid);
        assert!(st_p0.total_chunks > 1);
        let bc = st_p0.chunk_best_cure.expect("held chunk_best_cure");

        // Call 2 at k=bc, k=bc+1, and k=bc+4_275 must NOT return Exact(None) and must match fresh.
        for k_probe in [bc, bc + 1, bc + 4_275] {
            let mut st_fresh = EuclidBlockState::empty();
            let mut qs_fresh = Vec::with_capacity(256);
            let mut ev_f = 0_u32;
            let step_f = exact_next_cure_in_pnl_block_with_state(
                &pos,
                k_probe,
                381_634,
                None,
                e,
                PnlDirection::Adverse,
                a,
                c_d,
                198,
                20_000,
                99,
                10_000,
                12,
                2,
                &mut ev_f,
                1_000_000,
                &mut frames,
                &mut qs_fresh,
                &mut st_fresh,
            );
            let expected_cure = match step_f {
                EuclidBlockStep::Exact(Some(ans)) => ans,
                _ => panic!("expected fresh Exact(Some(_)) at k={k_probe}"),
            };

            let mut st_resume = st_p0;
            let mut qs_resume = queries.clone();
            let mut ev_r = ev_p0 + 1;
            let lim_r = ev_r + 1_000_000;
            let step_r = exact_next_cure_in_pnl_block_with_state(
                &pos,
                k_probe,
                381_634,
                None,
                e,
                PnlDirection::Adverse,
                a,
                c_d,
                198,
                20_000,
                99,
                10_000,
                12,
                2,
                &mut ev_r,
                lim_r,
                &mut frames,
                &mut qs_resume,
                &mut st_resume,
            );
            assert!(
                matches!(step_r, EuclidBlockStep::Exact(Some(ans)) if ans == expected_cure),
                "k={k_probe}: expected Exact(Some({expected_cure})), got {:?}",
                match step_r {
                    EuclidBlockStep::Exact(x) => format!("Exact({x:?})"),
                    EuclidBlockStep::LowerBound(n) => format!("LowerBound({n})"),
                    EuclidBlockStep::LowerBoundHasCure(n) => format!("LowerBoundHasCure({n})"),
                    EuclidBlockStep::Unsupported => "Unsupported".to_string(),
                }
            );
        }

        // Also test k=bc-1 on the persisted state: cache_matches accepts and matches fresh.
        let mut st_prev = st_p0;
        let mut qs_prev = queries.clone();
        let mut ev_p = ev_p0 + 1;
        let lim_p = ev_p + 1_000_000;
        let step_p = exact_next_cure_in_pnl_block_with_state(
            &pos,
            bc - 1,
            381_634,
            None,
            e,
            PnlDirection::Adverse,
            a,
            c_d,
            198,
            20_000,
            99,
            10_000,
            12,
            2,
            &mut ev_p,
            lim_p,
            &mut frames,
            &mut qs_prev,
            &mut st_prev,
        );
        let mut st_prev_f = EuclidBlockState::empty();
        let mut qs_prev_f = Vec::with_capacity(256);
        let mut ev_prev_f = 0_u32;
        let step_prev_f = exact_next_cure_in_pnl_block_with_state(
            &pos,
            bc - 1,
            381_634,
            None,
            e,
            PnlDirection::Adverse,
            a,
            c_d,
            198,
            20_000,
            99,
            10_000,
            12,
            2,
            &mut ev_prev_f,
            1_000_000,
            &mut frames,
            &mut qs_prev_f,
            &mut st_prev_f,
        );
        assert!(matches!(
            (step_p, step_prev_f),
            (EuclidBlockStep::Exact(Some(a1)), EuclidBlockStep::Exact(Some(a2))) if a1 == a2
        ));

        // R15-3: run_linear_with_state pausing with !lv.escalated and chunk_best_cure = Some(...)
        // must persist escalated = false (never escalated = true with step_w = 0).
        let specs = [RegimeCaseSpec {
            ivs: [(0, 1); 4],
            n_ivs: 1,
            r_lo: 0,
            r_hi: 1,
            k_lo: 193_795,
            k_hi: 381_634,
            is_borrow: false,
        }];
        let ctx = EuclidProblemCtx {
            specs: &specs,
            q: 381_634,
            k_pnl: None,
            block_end: 381_634,
            dir: PnlDirection::Adverse,
            dir_code: 2,
            is_sell: true,
            e_u256: e,
            a: 2,
            c_d,
            c_pnl: 1,
            rn_red: 99,
            d_raw: 10_000,
            r_n: 198,
            r_d: 20_000,
            f_n: 99,
            f_d: 10_000,
            target_u: 8,
            expanded_x_total: 2,
            total_exact_entries: 2,
            total_chunks_all: 1,
        };
        let mut lv = LocalEuclidVars {
            escalated: false,
            has_superset: true,
            z_rejects: 0,
            chunk_idx: 0,
            total_chunks: 1,
            chunk_search_lo: 214_583,
            chunk_search_hi: 214_620,
            chunk_best_cure: Some(253_139),
            cur_lo: 214_583,
            borrow_lo: 214_583,
            m_mod: c_d * 10_000,
            step_w: 0,
            step_z: 1,
        };
        let mut st_lin = EuclidBlockState::empty();
        let mut ev_lin = 0_u32;
        let step_lin = run_linear_with_state(
            214_583,
            214_620,
            &ctx,
            &mut lv,
            &mut ev_lin,
            1,
            &mut queries,
            &mut st_lin,
        );
        assert!(matches!(step_lin, EuclidBlockStep::LowerBoundHasCure(_)));
        assert_eq!(st_lin.chunk_best_cure, Some(253_139));
        assert!(st_lin.valid);
        assert!(!st_lin.escalated);
        assert_eq!(st_lin.step_w, 0);
    }

    #[test]
    fn issue_131_r16_5_multichunk_best_cure_reapplies_range_cannot_cure() {
        let pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 381_634,
            mark_price_ticks: 2_358_064,
            index_price_ticks: 2_358_064,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let e = U256::from_u128(2_358_064);
        let a = U256::from_u128(2);
        let c_d = 1_000_000_000_u128;
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);

        // 1. Fresh multi-chunk call (total_exact_entries = 2_000 > 256): finds 210_308 and prunes
        //    [193_795, 210_307] in O(1) instead of scanning later chunks (<= 24 evals).
        let mut ev_fresh = 0_u32;
        let mut st_fresh = EuclidBlockState::empty();
        let step_fresh = exact_next_cure_in_pnl_block_with_state(
            &pos,
            192_964,
            381_634,
            None,
            e,
            PnlDirection::Adverse,
            a,
            c_d,
            198,
            20_000,
            99,
            10_000,
            12,
            2,
            &mut ev_fresh,
            1_000_000,
            &mut frames,
            &mut queries,
            &mut st_fresh,
        );
        assert!(matches!(step_fresh, EuclidBlockStep::Exact(Some(210_308))));
        assert!(
            ev_fresh <= 24,
            "expected early O(1) prune, got ev_fresh={ev_fresh}"
        );
        assert!(!st_fresh.valid);

        // 2. Paused-then-resumed multi-chunk state holding chunk_best_cure = Some(210_308):
        //    resume_euclid_state re-applies range_cannot_cure(active_lo, chunk_search_hi)
        //    and returns Exact(Some(210_308)) with 0 evals burned.
        let mut st_res = EuclidBlockState {
            valid: true,
            dir: 2,
            c_pnl: 1,
            target_u: 9,
            block_end: 381_634,
            escalated: true,
            has_superset: false,
            z_rejects: 0,
            chunk_idx: 1,
            total_chunks: 8,
            chunk_search_lo: 193_795,
            chunk_search_hi: 210_307,
            chunk_best_cure: Some(210_308),
            cur_lo: 193_795,
            borrow_lo: 193_795,
            m_mod: c_d * 10_000,
            step_w: 2_358_064,
            step_z: 0,
        };
        queries.clear();
        let mut ev_res = 0_u32;
        let step_res = exact_next_cure_in_pnl_block_with_state(
            &pos,
            193_794,
            381_634,
            None,
            e,
            PnlDirection::Adverse,
            a,
            c_d,
            198,
            20_000,
            99,
            10_000,
            12,
            2,
            &mut ev_res,
            5,
            &mut frames,
            &mut queries,
            &mut st_res,
        );
        assert!(matches!(step_res, EuclidBlockStep::Exact(Some(210_308))));
        assert_eq!(ev_res, 0);
        assert!(!st_res.valid);

        // 3. Paused state without best cure where external block_end narrows below state.block_end:
        //    resume_euclid_state checks range_cannot_cure on the narrowed [active_lo, block_end].
        let mut st_nar = EuclidBlockState {
            valid: true,
            dir: 2,
            c_pnl: 1,
            target_u: 9,
            block_end: 381_634,
            escalated: true,
            has_superset: false,
            z_rejects: 0,
            chunk_idx: 1,
            total_chunks: 8,
            chunk_search_lo: 193_795,
            chunk_search_hi: 381_634,
            chunk_best_cure: None,
            cur_lo: 193_795,
            borrow_lo: 193_795,
            m_mod: c_d * 10_000,
            step_w: 2_358_064,
            step_z: 0,
        };
        queries.clear();
        let mut ev_nar = 0_u32;
        let step_nar = exact_next_cure_in_pnl_block_with_state(
            &pos,
            193_794,
            210_307,
            Some(210_308),
            e,
            PnlDirection::Adverse,
            a,
            c_d,
            198,
            20_000,
            99,
            10_000,
            12,
            2,
            &mut ev_nar,
            5,
            &mut frames,
            &mut queries,
            &mut st_nar,
        );
        assert!(matches!(step_nar, EuclidBlockStep::Exact(Some(210_308))));
        assert_eq!(ev_nar, 0);
        assert!(!st_nar.valid);
    }

    #[test]
    fn issue_134_r17_1_and_r17_4_multichunk_first_chunk_cap_and_room16_no_thrash() {
        // Reconstruct #134 C t=110302:
        // Favorable, sell, r = 81/30_000, f = 27/10_000, mark = 95_132, c_d = 1e9, dp = 2
        // (exec = 95_134), q = 187_799, k0 = 11_295, target_u = 1 (total_exact_entries = 19_057,
        // 75 chunks), exact cure = 187_799.
        let pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 187_799,
            mark_price_ticks: 95_132,
            index_price_ticks: 95_132,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let e = U256::from_u128(95_132);
        let a = U256::from_u128(2);
        let c_d = 1_000_000_000_u128;
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);

        // 1. R17-1: Fresh call (room = 1_000_000) must return Exact(Some(187_799)) in <= 128 evals
        //    instead of waiting for z_rejects >= 19_057 (~2,398 evals).
        let mut fresh_evals = 0_u32;
        let mut fresh_state = EuclidBlockState::empty();
        let fresh_step = exact_next_cure_in_pnl_block_with_state(
            &pos,
            11_295,
            187_799,
            None,
            e,
            PnlDirection::Favorable,
            a,
            c_d,
            81,
            30_000,
            27,
            10_000,
            1,
            0,
            &mut fresh_evals,
            1_000_000,
            &mut frames,
            &mut queries,
            &mut fresh_state,
        );
        assert!(matches!(fresh_step, EuclidBlockStep::Exact(Some(187_799))));
        assert!(
            fresh_evals <= 128,
            "R17-1 regression: fresh_evals={fresh_evals} > 128"
        );
        assert!(!fresh_state.valid);

        // 2. R17-4: Driving the same block with room = 64 and room = 16 via repeated stateful
        //    resumes (planner-style drive) must match Exact(Some(187_799)) with no thrashing.
        let mut drive_with_room = |room: u32| -> u32 {
            let mut cur_k = 11_295_u64;
            let mut total_ev = 0_u32;
            let mut st = EuclidBlockState::empty();
            queries.clear();
            for _ in 0..256_u32 {
                let mut ev = 0_u32;
                match exact_next_cure_in_pnl_block_with_state(
                    &pos,
                    cur_k,
                    187_799,
                    None,
                    e,
                    PnlDirection::Favorable,
                    a,
                    c_d,
                    81,
                    30_000,
                    27,
                    10_000,
                    1,
                    0,
                    &mut ev,
                    room,
                    &mut frames,
                    &mut queries,
                    &mut st,
                ) {
                    EuclidBlockStep::Exact(ans) => {
                        total_ev += ev;
                        assert_eq!(ans, Some(187_799));
                        assert!(!st.valid);
                        return total_ev;
                    }
                    EuclidBlockStep::LowerBound(next_k)
                    | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                        assert!(
                            next_k > cur_k && next_k <= 187_799,
                            "room={room}: invalid next_k={next_k} from cur_k={cur_k}"
                        );
                        total_ev += ev;
                        // Planner tests `next_k` before resuming the remaining suffix.
                        total_ev += 1;
                        if plateau_k_cures_eval(
                            next_k,
                            187_799,
                            PnlDirection::Favorable,
                            true,
                            e,
                            a.lo,
                            c_d,
                            81,
                            30_000,
                            27,
                            10_000,
                            1,
                        ) == Some(true)
                        {
                            assert_eq!(next_k, 187_799);
                            return total_ev;
                        }
                        cur_k = next_k;
                    }
                    EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
                }
            }
            panic!("room={room} did not finish within 256 calls (total_ev={total_ev})");
        };

        let evals_room64 = drive_with_room(64);
        let evals_room16 = drive_with_room(16);
        let evals_room8 = drive_with_room(8);
        assert!(
            evals_room64 <= 2 * fresh_evals,
            "room=64 thrash: evals_room64={evals_room64} > 2 * fresh_evals={fresh_evals}"
        );
        assert!(
            evals_room16 <= 2 * fresh_evals,
            "R17-4 room=16 thrash: evals_room16={evals_room16} > 2 * fresh_evals={fresh_evals}"
        );
        assert!(
            evals_room8 <= 2 * fresh_evals,
            "R18-2 room=8 thrash: evals_room8={evals_room8} > 2 * fresh_evals={fresh_evals}"
        );
    }

    #[test]
    fn issue_144_r18_1_d43401_and_r18_2_c23004_multichunk_no_thrash() {
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);

        // 1. R18-1: D t=43401 (Adverse, buy, r = 198/20_000, f = 99/10_000,
        //    mark = 606_000_000_001, c_d = 1e9, dp = 2, q = 377_634, k0 = 339_612,
        //    exact cure = 340_000).
        //    Chunk 0 of early y-lift only finds block_end (377_634); de-escalating back to z-lift
        //    instead of walking chunks 1..21 keeps fresh evals <= 80 (and room-8 <= 2 * fresh).
        let pos_d = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: -377_634,
            mark_price_ticks: 606_000_000_001,
            index_price_ticks: 606_000_000_001,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let e_d = U256::from_u128(606_000_000_001);
        let a_d = U256::from_u128(2);
        let c_d = 1_000_000_000_u128;

        let mut d_fresh_evals = 0_u32;
        let mut d_fresh_state = EuclidBlockState::empty();
        let d_fresh_step = exact_next_cure_in_pnl_block_with_state(
            &pos_d,
            339_612,
            377_634,
            None,
            e_d,
            PnlDirection::Adverse,
            a_d,
            c_d,
            198,
            20_000,
            99,
            10_000,
            2_265_579,
            0,
            &mut d_fresh_evals,
            1_000_000,
            &mut frames,
            &mut queries,
            &mut d_fresh_state,
        );
        assert!(matches!(
            d_fresh_step,
            EuclidBlockStep::Exact(Some(340_000))
        ));
        assert!(
            d_fresh_evals <= 80,
            "R18-1 regression: d_fresh_evals={d_fresh_evals} > 80"
        );
        assert!(!d_fresh_state.valid);

        let mut drive_d = |room: u32| -> (u32, u32) {
            let mut cur_k = 339_612_u64;
            let mut solver_ev = 0_u32;
            let mut total_ev = 0_u32;
            let mut st = EuclidBlockState::empty();
            queries.clear();
            for _ in 0..512_u32 {
                let mut ev = 0_u32;
                match exact_next_cure_in_pnl_block_with_state(
                    &pos_d,
                    cur_k,
                    377_634,
                    None,
                    e_d,
                    PnlDirection::Adverse,
                    a_d,
                    c_d,
                    198,
                    20_000,
                    99,
                    10_000,
                    2_265_579,
                    0,
                    &mut ev,
                    room,
                    &mut frames,
                    &mut queries,
                    &mut st,
                ) {
                    EuclidBlockStep::Exact(ans) => {
                        solver_ev += ev;
                        total_ev += ev;
                        assert_eq!(ans, Some(340_000));
                        assert!(!st.valid);
                        return (solver_ev, total_ev);
                    }
                    EuclidBlockStep::LowerBound(next_k)
                    | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                        assert!(
                            next_k > cur_k && next_k <= 377_634,
                            "D room={room}: invalid next_k={next_k} from cur_k={cur_k}"
                        );
                        solver_ev += ev;
                        total_ev += ev + 1;
                        if plateau_k_cures_eval(
                            next_k,
                            377_634,
                            PnlDirection::Adverse,
                            false,
                            e_d,
                            a_d.lo,
                            c_d,
                            198,
                            20_000,
                            99,
                            10_000,
                            2_265_578,
                        ) == Some(true)
                        {
                            assert_eq!(next_k, 340_000);
                            return (solver_ev, total_ev);
                        }
                        cur_k = next_k;
                    }
                    EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
                }
            }
            panic!("D room={room} did not finish within 512 calls (total_ev={total_ev})");
        };
        let (d_solver_room8, d_evals_room8) = drive_d(8);
        assert!(
            d_solver_room8 <= d_fresh_evals && d_evals_room8 <= 2 * d_fresh_evals,
            "R18-1/R18-2 D room=8 thrash: solver={d_solver_room8}/{d_fresh_evals}, total={d_evals_room8}/{d_fresh_evals}"
        );

        // 2. R18-2: C t=23004 (sell, r = 297/30_000, f = 99/10_000, mark = 707_069_378_540,
        //    c_d = 1e9, dp = 0, q = 93_542, k0 = 49_769, exact cure = 75_297).
        //    Driving at room = 15, 8, and 1 must match room = 1_000_000 without chunk-boundary
        //    de-escalation thrash.
        let pos_c = PositionSnapshot {
            instrument_id: 2,
            quantity_lots: 93_542,
            mark_price_ticks: 707_069_378_540,
            index_price_ticks: 707_069_378_540,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let e_c = U256::from_u128(707_069_378_540);
        let mut drive_c = |room: u32| -> (u32, u32) {
            let mut cur_k = 49_769_u64;
            let mut solver_ev = 0_u32;
            let mut total_ev = 0_u32;
            let mut st = EuclidBlockState::empty();
            queries.clear();
            for _ in 0..1024_u32 {
                let mut ev = 0_u32;
                match exact_next_cure_in_pnl_block_with_state(
                    &pos_c,
                    cur_k,
                    93_542,
                    None,
                    e_c,
                    PnlDirection::AtMark,
                    U256::ZERO,
                    c_d,
                    297,
                    30_000,
                    99,
                    10_000,
                    654_793,
                    0,
                    &mut ev,
                    room,
                    &mut frames,
                    &mut queries,
                    &mut st,
                ) {
                    EuclidBlockStep::Exact(ans) => {
                        solver_ev += ev;
                        total_ev += ev;
                        assert_eq!(ans, Some(75_297));
                        assert!(!st.valid);
                        return (solver_ev, total_ev);
                    }
                    EuclidBlockStep::LowerBound(next_k)
                    | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                        assert!(
                            next_k > cur_k && next_k <= 93_542,
                            "C room={room}: invalid next_k={next_k} from cur_k={cur_k}"
                        );
                        solver_ev += ev;
                        total_ev += ev + 1;
                        if plateau_k_cures_eval(
                            next_k,
                            93_542,
                            PnlDirection::AtMark,
                            true,
                            e_c,
                            0,
                            c_d,
                            297,
                            30_000,
                            99,
                            10_000,
                            654_793,
                        ) == Some(true)
                        {
                            assert_eq!(next_k, 75_297);
                            return (solver_ev, total_ev);
                        }
                        cur_k = next_k;
                    }
                    EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
                }
            }
            panic!("C room={room} did not finish within 1024 calls (total_ev={total_ev})");
        };

        let (c_solver_1e6, c_evals_1e6) = drive_c(1_000_000);
        let (_, c_evals_16) = drive_c(16);
        let (c_solver_15, c_evals_15) = drive_c(15);
        let (c_solver_8, c_evals_8) = drive_c(8);
        let (c_solver_1, _) = drive_c(1);
        assert!(
            c_evals_16 <= 2 * c_evals_1e6,
            "C room=16 thrash: {c_evals_16} > 2 * {c_evals_1e6}"
        );
        assert!(
            c_solver_15 <= c_solver_1e6 && c_evals_15 <= 2 * c_evals_1e6,
            "R18-2 C room=15 thrash: solver={c_solver_15}/{c_solver_1e6}, total={c_evals_15}/{c_evals_1e6}"
        );
        assert!(
            c_solver_8 <= c_solver_1e6 && c_evals_8 <= 2 * c_evals_1e6,
            "R18-2 C room=8 thrash: solver={c_solver_8}/{c_solver_1e6}, total={c_evals_8}/{c_evals_1e6}"
        );
        assert!(
            c_solver_1 <= c_solver_1e6,
            "R18-2 C room=1 thrash: solver={c_solver_1} > {c_solver_1e6}"
        );
    }

    #[test]
    fn issue_150_151_r19_block_end_prune_and_chunk_pause() {
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);
        let c_d = 1_000_000_000_u128;

        // 1. #150 (R19-2) solver pin: D t=135126 fresh (Adverse a=2, sell) -> Exact(Some(27_709)),
        //    evals_used == 0, !state.valid.
        let pos_d135 = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 27_709,
            mark_price_ticks: 78_741,
            index_price_ticks: 78_741,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let mut ev_d135 = 0_u32;
        let mut st_d135 = EuclidBlockState::empty();
        queries.clear();
        let step_d135 = exact_next_cure_in_pnl_block_with_state(
            &pos_d135,
            15_101,
            27_709,
            None,
            U256::from_u128(78_741),
            PnlDirection::Adverse,
            U256::from_u128(2),
            c_d,
            254,
            20_000,
            127,
            10_000,
            30,
            28,
            &mut ev_d135,
            1_000_000,
            &mut frames,
            &mut queries,
            &mut st_d135,
        );
        assert!(matches!(step_d135, EuclidBlockStep::Exact(Some(27_709))));
        assert_eq!(ev_d135, 0);
        assert!(!st_d135.valid);

        // 2. #150 (R19-2) solver pin: D t=124961 fresh -> Exact(Some(57_332)), evals_used == 0, !state.valid.
        let pos_d124 = PositionSnapshot {
            instrument_id: 2,
            quantity_lots: 57_332,
            mark_price_ticks: 649_480,
            index_price_ticks: 649_480,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let mut ev_d124 = 0_u32;
        let mut st_d124 = EuclidBlockState::empty();
        queries.clear();
        let step_d124 = exact_next_cure_in_pnl_block_with_state(
            &pos_d124,
            11_098,
            57_332,
            None,
            U256::from_u128(649_480),
            PnlDirection::AtMark,
            U256::ZERO,
            c_d,
            198,
            20_000,
            99,
            10_000,
            27,
            26,
            &mut ev_d124,
            1_000_000,
            &mut frames,
            &mut queries,
            &mut st_d124,
        );
        assert!(matches!(step_d124, EuclidBlockStep::Exact(Some(57_332))));
        assert_eq!(ev_d124, 0);
        assert!(!st_d124.valid);

        // 3. #150 range_box_bound parity check against range_cannot_cure across edge cases.
        #[allow(clippy::too_many_arguments)]
        fn check_box_parity(
            label: &str,
            lo: u64,
            hi: u64,
            q: u64,
            dir: PnlDirection,
            is_sell: bool,
            e: u128,
            a: u128,
            c_d: u128,
            r_n: u128,
            r_d: u128,
            f_n: u128,
            f_d: u128,
            target_u: u128,
            expected: RangeBoxBound,
        ) {
            let e_u256 = U256::from_u128(e);
            let got = range_box_bound(
                lo, hi, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
            );
            let cannot_all = range_cannot_cure(
                lo, hi, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
            );
            let cannot_prev = hi > lo
                && range_cannot_cure(
                    lo,
                    hi - 1,
                    q,
                    dir,
                    is_sell,
                    e_u256,
                    a,
                    c_d,
                    r_n,
                    r_d,
                    f_n,
                    f_d,
                    target_u,
                );
            let ref_bound = if cannot_all {
                RangeBoxBound::CannotCureAll
            } else if cannot_prev {
                RangeBoxBound::OnlyHiCanCure
            } else {
                RangeBoxBound::MayCureInterior
            };
            assert_eq!(got, ref_bound, "{label}: parity mismatch");
            assert_eq!(got, expected, "{label}: unexpected bound");
        }

        // (a) hi == lo: MayCureInterior and CannotCureAll
        check_box_parity(
            "hi_eq_lo_may",
            27_709,
            27_709,
            27_709,
            PnlDirection::AtMark,
            true,
            78_741,
            0,
            c_d,
            254,
            20_000,
            127,
            10_000,
            1_000,
            RangeBoxBound::MayCureInterior,
        );
        check_box_parity(
            "hi_eq_lo_cannot",
            27_709,
            27_709,
            27_709,
            PnlDirection::AtMark,
            true,
            78_741,
            0,
            c_d,
            254,
            20_000,
            127,
            10_000,
            0,
            RangeBoxBound::CannotCureAll,
        );
        // (b) hi == q: OnlyHiCanCure (D t=135126, D t=124961) and MayCureInterior
        check_box_parity(
            "hi_eq_q_d135_only_hi",
            15_102,
            27_709,
            27_709,
            PnlDirection::AtMark,
            true,
            78_741,
            0,
            c_d,
            254,
            20_000,
            127,
            10_000,
            1,
            RangeBoxBound::OnlyHiCanCure,
        );
        check_box_parity(
            "hi_eq_q_d124_only_hi",
            11_099,
            57_332,
            57_332,
            PnlDirection::AtMark,
            true,
            649_480,
            0,
            c_d,
            198,
            20_000,
            99,
            10_000,
            1,
            RangeBoxBound::OnlyHiCanCure,
        );
        // (c) slack == 0: sum_hi == target_u (hi=90 < q=100, e=1_000, c_d=100, r=1/10, f=1/100):
        //     at hi=90: rem_q=10, notional_min=100, req_min=10; lo=50: eg_min=500, fee_min=5 -> sum_hi=15.
        //     At hi-1=89: rem_q=11, notional_min=110, req_prev=11 -> 11 + 5 = 16 > 15 -> OnlyHiCanCure.
        check_box_parity(
            "slack_zero_only_hi",
            50,
            90,
            100,
            PnlDirection::AtMark,
            true,
            1_000,
            0,
            100,
            1,
            10,
            1,
            100,
            15,
            RangeBoxBound::OnlyHiCanCure,
        );
        //     slack == 0 with small e=1, c_d=100, r=1/10, f=0, hi=90, q=100:
        //     at hi=90: rem_q=10, req_min_n=10, notional_min=1, req_min=1.
        //     at hi-1=89: rem_q=11, req_prev_n=11, notional_prev=1, req_prev=1 -> sum=1 <= 1 -> MayCureInterior.
        check_box_parity(
            "slack_zero_may",
            50,
            90,
            100,
            PnlDirection::AtMark,
            true,
            1,
            0,
            100,
            1,
            10,
            0,
            100,
            1,
            RangeBoxBound::MayCureInterior,
        );
        // (d) slack > 0 with lhs <= rhs (division-free fast path):
        //     e=1_000, c_d=100, r=1/10, sum_hi=15, target_u=20 -> slack=5.
        //     lhs = (1000+99)*1 = 1099 <= rhs = 5*10*100 = 5000.
        check_box_parity(
            "slack_pos_lhs_le_rhs",
            50,
            90,
            100,
            PnlDirection::AtMark,
            true,
            1_000,
            0,
            100,
            1,
            10,
            1,
            100,
            20,
            RangeBoxBound::MayCureInterior,
        );
        // (e) slack > 0 with lhs > rhs:
        //     e=2_500, c_d=100, r=1/10, f=1/100, hi=90, q=100, lo=50:
        //     req_min=25, fee_min=1250/100=13, sum_hi=38.
        //     With target_u=39 (slack=1): lhs=(2500+99)*1=2599 > rhs=1*10*100=1000.
        //     req_prev: rem_q=11 -> notional=275 -> req_prev=28 -> 28+13=41 > 39 -> OnlyHiCanCure.
        check_box_parity(
            "slack_pos_lhs_gt_rhs_only_hi",
            50,
            90,
            100,
            PnlDirection::AtMark,
            true,
            2_500,
            0,
            100,
            1,
            10,
            1,
            100,
            39,
            RangeBoxBound::OnlyHiCanCure,
        );
        //     Same params with target_u=41 (slack=3): lhs=2599 <= rhs=3000 (skip),
        //     so use target_u=40 (slack=2): lhs=2599 > rhs=2000, req_prev=28, 28+13=41 > 40 -> OnlyHiCanCure;
        //     and with e=1_500, c_d=100, r=1/10, f=1/100, hi=90, q=100, lo=50:
        //     req_min=15, fee_min=8, sum_hi=23, req_prev (rem_q=11 -> notional=165 -> req=17), 17+8=25.
        //     At target_u=25 (slack=2): lhs=(1500+99)*1=1599, rhs=2*10*100=2000;
        //     wait with e=1_500, c_d=100, r=1/100, hi=90, lo=50, f=0:
        //     rem_q=10 -> req_min_n=15000 -> notional=150 -> req_min=2;
        //     rem_q=11 -> req_prev_n=16500 -> notional=165 -> req_prev=2 -> delta=0!
        //     At target_u=3 (slack=1): lhs=1599*1=1599 <= rhs=1*100*100;
        //     to get lhs > rhs while MayCureInterior: e=100, c_d=100, r=1/200, rem_q=1 (req_min_n=100, notional=1, req_min=1),
        //     hi-1: req_prev_n=200, notional=2, req_prev=1!
        //     With target_u=2 (slack=1): lhs=(100+99)*1=199, rhs=1*200*100=20000;
        //     scale c_d=100, r_n=1, r_d=2, e=201, rem_q=1: req_min_n=201, notional=3, req_min=2;
        //     hi-1: req_prev_n=402, notional=5, req_prev=3 -> +1.
        //     With c_d=2, e=200, r_n=3, r_d=200, rem_q=1, fee_min=0:
        //     notional_min=100, req_min=ceil(300/200)=2; notional_prev=200, req_prev=ceil(600/200)=3.
        //     If target_u=3 (slack=1): lhs=(200+1)*3=603 > rhs=1*200*2=400, and req_prev=3 <= target_u=3 -> MayCureInterior!
        check_box_parity(
            "slack_pos_lhs_gt_rhs_may",
            50,
            99,
            100,
            PnlDirection::AtMark,
            true,
            200,
            0,
            2,
            3,
            200,
            0,
            100,
            3,
            RangeBoxBound::MayCureInterior,
        );

        // 4. #151 (R19-3) pin: C t=23004 call count & eval count at room = 16, 15, 8.
        let pos_c = PositionSnapshot {
            instrument_id: 3,
            quantity_lots: 93_542,
            mark_price_ticks: 707_069_378_540,
            index_price_ticks: 707_069_378_540,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let e_c = U256::from_u128(707_069_378_540);
        let mut drive_c_calls = |room: u32| -> (u32, u32) {
            let mut cur_k = 49_769_u64;
            let mut solver_ev = 0_u32;
            let mut calls = 0_u32;
            let mut st = EuclidBlockState::empty();
            queries.clear();
            for _ in 0..1024_u32 {
                calls += 1;
                let mut ev = 0_u32;
                match exact_next_cure_in_pnl_block_with_state(
                    &pos_c,
                    cur_k,
                    93_542,
                    None,
                    e_c,
                    PnlDirection::AtMark,
                    U256::ZERO,
                    c_d,
                    297,
                    30_000,
                    99,
                    10_000,
                    654_793,
                    0,
                    &mut ev,
                    room,
                    &mut frames,
                    &mut queries,
                    &mut st,
                ) {
                    EuclidBlockStep::Exact(ans) => {
                        solver_ev += ev;
                        assert_eq!(ans, Some(75_297));
                        assert!(!st.valid);
                        return (calls, solver_ev);
                    }
                    EuclidBlockStep::LowerBound(next_k)
                    | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                        assert!(next_k > cur_k && next_k <= 93_542);
                        solver_ev += ev;
                        if plateau_k_cures_eval(
                            next_k,
                            93_542,
                            PnlDirection::AtMark,
                            true,
                            e_c,
                            0,
                            c_d,
                            297,
                            30_000,
                            99,
                            10_000,
                            654_793,
                        ) == Some(true)
                        {
                            assert_eq!(next_k, 75_297);
                            return (calls, solver_ev);
                        }
                        cur_k = next_k;
                    }
                    EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
                }
            }
            panic!("C t=23004 did not finish at room={room}");
        };
        let (calls_16, solver_ev_16) = drive_c_calls(16);
        let (calls_15, solver_ev_15) = drive_c_calls(15);
        let (_calls_8, solver_ev_8) = drive_c_calls(8);
        assert!(
            calls_15 <= calls_16 + 1,
            "R19-3 C room=15 calls={calls_15} > calls_16+1={}",
            calls_16 + 1
        );
        assert!(
            solver_ev_15 <= solver_ev_16,
            "R19-3 C room=15 solver_ev={solver_ev_15} > solver_ev_16={solver_ev_16}"
        );
        assert!(
            solver_ev_8 <= solver_ev_16,
            "R19-3 C room=8 solver_ev={solver_ev_8} > solver_ev_16={solver_ev_16}"
        );

        // 5. #151 (R19-4) pin: multi-chunk initial_ylift_fallback builds chunk 0 when room > 0
        //    (instead of stateless LowerBound bailout when rem_room < first_chunk_evals).
        let specs_r4 = [RegimeCaseSpec {
            ivs: [(0, 599), (0, 0), (0, 0), (0, 0)],
            n_ivs: 1,
            r_lo: 0,
            r_hi: 1,
            k_lo: 192_965,
            k_hi: 202_964,
            is_borrow: false,
        }];
        let ctx_r4 = EuclidProblemCtx {
            specs: &specs_r4,
            q: 381_634,
            k_pnl: None,
            block_end: 202_964,
            dir: PnlDirection::Adverse,
            dir_code: 2,
            is_sell: true,
            e_u256: U256::from_u128(2_358_064),
            a: 2,
            c_d,
            c_pnl: 1,
            rn_red: 99,
            d_raw: 10_000,
            r_n: 198,
            r_d: 20_000,
            f_n: 99,
            f_d: 10_000,
            target_u: 8,
            expanded_x_total: 600,
            total_exact_entries: 600,
            total_chunks_all: 3,
        };
        let mut lv_r4 = LocalEuclidVars {
            escalated: false,
            has_superset: true,
            z_rejects: 0,
            chunk_idx: 0,
            total_chunks: 3,
            chunk_search_lo: 192_965,
            chunk_search_hi: 202_964,
            chunk_best_cure: None,
            cur_lo: 192_965,
            borrow_lo: 192_965,
            m_mod: c_d * 10_000,
            step_w: 0,
            step_z: 1,
        };
        let mut st_r4 = EuclidBlockState::empty();
        queries.clear();
        let mut ev_r4 = 0_u32;
        let step_r4 = initial_ylift_fallback(
            192_964,
            &ctx_r4,
            &mut lv_r4,
            &mut ev_r4,
            4,
            &mut queries,
            &mut st_r4,
        );
        assert!(
            step_r4.is_none(),
            "R19-4: must build chunk 0 when rem_room > 0 even if rem_room < first_chunk_evals"
        );
        assert!(lv_r4.escalated, "R19-4 lv.escalated must be true");
        assert_eq!(lv_r4.total_chunks, 3);
        assert_eq!(queries.len(), MAX_EXACT_Y_QUERIES);
        assert_eq!(ev_r4, 0);
    }

    #[test]
    fn issue_151_153_r20_resume_chunk_cost_and_zero_room_onlyhi() {
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);
        let c_d = 1_000_000_000_u128;

        // 1. #153 (R20-1): Zero-room (`*evals_used == eval_limit`) fresh calls on D t=135126
        //    (Adverse, a=2, sell) and D t=124961 (AtMark, sell) return Exact(Some(block_end))
        //    with 0 extra evals both when `!state.valid` and when `state.valid` with mismatched state.
        let pos_d135 = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 27_709,
            mark_price_ticks: 78_741,
            index_price_ticks: 78_741,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        for mismatched in [false, true] {
            let mut ev = 4_u32;
            let mut st = EuclidBlockState::empty();
            if mismatched {
                st.valid = true;
                st.dir = 0;
                st.c_pnl = 999;
                st.target_u = 999;
                st.block_end = 99_999;
            }
            queries.clear();
            let step = exact_next_cure_in_pnl_block_with_state(
                &pos_d135,
                15_101,
                27_709,
                None,
                U256::from_u128(78_741),
                PnlDirection::Adverse,
                U256::from_u128(2),
                c_d,
                254,
                20_000,
                127,
                10_000,
                30,
                28,
                &mut ev,
                4,
                &mut frames,
                &mut queries,
                &mut st,
            );
            assert!(
                matches!(step, EuclidBlockStep::Exact(Some(27_709))),
                "D t=135126 zero-room (mismatched={mismatched}) did not return Exact(Some(27_709))"
            );
            assert_eq!(ev, 4, "D t=135126 zero-room charged evals");
            assert!(!st.valid);
        }

        let pos_d124 = PositionSnapshot {
            instrument_id: 2,
            quantity_lots: 57_332,
            mark_price_ticks: 649_480,
            index_price_ticks: 649_480,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        for mismatched in [false, true] {
            let mut ev = 4_u32;
            let mut st = EuclidBlockState::empty();
            if mismatched {
                st.valid = true;
                st.dir = 2;
                st.c_pnl = 999;
                st.target_u = 999;
                st.block_end = 99_999;
            }
            queries.clear();
            let step = exact_next_cure_in_pnl_block_with_state(
                &pos_d124,
                11_098,
                57_332,
                None,
                U256::from_u128(649_480),
                PnlDirection::AtMark,
                U256::ZERO,
                c_d,
                198,
                20_000,
                99,
                10_000,
                27,
                26,
                &mut ev,
                4,
                &mut frames,
                &mut queries,
                &mut st,
            );
            assert!(
                matches!(step, EuclidBlockStep::Exact(Some(57_332))),
                "D t=124961 zero-room (mismatched={mismatched}) did not return Exact(Some(57_332))"
            );
            assert_eq!(ev, 4, "D t=124961 zero-room charged evals");
            assert!(!st.valid);
        }

        // 2. #151 (reopened R19-4): resume_euclid_state with escalated multi-chunk state and
        //    remaining_span = 64 keeps built chunk walk when cur_uncached == 0 or chunk_evals < linear_evals,
        //    while euclid_queries.is_empty() still switches via Err(LowerBound/Exact).
        let specs_res = [RegimeCaseSpec {
            ivs: [(0, 299), (0, 0), (0, 0), (0, 0)],
            n_ivs: 1,
            r_lo: 0,
            r_hi: 1,
            k_lo: 101,
            k_hi: 200,
            is_borrow: false,
        }];
        let ctx_res = EuclidProblemCtx {
            specs: &specs_res,
            q: 500,
            k_pnl: None,
            block_end: 200,
            dir: PnlDirection::AtMark,
            dir_code: 1,
            is_sell: true,
            e_u256: U256::from_u128(78_741),
            a: 0,
            c_d,
            c_pnl: 0,
            rn_red: 99,
            d_raw: 10_000,
            r_n: 198,
            r_d: 20_000,
            f_n: 99,
            f_d: 10_000,
            target_u: 10_000_000,
            expanded_x_total: 300,
            total_exact_entries: 300,
            total_chunks_all: 2,
        };
        let base_state = EuclidBlockState {
            valid: true,
            dir: 1,
            c_pnl: 0,
            target_u: 10_000_000,
            block_end: 200,
            escalated: true,
            has_superset: false,
            z_rejects: 0,
            chunk_idx: 0,
            total_chunks: 2,
            chunk_search_lo: 101,
            chunk_search_hi: 164, // remaining_span = 164 - 101 + 1 = 64
            chunk_best_cure: None,
            cur_lo: 101,
            borrow_lo: 101,
            m_mod: c_d * 10_000,
            step_w: 78_741,
            step_z: 0,
        };
        let make_entry = |solved_from: u64| EuclidQueryEntry {
            lo_mod: 0,
            hi_mod: 1,
            y_offset: 0,
            base_r_lo: 0,
            base_r_hi: 1,
            k_lo: 101,
            k_hi: 200,
            win_k_hi: 0,
            cached_hit: 0,
            solved_from,
            mod_kind: 1,
            is_borrow: false,
        };

        // 2a. cur_uncached == 0 -> Ok(lv)
        queries.clear();
        for _ in 0..16 {
            queries.push(make_entry(101));
        }
        let mut st_0 = base_state;
        let mut ev_0 = 4_u32;
        let res_0 = resume_euclid_state(100, &ctx_res, &mut ev_0, 4, &mut queries, &mut st_0);
        assert!(
            matches!(res_0, Ok(ref lv) if lv.escalated && lv.total_chunks == 2),
            "expected Ok(lv) for cur_uncached == 0"
        );

        // 2b. cur_uncached == 16 (chunk_evals = 1 < linear_evals = 8) -> Ok(lv)
        queries.clear();
        for _ in 0..16 {
            queries.push(make_entry(0));
        }
        let mut st_16 = base_state;
        let mut ev_16 = 0_u32;
        let res_16 = resume_euclid_state(100, &ctx_res, &mut ev_16, 4, &mut queries, &mut st_16);
        assert!(
            matches!(res_16, Ok(ref lv) if lv.escalated && lv.total_chunks == 2),
            "expected Ok(lv) for cur_uncached == 16"
        );

        // 2c. euclid_queries.is_empty() with rem_entries >= remaining_span (300 >= 64) -> Err(LowerBound/Exact)
        queries.clear();
        let mut st_empty_lb = base_state;
        let mut ev_empty_lb = 4_u32;
        let res_empty_lb = resume_euclid_state(
            100,
            &ctx_res,
            &mut ev_empty_lb,
            4,
            &mut queries,
            &mut st_empty_lb,
        );
        assert!(
            matches!(res_empty_lb, Err(EuclidBlockStep::LowerBound(101))),
            "expected Err(LowerBound(101)) when euclid_queries.is_empty() and rem_entries >= span"
        );
        queries.clear();
        let mut st_empty_ex = base_state;
        let mut ev_empty_ex = 0_u32;
        let res_empty_ex = resume_euclid_state(
            100,
            &ctx_res,
            &mut ev_empty_ex,
            4,
            &mut queries,
            &mut st_empty_ex,
        );
        assert!(
            matches!(res_empty_ex, Err(EuclidBlockStep::Exact(Some(101)))),
            "expected Err(Exact(Some(101))) when euclid_queries.is_empty() with room and rem_entries >= span"
        );

        // 2d. #155 (R20-1): euclid_queries.is_empty() with rem_entries < remaining_span (2 < 64)
        //     keeps y-lift and builds the chunk instead of scanning 64 lots linearly.
        let specs_sparse = [RegimeCaseSpec {
            ivs: [(0, 1), (0, 0), (0, 0), (0, 0)],
            n_ivs: 1,
            r_lo: 0,
            r_hi: 1,
            k_lo: 101,
            k_hi: 200,
            is_borrow: false,
        }];
        let ctx_sparse = EuclidProblemCtx {
            specs: &specs_sparse,
            target_u: 0,
            ..ctx_res
        };
        queries.clear();
        let mut st_sparse = EuclidBlockState {
            target_u: 0,
            ..base_state
        };
        let mut ev_sparse = 0_u32;
        let res_sparse = resume_euclid_state(
            100,
            &ctx_sparse,
            &mut ev_sparse,
            4,
            &mut queries,
            &mut st_sparse,
        );
        assert!(
            matches!(res_sparse, Ok(ref lv) if lv.escalated && lv.total_chunks == 2)
                && queries.len() == 2,
            "expected Ok(lv) with built 2-entry chunk when rem_entries < remaining_span"
        );

        // 3. Multi-chunk drive test reproducing R19-4 narrowed remaining_span <= 64 after
        //    chunk pause at room = 16: room = 16 evals <= room_1e6_evals + 1.
        let pos_mc = PositionSnapshot {
            instrument_id: 3,
            quantity_lots: 41_411,
            mark_price_ticks: 6_716_001_400_000,
            index_price_ticks: 6_716_001_400_000,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let mut drive_mc = |room: u32, narrow_after_chunk1_pause: bool| -> u32 {
            let mut cur_k = 0_u64;
            let block_end = 41_411_u64;
            let mut total_ev = 0_u32;
            let mut saw_chunk1_pause = false;
            let mut st = EuclidBlockState::empty();
            queries.clear();
            for _ in 0..64_u32 {
                let mut ev = 0_u32;
                let step = exact_next_cure_in_pnl_block_with_state(
                    &pos_mc,
                    cur_k,
                    block_end,
                    None,
                    U256::from_u128(6_716_001_400_000),
                    PnlDirection::AtMark,
                    U256::ZERO,
                    c_d,
                    521,
                    10_000,
                    521,
                    10_000,
                    14_489_861,
                    0,
                    &mut ev,
                    room,
                    &mut frames,
                    &mut queries,
                    &mut st,
                );
                total_ev += ev;
                match step {
                    EuclidBlockStep::Exact(ans) => {
                        assert_eq!(ans, Some(1_422));
                        if narrow_after_chunk1_pause && room == 16 {
                            assert!(saw_chunk1_pause, "expected chunk 1 pause at room=16");
                        }
                        return total_ev;
                    }
                    EuclidBlockStep::LowerBound(next_k)
                    | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                        cur_k = next_k;
                        if narrow_after_chunk1_pause
                            && st.valid
                            && st.escalated
                            && st.total_chunks > 1
                            && st.chunk_idx == 1
                        {
                            saw_chunk1_pause = true;
                            assert!(!queries.is_empty());
                            // Narrow active span to 64 on resume with chunk 1 already built.
                            cur_k = st.chunk_search_hi.saturating_sub(64);
                        }
                    }
                    EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
                }
            }
            panic!("multi-chunk mc drive did not finish at room={room}");
        };
        let ev_mc_16 = drive_mc(16, true);
        let ev_mc_1e6 = drive_mc(1_000_000, false);
        assert!(
            ev_mc_16 <= ev_mc_1e6 + 1,
            "R19-4 multi-chunk room=16 evals={ev_mc_16} > room_1e6_evals+1={}",
            ev_mc_1e6 + 1
        );
    }

    #[test]
    fn issue_155_r20_advance_chunk_and_non_escalated_resume_and_box_bound() {
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);
        let c_d = 1_000_000_000_u128;

        // 1. #155 (R20-1): advance_euclid_chunk with remaining_span == 64 and rem_entries < 64
        //    builds the next chunk instead of switching to an 8-eval linear scan.
        let specs_adv = [RegimeCaseSpec {
            ivs: [(0, 271), (0, 0), (0, 0), (0, 0)],
            n_ivs: 1,
            r_lo: 0,
            r_hi: 1,
            k_lo: 37,
            k_hi: 100,
            is_borrow: false,
        }];
        let ctx_adv = EuclidProblemCtx {
            specs: &specs_adv,
            q: 500,
            k_pnl: None,
            block_end: 136_075,
            dir: PnlDirection::AtMark,
            dir_code: 1,
            is_sell: true,
            e_u256: U256::from_u128(78_741),
            a: 0,
            c_d,
            c_pnl: 0,
            rn_red: 99,
            d_raw: 10_000,
            r_n: 198,
            r_d: 20_000,
            f_n: 99,
            f_d: 10_000,
            target_u: 0,
            expanded_x_total: 272,
            total_exact_entries: 272,
            total_chunks_all: 2,
        };
        let mut lv_adv = LocalEuclidVars {
            escalated: true,
            has_superset: false,
            z_rejects: 8,
            chunk_idx: 0,
            total_chunks: 2,
            chunk_search_lo: 37,
            chunk_search_hi: 100, // remaining_span = 64 <= SHORT_SPAN_LINEAR_LIMIT, rem_entries = 16
            chunk_best_cure: Some(101),
            cur_lo: 37,
            borrow_lo: 37,
            m_mod: c_d * 10_000,
            step_w: 78_741,
            step_z: 0,
        };
        queries.clear();
        let mut ev_adv = 0_u32;
        let mut st_adv = EuclidBlockState::empty();
        let adv_step = advance_euclid_chunk(
            &ctx_adv,
            &mut lv_adv,
            &mut ev_adv,
            16,
            &mut queries,
            &mut st_adv,
        );
        assert!(
            adv_step.is_none() && lv_adv.chunk_idx == 1 && !queries.is_empty() && ev_adv == 0,
            "expected chunk 1 to build for span=64, rem_entries=16 instead of linear scan"
        );

        // With remaining_span == 8 (<= 8), advance_euclid_chunk still takes linear scan.
        lv_adv.chunk_idx = 0;
        lv_adv.chunk_search_lo = 93;
        lv_adv.chunk_search_hi = 100;
        let mut st_adv_8 = EuclidBlockState::empty();
        let adv_step_8 = advance_euclid_chunk(
            &ctx_adv,
            &mut lv_adv,
            &mut ev_adv,
            16,
            &mut queries,
            &mut st_adv_8,
        );
        assert!(
            adv_step_8.is_some(),
            "expected span=8 chunk advance to finish linearly"
        );

        // 2. #155 (R20-1): non-escalated z-lift resume with total_exact_entries > 32 and
        //    9 <= remaining_span <= 64 keeps z-lift instead of switching to linear scan.
        let mut st_zlift = EuclidBlockState {
            valid: true,
            dir: 1,
            c_pnl: 0,
            target_u: 10_000_000,
            block_end: 200,
            escalated: false,
            has_superset: false,
            z_rejects: 2,
            chunk_idx: 0,
            total_chunks: 1,
            chunk_search_lo: 104,
            chunk_search_hi: 158, // remaining_span = 55 <= SHORT_SPAN_LINEAR_LIMIT
            chunk_best_cure: None,
            cur_lo: 104,
            borrow_lo: 104,
            m_mod: c_d * 10_000,
            step_w: 78_741,
            step_z: 78_741,
        };
        let mut ev_zlift = 0_u32;
        queries.clear();
        let res_zlift = resume_euclid_state(
            103,
            &ctx_res_for_test(&specs_adv, c_d),
            &mut ev_zlift,
            4,
            &mut queries,
            &mut st_zlift,
        );
        assert!(
            matches!(res_zlift, Ok(ref lv) if !lv.escalated && lv.chunk_search_hi == 158),
            "expected non-escalated z-lift resume at span=55 to remain in z-lift"
        );

        // End-to-end small-room vs unlimited-room parity on multi-chunk pos_mc (first cure at 1_422)
        // starting close to the cure so chunk-0 pause + narrowed chunk-1 stays <= unlimited + 1.
        let pos_mc = PositionSnapshot {
            instrument_id: 3,
            quantity_lots: 41_411,
            mark_price_ticks: 6_716_001_400_000,
            index_price_ticks: 6_716_001_400_000,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let mut drive_span = |start_k: u64, room: u32| -> u32 {
            let mut cur_k = start_k;
            let mut total_ev = 0_u32;
            let mut st = EuclidBlockState::empty();
            queries.clear();
            for _ in 0..128_u32 {
                let mut ev = 0_u32;
                let step = exact_next_cure_in_pnl_block_with_state(
                    &pos_mc,
                    cur_k,
                    41_411,
                    None,
                    U256::from_u128(6_716_001_400_000),
                    PnlDirection::AtMark,
                    U256::ZERO,
                    c_d,
                    521,
                    10_000,
                    521,
                    10_000,
                    14_489_861,
                    0,
                    &mut ev,
                    room,
                    &mut frames,
                    &mut queries,
                    &mut st,
                );
                total_ev += ev;
                match step {
                    EuclidBlockStep::Exact(ans) => {
                        assert_eq!(ans, Some(1_422));
                        return total_ev;
                    }
                    EuclidBlockStep::LowerBound(nk) | EuclidBlockStep::LowerBoundHasCure(nk) => {
                        cur_k = nk;
                    }
                    EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
                }
            }
            panic!("drive_span exceeded step limit at start_k={start_k}, room={room}");
        };
        for start_k in [0_u64, 1_340] {
            let base_ev = drive_span(start_k, 1_000_000);
            for room in [64_u32, 16, 15, 8, 4, 1] {
                let ev = drive_span(start_k, room);
                assert!(
                    ev <= base_ev + 2,
                    "start_k={start_k} room={room} evals={ev} > base+2={}",
                    base_ev + 2
                );
            }
        }

        // 3. #155 (R20-2): range_box_bound_with_e_ceil matches brute-force prev check across
        //    u128 fast path, e_ceil = None, u128 overflow -> U256 slow fallback, n8_1, r9_1,
        //    and OnlyHiCanCure boundary cases.
        #[allow(clippy::too_many_arguments)]
        let brute_prev_verdict = |lo: u64,
                                  hi: u64,
                                  q: u64,
                                  dir: PnlDirection,
                                  is_sell: bool,
                                  e_u256: U256,
                                  a: u128,
                                  cd: u128,
                                  rn: u128,
                                  rd: u128,
                                  fn_: u128,
                                  fd: u128,
                                  tu: u128|
         -> RangeBoxBound {
            let rem_q = q - hi;
            let (_, req_min) = req_min_at_rem_q(rem_q, e_u256, cd, rn, rd).unwrap();
            let fee_min = fee_min_at_lo(lo, dir, is_sell, e_u256, a, cd, fn_, fd).unwrap();
            if req_min.saturating_add(fee_min) > tu {
                return RangeBoxBound::CannotCureAll;
            }
            if hi <= lo {
                return RangeBoxBound::MayCureInterior;
            }
            let (_, req_prev) = req_min_at_rem_q(rem_q + 1, e_u256, cd, rn, rd).unwrap();
            if req_prev.saturating_add(fee_min) > tu {
                RangeBoxBound::OnlyHiCanCure
            } else {
                RangeBoxBound::MayCureInterior
            }
        };

        type BoxCase = (
            u64,
            u64,
            u64,
            PnlDirection,
            bool,
            U256,
            u128,
            u128,
            u128,
            u128,
            u128,
            u128,
            u128,
        );
        let box_cases: &[BoxCase] = &[
            // n8_1-like slack fast path
            (
                1,
                20_001,
                50_000,
                PnlDirection::AtMark,
                true,
                U256::from_u128(10_000_001),
                0,
                1_000_000,
                1,
                10,
                1,
                100,
                10_000_000,
            ),
            // r9_1-like slack fast path
            (
                1,
                3_000_001,
                20_000_000,
                PnlDirection::AtMark,
                true,
                U256::from_u128(1_000_000_007),
                0,
                1_000_000,
                1,
                10,
                1,
                100,
                10_000_000,
            ),
            // D t=135126 OnlyHiCanCure
            (
                1,
                27_709,
                27_709,
                PnlDirection::Adverse,
                true,
                U256::from_u128(78_741),
                2,
                1_000_000_000,
                254,
                20_000,
                127,
                10_000,
                30,
            ),
            // D t=124961 OnlyHiCanCure
            (
                1,
                57_332,
                57_332,
                PnlDirection::AtMark,
                true,
                U256::from_u128(649_480),
                0,
                1_000_000_000,
                254,
                20_000,
                127,
                10_000,
                12,
            ),
            // u128 product overflow inside ec * rn_red -> falls back cleanly to U256 slow path
            (
                1,
                10,
                10,
                PnlDirection::AtMark,
                true,
                U256::from_u128(1_u128 << 100),
                0,
                1_000_000_000,
                1_u128 << 60,
                (1_u128 << 60) + 7,
                1,
                10_000,
                1_u128 << 105,
            ),
            // Full U256 e_u256 where e_ceil == None -> slow fallback
            (
                1,
                5,
                5,
                PnlDirection::AtMark,
                true,
                U256 { hi: 1, lo: 7 },
                0,
                1_000_000,
                1,
                10,
                1,
                100,
                10,
            ),
        ];
        for &(lo, hi, q, dir, is_sell, e_u256, a, cd, rn, rd, fn_, fd, tu) in box_cases {
            let g = gcd_u128(rn, rd);
            let rn_red = rn / g;
            let d_raw = rd / g;
            let e_ceil = e_u256.div_round_u128(cd, RoundingMode::Up).ok();
            let got_fast = range_box_bound_with_e_ceil(
                lo, hi, q, dir, is_sell, e_u256, e_ceil, a, cd, rn, rd, rn_red, d_raw, fn_, fd, tu,
            );
            let got_none = range_box_bound_with_e_ceil(
                lo, hi, q, dir, is_sell, e_u256, None, a, cd, rn, rd, rn_red, d_raw, fn_, fd, tu,
            );
            let want =
                brute_prev_verdict(lo, hi, q, dir, is_sell, e_u256, a, cd, rn, rd, fn_, fd, tu);
            assert_eq!(got_fast, want, "e_ceil=Some mismatch on lo={lo} hi={hi}");
            assert_eq!(got_none, want, "e_ceil=None mismatch on lo={lo} hi={hi}");
        }
    }

    #[test]
    fn issue_157_r21_1_zero_room_free_work_and_r19q_c_266411() {
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);

        // 1. Both zero-room fresh branches (`!state.valid` and mismatched `state.valid`):
        //    (a) span < 8 (Q7C it=716 second solver entry: k=467, be=473) finishes via
        //        linear_plateau_scan for 0 evals instead of returning LowerBound(468).
        let pos_716 = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: -1_845,
            mark_price_ticks: 608_828_548,
            index_price_ticks: 608_828_548,
            tick_size: 1,
            contract_num: 3,
            contract_den: 100,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        for mismatched in [false, true] {
            let mut ev = 3_u32;
            let mut st = EuclidBlockState::empty();
            if mismatched {
                st.valid = true;
                st.dir = 0;
                st.c_pnl = 999;
                st.target_u = 999;
                st.block_end = 99_999;
            }
            queries.clear();
            let step = exact_next_cure_in_pnl_block_with_state(
                &pos_716,
                467,
                473,
                Some(474),
                U256::mul_u128(3, 608_828_548),
                PnlDirection::Favorable,
                U256::from_u128(9),
                100,
                99,
                10_000,
                99,
                10_000,
                333_616_693,
                0,
                &mut ev,
                3,
                &mut frames,
                &mut queries,
                &mut st,
            );
            assert!(
                matches!(step, EuclidBlockStep::Exact(Some(474))),
                "Q7C it=716 zero-room (mismatched={mismatched}) got unexpected step"
            );
            assert_eq!(ev, 3);
            assert!(!st.valid);
        }

        //    (b) span >= 8 with eager y-lift (total_exact_entries <= EAGER_EXACT_Y_QUERIES)
        //        completing in < EUCLID_OPS_PER_EVAL ops finishes free at zero room, and
        //        one that needs >= EUCLID_OPS_PER_EVAL ops rolls back evals & state cleanly.
        let pos_eager = PositionSnapshot {
            instrument_id: 2,
            quantity_lots: 1_000,
            mark_price_ticks: 1_003,
            index_price_ticks: 1_003,
            tick_size: 1,
            contract_num: 1,
            contract_den: 100,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        for mismatched in [false, true] {
            let mut ev = 3_u32;
            let mut st = EuclidBlockState::empty();
            if mismatched {
                st.valid = true;
                st.dir = 2;
                st.c_pnl = 999;
                st.target_u = 999;
                st.block_end = 99_999;
            }
            queries.clear();
            let step = exact_next_cure_in_pnl_block_with_state(
                &pos_eager,
                1,
                500,
                Some(501),
                U256::from_u128(1_003),
                PnlDirection::AtMark,
                U256::ZERO,
                100,
                1,
                11,
                1,
                11,
                911,
                0,
                &mut ev,
                3,
                &mut frames,
                &mut queries,
                &mut st,
            );
            assert!(
                matches!(step, EuclidBlockStep::Exact(Some(501))),
                "eager zero-room free solve (mismatched={mismatched}) failed"
            );
            assert_eq!(ev, 3);
            assert!(!st.valid);
        }

        //    (c) Eager y-lift that requires >= 16 Euclid ops at zero room restores evals_used,
        //        clears state.valid, and returns LowerBound(k + 1).
        let pos_eager_roll = PositionSnapshot {
            instrument_id: 3,
            quantity_lots: 15_000,
            mark_price_ticks: 32_026,
            index_price_ticks: 32_026,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        for mismatched in [false, true] {
            let mut ev = 3_u32;
            let mut st = EuclidBlockState::empty();
            if mismatched {
                st.valid = true;
                st.dir = 2;
                st.c_pnl = 999;
                st.target_u = 999;
                st.block_end = 99_999;
            }
            queries.clear();
            let step = exact_next_cure_in_pnl_block_with_state(
                &pos_eager_roll,
                0,
                9,
                Some(10),
                U256::from_u128(32_026),
                PnlDirection::AtMark,
                U256::ZERO,
                1_000,
                1,
                31,
                1,
                31,
                15_497,
                0,
                &mut ev,
                3,
                &mut frames,
                &mut queries,
                &mut st,
            );
            assert!(
                matches!(step, EuclidBlockStep::LowerBound(1)),
                "eager zero-room rollback (mismatched={mismatched}) expected LowerBound(1)"
            );
            assert_eq!(ev, 3);
            assert!(!st.valid);
        }

        //    (d) z-lift (`total_exact_entries > EAGER_EXACT_Y_QUERIES`, Q7C it=1180 k=276..=299)
        //        completing in < 16 ops finishes free at zero room.
        let pos_1180 = PositionSnapshot {
            instrument_id: 4,
            quantity_lots: -2_436,
            mark_price_ticks: 262_663_170,
            index_price_ticks: 262_663_170,
            tick_size: 1,
            contract_num: 1,
            contract_den: 100,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        for mismatched in [false, true] {
            let mut ev = 3_u32;
            let mut st = EuclidBlockState::empty();
            if mismatched {
                st.valid = true;
                st.dir = 0;
                st.c_pnl = 999;
                st.target_u = 999;
                st.block_end = 99_999;
            }
            queries.clear();
            let step = exact_next_cure_in_pnl_block_with_state(
                &pos_1180,
                276,
                299,
                Some(300),
                U256::from_u128(262_663_170),
                PnlDirection::Favorable,
                U256::from_u128(4),
                100,
                27,
                10_000,
                27,
                10_000,
                17_275_871,
                0,
                &mut ev,
                3,
                &mut frames,
                &mut queries,
                &mut st,
            );
            assert!(
                matches!(step, EuclidBlockStep::Exact(Some(300))),
                "Q7C it=1180 zero-room z-lift (mismatched={mismatched}) failed"
            );
            assert_eq!(ev, 3);
            assert!(!st.valid);
        }

        // 2. #157 N21-1: Real R19-4 row C t=266411 (`r19q` seed 0x5EED_0015_E000_0003,
        //    Adverse buy, q=136_075, mark=154_000_000_001, dp=2, r=f=27/10_000, c_d=1e9,
        //    col=56_590, other=9, k0=27): answer 101, 18 evals at rooms 1_000_000, 16, 4.
        let pos_c266411 = PositionSnapshot {
            instrument_id: 5,
            quantity_lots: -136_075,
            mark_price_ticks: 154_000_000_001,
            index_price_ticks: 154_000_000_001,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let c_d = 1_000_000_000_u128;
        let e_c266 = U256::from_u128(154_000_000_001);
        for room in [1_000_000_u32, 16, 4] {
            let mut cur_k = 27_u64;
            let mut total_ev = 0_u32;
            let mut st = EuclidBlockState::empty();
            queries.clear();
            let mut ans = None;
            for _ in 0..64_u32 {
                let mut ev = 0_u32;
                match exact_next_cure_in_pnl_block_with_state(
                    &pos_c266411,
                    cur_k,
                    136_075,
                    None,
                    e_c266,
                    PnlDirection::Adverse,
                    U256::from_u128(2),
                    c_d,
                    27,
                    10_000,
                    27,
                    10_000,
                    56_590,
                    9,
                    &mut ev,
                    room,
                    &mut frames,
                    &mut queries,
                    &mut st,
                ) {
                    EuclidBlockStep::Exact(a) => {
                        total_ev += ev;
                        ans = a;
                        break;
                    }
                    EuclidBlockStep::LowerBound(nk) | EuclidBlockStep::LowerBoundHasCure(nk) => {
                        total_ev += ev;
                        if plateau_k_cures_eval(
                            nk,
                            136_075,
                            PnlDirection::Adverse,
                            false,
                            e_c266,
                            2,
                            c_d,
                            27,
                            10_000,
                            27,
                            10_000,
                            56_580,
                        ) == Some(true)
                        {
                            ans = Some(nk);
                            break;
                        }
                        cur_k = nk;
                    }
                    EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
                }
            }
            assert_eq!(ans, Some(101), "C t=266411 room={room} answer");
            assert_eq!(total_ev, 18, "C t=266411 room={room} evals");
        }
    }

    #[test]
    fn issue_160_short_chunk_prefix_probe_and_dt17249683() {
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);
        let c_d = 1_000_000_000_u128;

        // 1. Issue #160: D t=17249683 (Adverse buy, q=396_944, r=3/600, f=1/200,
        //    mark=142_714_285_715, c_n=7, c_d=1e9, dp=2, col=1_982_757, other=20, k0=87_988).
        //    Expected cure is 88_000, and chunk-1's short [87998, 88031] window finds it in the
        //    leading 7-lot free prefix probe with 17 evals at room 1_000_000 (room-monotonic,
        //    down from 19 on d776cb0).
        let pos_d17249683 = PositionSnapshot {
            instrument_id: 6,
            quantity_lots: -396_944,
            mark_price_ticks: 142_714_285_715,
            index_price_ticks: 142_714_285_715,
            tick_size: 1,
            contract_num: 7,
            contract_den: 1_000_000_000,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let e_d17249683 = U256::mul_u128(142_714_285_715, 7);
        let target_u_d = 1_982_736_u128; // col (1_982_757) - other (20) - pnl_vs_mark (1)
        let mut room16_ev = None;
        for room in [1_000_000_u32, 64, 16, 15, 8, 4, 1] {
            let mut cur_k = 87_988_u64;
            let mut total_ev = 0_u32;
            let mut st = EuclidBlockState::empty();
            queries.clear();
            let mut ans = None;
            for _ in 0..64_u32 {
                let mut ev = 0_u32;
                match exact_next_cure_in_pnl_block_with_state(
                    &pos_d17249683,
                    cur_k,
                    396_944,
                    None,
                    e_d17249683,
                    PnlDirection::Adverse,
                    U256::from_u128(2),
                    c_d,
                    3,
                    600,
                    1,
                    200,
                    1_982_757,
                    20,
                    &mut ev,
                    room,
                    &mut frames,
                    &mut queries,
                    &mut st,
                ) {
                    EuclidBlockStep::Exact(a) => {
                        total_ev += ev;
                        ans = a;
                        break;
                    }
                    EuclidBlockStep::LowerBound(nk) | EuclidBlockStep::LowerBoundHasCure(nk) => {
                        total_ev += ev;
                        if plateau_k_cures_eval(
                            nk,
                            396_944,
                            PnlDirection::Adverse,
                            false,
                            e_d17249683,
                            2,
                            c_d,
                            3,
                            600,
                            1,
                            200,
                            target_u_d,
                        ) == Some(true)
                        {
                            ans = Some(nk);
                            break;
                        }
                        cur_k = nk;
                    }
                    EuclidBlockStep::Unsupported => {
                        panic!("unexpected Unsupported at room={room}")
                    }
                }
            }
            assert_eq!(ans, Some(88_000), "D t=17249683 room={room} answer");
            assert!(
                total_ev <= 17,
                "D t=17249683 room={room} expected <= 17 evals, got {total_ev}"
            );
            if room == 16 {
                room16_ev = Some(total_ev);
            }
            if room == 1_000_000 {
                assert_eq!(total_ev, 17, "D t=17249683 room=1_000_000 evals");
            }
        }
        assert_eq!(room16_ev, Some(17));

        // 2. Paused-then-resumed short window (9 <= remaining_span <= 64, empty euclid_queries):
        //    (a) Cure inside first 7 lots hits in probe_short_chunk_prefix with 0 extra evals.
        let rn_red = 3_u128 / 3;
        let d_raw = 600_u128 / 3; // 200
        let specs_hit = [RegimeCaseSpec {
            ivs: [(0, 100), (0, 0), (0, 0), (0, 0)],
            n_ivs: 1,
            r_lo: 0,
            r_hi: 10,
            k_lo: 88_005,
            k_hi: 88_031,
            is_borrow: false,
        }];
        let ctx_hit = EuclidProblemCtx {
            specs: &specs_hit,
            q: 396_944,
            k_pnl: None,
            block_end: 88_031,
            dir: PnlDirection::Adverse,
            dir_code: 2,
            is_sell: false,
            e_u256: e_d17249683,
            a: 2,
            c_d,
            c_pnl: 1,
            rn_red,
            d_raw,
            r_n: 3,
            r_d: 600,
            f_n: 1,
            f_d: 200,
            target_u: target_u_d,
            expanded_x_total: 400,
            total_exact_entries: 400,
            total_chunks_all: 2,
        };
        let mut st_hit = EuclidBlockState {
            valid: true,
            dir: 2,
            c_pnl: 1,
            target_u: target_u_d,
            block_end: 88_031,
            escalated: true,
            has_superset: false,
            z_rejects: 0,
            chunk_idx: 1,
            total_chunks: 2,
            chunk_search_lo: 87_998,
            chunk_search_hi: 88_031, // remaining_span = 34 <= SHORT_SPAN_LINEAR_LIMIT
            chunk_best_cure: Some(88_032),
            cur_lo: 87_998,
            borrow_lo: 87_998,
            m_mod: c_d * d_raw,
            step_w: 1,
            step_z: 0,
        };
        let mut ev_hit = 0_u32;
        queries.clear();
        let res_hit =
            resume_euclid_state(87_997, &ctx_hit, &mut ev_hit, 4, &mut queries, &mut st_hit);
        assert!(matches!(res_hit, Err(EuclidBlockStep::Exact(Some(88_000)))));
        assert_eq!(ev_hit, 0, "short prefix hit must charge 0 evals");
        assert!(!st_hit.valid);

        //    (b) 7-lot prefix misses and narrows chunk_search_lo past chunk 0's live specs, causing
        //        build_exact_y_chunk to return empty so resume advances cleanly to chunk 1.
        let mut specs_empty = [RegimeCaseSpec {
            ivs: [(0, 0), (0, 0), (0, 0), (0, 0)],
            n_ivs: 1,
            r_lo: 0,
            r_hi: 0,
            k_lo: 1,
            k_hi: 10, // already dead for search_lo = 87_990
            is_borrow: false,
        }; MAX_EXACT_Y_QUERIES + 1];
        // A few specs in chunk 0 start alive at 87_990 but die once prefix probe narrows to 87_997,
        // keeping rem_entries (7) < remaining_span (31) so resume takes the chunk-build path.
        for s in &mut specs_empty[..6] {
            s.k_lo = 87_990;
            s.k_hi = 87_995;
        }
        specs_empty[MAX_EXACT_Y_QUERIES] = RegimeCaseSpec {
            ivs: [(0, 0), (0, 0), (0, 0), (0, 0)],
            n_ivs: 1,
            r_lo: 0,
            r_hi: 0,
            k_lo: 88_005,
            k_hi: 88_020,
            is_borrow: false,
        };
        let ctx_empty = EuclidProblemCtx {
            specs: &specs_empty,
            q: 396_944,
            k_pnl: None,
            block_end: 88_020,
            dir: PnlDirection::Adverse,
            dir_code: 2,
            is_sell: false,
            e_u256: e_d17249683,
            a: 2,
            c_d,
            c_pnl: 1,
            rn_red,
            d_raw,
            r_n: 3,
            r_d: 600,
            f_n: 1,
            f_d: 200,
            target_u: target_u_d,
            expanded_x_total: (MAX_EXACT_Y_QUERIES + 1) as u128,
            total_exact_entries: (MAX_EXACT_Y_QUERIES + 1) as u128,
            total_chunks_all: 2,
        };
        let mut st_empty = EuclidBlockState {
            valid: true,
            dir: 2,
            c_pnl: 1,
            target_u: target_u_d,
            block_end: 88_020,
            escalated: true,
            has_superset: false,
            z_rejects: 0,
            chunk_idx: 0,
            total_chunks: 2,
            chunk_search_lo: 87_990,
            chunk_search_hi: 88_020, // remaining_span = 31 <= SHORT_SPAN_LINEAR_LIMIT; 88_000 is at +10
            chunk_best_cure: Some(88_032),
            cur_lo: 87_990,
            borrow_lo: 87_990,
            m_mod: c_d * d_raw,
            step_w: 1,
            step_z: 0,
        };
        let mut ev_empty = 0_u32;
        queries.clear();
        let res_empty = resume_euclid_state(
            87_989,
            &ctx_empty,
            &mut ev_empty,
            4,
            &mut queries,
            &mut st_empty,
        );
        match res_empty {
            Ok(lv) => {
                assert_eq!(
                    lv.chunk_idx, 1,
                    "must advance to chunk 1 when chunk 0 empties"
                );
                assert_eq!(lv.chunk_search_lo, 87_997);
                assert!(!queries.is_empty());
            }
            Err(_) => panic!("expected Ok(lv) at chunk 1"),
        }

        // 3. #160 N1: Resumed non-empty `euclid_queries` keep-chunk branch (`cur_uncached > 0`,
        //    `*evals_used < eval_limit`, `9 <= remaining_span <= 64`) also probes leading 7 lots
        //    starting at `active_lo`:
        //    (c) Hit at 88_000 (3rd lot from active_lo = 87_998) finishes for 0 evals.
        let mk_nonempty_queries = |q: &mut Vec<EuclidQueryEntry>| {
            q.clear();
            q.push(EuclidQueryEntry {
                lo_mod: 0,
                hi_mod: 10,
                y_offset: 0,
                base_r_lo: 0,
                base_r_hi: 10,
                k_lo: 87_998,
                k_hi: 88_031,
                win_k_hi: 0,
                cached_hit: 0,
                solved_from: 0,
                mod_kind: 0,
                is_borrow: false,
            });
        };
        let mut st_keep_hit = EuclidBlockState {
            valid: true,
            dir: 2,
            c_pnl: 1,
            target_u: target_u_d,
            block_end: 88_031,
            escalated: true,
            has_superset: false,
            z_rejects: 0,
            chunk_idx: 1,
            total_chunks: 2,
            chunk_search_lo: 87_990,
            chunk_search_hi: 88_031,
            chunk_best_cure: Some(88_031),
            cur_lo: 87_998,
            borrow_lo: 87_998,
            m_mod: c_d * d_raw,
            step_w: 1,
            step_z: 0,
        };
        let mut ev_keep_hit = 1_u32;
        mk_nonempty_queries(&mut queries);
        let res_keep_hit = resume_euclid_state(
            87_997,
            &ctx_hit,
            &mut ev_keep_hit,
            4,
            &mut queries,
            &mut st_keep_hit,
        );
        assert!(matches!(
            res_keep_hit,
            Err(EuclidBlockStep::Exact(Some(88_000)))
        ));
        assert_eq!(ev_keep_hit, 1, "keep-chunk prefix hit must charge 0 evals");
        assert!(!st_keep_hit.valid);

        //    (d) Miss in first 7 lots starting from `active_lo = 87_990` (cure at 88_000 is +10)
        //        narrows cur_lo / borrow_lo / chunk_search_lo to 87_997 for 0 evals and keeps Ok(lv).
        let mut st_keep_miss = EuclidBlockState {
            valid: true,
            chunk_search_lo: 87_990,
            cur_lo: 87_990,
            borrow_lo: 87_990,
            ..st_keep_hit
        };
        let mut ev_keep_miss = 1_u32;
        mk_nonempty_queries(&mut queries);
        let res_keep_miss = resume_euclid_state(
            87_989,
            &ctx_hit,
            &mut ev_keep_miss,
            4,
            &mut queries,
            &mut st_keep_miss,
        );
        match res_keep_miss {
            Ok(lv) => {
                assert_eq!(lv.chunk_search_lo, 87_997);
                assert_eq!(lv.cur_lo, 87_997);
                assert_eq!(lv.borrow_lo, 87_997);
                assert_eq!(
                    ev_keep_miss, 1,
                    "keep-chunk prefix miss must charge 0 evals"
                );
            }
            Err(_) => panic!("expected Ok(lv) after keep-chunk prefix miss"),
        }
    }

    fn ctx_res_for_test<'a>(specs: &'a [RegimeCaseSpec], c_d: u128) -> EuclidProblemCtx<'a> {
        EuclidProblemCtx {
            specs,
            q: 500,
            k_pnl: None,
            block_end: 200,
            dir: PnlDirection::AtMark,
            dir_code: 1,
            is_sell: true,
            e_u256: U256::from_u128(78_741),
            a: 0,
            c_d,
            c_pnl: 0,
            rn_red: 99,
            d_raw: 10_000,
            r_n: 198,
            r_d: 20_000,
            f_n: 99,
            f_d: 10_000,
            target_u: 10_000_000,
            expanded_x_total: 300,
            total_exact_entries: 300,
            total_chunks_all: 1,
        }
    }

    #[test]
    fn issue_163_zero_room_span_8_matches_room_1_free_cure() {
        let mut frames = Vec::with_capacity(192);
        let mut queries = Vec::with_capacity(256);

        // Exact R22-1 row: AtMark buy, r=26/2000, f=13/1000, mark=660463, lot=2,
        // c_n=7, c_d=10007, q=143, col=1754, other=36, k=135, block_end=143 (span=8).
        let pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: -143,
            mark_price_ticks: 660_463,
            index_price_ticks: 660_463,
            tick_size: 1,
            contract_num: 7,
            contract_den: 10_007,
            lot_size: 2,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };
        let e_u256 = U256::mul_u128(660_463, 7 * 2);

        for room in [0_u32, 1] {
            let mut ev = 3_u32;
            let mut st = EuclidBlockState::empty();
            queries.clear();
            let step = exact_next_cure_in_pnl_block_with_state(
                &pos,
                135,
                143,
                None,
                e_u256,
                PnlDirection::AtMark,
                U256::ZERO,
                10_007,
                26,
                2_000,
                13,
                1_000,
                1_754,
                36,
                &mut ev,
                3 + room,
                &mut frames,
                &mut queries,
                &mut st,
            );
            assert!(
                matches!(step, EuclidBlockStep::Exact(Some(143))),
                "room={room} expected Exact(Some(143))"
            );
            assert_eq!(ev, 3, "room={room} must charge 0 evals");
            assert!(!st.valid);
        }

        // Companion span-8 non-curing row (same R22-1 col=1_754, shifted to k=134..=142 so
        // 135..=142 all reject and cure 143 is outside the window):
        // room 0 must prove 135..=141 failed and return LowerBound(142) for 0 evals,
        // whereas room 1 scans all 8 lots, charges 1 eval, and returns Exact(None).
        let mut ev0 = 3_u32;
        let mut st0 = EuclidBlockState::empty();
        queries.clear();
        let step0 = exact_next_cure_in_pnl_block_with_state(
            &pos,
            134,
            142,
            None,
            e_u256,
            PnlDirection::AtMark,
            U256::ZERO,
            10_007,
            26,
            2_000,
            13,
            1_000,
            1_754,
            36,
            &mut ev0,
            3,
            &mut frames,
            &mut queries,
            &mut st0,
        );
        let step_tag = |s: &EuclidBlockStep| -> (&'static str, Option<u64>) {
            match *s {
                EuclidBlockStep::Exact(v) => ("Exact", v),
                EuclidBlockStep::LowerBound(v) => ("LowerBound", Some(v)),
                EuclidBlockStep::LowerBoundHasCure(v) => ("LowerBoundHasCure", Some(v)),
                EuclidBlockStep::Unsupported => ("Unsupported", None),
            }
        };
        assert!(
            matches!(step0, EuclidBlockStep::LowerBound(142)),
            "non-curing span-8 room=0 expected LowerBound(142), got {:?}",
            step_tag(&step0)
        );
        assert_eq!(ev0, 3, "non-curing span-8 room=0 must charge 0 evals");
        assert!(!st0.valid);

        let mut ev1 = 3_u32;
        let mut st1 = EuclidBlockState::empty();
        queries.clear();
        let step1 = exact_next_cure_in_pnl_block_with_state(
            &pos,
            134,
            142,
            None,
            e_u256,
            PnlDirection::AtMark,
            U256::ZERO,
            10_007,
            26,
            2_000,
            13,
            1_000,
            1_754,
            36,
            &mut ev1,
            4,
            &mut frames,
            &mut queries,
            &mut st1,
        );
        assert!(
            matches!(step1, EuclidBlockStep::Exact(None)),
            "non-curing span-8 room=1 expected Exact(None)"
        );
        assert_eq!(ev1, 4, "non-curing span-8 room=1 must charge 1 eval");
        assert!(!st1.valid);
    }
}
