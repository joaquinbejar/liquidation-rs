package liquidation

/*
#include "liquidation.h"
*/
import "C"

import (
	"fmt"
	"math"
	"math/big"
)

// U128 is a zero-allocation unsigned 128-bit integer (`Lo + Hi * 2^64`).
type U128 struct {
	Lo uint64
	Hi uint64
}

// U128FromUint64 constructs a U128 from a uint64.
func U128FromUint64(v uint64) U128 {
	return U128{Lo: v, Hi: 0}
}

// FromUint64 constructs a U128 from a uint64.
func FromUint64(v uint64) U128 {
	return U128{Lo: v, Hi: 0}
}

// U128FromParts constructs a U128 from low and high 64-bit limbs.
func U128FromParts(lo, hi uint64) U128 {
	return U128{Lo: lo, Hi: hi}
}

// U128FromBigInt converts a non-negative *big.Int in [0, 2^128 - 1] to U128.
func U128FromBigInt(v *big.Int) (U128, error) {
	if v == nil || v.Sign() < 0 || v.BitLen() > 128 {
		return U128{}, fmt.Errorf("%w: big.Int out of U128 range", ErrInvalidParameters)
	}
	lo := v.Uint64()
	hi := new(big.Int).Rsh(v, 64).Uint64()
	return U128{Lo: lo, Hi: hi}, nil
}

// ToBigInt returns the exact mathematical value as a *big.Int.
func (u U128) ToBigInt() *big.Int {
	hi := new(big.Int).SetUint64(u.Hi)
	hi.Lsh(hi, 64)
	lo := new(big.Int).SetUint64(u.Lo)
	return hi.Or(hi, lo)
}

// Uint64 returns the uint64 value and true if u fits in uint64.
func (u U128) Uint64() (uint64, bool) {
	if u.Hi != 0 {
		return 0, false
	}
	return u.Lo, true
}

// IsZero reports whether u equals zero.
func (u U128) IsZero() bool {
	return u.Lo == 0 && u.Hi == 0
}

// String formats u in base 10.
func (u U128) String() string {
	if u.Hi == 0 {
		return fmt.Sprintf("%d", u.Lo)
	}
	return u.ToBigInt().String()
}

// I128 is a zero-allocation two's-complement signed 128-bit integer (`Lo + Hi * 2^64`).
type I128 struct {
	Lo uint64
	Hi int64
}

var (
	twoPow128  = new(big.Int).Lsh(big.NewInt(1), 128)
	i128MinBig = new(big.Int).Neg(new(big.Int).Lsh(big.NewInt(1), 127))
	i128MaxBig = new(big.Int).Sub(new(big.Int).Lsh(big.NewInt(1), 127), big.NewInt(1))
)

// I128FromInt64 constructs an I128 from an int64.
func I128FromInt64(v int64) I128 {
	hi := int64(0)
	if v < 0 {
		hi = -1
	}
	return I128{Lo: uint64(v), Hi: hi}
}

// FromInt64 constructs an I128 from an int64.
func FromInt64(v int64) I128 {
	return I128FromInt64(v)
}

// I128FromParts constructs an I128 from low uint64 and high signed int64 limbs.
func I128FromParts(lo uint64, hi int64) I128 {
	return I128{Lo: lo, Hi: hi}
}

// I128FromBigInt converts a *big.Int in [-2^127, 2^127 - 1] to two's-complement I128.
func I128FromBigInt(v *big.Int) (I128, error) {
	if v == nil || v.Cmp(i128MinBig) < 0 || v.Cmp(i128MaxBig) > 0 {
		return I128{}, fmt.Errorf("%w: big.Int out of I128 range", ErrInvalidParameters)
	}
	if v.Sign() >= 0 {
		lo := v.Uint64()
		hi := int64(new(big.Int).Rsh(v, 64).Uint64())
		return I128{Lo: lo, Hi: hi}, nil
	}
	u := new(big.Int).Add(twoPow128, v)
	lo := u.Uint64()
	hi := int64(new(big.Int).Rsh(u, 64).Uint64())
	return I128{Lo: lo, Hi: hi}, nil
}

// ToBigInt returns the exact signed mathematical value as a *big.Int.
func (x I128) ToBigInt() *big.Int {
	res := new(big.Int).SetInt64(x.Hi)
	res.Lsh(res, 64)
	lo := new(big.Int).SetUint64(x.Lo)
	return res.Add(res, lo)
}

// Int64 returns the int64 value and true if x fits in int64.
func (x I128) Int64() (int64, bool) {
	const signBit = uint64(1) << 63
	if x.Hi == 0 && x.Lo < signBit {
		return int64(x.Lo), true
	}
	if x.Hi == -1 && x.Lo >= signBit {
		return int64(x.Lo), true
	}
	return 0, false
}

// IsZero reports whether x equals zero.
func (x I128) IsZero() bool {
	return x.Lo == 0 && x.Hi == 0
}

// IsNegative reports whether x is strictly negative.
func (x I128) IsNegative() bool {
	return x.Hi < 0
}

// String formats x in base 10.
func (x I128) String() string {
	if v, ok := x.Int64(); ok {
		return fmt.Sprintf("%d", v)
	}
	return x.ToBigInt().String()
}

func u128ToC(u U128) C.liq_u128_t {
	return C.liq_u128_t{lo: C.uint64_t(u.Lo), hi: C.uint64_t(u.Hi)}
}

func u128FromC(u C.liq_u128_t) U128 {
	return U128{Lo: uint64(u.lo), Hi: uint64(u.hi)}
}

func i128ToC(x I128) C.liq_i128_t {
	return C.liq_i128_t{lo: C.uint64_t(x.Lo), hi: C.int64_t(x.Hi)}
}

func i128FromC(x C.liq_i128_t) I128 {
	return I128{Lo: uint64(x.lo), Hi: int64(x.hi)}
}

func boolToU8(b bool) C.uint8_t {
	if b {
		return 1
	}
	return 0
}

// ---- Enums ----

// PreconditionField identifies which PlanHeader precondition failed validation.
type PreconditionField uint32

const (
	PreconditionNone           PreconditionField = C.LIQ_PRECONDITION_NONE
	PreconditionAccountID      PreconditionField = C.LIQ_PRECONDITION_ACCOUNT_ID
	PreconditionOpenOrders     PreconditionField = C.LIQ_PRECONDITION_OPEN_ORDERS
	PreconditionPositionDigest PreconditionField = C.LIQ_PRECONDITION_POSITION_DIGEST
)

// IntentKind identifies the variant of a LiquidationIntent.
type IntentKind uint32

