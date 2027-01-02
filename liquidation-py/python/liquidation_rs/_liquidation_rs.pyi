"""Type stubs for the native `liquidation_rs._liquidation_rs` extension."""

from typing import Callable, Mapping, Optional, Sequence, Union

__version__: str
MAX_SCHEDULE_STEPS: int

# ---------------------------------------------------------------------------
# Exceptions
# ---------------------------------------------------------------------------

class PlanPreconditionField:
    AccountId: PlanPreconditionField
    OpenOrders: PlanPreconditionField
    PositionDigest: PlanPreconditionField
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...
    def __repr__(self) -> str: ...
    def __str__(self) -> str: ...

class LiquidationRsError(Exception): ...
class DivisionByZeroError(LiquidationRsError): ...
class ArithmeticOverflowError(LiquidationRsError): ...
class InvalidParametersError(LiquidationRsError): ...

class NonMonotonicTimestampError(LiquidationRsError):
    previous_ns: int
    now_ns: int

class StalePlanError(LiquidationRsError):
    expected_seq: int
    actual_seq: int

class PlanPreconditionMismatchError(LiquidationRsError):
    field: PlanPreconditionField
    expected: int
    actual: int

class MarginModelError(LiquidationRsError): ...
class UnsupportedNonMonotoneError(LiquidationRsError): ...
class AnalyticsError(LiquidationRsError): ...
class InvalidImpactParamsError(AnalyticsError): ...
class InvalidHorizonError(AnalyticsError): ...
class InvalidDepthInputError(AnalyticsError): ...
class InvalidCascadeConfigError(AnalyticsError): ...
class NonFiniteResultError(AnalyticsError): ...

# ---------------------------------------------------------------------------
# Fieldless Enums
# ---------------------------------------------------------------------------

class AccountHealth:
    Healthy: AccountHealth
    ReduceOnly: AccountHealth
    Bankrupt: AccountHealth
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class MarginMode:
    Isolated: MarginMode
    Cross: MarginMode
    Portfolio: MarginMode
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CloseoutTarget:
    Maintenance: CloseoutTarget
    Initial: CloseoutTarget
    Flat: CloseoutTarget
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CloseoutOrdering:
    LargestMaintenance: CloseoutOrdering
    CashFirst: CloseoutOrdering
    LowestSlippage: CloseoutOrdering
    HighestDeltaRisk: CloseoutOrdering
    ProRata: CloseoutOrdering
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class DeficitResolution:
    InsuranceFund: DeficitResolution
    AutoDeleveraging: DeficitResolution
    SocializedLoss: DeficitResolution
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ReferencePriceMode:
    Index: ReferencePriceMode
    Mark: ReferencePriceMode
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CloseTimeInForce:
    Ioc: CloseTimeInForce
    Fok: CloseTimeInForce
    Gtc: CloseTimeInForce
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class AuctionCancelReason:
    Expired: AuctionCancelReason
    AccountRecovered: AuctionCancelReason
    HostAborted: AuctionCancelReason
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class InsuranceInflowSource:
    LiquidationPenalty: InsuranceInflowSource
    PositiveResidual: InsuranceInflowSource
    ExternalTopUp: InsuranceInflowSource
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class XynthexOutcome:
    Recovered: XynthexOutcome
    Open: XynthexOutcome
    ClosedCovered: XynthexOutcome
    ClosedByAdl: XynthexOutcome
    Uncovered: XynthexOutcome
    PlanUnavailable: XynthexOutcome
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CloseoutOutcome:
    Recovered: CloseoutOutcome
    TargetMet: CloseoutOutcome
    PartialCloseout: CloseoutOutcome
    BudgetExhausted: CloseoutOutcome
    UnsupportedNonMonotone: CloseoutOutcome
    MarksUnknown: CloseoutOutcome
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CloseOutcome:
    Recovered: CloseOutcome
    FlatCovered: CloseOutcome
    FlatByAdl: CloseOutcome
    Uncovered: CloseOutcome
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LeftoverQuantaPolicy:
    RemainUncovered: LeftoverQuantaPolicy
    CcpAbsorbs: LeftoverQuantaPolicy
    LargestRemainderByAccountId: LeftoverQuantaPolicy
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class RoundingMode:
    Floor: RoundingMode
    Up: RoundingMode
    Down: RoundingMode
    TowardZero: RoundingMode
    HalfToEven: RoundingMode
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LiquidationPhaseKind:
    Inactive: LiquidationPhaseKind
    MarginCall: LiquidationPhaseKind
    Active: LiquidationPhaseKind
    AuctionPending: LiquidationPhaseKind
    DeficitResolution: LiquidationPhaseKind
    Closed: LiquidationPhaseKind
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CloseoutPolicyKind:
    SteppedBookSweep: CloseoutPolicyKind
    FullFlatten: CloseoutPolicyKind
    ProRataPortfolio: CloseoutPolicyKind
    StartDutchAuction: CloseoutPolicyKind
    TransferToBackstop: CloseoutPolicyKind
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LiquidationPriceStatus:
    Found: LiquidationPriceStatus
    Unliquidatable: LiquidationPriceStatus
    InvalidParameters: LiquidationPriceStatus
    UnsupportedNonMonotone: LiquidationPriceStatus
    NoCrossingProven: LiquidationPriceStatus
    BudgetExhausted: LiquidationPriceStatus
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class DefaultWaterfallPolicy:
    XynthexAdr0014: DefaultWaterfallPolicy
    DrawFirst: DefaultWaterfallPolicy
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ResidualDecisionKind:
    Recovered: ResidualDecisionKind
    OpenNoDraw: ResidualDecisionKind
    Draw: ResidualDecisionKind
    RunAdl: ResidualDecisionKind
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class SocializedResidualPolicy:
    RemainUncovered: SocializedResidualPolicy
    CcpAbsorbs: SocializedResidualPolicy
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CcpWaterfallStage:
    DefaulterIm: CcpWaterfallStage
    DefaulterDf: CcpWaterfallStage
    CcpSitg: CcpWaterfallStage
    SurvivorsDfProRata: CcpWaterfallStage
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

