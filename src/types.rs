//! Core domain types, closed intent set, confirmed-ledger preconditions, and typed errors.

use thiserror::Error;

/// Injected logical timestamp in nanoseconds (zero wall-clock access).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimestampNs(pub u64);

impl TimestampNs {
    /// Converts `millis` to nanoseconds, returning [`LiquidationError::ArithmeticOverflow`] on overflow.
    #[inline]
    pub const fn from_millis(millis: u64) -> Result<Self, LiquidationError> {
        match millis.checked_mul(1_000_000) {
            Some(ns) => Ok(Self(ns)),
            None => Err(LiquidationError::ArithmeticOverflow),
        }
    }
}

/// Account margining mode governing liquidation scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MarginMode {
    /// Margin and liquidation are isolated per position.
    Isolated,
    /// Collateral is shared across linear positions in the account.
    Cross,
    /// Risk-offset portfolio margin across correlated instruments.
    Portfolio,
}

/// Pure, stateless liquidation health state of an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AccountHealth {
    /// Account meets maintenance margin, has known marks, and non-negative cash and equity.
    Healthy,
    /// Collateral is below maintenance margin (or marks are unknown); only risk-reducing actions are permitted.
    ReduceOnly,
    /// Cash or equity is negative, or the account remains under maintenance after prior bankruptcy.
    Bankrupt,
}

/// Target health condition where a liquidation closeout stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CloseoutTarget {
    /// Stop as soon as collateral reaches maintenance margin and cash is non-negative.
    Maintenance,
    /// Stop once collateral reaches initial margin and cash is non-negative.
    Initial,
    /// Flatten every open position in the account.
    Flat,
}

/// Ordering policy for selecting positions during stepped closeout.
///
/// Ties are always broken deterministically by `instrument_id` ascending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CloseoutOrdering {
    /// Close positions with the largest maintenance margin requirement first.
    LargestMaintenance,
    /// Close positions that release the most cash first.
    CashFirst,
    /// Close positions with the lowest estimated execution slippage first.
    LowestSlippage,
    /// Close positions with the highest delta-notional risk first.
    HighestDeltaRisk,
    /// Reduce all positions proportionally.
    ProRata,
}

/// Mechanism used to absorb remaining negative equity after closeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DeficitResolution {
    /// Draw from the venue insurance fund.
    InsuranceFund,
    /// Allocate remaining deficit to profitable counterparties via auto-deleveraging.
    AutoDeleveraging,
    /// Apply a proportional haircut across winning accounts.
    SocializedLoss,
}

/// Reference price source used for slippage band calculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ReferencePriceMode {
    /// Index price reference (Xynthex ADR 0014 default).
    #[default]
    Index,
    /// Mark price reference.
    Mark,
}

/// Time-in-force qualifier emitted on closeout intents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CloseTimeInForce {
    /// Immediate-or-Cancel.
    #[default]
    Ioc,
    /// Fill-or-Kill.
    Fok,
    /// Good-Til-Cancelled.
    Gtc,
}

/// Reason a Dutch auction was cancelled or aborted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AuctionCancelReason {
    /// Auction duration elapsed without a clearing bid.
    Expired,
    /// Account recovered to healthy state before settlement.
    AccountRecovered,
    /// Cancelled explicitly by the host venue.
    HostAborted,
}

/// Source tag for optional insurance fund inflows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum InsuranceInflowSource {
    /// Fee/penalty share from liquidations.
    LiquidationPenalty,
    /// Positive closeout residual.
    PositiveResidual,
    /// External capital injection.
    ExternalTopUp,
}

/// Exact integer snapshot of an account's balances and margin requirements.
///
/// `v0.2.0` extends `v0.1.0` with [`AccountSnapshot::marks_known`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AccountSnapshot {
    /// Cash balance in quote quanta (signed; negative indicates debt).
    pub cash: i128,
    /// Total account equity in quote quanta.
    pub equity: i128,
    /// Collateral available for margin checks in quote quanta.
    pub collateral: i128,
    /// Total initial margin requirement in quote quanta.
    pub initial_margin: i128,
    /// Total maintenance margin requirement in quote quanta.
    pub maintenance_margin: i128,
    /// Whether all open position marks, equity, and collateral valuations are fresh/known.
    /// When `false`, [`crate::assess_health`] never returns [`AccountHealth::Healthy`].
    pub marks_known: bool,
}

impl AccountSnapshot {
    /// Constructs a snapshot with known/valid marks (`marks_known = true`).
    #[inline]
    #[must_use]
    pub const fn new(
        cash: i128,
        equity: i128,
        collateral: i128,
        initial_margin: i128,
        maintenance_margin: i128,
    ) -> Self {
        Self {
            cash,
            equity,
            collateral,
            initial_margin,
            maintenance_margin,
            marks_known: true,
        }
    }
}