const (
	IntentCancelRestingOrders      IntentKind = C.LIQ_INTENT_CANCEL_RESTING_ORDERS
	IntentSubmitSpotCollateralSale IntentKind = C.LIQ_INTENT_SUBMIT_SPOT_COLLATERAL_SALE
	IntentSubmitCloseOrder         IntentKind = C.LIQ_INTENT_SUBMIT_CLOSE_ORDER
	IntentStartAuction             IntentKind = C.LIQ_INTENT_START_AUCTION
	IntentSettleAuction            IntentKind = C.LIQ_INTENT_SETTLE_AUCTION
	IntentCancelAuction            IntentKind = C.LIQ_INTENT_CANCEL_AUCTION
	IntentTransferToBackstop       IntentKind = C.LIQ_INTENT_TRANSFER_TO_BACKSTOP
	IntentSetInsuranceEarmark      IntentKind = C.LIQ_INTENT_SET_INSURANCE_EARMARK
	IntentReleaseInsuranceEarmark  IntentKind = C.LIQ_INTENT_RELEASE_INSURANCE_EARMARK
	IntentDrawInsurance            IntentKind = C.LIQ_INTENT_DRAW_INSURANCE
	IntentCreditInsurance          IntentKind = C.LIQ_INTENT_CREDIT_INSURANCE
	IntentExecuteAdlClose          IntentKind = C.LIQ_INTENT_EXECUTE_ADL_CLOSE
	IntentCcpAdlTopUp              IntentKind = C.LIQ_INTENT_CCP_ADL_TOP_UP
	IntentApplySocializedHaircut   IntentKind = C.LIQ_INTENT_APPLY_SOCIALIZED_HAIRCUT
	IntentCcpSocializedResidual    IntentKind = C.LIQ_INTENT_CCP_SOCIALIZED_RESIDUAL
)

// CloseTIF specifies the time-in-force qualifier on closeout orders.
type CloseTIF uint32

const (
	CloseTIFIOC CloseTIF = C.LIQ_CLOSE_TIF_IOC
	CloseTIFFOK CloseTIF = C.LIQ_CLOSE_TIF_FOK
	CloseTIFGTC CloseTIF = C.LIQ_CLOSE_TIF_GTC
)

// AuctionCancelReason specifies why a Dutch auction was cancelled.
type AuctionCancelReason uint32

const (
	AuctionCancelExpired          AuctionCancelReason = C.LIQ_AUCTION_CANCEL_EXPIRED
	AuctionCancelAccountRecovered AuctionCancelReason = C.LIQ_AUCTION_CANCEL_ACCOUNT_RECOVERED
	AuctionCancelHostAborted      AuctionCancelReason = C.LIQ_AUCTION_CANCEL_HOST_ABORTED
)

// InsuranceInflowSource tags an optional inflow credited to the insurance fund.
type InsuranceInflowSource uint32

const (
	InsuranceInflowLiquidationPenalty InsuranceInflowSource = C.LIQ_INSURANCE_INFLOW_LIQUIDATION_PENALTY
	InsuranceInflowPositiveResidual   InsuranceInflowSource = C.LIQ_INSURANCE_INFLOW_POSITIVE_RESIDUAL
	InsuranceInflowExternalTopUp      InsuranceInflowSource = C.LIQ_INSURANCE_INFLOW_EXTERNAL_TOP_UP
)

// AccountHealth classifies an account's margin state.
type AccountHealth uint32

const (
	HealthHealthy    AccountHealth = C.LIQ_HEALTH_HEALTHY
	HealthReduceOnly AccountHealth = C.LIQ_HEALTH_REDUCE_ONLY
	HealthBankrupt   AccountHealth = C.LIQ_HEALTH_BANKRUPT
)

// ReferencePriceMode selects index or mark price for slippage bands.
type ReferencePriceMode uint32

const (
	RefPriceIndex ReferencePriceMode = C.LIQ_REF_PRICE_INDEX
	RefPriceMark  ReferencePriceMode = C.LIQ_REF_PRICE_MARK
)

// CloseoutTarget specifies the target health condition where closeout stops.
type CloseoutTarget uint32

const (
	CloseoutTargetMaintenance CloseoutTarget = C.LIQ_CLOSEOUT_TARGET_MAINTENANCE
	CloseoutTargetInitial     CloseoutTarget = C.LIQ_CLOSEOUT_TARGET_INITIAL
	CloseoutTargetFlat        CloseoutTarget = C.LIQ_CLOSEOUT_TARGET_FLAT
)

// CloseoutOrdering selects position ranking for stepped closeout.
type CloseoutOrdering uint32

const (
	CloseoutOrderLargestMaintenance CloseoutOrdering = C.LIQ_CLOSEOUT_ORDER_LARGEST_MAINTENANCE
	CloseoutOrderCashFirst          CloseoutOrdering = C.LIQ_CLOSEOUT_ORDER_CASH_FIRST
	CloseoutOrderLowestSlippage     CloseoutOrdering = C.LIQ_CLOSEOUT_ORDER_LOWEST_SLIPPAGE
	CloseoutOrderHighestDeltaRisk   CloseoutOrdering = C.LIQ_CLOSEOUT_ORDER_HIGHEST_DELTA_RISK
	CloseoutOrderProRata            CloseoutOrdering = C.LIQ_CLOSEOUT_ORDER_PRO_RATA
)

// CloseoutPolicyKind selects the Stage-3 closeout strategy.
type CloseoutPolicyKind uint32

const (
	CloseoutPolicySteppedBookSweep   CloseoutPolicyKind = C.LIQ_CLOSEOUT_POLICY_STEPPED_BOOK_SWEEP
	CloseoutPolicyFullFlatten        CloseoutPolicyKind = C.LIQ_CLOSEOUT_POLICY_FULL_FLATTEN
	CloseoutPolicyProRataPortfolio   CloseoutPolicyKind = C.LIQ_CLOSEOUT_POLICY_PRO_RATA_PORTFOLIO
	CloseoutPolicyStartDutchAuction  CloseoutPolicyKind = C.LIQ_CLOSEOUT_POLICY_START_DUTCH_AUCTION
	CloseoutPolicyTransferToBackstop CloseoutPolicyKind = C.LIQ_CLOSEOUT_POLICY_TRANSFER_TO_BACKSTOP
)

// CloseoutOutcome reports the projected outcome of a Stage 2/3 closeout plan.
type CloseoutOutcome uint32

const (
	CloseoutOutcomeRecovered              CloseoutOutcome = C.LIQ_CLOSEOUT_OUTCOME_RECOVERED
	CloseoutOutcomeTargetMet              CloseoutOutcome = C.LIQ_CLOSEOUT_OUTCOME_TARGET_MET
	CloseoutOutcomePartialCloseout        CloseoutOutcome = C.LIQ_CLOSEOUT_OUTCOME_PARTIAL_CLOSEOUT
	CloseoutOutcomeBudgetExhausted        CloseoutOutcome = C.LIQ_CLOSEOUT_OUTCOME_BUDGET_EXHAUSTED
	CloseoutOutcomeUnsupportedNonMonotone CloseoutOutcome = C.LIQ_CLOSEOUT_OUTCOME_UNSUPPORTED_NON_MONOTONE
	CloseoutOutcomeMarksUnknown           CloseoutOutcome = C.LIQ_CLOSEOUT_OUTCOME_MARKS_UNKNOWN
)

