//! Portable 128-bit integer structs, pinned C enums, and element-by-element ABI converters.

use liquidation_core::types::{
    AccountHealth, AccountSnapshot, AuctionCancelReason, CloseOutcome, CloseTimeInForce,
    CloseoutOrdering, CloseoutOutcome, CloseoutTarget, InsuranceDraw, InsuranceInflowSource,
    LiquidationPhase, PlanHeader, PositionSnapshot, ReferencePriceMode, TimestampNs,
    XynthexOutcome,
};

use crate::error::{FfiError, LIQ_STATUS_INVALID_ENUM};
use crate::guard::{check_bool, check_struct_size};

/// Unsigned 128-bit integer: mathematical value = `lo + hi * 2^64`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_u128_t {
    /// Low 64 bits.
    pub lo: u64,
    /// High 64 bits.
    pub hi: u64,
}

/// Signed 128-bit integer in two's-complement representation:
/// mathematical value = `lo + hi * 2^64` (`hi < 0` iff negative).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_i128_t {
    /// Low 64 bits.
    pub lo: u64,
    /// High 64 signed bits.
    pub hi: i64,
}

impl From<u128> for liq_u128_t {
    #[inline]
    fn from(v: u128) -> Self {
        Self {
            lo: v as u64,
            hi: (v >> 64) as u64,
        }
    }
}

impl From<liq_u128_t> for u128 {
    #[inline]
    fn from(v: liq_u128_t) -> Self {
        (u128::from(v.hi) << 64) | u128::from(v.lo)
    }
}

impl From<i128> for liq_i128_t {
    #[inline]
    fn from(v: i128) -> Self {
        Self {
            lo: v as u64,
            hi: (v >> 64) as i64,
        }
    }
}

impl From<liq_i128_t> for i128 {
    #[inline]
    fn from(v: liq_i128_t) -> Self {
        (((v.hi as i128) << 64) as u128 | u128::from(v.lo)) as i128
    }
}

/// Pure account health classification.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_account_health_t {
    /// Account meets maintenance margin, has known marks, and non-negative cash and equity.
    LIQ_HEALTH_HEALTHY = 0,
    /// Collateral is below maintenance margin (or marks are unknown); risk-reducing only.
    LIQ_HEALTH_REDUCE_ONLY = 1,
    /// Cash or equity is negative, or remains under maintenance after prior bankruptcy.
    LIQ_HEALTH_BANKRUPT = 2,
}

/// Reference price source for slippage band calculation.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_reference_price_mode_t {
    /// Index price reference (Xynthex ADR 0014 default).
    LIQ_REF_PRICE_INDEX = 0,
    /// Mark price reference.
    LIQ_REF_PRICE_MARK = 1,
}

/// Target health condition where a liquidation closeout stops.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_closeout_target_t {
    /// Stop once collateral reaches maintenance margin and cash >= 0.
    LIQ_CLOSEOUT_TARGET_MAINTENANCE = 0,
    /// Stop once collateral reaches initial margin and cash >= 0.
    LIQ_CLOSEOUT_TARGET_INITIAL = 1,
    /// Flatten every open position in the account.
    LIQ_CLOSEOUT_TARGET_FLAT = 2,
}

/// Deterministic position selection ordering for stepped closeout.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_closeout_ordering_t {
    /// Close positions with the largest maintenance margin first.
    LIQ_CLOSEOUT_ORDER_LARGEST_MAINTENANCE = 0,
    /// Close positions releasing the most cash first.
    LIQ_CLOSEOUT_ORDER_CASH_FIRST = 1,
    /// Close positions with lowest estimated slippage first.
    LIQ_CLOSEOUT_ORDER_LOWEST_SLIPPAGE = 2,
    /// Close positions with highest delta-notional risk first.
    LIQ_CLOSEOUT_ORDER_HIGHEST_DELTA_RISK = 3,
    /// Reduce all positions proportionally.
    LIQ_CLOSEOUT_ORDER_PRO_RATA = 4,
}

