package liquidation

/*
#include <stdlib.h>
#include "shims.h"
*/
import "C"

import (
	"fmt"
	"unsafe"
)

func allocPositionsC(positions []PositionSnapshot) (*C.liq_position_snapshot_t, C.size_t, error) {
	n := len(positions)
	if n == 0 {
		return nil, 0, nil
	}
	if err := checkSliceAllocLen(n, C.sizeof_liq_position_snapshot_t); err != nil {
		return nil, 0, err
	}
	buf := (*C.liq_position_snapshot_t)(C.calloc(C.size_t(n), C.sizeof_liq_position_snapshot_t))
	if buf == nil {
		return nil, 0, fmt.Errorf("liquidation: C.calloc failed for %d positions", n)
	}
	dst := unsafe.Slice(buf, n)
	for i := range positions {
		dst[i] = positions[i].toC()
	}
	return buf, C.size_t(n), nil
}

// AssessHealth evaluates an account's pure AccountHealth from snapshot and optional previous health.
func AssessHealth(snapshot AccountSnapshot, previous *AccountHealth) (AccountHealth, error) {
	if err := checkABIVersion(); err != nil {
		return 0, err
	}
	var hasPrev C.uint8_t
	var prevC C.uint32_t
	if previous != nil {
		hasPrev = 1
		prevC = C.uint32_t(*previous)
	}
	res := C.liq_shim_assess_health(snapshot.toC(), hasPrev, prevC)
	if res.status != C.LIQ_STATUS_OK {
		return 0, decodeErrorVal("AssessHealth", res.status, res.err_detail)
	}
	return AccountHealth(res.health), nil
}

// ComputeInsuranceDraw computes how much of shortfall can be covered by availableFund.
func ComputeInsuranceDraw(shortfall, availableFund I128) (InsuranceDraw, error) {
	if err := checkABIVersion(); err != nil {
		return InsuranceDraw{}, err
	}
	res := C.liq_shim_compute_insurance_draw(i128ToC(shortfall), i128ToC(availableFund))
	if res.status != C.LIQ_STATUS_OK {
		return InsuranceDraw{}, decodeErrorVal("ComputeInsuranceDraw", res.status, res.err_detail)
	}
	return insuranceDrawFromC(res.draw), nil
}

// PositionDigest computes the deterministic 64-bit open-position digest for PlanHeader.
func PositionDigest(positions []PositionSnapshot) (uint64, error) {
	if err := checkABIVersion(); err != nil {
		return 0, err
	}
	cPos, cLen, err := allocPositionsC(positions)
	if err != nil {
		return 0, err
	}
	if cPos != nil {
		defer C.free(unsafe.Pointer(cPos))
	}
	res := C.liq_shim_position_digest(cPos, cLen)
	if res.status != C.LIQ_STATUS_OK {
		return 0, decodeErrorVal("PositionDigest", res.status, res.err_detail)
	}
	return uint64(res.digest), nil
}

// Validate checks all four confirmed-ledger preconditions recorded in the PlanHeader.
//
// Returns *StalePlanError (matching ErrStalePlan) on confirmed_seq mismatch, or
// *PlanPreconditionMismatchError (matching ErrPlanPreconditionMismatch) on
// account_id, open_orders, or position_digest mismatch.
func (h PlanHeader) Validate(
	actualAccountID uint64,
	actualConfirmedSeq uint64,
	actualOpenOrders uint32,
	actualPositionDigest uint64,
) error {
	if err := checkABIVersion(); err != nil {
		return err
	}
	res := C.liq_shim_plan_header_validate(
		h.toC(),
		C.uint64_t(actualAccountID),
		C.uint64_t(actualConfirmedSeq),
		C.uint32_t(actualOpenOrders),
		C.uint64_t(actualPositionDigest),
	)
	if res.status != C.LIQ_STATUS_OK {
		return decodeErrorVal("PlanHeader.Validate", res.status, res.err_detail)
	}
	return nil
}