// XynthexOutcome reports the canonical ADR 0014 liquidation outcome.
type XynthexOutcome uint32

const (
	XynthexOutcomeRecovered       XynthexOutcome = C.LIQ_XYNTHEX_OUTCOME_RECOVERED
	XynthexOutcomeOpen            XynthexOutcome = C.LIQ_XYNTHEX_OUTCOME_OPEN
	XynthexOutcomeClosedCovered   XynthexOutcome = C.LIQ_XYNTHEX_OUTCOME_CLOSED_COVERED
	XynthexOutcomeClosedByADL     XynthexOutcome = C.LIQ_XYNTHEX_OUTCOME_CLOSED_BY_ADL
	XynthexOutcomeUncovered       XynthexOutcome = C.LIQ_XYNTHEX_OUTCOME_UNCOVERED
	XynthexOutcomePlanUnavailable XynthexOutcome = C.LIQ_XYNTHEX_OUTCOME_PLAN_UNAVAILABLE
)

// PhaseKind identifies the operational state of StateTracker.
type PhaseKind uint32

const (
	PhaseInactive          PhaseKind = C.LIQ_PHASE_INACTIVE
	PhaseMarginCall        PhaseKind = C.LIQ_PHASE_MARGIN_CALL
	PhaseActive            PhaseKind = C.LIQ_PHASE_ACTIVE
	PhaseAuctionPending    PhaseKind = C.LIQ_PHASE_AUCTION_PENDING
	PhaseDeficitResolution PhaseKind = C.LIQ_PHASE_DEFICIT_RESOLUTION
	PhaseClosed            PhaseKind = C.LIQ_PHASE_CLOSED
)

// CloseOutcome identifies the terminal result inside PhaseClosed.
type CloseOutcome uint32

const (
	CloseOutcomeRecovered   CloseOutcome = C.LIQ_CLOSE_OUTCOME_RECOVERED
	CloseOutcomeFlatCovered CloseOutcome = C.LIQ_CLOSE_OUTCOME_FLAT_COVERED
	CloseOutcomeFlatByADL   CloseOutcome = C.LIQ_CLOSE_OUTCOME_FLAT_BY_ADL
	CloseOutcomeUncovered   CloseOutcome = C.LIQ_CLOSE_OUTCOME_UNCOVERED
)

// PriceResultKind classifies a liquidation/bankruptcy price computation result.
type PriceResultKind uint32

const (
	PriceFound                  PriceResultKind = C.LIQ_PRICE_FOUND
	PriceUnliquidatable         PriceResultKind = C.LIQ_PRICE_UNLIQUIDATABLE
	PriceInvalidParameters      PriceResultKind = C.LIQ_PRICE_INVALID_PARAMETERS
	PriceUnsupportedNonMonotone PriceResultKind = C.LIQ_PRICE_UNSUPPORTED_NON_MONOTONE
	PriceNoCrossingProven       PriceResultKind = C.LIQ_PRICE_NO_CROSSING_PROVEN
	PriceBudgetExhausted        PriceResultKind = C.LIQ_PRICE_BUDGET_EXHAUSTED
)

// ADLPolicyKind selects the ADL allocation and cash-flow policy.
type ADLPolicyKind uint32

const (
	ADLPolicyADR0014        ADLPolicyKind = C.LIQ_ADL_POLICY_ADR0014
	ADLPolicyGenericProRata ADLPolicyKind = C.LIQ_ADL_POLICY_GENERIC_PRO_RATA
)

// LeftoverQuantaPolicy specifies how rounding quanta are resolved under ADLPolicyGenericProRata.
type LeftoverQuantaPolicy uint32

const (
	LeftoverRemainUncovered             LeftoverQuantaPolicy = C.LIQ_LEFTOVER_REMAIN_UNCOVERED
	LeftoverCcpAbsorbs                  LeftoverQuantaPolicy = C.LIQ_LEFTOVER_CCP_ABSORBS
	LeftoverLargestRemainderByAccountID LeftoverQuantaPolicy = C.LIQ_LEFTOVER_LARGEST_REMAINDER_BY_ACCOUNT_ID
)

// WaterfallPolicy selects the venue residual waterfall policy.
type WaterfallPolicy uint32

const (
	WaterfallPolicyXynthexADR0014 WaterfallPolicy = C.LIQ_WATERFALL_POLICY_XYNTHEX_ADR0014
	WaterfallPolicyDrawFirst      WaterfallPolicy = C.LIQ_WATERFALL_POLICY_DRAW_FIRST
)

// ResidualDecisionKind identifies the action emitted by DecideResidual.
type ResidualDecisionKind uint32

const (
	ResidualRecovered  ResidualDecisionKind = C.LIQ_RESIDUAL_RECOVERED
	ResidualOpenNoDraw ResidualDecisionKind = C.LIQ_RESIDUAL_OPEN_NO_DRAW
	ResidualDraw       ResidualDecisionKind = C.LIQ_RESIDUAL_DRAW
	ResidualRunADL     ResidualDecisionKind = C.LIQ_RESIDUAL_RUN_ADL
)

// SocializedResidualPolicy selects how floored rounding residual is handled in PlanSocializedLoss.
type SocializedResidualPolicy uint32

const (
	SocializedRemainUncovered SocializedResidualPolicy = C.LIQ_SOCIALIZED_REMAIN_UNCOVERED
	SocializedCcpAbsorbs      SocializedResidualPolicy = C.LIQ_SOCIALIZED_CCP_ABSORBS
)

// PendingPlanKind identifies the pending result stored inside Scratch.
type PendingPlanKind uint32

const (
	PendingNone                PendingPlanKind = C.LIQ_PENDING_NONE
	PendingBatch               PendingPlanKind = C.LIQ_PENDING_BATCH
	PendingCloseout            PendingPlanKind = C.LIQ_PENDING_CLOSEOUT
	PendingCollateralWaterfall PendingPlanKind = C.LIQ_PENDING_COLLATERAL_WATERFALL
	PendingADL                 PendingPlanKind = C.LIQ_PENDING_ADL
	PendingSocializedLoss      PendingPlanKind = C.LIQ_PENDING_SOCIALIZED_LOSS
)

// ---- Domain Structs ----