/// Stage-3 closeout strategy discriminator.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_closeout_policy_kind_t {
    /// Minimum lot sweep across ranked positions until `target` is satisfied.
    LIQ_CLOSEOUT_POLICY_STEPPED_BOOK_SWEEP = 0,
    /// Liquidate 100% of open positions within slippage & level caps.
    LIQ_CLOSEOUT_POLICY_FULL_FLATTEN = 1,
    /// Scale every open position proportionally toward zero on its discrete lot grid.
    LIQ_CLOSEOUT_POLICY_PRO_RATA_PORTFOLIO = 2,
    /// Launch a stateless Dutch auction.
    LIQ_CLOSEOUT_POLICY_START_DUTCH_AUCTION = 3,
    /// Transfer a distressed portfolio to an external backstop pool.
    LIQ_CLOSEOUT_POLICY_TRANSFER_TO_BACKSTOP = 4,
}

/// Outcome of planning a single account's Stage 2/3 closeout pass.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_closeout_outcome_t {
    /// Account was already `Healthy` under the target; no closeout needed.
    LIQ_CLOSEOUT_OUTCOME_RECOVERED = 0,
    /// Emitted closeout intents satisfy target on the projected state. If the search budget
    /// (`max_search_evals`) ran out, the plan may close more lots than the minimum.
    LIQ_CLOSEOUT_OUTCOME_TARGET_MET = 1,
    /// Emitted closeout intents consumed available liquidity without yet meeting target, or the search
    /// budget ran out after orders on earlier levels were already emitted.
    LIQ_CLOSEOUT_OUTCOME_PARTIAL_CLOSEOUT = 2,
    /// Search budget (`max_search_evals`) ran out with no verified close that meets the target and no
    /// order on an earlier level.
    LIQ_CLOSEOUT_OUTCOME_BUDGET_EXHAUSTED = 3,
    /// Monotone bisection required where `NotGuaranteed` and fallback disabled.
    LIQ_CLOSEOUT_OUTCOME_UNSUPPORTED_NON_MONOTONE = 4,
    /// Marks are unknown (`!marks_known`) for a margin-based target.
    LIQ_CLOSEOUT_OUTCOME_MARKS_UNKNOWN = 5,
}

/// Canonical Xynthex ADR 0014 `Outcome` variant.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_xynthex_outcome_t {
    /// Account recovered to healthy.
    LIQ_XYNTHEX_OUTCOME_RECOVERED = 0,
    /// Liquidation remains open.
    LIQ_XYNTHEX_OUTCOME_OPEN = 1,
    /// Account flattened and covered by insurance draw.
    LIQ_XYNTHEX_OUTCOME_CLOSED_COVERED = 2,
    /// Account flattened and deficit absorbed completely by ADL.
    LIQ_XYNTHEX_OUTCOME_CLOSED_BY_ADL = 3,
    /// Deficit could not be covered fully.
    LIQ_XYNTHEX_OUTCOME_UNCOVERED = 4,
    /// Bounded search exhausted without finding a curing closeout.
    LIQ_XYNTHEX_OUTCOME_PLAN_UNAVAILABLE = 5,
}

/// Stateful operational phase kind for [`liq_phase_state_t`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_phase_kind_t {
    /// No active margin call or liquidation.
    LIQ_PHASE_INACTIVE = 0,
    /// Grace window before forced closeout starts.
    LIQ_PHASE_MARGIN_CALL = 1,
    /// Active closeout / collateral waterfall execution.
    LIQ_PHASE_ACTIVE = 2,
    /// Waiting for an active Dutch auction to settle or expire.
    LIQ_PHASE_AUCTION_PENDING = 3,
    /// Awaiting confirmed-ledger residual resolution.
    LIQ_PHASE_DEFICIT_RESOLUTION = 4,
    /// Terminal or paused closed state with `close_outcome`.
    LIQ_PHASE_CLOSED = 5,
}

/// Terminal closeout result recorded inside `LIQ_PHASE_CLOSED`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_close_outcome_t {
    /// Account returned to `Healthy`.
    LIQ_CLOSE_OUTCOME_RECOVERED = 0,
    /// Account flattened and all deficit covered by insurance fund.
    LIQ_CLOSE_OUTCOME_FLAT_COVERED = 1,
    /// Account flattened and shortfall covered 100% by ADL.
    LIQ_CLOSE_OUTCOME_FLAT_BY_ADL = 2,
    /// Deficit remains uncovered after exhausting available waterfalls.
    LIQ_CLOSE_OUTCOME_UNCOVERED = 3,
}