// DecideResidual evaluates the pure post-closeout residual waterfall decision.
func DecideResidual(
	health AccountHealth,
	shortfallX I128,
	freeInsurance I128,
	hasPositions bool,
	hasSellableCollateral bool,
	policy WaterfallPolicy,
) (ResidualDecision, error) {
	if err := checkABIVersion(); err != nil {
		return ResidualDecision{}, err
	}
	res := C.liq_shim_decide_residual(
		C.uint32_t(health),
		i128ToC(shortfallX),
		i128ToC(freeInsurance),
		boolToU8(hasPositions),
		boolToU8(hasSellableCollateral),
		C.uint32_t(policy),
	)
	if res.status != C.LIQ_STATUS_OK {
		return ResidualDecision{}, decodeErrorVal("DecideResidual", res.status, res.err_detail)
	}
	return residualDecisionFromC(res.decision), nil
}

// DiscountBps computes the Dutch auction discount/premium in basis points at nowTsNs.
func (c DutchAuctionConfig) DiscountBps(nowTsNs uint64) (uint32, error) {
	if err := checkABIVersion(); err != nil {
		return 0, err
	}
	res := C.liq_shim_dutch_auction_discount_bps(c.toC(), C.uint64_t(nowTsNs))
	if res.status != C.LIQ_STATUS_OK {
		return 0, decodeErrorVal("DutchAuctionConfig.DiscountBps", res.status, res.err_detail)
	}
	return uint32(res.bps), nil
}

// ClearingPrice computes the tick-aligned Dutch auction clearing price at nowTsNs.
func (c DutchAuctionConfig) ClearingPrice(markPriceTicks U128, nowTsNs uint64) (U128, error) {
	if err := checkABIVersion(); err != nil {
		return U128{}, err
	}
	res := C.liq_shim_dutch_auction_clearing_price(c.toC(), u128ToC(markPriceTicks), C.uint64_t(nowTsNs))
	if res.status != C.LIQ_STATUS_OK {
		return U128{}, decodeErrorVal("DutchAuctionConfig.ClearingPrice", res.status, res.err_detail)
	}
	return u128FromC(res.price_ticks), nil
}

// SettleBid builds an IntentSettleAuction at the deterministic clearing price for nowTsNs.
func (c DutchAuctionConfig) SettleBid(
	intentID uint64,
	bidderAccount uint64,
	markPriceTicks U128,
	nowTsNs uint64,
) (Intent, error) {
	if err := checkABIVersion(); err != nil {
		return Intent{}, err
	}
	res := C.liq_shim_settle_auction_bid(
		c.toC(),
		C.uint64_t(intentID),
		C.uint64_t(bidderAccount),
		u128ToC(markPriceTicks),
		C.uint64_t(nowTsNs),
	)
	if res.status != C.LIQ_STATUS_OK {
		return Intent{}, decodeErrorVal("DutchAuctionConfig.SettleBid", res.status, res.err_detail)
	}
	return decodeIntent(res.intent), nil
}

// CancelIntent builds an IntentCancelAuction for this auction config.
func (c DutchAuctionConfig) CancelIntent(intentID uint64, reason AuctionCancelReason) (Intent, error) {
	if err := checkABIVersion(); err != nil {
		return Intent{}, err
	}
	res := C.liq_shim_cancel_auction_intent(c.toC(), C.uint64_t(intentID), C.uint32_t(reason))
	if res.status != C.LIQ_STATUS_OK {
		return Intent{}, decodeErrorVal("DutchAuctionConfig.CancelIntent", res.status, res.err_detail)
	}
	return decodeIntent(res.intent), nil
}