// AccountSnapshot represents an account's balances and margin requirements.
type AccountSnapshot struct {
	MarksKnown        bool
	Cash              I128
	Equity            I128
	Collateral        I128
	InitialMargin     I128
	MaintenanceMargin I128
}

func (s AccountSnapshot) toC() C.liq_account_snapshot_t {
	return C.liq_account_snapshot_t{
		struct_size:        C.uint32_t(C.sizeof_liq_account_snapshot_t),
		marks_known:        boolToU8(s.MarksKnown),
		cash:               i128ToC(s.Cash),
		equity:             i128ToC(s.Equity),
		collateral:         i128ToC(s.Collateral),
		initial_margin:     i128ToC(s.InitialMargin),
		maintenance_margin: i128ToC(s.MaintenanceMargin),
	}
}

// PositionSnapshot represents a single open derivative/perpetual/option position.
type PositionSnapshot struct {
	InstrumentID               uint64
	QuantityLots               int64
	LotSize                    uint64
	EstimatedSlippageBps       uint32
	MarkPriceTicks             U128
	IndexPriceTicks            U128
	TickSize                   U128
	ContractNum                I128
	ContractDen                I128
	InitialMargin              I128
	MaintenanceMargin          I128
	EstimatedCashReleasePerLot I128
	DeltaNotional              I128
}

func (p PositionSnapshot) toC() C.liq_position_snapshot_t {
	return C.liq_position_snapshot_t{
		instrument_id:                  C.uint64_t(p.InstrumentID),
		quantity_lots:                  C.int64_t(p.QuantityLots),
		lot_size:                       C.uint64_t(p.LotSize),
		estimated_slippage_bps:         C.uint32_t(p.EstimatedSlippageBps),
		mark_price_ticks:               u128ToC(p.MarkPriceTicks),
		index_price_ticks:              u128ToC(p.IndexPriceTicks),
		tick_size:                      u128ToC(p.TickSize),
		contract_num:                   i128ToC(p.ContractNum),
		contract_den:                   i128ToC(p.ContractDen),
		initial_margin:                 i128ToC(p.InitialMargin),
		maintenance_margin:             i128ToC(p.MaintenanceMargin),
		estimated_cash_release_per_lot: i128ToC(p.EstimatedCashReleasePerLot),
		delta_notional:                 i128ToC(p.DeltaNotional),
	}
}

// CollateralPriority configures a spot collateral asset for Stage-2 liquidation.
type CollateralPriority struct {
	AssetID                  uint64
	AvailableLots            uint64
	MinLot                   uint64
	LotSize                  uint64
	ReferenceMode            ReferencePriceMode
	ContractNum              I128
	ContractDen              I128
	IndexPriceTicks          U128
	MarkPriceTicks           U128
	TickSize                 U128
	CreditedCollateralPerLot I128
	MaxSlippageNum           U128
	MaxSlippageDen           U128
}

func (c CollateralPriority) toC() C.liq_collateral_priority_t {
	return C.liq_collateral_priority_t{
		asset_id:                    C.uint64_t(c.AssetID),
		available_lots:              C.uint64_t(c.AvailableLots),
		min_lot:                     C.uint64_t(c.MinLot),
		lot_size:                    C.uint64_t(c.LotSize),
		reference_mode:              C.uint32_t(c.ReferenceMode),
		contract_num:                i128ToC(c.ContractNum),
		contract_den:                i128ToC(c.ContractDen),
		index_price_ticks:           u128ToC(c.IndexPriceTicks),
		mark_price_ticks:            u128ToC(c.MarkPriceTicks),
		tick_size:                   u128ToC(c.TickSize),
		credited_collateral_per_lot: i128ToC(c.CreditedCollateralPerLot),
		max_slippage_num:            u128ToC(c.MaxSlippageNum),
		max_slippage_den:            u128ToC(c.MaxSlippageDen),
	}
}

// LiquidityLevel is a single aggregate order-book price level.
type LiquidityLevel struct {
	PriceTicks U128
	QtyLots    uint64
}

// BookInstrument holds opposite-side order-book depth for a single instrument.
type BookInstrument struct {
	InstrumentID uint64
	Bids         []LiquidityLevel
	Asks         []LiquidityLevel
}

// BookSnapshot provides order-book depth sorted strictly ascending by InstrumentID.
type BookSnapshot struct {
	Instruments []BookInstrument
}

// CloseoutConfig configures Stage-2 collateral waterfall and Stage-3 closeout planning.
type CloseoutConfig struct {
	PolicyKind               CloseoutPolicyKind
	Ordering                 CloseoutOrdering
	Target                   CloseoutTarget
	NonMonotoneGridSteps     uint32
	ReferenceMode            ReferencePriceMode
	MaxSearchEvals           uint32
	TIF                      CloseTIF
	AllowNonMonotoneFallback bool
	MaxLevels                uint64
	AuctionID                uint64
	DurationNs               uint64
	BackstopPoolID           uint64
	ReservePriceTicks        U128
	MaxSlippageNum           U128
	MaxSlippageDen           U128
	TakerFeeNum              I128
	TakerFeeDen              I128
}

func (c CloseoutConfig) toC() C.liq_closeout_config_t {
	return C.liq_closeout_config_t{
		struct_size:                 C.uint32_t(C.sizeof_liq_closeout_config_t),
		policy_kind:                 C.uint32_t(c.PolicyKind),
		ordering:                    C.uint32_t(c.Ordering),
		target:                      C.uint32_t(c.Target),
		non_monotone_grid_steps:     C.uint32_t(c.NonMonotoneGridSteps),
		reference_mode:              C.uint32_t(c.ReferenceMode),
		max_search_evals:            C.uint32_t(c.MaxSearchEvals),
		tif:                         C.uint32_t(c.TIF),
		allow_non_monotone_fallback: boolToU8(c.AllowNonMonotoneFallback),
		max_levels:                  C.uint64_t(c.MaxLevels),
		auction_id:                  C.uint64_t(c.AuctionID),
		duration_ns:                 C.uint64_t(c.DurationNs),
		backstop_pool_id:            C.uint64_t(c.BackstopPoolID),
		reserve_price_ticks:         u128ToC(c.ReservePriceTicks),
		max_slippage_num:            u128ToC(c.MaxSlippageNum),
		max_slippage_den:            u128ToC(c.MaxSlippageDen),
		taker_fee_num:               i128ToC(c.TakerFeeNum),
		taker_fee_den:               i128ToC(c.TakerFeeDen),
	}
}

// PlanHeader records confirmed-ledger preconditions attached to a plan.
type PlanHeader struct {
	PlanID                 uint64
	AccountID              uint64
	ExpectedConfirmedSeq   uint64
	ExpectedPositionDigest uint64
	ExpectedOpenOrders     uint32
}