/// Order time-in-force qualifier emitted on closeout intents.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_close_tif_t {
    /// Immediate-or-Cancel.
    LIQ_CLOSE_TIF_IOC = 0,
    /// Fill-or-Kill.
    LIQ_CLOSE_TIF_FOK = 1,
    /// Good-Til-Cancelled.
    LIQ_CLOSE_TIF_GTC = 2,
}

/// Reason a Dutch auction was cancelled or aborted.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_auction_cancel_reason_t {
    /// Auction duration elapsed without a clearing bid.
    LIQ_AUCTION_CANCEL_EXPIRED = 0,
    /// Account recovered to healthy state before settlement.
    LIQ_AUCTION_CANCEL_ACCOUNT_RECOVERED = 1,
    /// Cancelled explicitly by the host venue.
    LIQ_AUCTION_CANCEL_HOST_ABORTED = 2,
}

/// Source tag for optional insurance fund inflows.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_insurance_inflow_source_t {
    /// Fee/penalty share from liquidations.
    LIQ_INSURANCE_INFLOW_LIQUIDATION_PENALTY = 0,
    /// Positive closeout residual.
    LIQ_INSURANCE_INFLOW_POSITIVE_RESIDUAL = 1,
    /// External capital injection.
    LIQ_INSURANCE_INFLOW_EXTERNAL_TOP_UP = 2,
}

/// Confirmed-ledger preconditions attached to every generated closeout or ADL plan.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_plan_header_t {
    /// Unique identifier for this generated plan.
    pub plan_id: u64,
    /// Account identifier this plan applies to.
    pub account_id: u64,
    /// Confirmed ledger sequence number of the input snapshot.
    pub expected_confirmed_seq: u64,
    /// Deterministic digest of open positions expected at planning time.
    pub expected_position_digest: u64,
    /// Open resting order count expected at planning time.
    pub expected_open_orders: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
}

impl From<PlanHeader> for liq_plan_header_t {
    #[inline]
    fn from(h: PlanHeader) -> Self {
        Self {
            plan_id: h.plan_id,
            account_id: h.account_id,
            expected_confirmed_seq: h.expected_confirmed_seq,
            expected_position_digest: h.expected_position_digest,
            expected_open_orders: h.expected_open_orders,
            _pad0: 0,
        }
    }
}

impl From<&liq_plan_header_t> for PlanHeader {
    #[inline]
    fn from(h: &liq_plan_header_t) -> Self {
        Self {
            plan_id: h.plan_id,
            account_id: h.account_id,
            expected_confirmed_seq: h.expected_confirmed_seq,
            expected_open_orders: h.expected_open_orders,
            expected_position_digest: h.expected_position_digest,
        }
    }
}

/// Exact integer snapshot of an account's balances and margin requirements.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct liq_account_snapshot_t {
    /// Must equal `sizeof(liq_account_snapshot_t)`.
    pub struct_size: u32,
    /// `1` if all open position marks, equity, and collateral are fresh/known; `0` otherwise.
    pub marks_known: u8,
    /// Explicit padding (must be `0`).
    pub _pad0: [u8; 3],
    /// Cash balance in quote quanta.
    pub cash: liq_i128_t,
    /// Total account equity in quote quanta.
    pub equity: liq_i128_t,
    /// Collateral available for margin checks in quote quanta.
    pub collateral: liq_i128_t,
    /// Total initial margin requirement in quote quanta.
    pub initial_margin: liq_i128_t,
    /// Total maintenance margin requirement in quote quanta.
    pub maintenance_margin: liq_i128_t,
}

impl liq_account_snapshot_t {
    #[inline]
    pub(crate) fn decode(&self) -> Result<AccountSnapshot, FfiError> {
        check_struct_size::<liq_account_snapshot_t>(self.struct_size)?;
        let marks_known = check_bool(self.marks_known)?;
        Ok(AccountSnapshot {
            cash: self.cash.into(),
            equity: self.equity.into(),
            collateral: self.collateral.into(),
            initial_margin: self.initial_margin.into(),
            maintenance_margin: self.maintenance_margin.into(),
            marks_known,
        })
    }
}