// SplitLiquidationPenalty splits totalPenaltyQuanta across liquidator, insurance fund, and venue.
func SplitLiquidationPenalty(totalPenaltyQuanta U128, config PenaltySplitConfig) (PenaltySplit, error) {
	if err := checkABIVersion(); err != nil {
		return PenaltySplit{}, err
	}
	res := C.liq_shim_split_liquidation_penalty(u128ToC(totalPenaltyQuanta), config.toC())
	if res.status != C.LIQ_STATUS_OK {
		return PenaltySplit{}, decodeErrorVal("SplitLiquidationPenalty", res.status, res.err_detail)
	}
	return penaltySplitFromC(res.split), nil
}

// LinearLiquidationPrice computes the exact linear liquidation price.
func LinearLiquidationPrice(params LinearPositionParams) (PriceResult, error) {
	if err := checkABIVersion(); err != nil {
		return PriceResult{}, err
	}
	res := C.liq_shim_linear_liquidation_price(params.toC())
	if res.status != C.LIQ_STATUS_OK {
		return PriceResult{}, decodeErrorVal("LinearLiquidationPrice", res.status, res.err_detail)
	}
	return priceResultFromC(res.result), nil
}

// LinearBankruptcyPrice computes the exact linear bankruptcy price.
func LinearBankruptcyPrice(params LinearPositionParams) (PriceResult, error) {
	if err := checkABIVersion(); err != nil {
		return PriceResult{}, err
	}
	res := C.liq_shim_linear_bankruptcy_price(params.toC())
	if res.status != C.LIQ_STATUS_OK {
		return PriceResult{}, decodeErrorVal("LinearBankruptcyPrice", res.status, res.err_detail)
	}
	return priceResultFromC(res.result), nil
}

// LinearLiquidationPriceCross computes single-instrument Cross linear liquidation price.
func LinearLiquidationPriceCross(params LinearPositionParams, availableCrossBuffer I128) (PriceResult, error) {
	if err := checkABIVersion(); err != nil {
		return PriceResult{}, err
	}
	res := C.liq_shim_linear_liquidation_price_cross(params.toC(), i128ToC(availableCrossBuffer))
	if res.status != C.LIQ_STATUS_OK {
		return PriceResult{}, decodeErrorVal("LinearLiquidationPriceCross", res.status, res.err_detail)
	}
	return priceResultFromC(res.result), nil
}

// LinearLiquidationPriceCrossCeterisParibus computes Cross linear liquidation price holding other positions fixed.
func LinearLiquidationPriceCrossCeterisParibus(
	params LinearPositionParams,
	accountCollateral I128,
	otherPositionsMM I128,
) (PriceResult, error) {
	if err := checkABIVersion(); err != nil {
		return PriceResult{}, err
	}
	res := C.liq_shim_linear_liquidation_price_cross_ceteris_paribus(
		params.toC(),
		i128ToC(accountCollateral),
		i128ToC(otherPositionsMM),
	)
	if res.status != C.LIQ_STATUS_OK {
		return PriceResult{}, decodeErrorVal("LinearLiquidationPriceCrossCeterisParibus", res.status, res.err_detail)
	}
	return priceResultFromC(res.result), nil
}

// InverseLiquidationPrice computes the exact inverse contract liquidation price.
func InverseLiquidationPrice(params InversePositionParams) (PriceResult, error) {
	if err := checkABIVersion(); err != nil {
		return PriceResult{}, err
	}
	res := C.liq_shim_inverse_liquidation_price(params.toC())
	if res.status != C.LIQ_STATUS_OK {
		return PriceResult{}, decodeErrorVal("InverseLiquidationPrice", res.status, res.err_detail)
	}
	return priceResultFromC(res.result), nil
}

// InverseBankruptcyPrice computes the exact inverse contract bankruptcy price.
func InverseBankruptcyPrice(params InversePositionParams) (PriceResult, error) {
	if err := checkABIVersion(); err != nil {
		return PriceResult{}, err
	}
	res := C.liq_shim_inverse_bankruptcy_price(params.toC())
	if res.status != C.LIQ_STATUS_OK {
		return PriceResult{}, decodeErrorVal("InverseBankruptcyPrice", res.status, res.err_detail)
	}
	return priceResultFromC(res.result), nil
}