func (h PlanHeader) toC() C.liq_plan_header_t {
	return C.liq_plan_header_t{
		plan_id:                  C.uint64_t(h.PlanID),
		account_id:               C.uint64_t(h.AccountID),
		expected_confirmed_seq:   C.uint64_t(h.ExpectedConfirmedSeq),
		expected_position_digest: C.uint64_t(h.ExpectedPositionDigest),
		expected_open_orders:     C.uint32_t(h.ExpectedOpenOrders),
	}
}

func planHeaderFromC(h C.liq_plan_header_t) PlanHeader {
	return PlanHeader{
		PlanID:                 uint64(h.plan_id),
		AccountID:              uint64(h.account_id),
		ExpectedConfirmedSeq:   uint64(h.expected_confirmed_seq),
		ExpectedPositionDigest: uint64(h.expected_position_digest),
		ExpectedOpenOrders:     uint32(h.expected_open_orders),
	}
}

// CloseoutPlan summarizes a single-account closeout plan.
type CloseoutPlan struct {
	Outcome                     CloseoutOutcome
	EvalsUsed                   uint32
	ResultGen                   uint64
	IntentsCount                uint64
	ProjectedRemainingPositions uint64
	Header                      PlanHeader
	ProjectedCash               I128
	ProjectedCollateral         I128
	ProjectedDeficit            I128
}

func closeoutPlanFromC(p C.liq_closeout_plan_t) CloseoutPlan {
	return CloseoutPlan{
		Outcome:                     CloseoutOutcome(p.outcome),
		EvalsUsed:                   uint32(p.evals_used),
		ResultGen:                   uint64(p.result_gen),
		IntentsCount:                uint64(p.intents_count),
		ProjectedRemainingPositions: uint64(p.projected_remaining_positions),
		Header:                      planHeaderFromC(p.header),
		ProjectedCash:               i128FromC(p.projected_cash),
		ProjectedCollateral:         i128FromC(p.projected_collateral),
		ProjectedDeficit:            i128FromC(p.projected_deficit),
	}
}

// BatchPlan summarizes a Phase-1 batch cancellation plan.
type BatchPlan struct {
	ResultGen    uint64
	DueCount     uint64
	IntentsCount uint64
}

func batchPlanFromC(p C.liq_batch_plan_t) BatchPlan {
	return BatchPlan{
		ResultGen:    uint64(p.result_gen),
		DueCount:     uint64(p.due_count),
		IntentsCount: uint64(p.intents_count),
	}
}

// WaterfallSummary summarizes a Stage-2 spot collateral waterfall plan.
type WaterfallSummary struct {
	ResultGen         uint64
	IntentsEmitted    uint64
	NextIntentIDOut   uint64
	NetCashProceeds   I128
	NetCollateralGain I128
}

func waterfallSummaryFromC(s C.liq_waterfall_summary_t) WaterfallSummary {
	return WaterfallSummary{
		ResultGen:         uint64(s.result_gen),
		IntentsEmitted:    uint64(s.intents_emitted),
		NextIntentIDOut:   uint64(s.next_intent_id_out),
		NetCashProceeds:   i128FromC(s.net_cash_proceeds),
		NetCollateralGain: i128FromC(s.net_collateral_gain),
	}
}

// ADLCandidate represents an eligible opposite-side counterparty for ADL.
type ADLCandidate struct {
	AccountID        uint64
	PositionLots     int64
	InLiquidation    bool
	MarkValueQuanta  I128
	BasisQuanta      I128
	UpnlQuanta       I128
	CollateralQuanta I128
	EquityQuanta     I128
	MarginQuanta     I128
	ShortfallXQuanta I128
}

func (c ADLCandidate) toC() C.liq_adl_candidate_t {
	return C.liq_adl_candidate_t{
		account_id:         C.uint64_t(c.AccountID),
		position_lots:      C.int64_t(c.PositionLots),
		in_liquidation:     boolToU8(c.InLiquidation),
		mark_value_quanta:  i128ToC(c.MarkValueQuanta),
		basis_quanta:       i128ToC(c.BasisQuanta),
		upnl_quanta:        i128ToC(c.UpnlQuanta),
		collateral_quanta:  i128ToC(c.CollateralQuanta),
		equity_quanta:      i128ToC(c.EquityQuanta),
		margin_quanta:      i128ToC(c.MarginQuanta),
		shortfall_x_quanta: i128ToC(c.ShortfallXQuanta),
	}
}

// ADLInstrumentInput bundles per-instrument state and candidates for PlanADL.
type ADLInstrumentInput struct {
	InstrumentID    uint64
	BankruptQtyLots int64
	LotSize         uint64
	IsOption        bool
	MarkPriceTicks  U128
	ContractNum     I128
	ContractDen     I128
	Candidates      []ADLCandidate
}

// ADLPolicy configures ADL allocation and leftover quanta resolution.
type ADLPolicy struct {
	Kind           ADLPolicyKind
	LeftoverPolicy LeftoverQuantaPolicy
	MaxShiftNum    I128
	MaxShiftDen    I128
}

func (p ADLPolicy) toC() C.liq_adl_policy_t {
	return C.liq_adl_policy_t{
		struct_size:     C.uint32_t(C.sizeof_liq_adl_policy_t),
		kind:            C.uint32_t(p.Kind),
		leftover_policy: C.uint32_t(p.LeftoverPolicy),
		max_shift_num:   i128ToC(p.MaxShiftNum),
		max_shift_den:   i128ToC(p.MaxShiftDen),
	}
}

// ADLRecord reports accounting and reconciliation metrics emitted by PlanADL.
type ADLRecord struct {
	HasMaxShiftClamped        bool
	MaxShiftClamped           bool
	YRequested                I128
	Ys                        I128
	YPrime                    I128
	NAll                      I128
	NShifted                  I128
	TheoreticalUnallocated    I128
	ExpectedConfirmedResidual I128
	// ActualAssigned is the total shift recorded as assigned. Under ADLPolicyADR0014 it is the sum of
	// the counterparty-side shifts of the flows not closed at mark and does NOT include CcpTopUp.
	// Under ADLPolicyGenericProRata it is the sum of the flow shifts plus CcpTopUp, which only
	// LeftoverCcpAbsorbs can make non-zero. Do not add CcpTopUp to it: under ADLPolicyGenericProRata
	// that counts the top-up twice. The amount covered, CCP top-up included, is
	// YRequested - RemainingUncovered under every policy.
	ActualAssigned I128
	// RemainingUncovered is the part of YRequested left uncovered after the flows and after CcpTopUp,
	// always equal to ExpectedConfirmedResidual. Under ADLPolicyADR0014 it derives from the
	// bankrupt-side cash and can differ from YRequested - ActualAssigned. Under
	// ADLPolicyGenericProRata it is YRequested - ActualAssigned. Do not subtract CcpTopUp from it.
	RemainingUncovered  I128
	CcpRoundingResidual I128
	// CcpTopUp is the amount of the emitted IntentCcpAdlTopUp intent (0 when none is emitted). Under
	// ADLPolicyADR0014 it is paid only when YPrime == YRequested and is not included in
	// ActualAssigned. Under ADLPolicyGenericProRata it is non-zero only with LeftoverCcpAbsorbs, also
	// when YPrime < YRequested, and is already included in ActualAssigned.
	CcpTopUp I128
}