/// Snapshot of a single open derivative/perpetual/option position (fixed array stride).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_position_snapshot_t {
    /// Unique instrument identifier.
    pub instrument_id: u64,
    /// Signed net position in lots (`> 0` long, `< 0` short).
    pub quantity_lots: i64,
    /// Contract lot step (`>= 1`).
    pub lot_size: u64,
    /// Estimated slippage in basis points (`LowestSlippage` ordering hint).
    pub estimated_slippage_bps: u32,
    /// Explicit padding.
    pub _pad0: u32,
    /// Current mark price in integer ticks.
    pub mark_price_ticks: liq_u128_t,
    /// Current index price in integer ticks.
    pub index_price_ticks: liq_u128_t,
    /// Tick size of the instrument price grid (`>= 1`).
    pub tick_size: liq_u128_t,
    /// Contract multiplier numerator.
    pub contract_num: liq_i128_t,
    /// Contract multiplier denominator (`>= 1`).
    pub contract_den: liq_i128_t,
    /// Initial margin attributed to this position.
    pub initial_margin: liq_i128_t,
    /// Maintenance margin attributed to this position.
    pub maintenance_margin: liq_i128_t,
    /// Estimated cash released per closed lot at reference price.
    pub estimated_cash_release_per_lot: liq_i128_t,
    /// Unsigned delta notional magnitude in quote quanta.
    pub delta_notional: liq_i128_t,
}

impl From<&liq_position_snapshot_t> for PositionSnapshot {
    #[inline]
    fn from(c: &liq_position_snapshot_t) -> Self {
        Self {
            instrument_id: c.instrument_id,
            quantity_lots: c.quantity_lots,
            mark_price_ticks: c.mark_price_ticks.into(),
            index_price_ticks: c.index_price_ticks.into(),
            tick_size: c.tick_size.into(),
            contract_num: c.contract_num.into(),
            contract_den: c.contract_den.into(),
            lot_size: c.lot_size,
            initial_margin: c.initial_margin.into(),
            maintenance_margin: c.maintenance_margin.into(),
            estimated_cash_release_per_lot: c.estimated_cash_release_per_lot.into(),
            delta_notional: c.delta_notional.into(),
            estimated_slippage_bps: c.estimated_slippage_bps,
        }
    }
}

/// Result of drawing from an insurance fund to cover an account shortfall.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_insurance_draw_t {
    /// Must equal `sizeof(liq_insurance_draw_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Amount drawn from the insurance fund in quote quanta.
    pub drawn: liq_i128_t,
    /// Uncovered shortfall remaining after the draw in quote quanta.
    pub remaining_shortfall: liq_i128_t,
}

impl liq_insurance_draw_t {
    #[inline]
    pub(crate) fn from_core(d: InsuranceDraw) -> Self {
        Self {
            struct_size: core::mem::size_of::<Self>() as u32,
            _pad0: 0,
            drawn: d.drawn.into(),
            remaining_shortfall: d.remaining_shortfall.into(),
        }
    }
}

/// Operational liquidation phase state returned by [`crate::health::liq_state_tracker_t`] queries.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_phase_state_t {
    /// Must equal `sizeof(liq_phase_state_t)`.
    pub struct_size: u32,
    /// Phase discriminant (`liq_phase_kind_t`).
    pub kind: u32,
    /// Terminal outcome (`liq_close_outcome_t`), valid when `kind == LIQ_PHASE_CLOSED`.
    pub close_outcome: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Timestamp when margin call began (`LIQ_PHASE_MARGIN_CALL`).
    pub margin_call_since_ns: u64,
    /// Deadline timestamp (`LIQ_PHASE_MARGIN_CALL` or `LIQ_PHASE_AUCTION_PENDING`).
    pub deadline_ns: u64,
    /// Host-assigned auction identifier (`LIQ_PHASE_AUCTION_PENDING`).
    pub auction_id: u64,
}