/// Snapshot of a single open derivative/perpetual/option position for liquidation planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PositionSnapshot {
    /// Unique instrument identifier.
    pub instrument_id: u64,
    /// Signed net position in lots (`> 0` long, `< 0` short).
    pub quantity_lots: i64,
    /// Current mark price in integer ticks.
    pub mark_price_ticks: u128,
    /// Current index price in integer ticks.
    pub index_price_ticks: u128,
    /// Tick size of the instrument price grid (`>= 1`).
    pub tick_size: u128,
    /// Contract multiplier converting `lots * lot_size * price_ticks` to cash quanta per tick unit.
    ///
    /// Specifically, value change per lot for `delta_price_ticks` ticks is
    /// `delta_price_ticks * lot_size * contract_num / contract_den`.
    pub contract_num: i128,
    /// Contract value denominator (`>= 1`).
    pub contract_den: i128,
    /// Contract lot step (`>= 1`).
    pub lot_size: u64,
    /// Initial margin attributed to this position (used by additive/isolated modes).
    pub initial_margin: i128,
    /// Maintenance margin attributed to this position (used for [`CloseoutOrdering::LargestMaintenance`]).
    pub maintenance_margin: i128,
    /// Estimated cash released per closed lot at reference price (`CashFirst` ordering hint).
    pub estimated_cash_release_per_lot: i128,
    /// Unsigned delta notional magnitude in quote quanta (`HighestDeltaRisk` ordering hint).
    pub delta_notional: i128,
    /// Estimated slippage in basis points (`LowestSlippage` ordering hint).
    pub estimated_slippage_bps: u32,
}

/// Stateful operational phase of an account undergoing margin call or closeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LiquidationPhase {
    /// No active margin call or liquidation.
    Inactive,
    /// Grace window before forced closeout starts.
    MarginCall {
        /// Timestamp when the margin call began.
        since: TimestampNs,
        /// Deadline timestamp after which closeout becomes active.
        deadline: TimestampNs,
    },
    /// Active closeout / collateral waterfall execution.
    Active,
    /// Waiting for an active Dutch auction to settle or expire.
    AuctionPending {
        /// Host-assigned auction identifier.
        auction_id: u64,
        /// Auction expiration timestamp.
        deadline: TimestampNs,
    },
    /// Awaiting confirmed-ledger residual resolution (insurance/ADL/socialized loss).
    DeficitResolution,
    /// Terminal or paused closed state with outcome.
    Closed(CloseOutcome),
}

/// Terminal closeout result recorded inside [`LiquidationPhase::Closed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CloseOutcome {
    /// Account returned to [`AccountHealth::Healthy`].
    Recovered,
    /// Account flattened and all deficit covered by the insurance fund.
    FlatCovered,
    /// Account flattened and shortfall covered 100% by ADL (`Y' == Y`).
    FlatByAdl,
    /// Deficit remains uncovered after exhausting available waterfalls.
    Uncovered,
}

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
    /// Emitted closeout intents satisfy [`CloseoutTarget`] on the projected state.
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