func adlRecordFromC(r C.liq_adl_record_t) ADLRecord {
	return ADLRecord{
		HasMaxShiftClamped:        r.has_max_shift_clamped != 0,
		MaxShiftClamped:           r.max_shift_clamped != 0,
		YRequested:                i128FromC(r.y_requested),
		Ys:                        i128FromC(r.y_s),
		YPrime:                    i128FromC(r.y_prime),
		NAll:                      i128FromC(r.n_all),
		NShifted:                  i128FromC(r.n_shifted),
		TheoreticalUnallocated:    i128FromC(r.theoretical_unallocated),
		ExpectedConfirmedResidual: i128FromC(r.expected_confirmed_residual),
		ActualAssigned:            i128FromC(r.actual_assigned),
		RemainingUncovered:        i128FromC(r.remaining_uncovered),
		CcpRoundingResidual:       i128FromC(r.ccp_rounding_residual),
		CcpTopUp:                  i128FromC(r.ccp_top_up),
	}
}

// ADLPlan summarizes an ADL execution plan.
type ADLPlan struct {
	ResultGen    uint64
	IntentsCount uint64
	Header       PlanHeader
	Record       ADLRecord
}

func adlPlanFromC(p C.liq_adl_plan_t) ADLPlan {
	return ADLPlan{
		ResultGen:    uint64(p.result_gen),
		IntentsCount: uint64(p.intents_count),
		Header:       planHeaderFromC(p.header),
		Record:       adlRecordFromC(p.record),
	}
}

// ProfitableAccount is an eligible survivor account for socialized loss allocation.
type ProfitableAccount struct {
	AccountID    uint64
	ProfitQuanta I128
}

// SocializedLossSummary summarizes a socialized-loss haircut plan.
type SocializedLossSummary struct {
	ResultGen          uint64
	IntentsEmitted     uint64
	NextIntentIDOut    uint64
	YRequested         I128
	ActualCollected    I128
	RoundingResidual   I128
	CcpAbsorbed        I128
	RemainingUncovered I128
}

func socializedSummaryFromC(s C.liq_socialized_loss_summary_t) SocializedLossSummary {
	return SocializedLossSummary{
		ResultGen:          uint64(s.result_gen),
		IntentsEmitted:     uint64(s.intents_emitted),
		NextIntentIDOut:    uint64(s.next_intent_id_out),
		YRequested:         i128FromC(s.y_requested),
		ActualCollected:    i128FromC(s.actual_collected),
		RoundingResidual:   i128FromC(s.rounding_residual),
		CcpAbsorbed:        i128FromC(s.ccp_absorbed),
		RemainingUncovered: i128FromC(s.remaining_uncovered),
	}
}

// SurvivorDFMember is a clearing member's default-fund contribution.
type SurvivorDFMember struct {
	AccountID          uint64
	ContributionQuanta I128
}

// SurvivorDebit is a default-fund debit emitted by EvaluateCcpWaterfall.
type SurvivorDebit struct {
	AccountID   uint64
	DebitQuanta I128
}

// CCPWaterfallResult summarizes a 4-stage CCP default waterfall evaluation.
type CCPWaterfallResult struct {
	ResultGen          uint64
	DebitsCount        uint64
	DefaulterIMDrawn   I128
	DefaulterDFDrawn   I128
	CcpSITGDrawn       I128
	SurvivorsDFDrawn   I128
	RemainingUncovered I128
}

func ccpResultFromC(r C.liq_ccp_waterfall_result_t) CCPWaterfallResult {
	return CCPWaterfallResult{
		ResultGen:          uint64(r.result_gen),
		DebitsCount:        uint64(r.debits_count),
		DefaulterIMDrawn:   i128FromC(r.defaulter_im_drawn),
		DefaulterDFDrawn:   i128FromC(r.defaulter_df_drawn),
		CcpSITGDrawn:       i128FromC(r.ccp_sitg_drawn),
		SurvivorsDFDrawn:   i128FromC(r.survivors_df_drawn),
		RemainingUncovered: i128FromC(r.remaining_uncovered),
	}
}

// PhaseState describes the current operational liquidation phase.
type PhaseState struct {
	Kind              PhaseKind
	CloseOutcome      CloseOutcome
	MarginCallSinceNs uint64
	DeadlineNs        uint64
	AuctionID         uint64
}

func (p PhaseState) toC() C.liq_phase_state_t {
	return C.liq_phase_state_t{
		struct_size:          C.uint32_t(C.sizeof_liq_phase_state_t),
		kind:                 C.uint32_t(p.Kind),
		close_outcome:        C.uint32_t(p.CloseOutcome),
		margin_call_since_ns: C.uint64_t(p.MarginCallSinceNs),
		deadline_ns:          C.uint64_t(p.DeadlineNs),
		auction_id:           C.uint64_t(p.AuctionID),
	}
}

func phaseStateFromC(p C.liq_phase_state_t) PhaseState {
	return PhaseState{
		Kind:              PhaseKind(p.kind),
		CloseOutcome:      CloseOutcome(p.close_outcome),
		MarginCallSinceNs: uint64(p.margin_call_since_ns),
		DeadlineNs:        uint64(p.deadline_ns),
		AuctionID:         uint64(p.auction_id),
	}
}

// MarginCallConfig configures StateTracker.
type MarginCallConfig struct {
	CureTarget      CloseoutTarget
	HardMMBps       *uint32
	GraceDurationNs *uint64
}

func (c MarginCallConfig) toC() C.liq_margin_call_config_t {
	var hasGrace, hasHard C.uint8_t
	var graceNs C.uint64_t
	var hardBps C.uint32_t
	if c.GraceDurationNs != nil {
		hasGrace = 1
		graceNs = C.uint64_t(*c.GraceDurationNs)
	}
	if c.HardMMBps != nil {
		hasHard = 1
		hardBps = C.uint32_t(*c.HardMMBps)
	}
	return C.liq_margin_call_config_t{
		struct_size:        C.uint32_t(C.sizeof_liq_margin_call_config_t),
		cure_target:        C.uint32_t(c.CureTarget),
		hard_mm_bps:        hardBps,
		has_grace_duration: hasGrace,
		has_hard_mm_bps:    hasHard,
		grace_duration_ns:  graceNs,
	}
}