impl liq_phase_state_t {
    #[inline]
    pub(crate) fn from_core(phase: LiquidationPhase) -> Self {
        let mut out = Self {
            struct_size: core::mem::size_of::<Self>() as u32,
            kind: 0,
            close_outcome: 0,
            _pad0: 0,
            margin_call_since_ns: 0,
            deadline_ns: 0,
            auction_id: 0,
        };
        match phase {
            LiquidationPhase::Inactive => {
                out.kind = liq_phase_kind_t::LIQ_PHASE_INACTIVE as u32;
            }
            LiquidationPhase::MarginCall { since, deadline } => {
                out.kind = liq_phase_kind_t::LIQ_PHASE_MARGIN_CALL as u32;
                out.margin_call_since_ns = since.0;
                out.deadline_ns = deadline.0;
            }
            LiquidationPhase::Active => {
                out.kind = liq_phase_kind_t::LIQ_PHASE_ACTIVE as u32;
            }
            LiquidationPhase::AuctionPending {
                auction_id,
                deadline,
            } => {
                out.kind = liq_phase_kind_t::LIQ_PHASE_AUCTION_PENDING as u32;
                out.auction_id = auction_id;
                out.deadline_ns = deadline.0;
            }
            LiquidationPhase::DeficitResolution => {
                out.kind = liq_phase_kind_t::LIQ_PHASE_DEFICIT_RESOLUTION as u32;
            }
            LiquidationPhase::Closed(outcome) => {
                out.kind = liq_phase_kind_t::LIQ_PHASE_CLOSED as u32;
                out.close_outcome = close_outcome_to_c(outcome);
            }
        }
        out
    }

    pub(crate) fn decode(&self) -> Result<LiquidationPhase, FfiError> {
        check_struct_size::<liq_phase_state_t>(self.struct_size)?;
        match self.kind {
            x if x == liq_phase_kind_t::LIQ_PHASE_INACTIVE as u32 => Ok(LiquidationPhase::Inactive),
            x if x == liq_phase_kind_t::LIQ_PHASE_MARGIN_CALL as u32 => {
                Ok(LiquidationPhase::MarginCall {
                    since: TimestampNs(self.margin_call_since_ns),
                    deadline: TimestampNs(self.deadline_ns),
                })
            }
            x if x == liq_phase_kind_t::LIQ_PHASE_ACTIVE as u32 => Ok(LiquidationPhase::Active),
            x if x == liq_phase_kind_t::LIQ_PHASE_AUCTION_PENDING as u32 => {
                Ok(LiquidationPhase::AuctionPending {
                    auction_id: self.auction_id,
                    deadline: TimestampNs(self.deadline_ns),
                })
            }
            x if x == liq_phase_kind_t::LIQ_PHASE_DEFICIT_RESOLUTION as u32 => {
                Ok(LiquidationPhase::DeficitResolution)
            }
            x if x == liq_phase_kind_t::LIQ_PHASE_CLOSED as u32 => Ok(LiquidationPhase::Closed(
                close_outcome_from_c(self.close_outcome)?,
            )),
            _ => Err(FfiError::simple(
                LIQ_STATUS_INVALID_ENUM,
                "invalid liq_phase_kind_t discriminant",
            )),
        }
    }
}

#[inline]
pub(crate) fn account_health_to_c(h: AccountHealth) -> u32 {
    match h {
        AccountHealth::Healthy => liq_account_health_t::LIQ_HEALTH_HEALTHY as u32,
        AccountHealth::ReduceOnly => liq_account_health_t::LIQ_HEALTH_REDUCE_ONLY as u32,
        AccountHealth::Bankrupt => liq_account_health_t::LIQ_HEALTH_BANKRUPT as u32,
    }
}

#[inline]
pub(crate) fn account_health_from_c(v: u32) -> Result<AccountHealth, FfiError> {
    match v {
        x if x == liq_account_health_t::LIQ_HEALTH_HEALTHY as u32 => Ok(AccountHealth::Healthy),
        x if x == liq_account_health_t::LIQ_HEALTH_REDUCE_ONLY as u32 => {
            Ok(AccountHealth::ReduceOnly)
        }
        x if x == liq_account_health_t::LIQ_HEALTH_BANKRUPT as u32 => Ok(AccountHealth::Bankrupt),
        _ => Err(FfiError::simple(
            LIQ_STATUS_INVALID_ENUM,
            "invalid liq_account_health_t discriminant",
        )),
    }
}