/// Complete and closed set of side-effect-free intents emitted by `liquidation-rs` (ADR 0001 §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LiquidationIntent {
    /// Phase-1 mass cancel of all resting orders for `account`.
    CancelRestingOrders {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Target account identifier.
        account: u64,
    },
    /// Stage-2 non-credited collateral sale (e.g., spot `XYZ`).
    SubmitSpotCollateralSale {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Target account identifier.
        account: u64,
        /// Spot asset/instrument identifier.
        asset: u64,
        /// Whole lots to sell.
        qty_lots: u64,
        /// Minimum acceptable sell limit price in ticks.
        limit_ticks: u128,
    },
    /// Stage-3 forced derivative/position closeout order.
    SubmitCloseOrder {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Target account identifier.
        account: u64,
        /// Instrument identifier.
        instrument_id: u64,
        /// `true` for a sell close, `false` for a buy close.
        is_sell: bool,
        /// Whole lots to close.
        qty_lots: u64,
        /// Worst acceptable execution limit price in ticks.
        limit_ticks: u128,
        /// Order time-in-force.
        tif: CloseTimeInForce,
        /// Always `true` for forced closeouts.
        reduce_only: bool,
    },
    /// Stage-3 Dutch auction launch.
    StartAuction {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Target account identifier.
        account: u64,
        /// Host-assigned auction id.
        auction_id: u64,
        /// Starting reserve price in ticks.
        reserve_price_ticks: u128,
        /// Positive auction duration in nanoseconds.
        duration_ns: u64,
    },
    /// Complete an accepted Dutch auction.
    SettleAuction {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Liquidated account identifier.
        account: u64,
        /// Auction identifier.
        auction_id: u64,
        /// Winning bidder account identifier.
        bidder_account: u64,
        /// Clearing price in ticks.
        clearing_price_ticks: u128,
    },
    /// Abort or expire an unfilled Dutch auction.
    CancelAuction {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Target account identifier.
        account: u64,
        /// Auction identifier.
        auction_id: u64,
        /// Cancellation reason.
        reason: AuctionCancelReason,
    },
    /// Hand a distressed portfolio to a protocol backstop pool.
    TransferToBackstop {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Target account identifier.
        account: u64,
        /// Backstop pool identifier.
        backstop_pool_id: u64,
    },
    /// Reserve part of the free insurance fund balance for `account`.
    SetInsuranceEarmark {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Target account identifier.
        account: u64,
        /// Reserved quanta.
        amount: i128,
    },
    /// Release `account`'s insurance earmark upon draw or recovery.
    ReleaseInsuranceEarmark {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Target account identifier.
        account: u64,
    },
    /// Debit insurance fund and credit `account` (`Cause::InsuranceDraw`).
    DrawInsurance {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Target account identifier.
        account: u64,
        /// Drawn quanta.
        amount: i128,
    },
    /// Optional penalty/residual insurance inflow (disabled by default; never used in Xynthex v1).
    CreditInsurance {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Source account identifier.
        account: u64,
        /// Credited quanta.
        amount: i128,
        /// Inflow classification.
        source: InsuranceInflowSource,
    },
    /// Atomic CCP-settled auto-deleveraging (ADL) closeout leg.
    ExecuteAdlClose {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Bankrupt account identifier.
        bankrupt_account: u64,
        /// Selected counterparty account identifier.
        counterparty: u64,
        /// Instrument identifier.
        instrument_id: u64,
        /// Closed quantity in lots.
        qty_lots: u64,
        /// Bankrupt account's signed cash flow in quanta (rounded in its favor).
        bankrupt_cash_quanta: i128,
        /// Counterparty's signed cash flow in quanta (rounded half-to-even).
        counterparty_cash_quanta: i128,
        /// Whether this close executed at mark (`true` for bankrupt counterparties).
        at_mark: bool,
    },
    /// Up to 1 quantum/position CCP rounding top-up when ADL is fully allocated (`Y' == Y`).
    CcpAdlTopUp {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Bankrupt account identifier.
        bankrupt_account: u64,
        /// Top-up amount in quanta.
        amount: i128,
    },
    /// Socialized loss debit applied to a profitable survivor account.
    ApplySocializedHaircut {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Profitable account identifier.
        account: u64,
        /// Floored haircut amount debited in quanta.
        amount: i128,
        /// Remaining shortfall quanta routed to CCP/uncovered policy.
        ccp_residual: i128,
    },
    /// CCP-absorbed socialized-loss rounding residual emitted when every winner's floored
    /// haircut is `0` under `SocializedResidualPolicy::CcpAbsorbs`.
    CcpSocializedResidual {
        /// Deterministic per-plan intent id.
        intent_id: u64,
        /// Rounding residual absorbed by the CCP in quote quanta (`> 0`).
        amount: i128,
    },
}

/// Typed errors returned by `liquidation-rs`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LiquidationError {
    /// Division by zero in exact integer or rational arithmetic.
    #[error("division by zero")]
    DivisionByZero,
    /// Checked integer arithmetic overflowed representable bounds.
    #[error("arithmetic overflow")]
    ArithmeticOverflow,
    /// Invalid configuration or input parameters.
    #[error("invalid parameters: {0}")]
    InvalidParameters(&'static str),
    /// Timestamp decreased strictly below the previously observed monotonic timestamp.
    #[error("non-monotonic timestamp: prev={previous_ns}, now={now_ns}")]
    NonMonotonicTimestamp {
        /// Previous observed timestamp in nanoseconds.
        previous_ns: u64,
        /// Newly supplied timestamp in nanoseconds.
        now_ns: u64,
    },
    /// Plan preconditions no longer match the host's confirmed ledger state.
    #[error("stale plan: expected confirmed seq {expected_seq}, actual {actual_seq}")]
    StalePlan {
        /// Confirmed sequence captured in [`PlanHeader`].
        expected_seq: u64,
        /// Current authoritative confirmed sequence.
        actual_seq: u64,
    },
    /// Failure returned by a [`crate::traits::MarginModel`] implementation (propagated typed; never masked).
    #[error("margin model failure: {0}")]
    MarginModel(String),
    /// Bisection requested on a non-monotone interval or multi-leg portfolio when fallback search is disabled.
    #[error("non-monotone predicate does not permit bisection")]
    UnsupportedNonMonotone,
}

/// Computes a deterministic 64-bit word-wise digest of open position identifiers and quantities for [`PlanHeader`].
#[must_use]
pub fn position_digest(positions: &[PositionSnapshot]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;

    let mut hash = OFFSET_BASIS;
    for pos in positions {
        hash = (hash.rotate_left(5) ^ pos.instrument_id).wrapping_mul(PRIME);
        hash ^= hash >> 32;
        hash = (hash.rotate_left(5) ^ (pos.quantity_lots as u64)).wrapping_mul(PRIME);
        hash ^= hash >> 32;
    }
    // Avalanche upper bits across the full 64-bit word.
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash
}