// LinearInstrumentRates defines exact rational IM/MM rates (`IMRateNum/RateDen`, `MMRateNum/RateDen`).
type LinearInstrumentRates struct {
	IMRateNum I128
	MMRateNum I128
	RateDen   I128
}

func (r LinearInstrumentRates) toC() C.liq_linear_instrument_rates_t {
	return C.liq_linear_instrument_rates_t{
		im_rate_num: i128ToC(r.IMRateNum),
		mm_rate_num: i128ToC(r.MMRateNum),
		rate_den:    i128ToC(r.RateDen),
	}
}

func linearRatesFromC(r C.liq_linear_instrument_rates_t) LinearInstrumentRates {
	return LinearInstrumentRates{
		IMRateNum: i128FromC(r.im_rate_num),
		MMRateNum: i128FromC(r.mm_rate_num),
		RateDen:   i128FromC(r.rate_den),
	}
}

// LinearInstrumentEntry maps an instrument ID to its exact rational IM/MM rates.
type LinearInstrumentEntry struct {
	InstrumentID uint64
	Rates        LinearInstrumentRates
}

// MarginPair holds computed initial and maintenance margins.
type MarginPair struct {
	InitialMargin     I128
	MaintenanceMargin I128
}

// LinearPositionParams configures analytical linear liquidation/bankruptcy price calculation.
type LinearPositionParams struct {
	QuantityLots        int64
	LotSize             uint64
	ContractNum         I128
	ContractDen         I128
	EntryPriceTicks     U128
	AllocatedCollateral I128
	MaintenanceRateNum  I128
	FeeRateNum          I128
	RateDen             I128
	TickSize            U128
}

func (p LinearPositionParams) toC() C.liq_linear_position_params_t {
	return C.liq_linear_position_params_t{
		struct_size:          C.uint32_t(C.sizeof_liq_linear_position_params_t),
		quantity_lots:        C.int64_t(p.QuantityLots),
		lot_size:             C.uint64_t(p.LotSize),
		contract_num:         i128ToC(p.ContractNum),
		contract_den:         i128ToC(p.ContractDen),
		entry_price_ticks:    u128ToC(p.EntryPriceTicks),
		allocated_collateral: i128ToC(p.AllocatedCollateral),
		maintenance_rate_num: i128ToC(p.MaintenanceRateNum),
		fee_rate_num:         i128ToC(p.FeeRateNum),
		rate_den:             i128ToC(p.RateDen),
		tick_size:            u128ToC(p.TickSize),
	}
}

// InversePositionParams configures analytical inverse liquidation/bankruptcy price calculation.
type InversePositionParams struct {
	IsLong             bool
	NotionalUnits      U128
	EntryPriceTicks    U128
	CoinCollateralNum  I128
	CoinCollateralDen  I128
	MaintenanceRateNum I128
	FeeRateNum         I128
	RateDen            I128
	TickSize           U128
}

func (p InversePositionParams) toC() C.liq_inverse_position_params_t {
	return C.liq_inverse_position_params_t{
		struct_size:          C.uint32_t(C.sizeof_liq_inverse_position_params_t),
		is_long:              boolToU8(p.IsLong),
		notional_units:       u128ToC(p.NotionalUnits),
		entry_price_ticks:    u128ToC(p.EntryPriceTicks),
		coin_collateral_num:  i128ToC(p.CoinCollateralNum),
		coin_collateral_den:  i128ToC(p.CoinCollateralDen),
		maintenance_rate_num: i128ToC(p.MaintenanceRateNum),
		fee_rate_num:         i128ToC(p.FeeRateNum),
		rate_den:             i128ToC(p.RateDen),
		tick_size:            u128ToC(p.TickSize),
	}
}

// OptionLiqParams configures restricted single-leg short option liquidation price checks.
type OptionLiqParams struct {
	MaxSearchEvals uint32
	InstrumentID   uint64
	IsCall         bool
	IndexLoTicks   U128
	IndexHiTicks   U128
	TickSize       U128
	TakerFeeNum    I128
	TakerFeeDen    I128
}

func (p OptionLiqParams) toC() C.liq_option_liq_params_t {
	return C.liq_option_liq_params_t{
		struct_size:      C.uint32_t(C.sizeof_liq_option_liq_params_t),
		max_search_evals: C.uint32_t(p.MaxSearchEvals),
		instrument_id:    C.uint64_t(p.InstrumentID),
		is_call:          boolToU8(p.IsCall),
		index_lo_ticks:   u128ToC(p.IndexLoTicks),
		index_hi_ticks:   u128ToC(p.IndexHiTicks),
		tick_size:        u128ToC(p.TickSize),
		taker_fee_num:    i128ToC(p.TakerFeeNum),
		taker_fee_den:    i128ToC(p.TakerFeeDen),
	}
}

// PriceResult represents the outcome of a liquidation or bankruptcy price query.
type PriceResult struct {
	Kind       PriceResultKind
	PriceTicks U128
	Message    string
}

//go:noinline
func priceMessageFromC(r C.liq_price_result_t) string {
	return C.GoString(&r.message[0])
}

func priceResultFromC(r C.liq_price_result_t) PriceResult {
	out := PriceResult{
		Kind:       PriceResultKind(r.kind),
		PriceTicks: u128FromC(r.price_ticks),
	}
	if out.Kind == PriceInvalidParameters {
		out.Message = priceMessageFromC(r)
	}
	return out
}

// InsuranceFundConfig configures an InsuranceFund handle.
type InsuranceFundConfig struct {
	AllowPenaltyInflows bool
}

func (c InsuranceFundConfig) toC() C.liq_insurance_fund_config_t {
	return C.liq_insurance_fund_config_t{
		struct_size:           C.uint32_t(C.sizeof_liq_insurance_fund_config_t),
		allow_penalty_inflows: boolToU8(c.AllowPenaltyInflows),
	}
}

// InsuranceDraw reports the amount drawn and remaining uncovered shortfall.
type InsuranceDraw struct {
	Drawn              I128
	RemainingShortfall I128
}

func insuranceDrawFromC(d C.liq_insurance_draw_t) InsuranceDraw {
	return InsuranceDraw{
		Drawn:              i128FromC(d.drawn),
		RemainingShortfall: i128FromC(d.remaining_shortfall),
	}
}

// ResidualDecision represents the output of DecideResidual.
type ResidualDecision struct {
	Kind                   ResidualDecisionKind
	PostponeDrawIfSellable bool
	Amount                 I128
	InsuranceDrawAfterADL  I128
}

func residualDecisionFromC(d C.liq_residual_decision_t) ResidualDecision {
	return ResidualDecision{
		Kind:                   ResidualDecisionKind(d.kind),
		PostponeDrawIfSellable: d.postpone_draw_if_sellable != 0,
		Amount:                 i128FromC(d.amount),
		InsuranceDrawAfterADL:  i128FromC(d.insurance_draw_after_adl),
	}
}