#[inline]
pub(crate) fn ref_price_mode_from_c(v: u32) -> Result<ReferencePriceMode, FfiError> {
    match v {
        x if x == liq_reference_price_mode_t::LIQ_REF_PRICE_INDEX as u32 => {
            Ok(ReferencePriceMode::Index)
        }
        x if x == liq_reference_price_mode_t::LIQ_REF_PRICE_MARK as u32 => {
            Ok(ReferencePriceMode::Mark)
        }
        _ => Err(FfiError::simple(
            LIQ_STATUS_INVALID_ENUM,
            "invalid liq_reference_price_mode_t discriminant",
        )),
    }
}

#[inline]
pub(crate) fn closeout_target_to_c(t: CloseoutTarget) -> u32 {
    match t {
        CloseoutTarget::Maintenance => {
            liq_closeout_target_t::LIQ_CLOSEOUT_TARGET_MAINTENANCE as u32
        }
        CloseoutTarget::Initial => liq_closeout_target_t::LIQ_CLOSEOUT_TARGET_INITIAL as u32,
        CloseoutTarget::Flat => liq_closeout_target_t::LIQ_CLOSEOUT_TARGET_FLAT as u32,
    }
}

#[inline]
pub(crate) fn closeout_target_from_c(v: u32) -> Result<CloseoutTarget, FfiError> {
    match v {
        x if x == liq_closeout_target_t::LIQ_CLOSEOUT_TARGET_MAINTENANCE as u32 => {
            Ok(CloseoutTarget::Maintenance)
        }
        x if x == liq_closeout_target_t::LIQ_CLOSEOUT_TARGET_INITIAL as u32 => {
            Ok(CloseoutTarget::Initial)
        }
        x if x == liq_closeout_target_t::LIQ_CLOSEOUT_TARGET_FLAT as u32 => {
            Ok(CloseoutTarget::Flat)
        }
        _ => Err(FfiError::simple(
            LIQ_STATUS_INVALID_ENUM,
            "invalid liq_closeout_target_t discriminant",
        )),
    }
}

#[inline]
pub(crate) fn closeout_ordering_from_c(v: u32) -> Result<CloseoutOrdering, FfiError> {
    match v {
        x if x == liq_closeout_ordering_t::LIQ_CLOSEOUT_ORDER_LARGEST_MAINTENANCE as u32 => {
            Ok(CloseoutOrdering::LargestMaintenance)
        }
        x if x == liq_closeout_ordering_t::LIQ_CLOSEOUT_ORDER_CASH_FIRST as u32 => {
            Ok(CloseoutOrdering::CashFirst)
        }
        x if x == liq_closeout_ordering_t::LIQ_CLOSEOUT_ORDER_LOWEST_SLIPPAGE as u32 => {
            Ok(CloseoutOrdering::LowestSlippage)
        }
        x if x == liq_closeout_ordering_t::LIQ_CLOSEOUT_ORDER_HIGHEST_DELTA_RISK as u32 => {
            Ok(CloseoutOrdering::HighestDeltaRisk)
        }
        x if x == liq_closeout_ordering_t::LIQ_CLOSEOUT_ORDER_PRO_RATA as u32 => {
            Ok(CloseoutOrdering::ProRata)
        }
        _ => Err(FfiError::simple(
            LIQ_STATUS_INVALID_ENUM,
            "invalid liq_closeout_ordering_t discriminant",
        )),
    }
}

#[inline]
pub(crate) fn closeout_outcome_to_c(o: CloseoutOutcome) -> u32 {
    match o {
        CloseoutOutcome::Recovered => liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_RECOVERED as u32,
        CloseoutOutcome::TargetMet => {
            liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_TARGET_MET as u32
        }
        CloseoutOutcome::PartialCloseout => {
            liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_PARTIAL_CLOSEOUT as u32
        }
        CloseoutOutcome::BudgetExhausted => {
            liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_BUDGET_EXHAUSTED as u32
        }
        CloseoutOutcome::UnsupportedNonMonotone => {
            liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_UNSUPPORTED_NON_MONOTONE as u32
        }
        CloseoutOutcome::MarksUnknown => {
            liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_MARKS_UNKNOWN as u32
        }
    }
}