# ---------------------------------------------------------------------------
# Intents (15 frozen structural-matchable subclasses)
# ---------------------------------------------------------------------------

class IntentKind:
    CancelRestingOrders: IntentKind
    SubmitSpotCollateralSale: IntentKind
    SubmitCloseOrder: IntentKind
    StartAuction: IntentKind
    SettleAuction: IntentKind
    CancelAuction: IntentKind
    TransferToBackstop: IntentKind
    SetInsuranceEarmark: IntentKind
    ReleaseInsuranceEarmark: IntentKind
    DrawInsurance: IntentKind
    CreditInsurance: IntentKind
    ExecuteAdlClose: IntentKind
    CcpAdlTopUp: IntentKind
    ApplySocializedHaircut: IntentKind
    CcpSocializedResidual: IntentKind
    def __int__(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LiquidationIntent:
    @property
    def kind(self) -> IntentKind: ...
    @property
    def intent_id(self) -> int: ...

class CancelRestingOrders(LiquidationIntent):
    __match_args__ = ("intent_id", "account")
    account: int
    def __init__(self, intent_id: int, account: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class SubmitSpotCollateralSale(LiquidationIntent):
    __match_args__ = ("intent_id", "account", "asset", "qty_lots", "limit_ticks")
    account: int
    asset: int
    qty_lots: int
    limit_ticks: int
    def __init__(
        self, intent_id: int, account: int, asset: int, qty_lots: int, limit_ticks: int
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class SubmitCloseOrder(LiquidationIntent):
    __match_args__ = (
        "intent_id",
        "account",
        "instrument_id",
        "is_sell",
        "qty_lots",
        "limit_ticks",
        "tif",
        "reduce_only",
    )
    account: int
    instrument_id: int
    is_sell: bool
    qty_lots: int
    limit_ticks: int
    tif: CloseTimeInForce
    reduce_only: bool
    def __init__(
        self,
        intent_id: int,
        account: int,
        instrument_id: int,
        is_sell: bool,
        qty_lots: int,
        limit_ticks: int,
        tif: CloseTimeInForce,
        reduce_only: bool,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class StartAuction(LiquidationIntent):
    __match_args__ = (
        "intent_id",
        "account",
        "auction_id",
        "reserve_price_ticks",
        "duration_ns",
    )
    account: int
    auction_id: int
    reserve_price_ticks: int
    duration_ns: int
    def __init__(
        self,
        intent_id: int,
        account: int,
        auction_id: int,
        reserve_price_ticks: int,
        duration_ns: int,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class SettleAuction(LiquidationIntent):
    __match_args__ = (
        "intent_id",
        "account",
        "auction_id",
        "bidder_account",
        "clearing_price_ticks",
    )
    account: int
    auction_id: int
    bidder_account: int
    clearing_price_ticks: int
    def __init__(
        self,
        intent_id: int,
        account: int,
        auction_id: int,
        bidder_account: int,
        clearing_price_ticks: int,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CancelAuction(LiquidationIntent):
    __match_args__ = ("intent_id", "account", "auction_id", "reason")
    account: int
    auction_id: int
    reason: AuctionCancelReason
    def __init__(
        self, intent_id: int, account: int, auction_id: int, reason: AuctionCancelReason
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class TransferToBackstop(LiquidationIntent):
    __match_args__ = ("intent_id", "account", "backstop_pool_id")
    account: int
    backstop_pool_id: int
    def __init__(self, intent_id: int, account: int, backstop_pool_id: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class SetInsuranceEarmark(LiquidationIntent):
    __match_args__ = ("intent_id", "account", "amount")
    account: int
    amount: int
    def __init__(self, intent_id: int, account: int, amount: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ReleaseInsuranceEarmark(LiquidationIntent):
    __match_args__ = ("intent_id", "account")
    account: int
    def __init__(self, intent_id: int, account: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class DrawInsurance(LiquidationIntent):
    __match_args__ = ("intent_id", "account", "amount")
    account: int
    amount: int
    def __init__(self, intent_id: int, account: int, amount: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CreditInsurance(LiquidationIntent):
    __match_args__ = ("intent_id", "account", "amount", "source")
    account: int
    amount: int
    source: InsuranceInflowSource
    def __init__(
        self, intent_id: int, account: int, amount: int, source: InsuranceInflowSource
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ExecuteAdlClose(LiquidationIntent):
    __match_args__ = (
        "intent_id",
        "bankrupt_account",
        "counterparty",
        "instrument_id",
        "qty_lots",
        "bankrupt_cash_quanta",
        "counterparty_cash_quanta",
        "at_mark",
    )
    bankrupt_account: int
    counterparty: int
    instrument_id: int
    qty_lots: int
    bankrupt_cash_quanta: int
    counterparty_cash_quanta: int
    at_mark: bool
    def __init__(
        self,
        intent_id: int,
        bankrupt_account: int,
        counterparty: int,
        instrument_id: int,
        qty_lots: int,
        bankrupt_cash_quanta: int,
        counterparty_cash_quanta: int,
        at_mark: bool,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CcpAdlTopUp(LiquidationIntent):
    __match_args__ = ("intent_id", "bankrupt_account", "amount")
    bankrupt_account: int
    amount: int
    def __init__(self, intent_id: int, bankrupt_account: int, amount: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class ApplySocializedHaircut(LiquidationIntent):
    __match_args__ = ("intent_id", "account", "amount", "ccp_residual")
    account: int
    amount: int
    ccp_residual: int
    def __init__(
        self, intent_id: int, account: int, amount: int, ccp_residual: int
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CcpSocializedResidual(LiquidationIntent):
    __match_args__ = ("intent_id", "amount")
    amount: int
    def __init__(self, intent_id: int, amount: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

# ---------------------------------------------------------------------------
# Core structs & functions
# ---------------------------------------------------------------------------

class AccountSnapshot:
    cash: int
    equity: int
    collateral: int
    initial_margin: int
    maintenance_margin: int
    marks_known: bool
    def __init__(
        self,
        cash: int,
        equity: int,
        collateral: int,
        initial_margin: int,
        maintenance_margin: int,
        marks_known: bool = True,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class PositionSnapshot:
    instrument_id: int
    quantity_lots: int
    mark_price_ticks: int
    index_price_ticks: int
    tick_size: int
    contract_num: int
    contract_den: int
    lot_size: int
    initial_margin: int
    maintenance_margin: int
    estimated_cash_release_per_lot: int
    delta_notional: int
    estimated_slippage_bps: int
    def __init__(
        self,
        instrument_id: int,
        quantity_lots: int,
        mark_price_ticks: int,
        index_price_ticks: int,
        tick_size: int,
        contract_num: int,
        contract_den: int,
        lot_size: int,
        initial_margin: int = 0,
        maintenance_margin: int = 0,
        estimated_cash_release_per_lot: int = 0,
        delta_notional: int = 0,
        estimated_slippage_bps: int = 0,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class InsuranceDraw:
    drawn: int
    remaining_shortfall: int
    def __init__(self, drawn: int, remaining_shortfall: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LiquidationPhase:
    Inactive: LiquidationPhase
    Active: LiquidationPhase
    DeficitResolution: LiquidationPhase
    kind: LiquidationPhaseKind
    since: Optional[int]
    deadline: Optional[int]
    auction_id: Optional[int]
    outcome: Optional[CloseOutcome]
    @staticmethod
    def MarginCall(since: int, deadline: int) -> LiquidationPhase: ...
    @staticmethod
    def AuctionPending(auction_id: int, deadline: int) -> LiquidationPhase: ...
    @staticmethod
    def Closed(outcome: CloseOutcome) -> LiquidationPhase: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class MarginCallConfig:
    grace_duration_ns: Optional[int]
    cure_target: CloseoutTarget
    hard_mm_bps: Optional[int]
    def __init__(
        self,
        grace_duration_ns: Optional[int] = None,
        cure_target: CloseoutTarget = ...,
        hard_mm_bps: Optional[int] = None,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LiquidationStateTracker:
    phase: LiquidationPhase
    last_health: Optional[AccountHealth]
    cure_target: CloseoutTarget
    def __init__(self, config: Optional[MarginCallConfig] = None) -> None: ...
    def on_snapshot(self, snapshot: AccountSnapshot, now_ns: int) -> LiquidationPhase: ...
    def on_snapshot_with_open_positions(
        self, snapshot: AccountSnapshot, now_ns: int, has_open_positions: bool
    ) -> LiquidationPhase: ...
    def on_auction_started(self, auction_id: int, deadline_ns: int) -> None: ...
    def on_closeout_result(
        self,
        outcome: CloseoutOutcome,
        has_open_positions_or_sellable: bool,
        has_deficit: bool,
    ) -> XynthexOutcome: ...
    def on_deficit_resolved(self, outcome: CloseOutcome) -> XynthexOutcome: ...

class LinearPositionParams:
    quantity_lots: int
    lot_size: int
    contract_num: int
    contract_den: int
    entry_price_ticks: int
    allocated_collateral: int
    maintenance_rate_num: int
    fee_rate_num: int
    rate_den: int
    tick_size: int
    def __init__(
        self,
        quantity_lots: int,
        lot_size: int,
        contract_num: int,
        contract_den: int,
        entry_price_ticks: int,
        allocated_collateral: int,
        maintenance_rate_num: int,
        fee_rate_num: int,
        rate_den: int,
        tick_size: int,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class InversePositionParams:
    notional_units: int
    entry_price_ticks: int
    is_long: bool
    coin_collateral_num: int
    coin_collateral_den: int
    maintenance_rate_num: int
    fee_rate_num: int
    rate_den: int
    tick_size: int
    def __init__(
        self,
        notional_units: int,
        entry_price_ticks: int,
        is_long: bool,
        coin_collateral_num: int,
        coin_collateral_den: int,
        maintenance_rate_num: int,
        fee_rate_num: int,
        rate_den: int,
        tick_size: int,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class OptionLiqParams:
    instrument_id: int
    is_call: bool
    index_lo_ticks: int
    index_hi_ticks: int
    tick_size: int
    taker_fee_num: int
    taker_fee_den: int
    max_search_evals: int
    def __init__(
        self,
        instrument_id: int,
        is_call: bool,
        index_lo_ticks: int,
        index_hi_ticks: int,
        tick_size: int,
        taker_fee_num: int,
        taker_fee_den: int,
        max_search_evals: int,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LiquidationPriceResult:
    Unliquidatable: LiquidationPriceResult
    UnsupportedNonMonotone: LiquidationPriceResult
    NoCrossingProven: LiquidationPriceResult
    BudgetExhausted: LiquidationPriceResult
    status: LiquidationPriceStatus
    price_ticks: Optional[int]
    error_message: Optional[str]
    is_found: bool
    is_unliquidatable: bool
    is_invalid_parameters: bool
    is_unsupported_non_monotone: bool
    is_no_crossing_proven: bool
    is_budget_exhausted: bool
    @staticmethod
    def Found(price_ticks: int) -> LiquidationPriceResult: ...
    def unwrap(self) -> int: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class LiquidityLevel:
    price_ticks: int
    qty_lots: int
    def __init__(self, price_ticks: int, qty_lots: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class BookLiquidity:
    def __init__(
        self,
        levels: Optional[Mapping[tuple[int, bool], Sequence[LiquidityLevel]]] = None,
    ) -> None: ...
    @staticmethod
    def from_sides(
        sell_levels: Optional[Mapping[int, Sequence[LiquidityLevel]]] = None,
        buy_levels: Optional[Mapping[int, Sequence[LiquidityLevel]]] = None,
    ) -> BookLiquidity: ...
    def levels(self, instrument_id: int, is_sell_close: bool) -> list[LiquidityLevel]: ...
    def __eq__(self, other: object) -> bool: ...

BookLiquidityInput = Union[
    BookLiquidity, Mapping[tuple[int, bool], Sequence[LiquidityLevel]]
]

class LinearInstrumentRates:
    im_rate_num: int
    mm_rate_num: int
    rate_den: int
    def __init__(self, im_rate_num: int, mm_rate_num: int, rate_den: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class PerPositionLinearModel:
    def __init__(
        self,
        entries: Union[
            Sequence[tuple[int, LinearInstrumentRates]],
            Mapping[int, LinearInstrumentRates],
        ],
        default_rates: LinearInstrumentRates,
    ) -> None: ...
    def rates_for(self, instrument_id: int) -> LinearInstrumentRates: ...
    def position_margin(self, pos: PositionSnapshot) -> tuple[int, int]: ...
    def position_maintenance_margin(self, pos: PositionSnapshot) -> int: ...
    def margin_for(self, positions: Sequence[PositionSnapshot]) -> tuple[int, int]: ...
    def __eq__(self, other: object) -> bool: ...

class PlanHeader:
    plan_id: int
    account_id: int
    expected_confirmed_seq: int
    expected_open_orders: int
    expected_position_digest: int
    def __init__(
        self,
        plan_id: int,
        account_id: int,
        expected_confirmed_seq: int,
        expected_open_orders: int,
        expected_position_digest: int,
    ) -> None: ...
    def validate_confirmed_seq(self, actual_confirmed_seq: int) -> None: ...
    def validate(
        self,
        actual_account_id: int,
        actual_confirmed_seq: int,
        actual_open_orders: int,
        actual_position_digest: int,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CollateralPriority:
    asset_id: int
    available_lots: int
    min_lot: int
    lot_size: int
    contract_num: int
    contract_den: int
    index_price_ticks: int
    mark_price_ticks: int
    tick_size: int
    credited_collateral_per_lot: int
    max_slippage_num: int
    max_slippage_den: int
    reference_mode: ReferencePriceMode
    def __init__(
        self,
        asset_id: int,
        available_lots: int,
        min_lot: int,
        lot_size: int,
        contract_num: int,
        contract_den: int,
        index_price_ticks: int,
        mark_price_ticks: int,
        tick_size: int,
        credited_collateral_per_lot: int = 0,
        max_slippage_num: int = 0,
        max_slippage_den: int = 1,
        reference_mode: ReferencePriceMode = ...,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class WaterfallSummary:
    net_cash_proceeds: int
    net_collateral_gain: int
    intents_emitted: int
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CloseoutPolicy:
    kind: CloseoutPolicyKind
    ordering: Optional[CloseoutOrdering]
    target: Optional[CloseoutTarget]
    non_monotone_grid_steps: Optional[int]
    auction_id: Optional[int]
    reserve_price_ticks: Optional[int]
    duration_ns: Optional[int]
    backstop_pool_id: Optional[int]
    @staticmethod
    def stepped_book_sweep(
        ordering: CloseoutOrdering, target: CloseoutTarget
    ) -> CloseoutPolicy: ...
    @staticmethod
    def full_flatten() -> CloseoutPolicy: ...
    @staticmethod
    def pro_rata_portfolio(
        target: CloseoutTarget, non_monotone_grid_steps: int = 0
    ) -> CloseoutPolicy: ...
    @staticmethod
    def start_dutch_auction(
        auction_id: int, reserve_price_ticks: int, duration_ns: int
    ) -> CloseoutPolicy: ...
    @staticmethod
    def transfer_to_backstop(backstop_pool_id: int) -> CloseoutPolicy: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CloseoutConfig:
    policy: CloseoutPolicy
    reference_mode: ReferencePriceMode
    max_slippage_num: int
    max_slippage_den: int
    max_levels: int
    taker_fee_num: int
    taker_fee_den: int
    max_search_evals: int
    allow_non_monotone_fallback: bool
    tif: CloseTimeInForce
    def __init__(
        self,
        policy: CloseoutPolicy,
        reference_mode: ReferencePriceMode = ...,
        max_slippage_num: int = 50,
        max_slippage_den: int = 10_000,
        max_levels: int = 32,
        taker_fee_num: int = 0,
        taker_fee_den: int = 10_000,
        max_search_evals: int = 64,
        allow_non_monotone_fallback: bool = False,
        tif: CloseTimeInForce = ...,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CloseoutPlan:
    header: PlanHeader
    outcome: CloseoutOutcome
    intents_count: int
    projected_cash: int
    projected_collateral: int
    projected_deficit: int
    projected_remaining_positions: int
    evals_used: int
    intents: list[LiquidationIntent]

class LiquidationScratch:
    intents_count: int
    def __init__(self) -> None: ...
    @staticmethod
    def with_capacity(
        positions_cap: int, intents_cap: int, accounts_cap: int
    ) -> LiquidationScratch: ...
    def clear(self) -> None: ...
    def intents(self) -> list[LiquidationIntent]: ...
    def due_accounts(self) -> list[int]: ...
    def pro_rata_levels_len(self) -> int: ...
    def pro_rata_levels_capacity(self) -> int: ...

class AdlPolicy:
    is_adr0014: bool
    is_generic_pro_rata: bool
    max_shift_num: int
    max_shift_den: int
    leftover_policy: Optional[LeftoverQuantaPolicy]
    @staticmethod
    def adr0014(max_shift_num: int, max_shift_den: int) -> AdlPolicy: ...
    @staticmethod
    def generic_pro_rata(
        max_shift_num: int,
        max_shift_den: int,
        leftover_policy: LeftoverQuantaPolicy = ...,
    ) -> AdlPolicy: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class Adr0014Ranking:
    def __init__(self) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CounterpartyCandidate:
    account_id: int
    position_lots: int
    mark_value_quanta: int
    basis_quanta: int
    upnl_quanta: int
    collateral_quanta: int
    equity_quanta: int
    margin_quanta: int
    in_liquidation: bool
    shortfall_x_quanta: int
    def __init__(
        self,
        account_id: int,
        position_lots: int,
        mark_value_quanta: int,
        basis_quanta: int,
        upnl_quanta: int,
        collateral_quanta: int,
        equity_quanta: int = 0,
        margin_quanta: int = 0,
        in_liquidation: bool = False,
        shortfall_x_quanta: int = 0,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class AdlInstrumentInput:
    instrument_id: int
    bankrupt_qty_lots: int
    mark_price_ticks: int
    lot_size: int
    contract_num: int
    contract_den: int
    is_option: bool
    candidates: list[CounterpartyCandidate]
    def __init__(
        self,
        instrument_id: int,
        bankrupt_qty_lots: int,
        mark_price_ticks: int,
        lot_size: int,
        contract_num: int,
        contract_den: int,
        is_option: bool = False,
        candidates: Sequence[CounterpartyCandidate] = (),
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class AdlRecord:
    y_requested: int
    y_s: int
    y_prime: int
    n_all: int
    n_shifted: int
    theoretical_unallocated: int
    expected_confirmed_residual: int
    # Total shift recorded as assigned.
    #
    # Under `Adr0014` it is the sum of the counterparty-side shifts of the flows not closed at mark and
    # does NOT include `ccp_top_up`. Under `GenericProRata` it is the sum of the flow shifts plus
    # `ccp_top_up`, which only `LeftoverQuantaPolicy.CcpAbsorbs` can make non-zero.
    #
    # Do not add `ccp_top_up` to it: under `GenericProRata` that counts the top-up twice. The amount
    # covered, CCP top-up included, is `y_requested - remaining_uncovered` under every policy.
    actual_assigned: int
    # Part of `y_requested` left uncovered after the flows and after `ccp_top_up`.
    #
    # Always equal to `expected_confirmed_residual`. Under `Adr0014` it derives from the bankrupt-side
    # cash and can differ from `y_requested - actual_assigned`. Under `GenericProRata` it is
    # `y_requested - actual_assigned`. Do not subtract `ccp_top_up` from it.
    remaining_uncovered: int
    ccp_rounding_residual: int
    # Amount of the emitted `CcpAdlTopUp` intent (`0` when none is emitted).
    #
    # Under `Adr0014` it is paid only when `y_prime == y_requested` and is not included in
    # `actual_assigned`. Under `GenericProRata` it is non-zero only with
    # `LeftoverQuantaPolicy.CcpAbsorbs`, also when `y_prime < y_requested`, and is already included in
    # `actual_assigned`.
    ccp_top_up: int
    max_shift_clamped: Optional[bool]
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class AdlPlan:
    header: PlanHeader
    record: AdlRecord
    intents_count: int
    intents: list[LiquidationIntent]

def assess_health(
    snapshot: AccountSnapshot, previous: Optional[AccountHealth] = None
) -> AccountHealth: ...
def compute_insurance_draw(shortfall: int, available_fund: int) -> InsuranceDraw: ...
def position_digest(positions: Sequence[PositionSnapshot]) -> int: ...
def mul_div_i128(
    a: int, b: int, d: int, mode: RoundingMode = ...
) -> int: ...
def linear_liquidation_price(params: LinearPositionParams) -> LiquidationPriceResult: ...
def linear_bankruptcy_price(params: LinearPositionParams) -> LiquidationPriceResult: ...
def linear_liquidation_price_cross(
    params: LinearPositionParams, available_cross_buffer: int
) -> LiquidationPriceResult: ...
def linear_liquidation_price_cross_ceteris_paribus(
    params: LinearPositionParams, account_collateral: int, other_positions_mm: int
) -> LiquidationPriceResult: ...
def inverse_liquidation_price(params: InversePositionParams) -> LiquidationPriceResult: ...
def inverse_bankruptcy_price(params: InversePositionParams) -> LiquidationPriceResult: ...
def option_liquidation_price(
    model: PerPositionLinearModel,
    snapshot: AccountSnapshot,
    positions: Sequence[PositionSnapshot],
    params: OptionLiqParams,
    is_underwater_at_index: Callable[[int], bool],
) -> LiquidationPriceResult: ...
def plan_batch(
    due_accounts: Sequence[int],
    start_intent_id: int = 1,
    scratch: Optional[LiquidationScratch] = None,
) -> tuple[list[int], list[LiquidationIntent]]: ...
def plan_collateral_waterfall(
    account_id: int,
    priorities: Sequence[CollateralPriority],
    book: BookLiquidityInput,
    initial_mm_shortfall: int,
    initial_cash_shortfall: int,
    max_levels: int,
    taker_fee_num: int,
    taker_fee_den: int,
    next_intent_id: int = 1,
) -> tuple[WaterfallSummary, int, list[LiquidationIntent]]: ...
def plan_closeout(
    plan_id: int,
    account_id: int,
    confirmed_seq: int,
    open_orders_count: int,
    snapshot: AccountSnapshot,
    previous_health: Optional[AccountHealth],
    positions: Sequence[PositionSnapshot],
    collateral_priorities: Sequence[CollateralPriority],
    config: CloseoutConfig,
    model: PerPositionLinearModel,
    book: BookLiquidityInput,
    scratch: Optional[LiquidationScratch] = None,
) -> CloseoutPlan: ...
def plan_closeout_for_phase(
    plan_id: int,
    account_id: int,
    confirmed_seq: int,
    open_orders_count: int,
    snapshot: AccountSnapshot,
    previous_health: Optional[AccountHealth],
    phase: LiquidationPhase,
    positions: Sequence[PositionSnapshot],
    collateral_priorities: Sequence[CollateralPriority],
    config: CloseoutConfig,
    model: PerPositionLinearModel,
    book: BookLiquidityInput,
    scratch: Optional[LiquidationScratch] = None,
) -> CloseoutPlan: ...
def plan_adl(
    plan_id: int,
    bankrupt_account: int,
    confirmed_seq: int,
    open_orders_count: int,
    positions_for_digest: Sequence[PositionSnapshot],
    y_requested: int,
    instruments: Sequence[AdlInstrumentInput],
    policy: AdlPolicy,
    ranking: Optional[Adr0014Ranking] = None,
    scratch: Optional[LiquidationScratch] = None,
) -> AdlPlan: ...

# ---------------------------------------------------------------------------
# Backstop
# ---------------------------------------------------------------------------

class InsuranceFundConfig:
    allow_penalty_inflows: bool
    def __init__(self, allow_penalty_inflows: bool = False) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class InsuranceFund:
    balance: int
    hash_seed: int
    def __init__(
        self,
        initial_balance: int,
        config: Optional[InsuranceFundConfig] = None,
        capacity: int = 0,
        hash_seed: int = 0,
    ) -> None: ...
    @staticmethod
    def with_capacity(initial_balance: int, capacity: int) -> InsuranceFund: ...
    @staticmethod
    def with_config_and_capacity(
        initial_balance: int, config: InsuranceFundConfig, capacity: int
    ) -> InsuranceFund: ...
    @staticmethod
    def with_hash_seed(
        initial_balance: int, capacity: int, hash_seed: int
    ) -> InsuranceFund: ...
    @staticmethod
    def with_config_capacity_and_seed(
        initial_balance: int,
        config: InsuranceFundConfig,
        capacity: int,
        hash_seed: int,
    ) -> InsuranceFund: ...
    def earmark_of(self, account: int) -> int: ...
    def free_balance_for(self, account: int) -> int: ...
    def set_earmark(
        self, account: int, amount: int, intent_id: int
    ) -> SetInsuranceEarmark: ...
    def release_earmark(
        self, account: int, intent_id: int
    ) -> Optional[ReleaseInsuranceEarmark]: ...
    def apply_draw(
        self, account: int, shortfall: int, intent_id: int
    ) -> tuple[InsuranceDraw, Optional[LiquidationIntent]]: ...
    def credit_inflow(
        self,
        account: int,
        amount: int,
        source: InsuranceInflowSource,
        intent_id: int,
    ) -> Optional[CreditInsurance]: ...
    def __eq__(self, other: object) -> bool: ...

class ResidualDecision:
    Recovered: ResidualDecision
    OpenNoDraw: ResidualDecision
    kind: ResidualDecisionKind
    amount: Optional[int]
    y: Optional[int]
    postpone_draw_if_sellable: Optional[bool]
    insurance_draw_after_adl: Optional[int]
    @staticmethod
    def Draw(amount: int) -> ResidualDecision: ...
    @staticmethod
    def RunAdl(
        y: int, postpone_draw_if_sellable: bool, insurance_draw_after_adl: int
    ) -> ResidualDecision: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class DutchAuctionConfig:
    auction_id: int
    account: int
    start_ts_ns: int
    duration_ns: int
    start_discount_bps: int
    max_discount_bps: int
    tick_size: int
    is_sell: bool
    def __init__(
        self,
        auction_id: int,
        account: int,
        start_ts_ns: int,
        duration_ns: int,
        start_discount_bps: int,
        max_discount_bps: int,
        tick_size: int,
        is_sell: bool,
    ) -> None: ...
    def validate(self) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class PenaltySplitConfig:
    liquidator_bps: int
    insurance_bps: int
    venue_bps: int
    insurance_inflows_enabled: bool
    def __init__(
        self,
        liquidator_bps: int,
        insurance_bps: int,
        venue_bps: int,
        insurance_inflows_enabled: bool,
    ) -> None: ...
    def validate(self) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class PenaltySplit:
    total_penalty_quanta: int
    liquidator_quanta: int
    insurance_quanta: int
    venue_quanta: int
    def __eq__(self, other: object) -> bool: ...

class ProfitableAccount:
    account_id: int
    profit_quanta: int
    def __init__(self, account_id: int, profit_quanta: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class SocializedLossSummary:
    y_requested: int
    actual_collected: int
    rounding_residual: int
    ccp_absorbed: int
    remaining_uncovered: int
    intents_emitted: int
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class SurvivorDfMember:
    account_id: int
    contribution_quanta: int
    def __init__(self, account_id: int, contribution_quanta: int) -> None: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class CcpWaterfallResult:
    defaulter_im_drawn: int
    defaulter_df_drawn: int
    ccp_sitg_drawn: int
    survivors_df_drawn: int
    remaining_uncovered: int
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

def decide_residual(
    health: AccountHealth,
    shortfall_x: int,
    free_insurance: int,
    has_positions: bool,
    has_sellable_collateral: bool,
    policy: DefaultWaterfallPolicy = ...,
) -> ResidualDecision: ...
def dutch_auction_discount_bps(config: DutchAuctionConfig, now_ts_ns: int) -> int: ...
def dutch_auction_clearing_price(
    config: DutchAuctionConfig, mark_price_ticks: int, now_ts_ns: int
) -> int: ...
def settle_auction_bid(
    config: DutchAuctionConfig,
    intent_id: int,
    bidder_account: int,
    mark_price_ticks: int,
    now_ts_ns: int,
) -> SettleAuction: ...
def cancel_auction_intent(
    config: DutchAuctionConfig, intent_id: int, reason: AuctionCancelReason
) -> CancelAuction: ...
def split_liquidation_penalty(
    total_penalty_quanta: int, config: PenaltySplitConfig
) -> PenaltySplit: ...
def plan_socialized_loss(
    y_deficit: int,
    winners: Sequence[ProfitableAccount],
    residual_policy: SocializedResidualPolicy = ...,
    next_intent_id: int = 1,
) -> tuple[SocializedLossSummary, int, list[LiquidationIntent]]: ...
def evaluate_ccp_waterfall(
    deficit: int,
    defaulter_im: int,
    defaulter_df: int,
    ccp_sitg: int,
    survivors: Sequence[SurvivorDfMember],
) -> tuple[CcpWaterfallResult, list[tuple[int, int]]]: ...

# ---------------------------------------------------------------------------
# Analytics
# ---------------------------------------------------------------------------

class AlmgrenChrissParams:
    total_shares: float
    total_horizon_secs: float
    steps: int
    permanent_impact_gamma: float
    temporary_impact_eta: float
    half_spread_epsilon: float
    volatility_sigma: float
    risk_aversion_lambda: float
    def __init__(
        self,
        total_shares: float,
        total_horizon_secs: float,
        steps: int,
        permanent_impact_gamma: float,
        temporary_impact_eta: float,
        half_spread_epsilon: float,
        volatility_sigma: float,
        risk_aversion_lambda: float,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class TradeSlice:
    step_index: int
    t_offset: float
    qty: float
    remaining_qty: float
    expected_impact_cost: float
    def __eq__(self, other: object) -> bool: ...

class OptimalSchedule:
    slices: list[TradeSlice]
    tau_secs: float
    eta_tilde: float
    kappa: float
    half_life: Optional[float]
    expected_shortfall: float
    shortfall_variance: float
    def __eq__(self, other: object) -> bool: ...

class SimulatedAccount:
    account_id: int
    initial_cash: float
    position_qty: float
    entry_price: float
    initial_margin_rate: float
    maintenance_margin_rate: float
    def __init__(
        self,
        account_id: int,
        initial_cash: float,
        position_qty: float,
        entry_price: float,
        initial_margin_rate: float,
        maintenance_margin_rate: float,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class BookDepthModel:
    bid_levels: list[LiquidityLevel]
    ask_levels: list[LiquidityLevel]
    tick_scale: float
    lot_scale: float
    replenishment_rate: float
    def __init__(
        self,
        bid_levels: Sequence[LiquidityLevel],
        ask_levels: Sequence[LiquidityLevel],
        tick_scale: float,
        lot_scale: float,
        replenishment_rate: float,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class CascadeConfig:
    initial_mark_price: float
    initial_shock_pct: float
    permanent_impact_gamma: float
    max_unfilled_slippage_pct: float
    closeout_fee_rate: float
    initial_insurance_fund: float
    max_rounds: int
    def __init__(
        self,
        initial_mark_price: float,
        initial_shock_pct: float,
        permanent_impact_gamma: float,
        max_unfilled_slippage_pct: float,
        closeout_fee_rate: float,
        initial_insurance_fund: float,
        max_rounds: int,
    ) -> None: ...
    def __eq__(self, other: object) -> bool: ...

class CascadeRoundSummary:
    round: int
    mark_price: float
    newly_liquidated: int
    closeout_notional: float
    signed_net_flow: float
    insurance_draw: float
    adl_shortfall: float
    endogenous_price_delta: float
    def __eq__(self, other: object) -> bool: ...

class CascadeReport:
    terminal_price: float
    total_endogenous_slippage_pct: float
    accounts_liquidated: int
    total_closeout_notional: float
    peak_insurance_draw: float
    remaining_insurance_fund: float
    insurance_exhausted: bool
    total_adl_shortfall: float
    rounds_to_converge: int
    per_round_trace: list[CascadeRoundSummary]
    def __eq__(self, other: object) -> bool: ...

def compute_optimal_schedule(params: AlmgrenChrissParams) -> OptimalSchedule: ...
def calibrate_temporary_impact_eta(
    levels: Sequence[LiquidityLevel], reference_price: float, is_sell: bool
) -> float: ...
def simulate_cascade(
    accounts: Sequence[SimulatedAccount],
    book: BookDepthModel,
    config: CascadeConfig,
) -> CascadeReport: ...
def _test_raise_analytics_core(kind: str) -> None: ...