// DutchAuctionConfig configures deterministic Dutch liquidation auction pricing.
type DutchAuctionConfig struct {
	StartDiscountBps uint32
	MaxDiscountBps   uint32
	IsSell           bool
	AuctionID        uint64
	Account          uint64
	StartTsNs        uint64
	DurationNs       uint64
	TickSize         U128
}

func (c DutchAuctionConfig) toC() C.liq_dutch_auction_config_t {
	return C.liq_dutch_auction_config_t{
		struct_size:        C.uint32_t(C.sizeof_liq_dutch_auction_config_t),
		start_discount_bps: C.uint32_t(c.StartDiscountBps),
		max_discount_bps:   C.uint32_t(c.MaxDiscountBps),
		is_sell:            boolToU8(c.IsSell),
		auction_id:         C.uint64_t(c.AuctionID),
		account:            C.uint64_t(c.Account),
		start_ts_ns:        C.uint64_t(c.StartTsNs),
		duration_ns:        C.uint64_t(c.DurationNs),
		tick_size:          u128ToC(c.TickSize),
	}
}

// PenaltySplitConfig defines basis-point splits (summing to 10_000) for liquidation penalties.
type PenaltySplitConfig struct {
	LiquidatorBps           uint32
	InsuranceBps            uint32
	VenueBps                uint32
	InsuranceInflowsEnabled bool
}

func (c PenaltySplitConfig) toC() C.liq_penalty_split_config_t {
	return C.liq_penalty_split_config_t{
		struct_size:               C.uint32_t(C.sizeof_liq_penalty_split_config_t),
		liquidator_bps:            C.uint32_t(c.LiquidatorBps),
		insurance_bps:             C.uint32_t(c.InsuranceBps),
		venue_bps:                 C.uint32_t(c.VenueBps),
		insurance_inflows_enabled: boolToU8(c.InsuranceInflowsEnabled),
	}
}

// PenaltySplit holds the exact conserved allocation of a liquidation penalty.
type PenaltySplit struct {
	TotalPenaltyQuanta U128
	LiquidatorQuanta   U128
	InsuranceQuanta    U128
	VenueQuanta        U128
}

func penaltySplitFromC(s C.liq_penalty_split_t) PenaltySplit {
	return PenaltySplit{
		TotalPenaltyQuanta: u128FromC(s.total_penalty_quanta),
		LiquidatorQuanta:   u128FromC(s.liquidator_quanta),
		InsuranceQuanta:    u128FromC(s.insurance_quanta),
		VenueQuanta:        u128FromC(s.venue_quanta),
	}
}

// PlanMeta returns the unified metadata for a pending plan copied from Scratch.
type PlanMeta struct {
	PlanKind   PendingPlanKind
	ResultGen  uint64
	IntentsLen uint64
	Header     PlanHeader
	Closeout   CloseoutPlan
	Batch      BatchPlan
	Waterfall  WaterfallSummary
	ADL        ADLPlan
	Socialized SocializedLossSummary
}

func planMetaFromC(m C.liq_plan_meta_t) PlanMeta {
	return PlanMeta{
		PlanKind:   PendingPlanKind(m.plan_kind),
		ResultGen:  uint64(m.result_gen),
		IntentsLen: uint64(m.intents_len),
		Header:     planHeaderFromC(m.header),
		Closeout:   closeoutPlanFromC(m.closeout),
		Batch:      batchPlanFromC(m.batch),
		Waterfall:  waterfallSummaryFromC(m.waterfall),
		ADL:        adlPlanFromC(m.adl),
		Socialized: socializedSummaryFromC(m.socialized),
	}
}

// Intent represents any of the 15 closed LiquidationIntent variants decoded from C ABI.
//
// HasAccount distinguishes whether Account is populated (false for
// IntentCcpSocializedResidual, preventing confusion with account 0).
type Intent struct {
	Kind           IntentKind
	HasAccount     bool
	IntentID       uint64
	Account        uint64
	Counterparty   uint64
	InstrumentID   uint64
	Asset          uint64
	AuctionID      uint64
	BidderAccount  uint64
	BackstopPoolID uint64
	QtyLots        uint64
	DurationNs     uint64
	PriceTicks     U128
	Amount         I128
	Amount2        I128
	TIF            CloseTIF
	CancelReason   AuctionCancelReason
	InflowSource   InsuranceInflowSource
	IsSell         bool
	ReduceOnly     bool
	AtMark         bool
}

func decodeIntentInto(src *C.liq_intent_t, dst *Intent) {
	*dst = Intent{
		Kind:           IntentKind(src.kind),
		HasAccount:     (uint32(src.flags) & uint32(C.LIQ_INTENT_FLAG_HAS_ACCOUNT)) != 0,
		IntentID:       uint64(src.intent_id),
		Account:        uint64(src.account),
		Counterparty:   uint64(src.counterparty),
		InstrumentID:   uint64(src.instrument_id),
		Asset:          uint64(src.asset),
		AuctionID:      uint64(src.auction_id),
		BidderAccount:  uint64(src.bidder_account),
		BackstopPoolID: uint64(src.backstop_pool_id),
		QtyLots:        uint64(src.qty_lots),
		DurationNs:     uint64(src.duration_ns),
		PriceTicks:     u128FromC(src.price_ticks),
		Amount:         i128FromC(src.amount),
		Amount2:        i128FromC(src.amount2),
		TIF:            CloseTIF(src.tif),
		CancelReason:   AuctionCancelReason(src.cancel_reason),
		InflowSource:   InsuranceInflowSource(src.inflow_source),
		IsSell:         src.is_sell != 0,
		ReduceOnly:     src.reduce_only != 0,
		AtMark:         src.at_mark != 0,
	}
}

func decodeIntent(src C.liq_intent_t) Intent {
	var out Intent
	decodeIntentInto(&src, &out)
	return out
}

// CloneIntents returns an independent heap-allocated copy of src so callers can
// retain intents beyond the next Scratch operation or Close().
func CloneIntents(src []Intent) []Intent {
	if len(src) == 0 {
		return nil
	}
	cp := make([]Intent, len(src))
	copy(cp, src)
	return cp
}

// checkSliceMulOverflow verifies n * elemSize fits in int and C size bounds.
func checkSliceAllocLen(n int, elemSize uintptr) error {
	if n < 0 {
		return fmt.Errorf("%w: negative length", ErrInvalidParameters)
	}
	if n == 0 || elemSize == 0 {
		return nil
	}
	if uintptr(n) > uintptr(math.MaxInt)/elemSize {
		return fmt.Errorf("%w: slice byte length overflow", ErrInvalidParameters)
	}
	return nil
}