#[inline]
pub(crate) fn closeout_outcome_from_c(v: u32) -> Result<CloseoutOutcome, FfiError> {
    match v {
        x if x == liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_RECOVERED as u32 => {
            Ok(CloseoutOutcome::Recovered)
        }
        x if x == liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_TARGET_MET as u32 => {
            Ok(CloseoutOutcome::TargetMet)
        }
        x if x == liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_PARTIAL_CLOSEOUT as u32 => {
            Ok(CloseoutOutcome::PartialCloseout)
        }
        x if x == liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_BUDGET_EXHAUSTED as u32 => {
            Ok(CloseoutOutcome::BudgetExhausted)
        }
        x if x == liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_UNSUPPORTED_NON_MONOTONE as u32 => {
            Ok(CloseoutOutcome::UnsupportedNonMonotone)
        }
        x if x == liq_closeout_outcome_t::LIQ_CLOSEOUT_OUTCOME_MARKS_UNKNOWN as u32 => {
            Ok(CloseoutOutcome::MarksUnknown)
        }
        _ => Err(FfiError::simple(
            LIQ_STATUS_INVALID_ENUM,
            "invalid liq_closeout_outcome_t discriminant",
        )),
    }
}

#[inline]
pub(crate) fn xynthex_outcome_to_c(o: XynthexOutcome) -> u32 {
    match o {
        XynthexOutcome::Recovered => liq_xynthex_outcome_t::LIQ_XYNTHEX_OUTCOME_RECOVERED as u32,
        XynthexOutcome::Open => liq_xynthex_outcome_t::LIQ_XYNTHEX_OUTCOME_OPEN as u32,
        XynthexOutcome::ClosedCovered => {
            liq_xynthex_outcome_t::LIQ_XYNTHEX_OUTCOME_CLOSED_COVERED as u32
        }
        XynthexOutcome::ClosedByAdl => {
            liq_xynthex_outcome_t::LIQ_XYNTHEX_OUTCOME_CLOSED_BY_ADL as u32
        }
        XynthexOutcome::Uncovered => liq_xynthex_outcome_t::LIQ_XYNTHEX_OUTCOME_UNCOVERED as u32,
        XynthexOutcome::PlanUnavailable => {
            liq_xynthex_outcome_t::LIQ_XYNTHEX_OUTCOME_PLAN_UNAVAILABLE as u32
        }
    }
}

#[inline]
pub(crate) fn close_outcome_to_c(o: CloseOutcome) -> u32 {
    match o {
        CloseOutcome::Recovered => liq_close_outcome_t::LIQ_CLOSE_OUTCOME_RECOVERED as u32,
        CloseOutcome::FlatCovered => liq_close_outcome_t::LIQ_CLOSE_OUTCOME_FLAT_COVERED as u32,
        CloseOutcome::FlatByAdl => liq_close_outcome_t::LIQ_CLOSE_OUTCOME_FLAT_BY_ADL as u32,
        CloseOutcome::Uncovered => liq_close_outcome_t::LIQ_CLOSE_OUTCOME_UNCOVERED as u32,
    }
}

#[inline]
pub(crate) fn close_outcome_from_c(v: u32) -> Result<CloseOutcome, FfiError> {
    match v {
        x if x == liq_close_outcome_t::LIQ_CLOSE_OUTCOME_RECOVERED as u32 => {
            Ok(CloseOutcome::Recovered)
        }
        x if x == liq_close_outcome_t::LIQ_CLOSE_OUTCOME_FLAT_COVERED as u32 => {
            Ok(CloseOutcome::FlatCovered)
        }
        x if x == liq_close_outcome_t::LIQ_CLOSE_OUTCOME_FLAT_BY_ADL as u32 => {
            Ok(CloseOutcome::FlatByAdl)
        }
        x if x == liq_close_outcome_t::LIQ_CLOSE_OUTCOME_UNCOVERED as u32 => {
            Ok(CloseOutcome::Uncovered)
        }
        _ => Err(FfiError::simple(
            LIQ_STATUS_INVALID_ENUM,
            "invalid liq_close_outcome_t discriminant",
        )),
    }
}

#[inline]
pub(crate) fn close_tif_to_c(t: CloseTimeInForce) -> u32 {
    match t {
        CloseTimeInForce::Ioc => liq_close_tif_t::LIQ_CLOSE_TIF_IOC as u32,
        CloseTimeInForce::Fok => liq_close_tif_t::LIQ_CLOSE_TIF_FOK as u32,
        CloseTimeInForce::Gtc => liq_close_tif_t::LIQ_CLOSE_TIF_GTC as u32,
    }
}

