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
    /// Up to 1 quantum/position CCP rounding top-up: under `Adr0014` when ADL is fully allocated
    /// (`Y' == Y`), under `GenericProRata` when `CcpAbsorbs` pays the leftover of `Y'`.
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