#[inline]
pub(crate) fn close_tif_from_c(v: u32) -> Result<CloseTimeInForce, FfiError> {
    match v {
        x if x == liq_close_tif_t::LIQ_CLOSE_TIF_IOC as u32 => Ok(CloseTimeInForce::Ioc),
        x if x == liq_close_tif_t::LIQ_CLOSE_TIF_FOK as u32 => Ok(CloseTimeInForce::Fok),
        x if x == liq_close_tif_t::LIQ_CLOSE_TIF_GTC as u32 => Ok(CloseTimeInForce::Gtc),
        _ => Err(FfiError::simple(
            LIQ_STATUS_INVALID_ENUM,
            "invalid liq_close_tif_t discriminant",
        )),
    }
}

#[inline]
pub(crate) fn auction_cancel_reason_to_c(r: AuctionCancelReason) -> u32 {
    match r {
        AuctionCancelReason::Expired => {
            liq_auction_cancel_reason_t::LIQ_AUCTION_CANCEL_EXPIRED as u32
        }
        AuctionCancelReason::AccountRecovered => {
            liq_auction_cancel_reason_t::LIQ_AUCTION_CANCEL_ACCOUNT_RECOVERED as u32
        }
        AuctionCancelReason::HostAborted => {
            liq_auction_cancel_reason_t::LIQ_AUCTION_CANCEL_HOST_ABORTED as u32
        }
    }
}

#[inline]
pub(crate) fn auction_cancel_reason_from_c(v: u32) -> Result<AuctionCancelReason, FfiError> {
    match v {
        x if x == liq_auction_cancel_reason_t::LIQ_AUCTION_CANCEL_EXPIRED as u32 => {
            Ok(AuctionCancelReason::Expired)
        }
        x if x == liq_auction_cancel_reason_t::LIQ_AUCTION_CANCEL_ACCOUNT_RECOVERED as u32 => {
            Ok(AuctionCancelReason::AccountRecovered)
        }
        x if x == liq_auction_cancel_reason_t::LIQ_AUCTION_CANCEL_HOST_ABORTED as u32 => {
            Ok(AuctionCancelReason::HostAborted)
        }
        _ => Err(FfiError::simple(
            LIQ_STATUS_INVALID_ENUM,
            "invalid liq_auction_cancel_reason_t discriminant",
        )),
    }
}

#[inline]
pub(crate) fn insurance_inflow_source_to_c(s: InsuranceInflowSource) -> u32 {
    match s {
        InsuranceInflowSource::LiquidationPenalty => {
            liq_insurance_inflow_source_t::LIQ_INSURANCE_INFLOW_LIQUIDATION_PENALTY as u32
        }
        InsuranceInflowSource::PositiveResidual => {
            liq_insurance_inflow_source_t::LIQ_INSURANCE_INFLOW_POSITIVE_RESIDUAL as u32
        }
        InsuranceInflowSource::ExternalTopUp => {
            liq_insurance_inflow_source_t::LIQ_INSURANCE_INFLOW_EXTERNAL_TOP_UP as u32
        }
    }
}

#[inline]
pub(crate) fn insurance_inflow_source_from_c(v: u32) -> Result<InsuranceInflowSource, FfiError> {
    match v {
        x if x
            == liq_insurance_inflow_source_t::LIQ_INSURANCE_INFLOW_LIQUIDATION_PENALTY as u32 =>
        {
            Ok(InsuranceInflowSource::LiquidationPenalty)
        }
        x if x == liq_insurance_inflow_source_t::LIQ_INSURANCE_INFLOW_POSITIVE_RESIDUAL as u32 => {
            Ok(InsuranceInflowSource::PositiveResidual)
        }
        x if x == liq_insurance_inflow_source_t::LIQ_INSURANCE_INFLOW_EXTERNAL_TOP_UP as u32 => {
            Ok(InsuranceInflowSource::ExternalTopUp)
        }
        _ => Err(FfiError::simple(
            LIQ_STATUS_INVALID_ENUM,
            "invalid liq_insurance_inflow_source_t discriminant",
        )),
    }
}
