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

type insuranceFundState struct {
	ptr       *C.liq_insurance_fund_t
	errDetail *C.liq_error_detail_t
	closed    bool
}

// InsuranceFund is a copy-safe handle owning a mutable InsuranceFund.
// Callers must synchronize concurrent accesses to the same InsuranceFund externally.
type InsuranceFund struct {
	state *insuranceFundState
}

// NewInsuranceFund creates a new InsuranceFund with initialBalance >= 0, optional config,
// preallocated earmark capacity, and deterministic hashSeed.
func NewInsuranceFund(
	initialBalance I128,
	config *InsuranceFundConfig,
	capacity uint,
	hashSeed uint64,
) (InsuranceFund, error) {
	if err := checkABIVersion(); err != nil {
		return InsuranceFund{}, err
	}
	errDetail := (*C.liq_error_detail_t)(C.calloc(1, C.sizeof_liq_error_detail_t))
	if errDetail == nil {
		return InsuranceFund{}, fmt.Errorf("liquidation: C.calloc failed for InsuranceFund errDetail")
	}
	var hasCfg C.uint8_t
	var cfgC C.liq_insurance_fund_config_t
	if config != nil {
		hasCfg = 1
		cfgC = config.toC()
	}
	var raw *C.liq_insurance_fund_t
	st := C.liq_shim_insurance_fund_create(
		i128ToC(initialBalance),
		hasCfg,
		cfgC,
		C.size_t(capacity),
		C.uint64_t(hashSeed),
		&raw,
		errDetail,
	)
	if st != C.LIQ_STATUS_OK {
		err := decodeError("NewInsuranceFund", st, errDetail)
		C.free(unsafe.Pointer(errDetail))
		return InsuranceFund{}, err
	}
	return InsuranceFund{
		state: &insuranceFundState{
			ptr:       raw,
			errDetail: errDetail,
		},
	}, nil
}

// Close releases native InsuranceFund resources once.
// It is idempotent and safe to call on zero-value or copied handles.
func (f InsuranceFund) Close() error {
	if f.state == nil || f.state.closed {
		return nil
	}
	C.liq_insurance_fund_destroy(f.state.ptr)
	f.state.ptr = nil
	if f.state.errDetail != nil {
		C.free(unsafe.Pointer(f.state.errDetail))
		f.state.errDetail = nil
	}
	f.state.closed = true
	return nil
}

// IsClosed reports whether the handle is zero-value or has been closed.
func (f InsuranceFund) IsClosed() bool {
	return f.state == nil || f.state.closed
}

// IsPoisoned reports whether the handle was poisoned by an earlier internal Rust panic.
func (f InsuranceFund) IsPoisoned() (bool, error) {
	if f.IsClosed() {
		return false, ErrClosed
	}
	res := C.liq_shim_insurance_fund_is_poisoned(f.state.ptr, f.state.errDetail)
	if res.status != C.LIQ_STATUS_OK {
		return false, decodeError("InsuranceFund.IsPoisoned", res.status, f.state.errDetail)
	}
	return res.flag != 0, nil
}

// Balance returns the total settled balance in the insurance fund.
func (f InsuranceFund) Balance() (I128, error) {
	if f.IsClosed() {
		return I128{}, ErrClosed
	}
	res := C.liq_shim_insurance_fund_balance(f.state.ptr, f.state.errDetail)
	if res.status != C.LIQ_STATUS_OK {
		return I128{}, decodeError("InsuranceFund.Balance", res.status, f.state.errDetail)
	}
	return i128FromC(res.value), nil
}

// HashSeed returns the deterministic earmark table hash seed.
func (f InsuranceFund) HashSeed() (uint64, error) {
	if f.IsClosed() {
		return 0, ErrClosed
	}
	res := C.liq_shim_insurance_fund_hash_seed(f.state.ptr, f.state.errDetail)
	if res.status != C.LIQ_STATUS_OK {
		return 0, decodeError("InsuranceFund.HashSeed", res.status, f.state.errDetail)
	}
	return uint64(res.value), nil
}

// EarmarkOf returns the active earmark held for account (0 if none).
func (f InsuranceFund) EarmarkOf(account uint64) (I128, error) {
	if f.IsClosed() {
		return I128{}, ErrClosed
	}
	res := C.liq_shim_insurance_fund_earmark_of(f.state.ptr, C.uint64_t(account), f.state.errDetail)
	if res.status != C.LIQ_STATUS_OK {
		return I128{}, decodeError("InsuranceFund.EarmarkOf", res.status, f.state.errDetail)
	}
	return i128FromC(res.value), nil
}

// FreeBalanceFor returns the free insurance balance available to account.
func (f InsuranceFund) FreeBalanceFor(account uint64) (I128, error) {
	if f.IsClosed() {
		return I128{}, ErrClosed
	}
	res := C.liq_shim_insurance_fund_free_balance_for(f.state.ptr, C.uint64_t(account), f.state.errDetail)
	if res.status != C.LIQ_STATUS_OK {
		return I128{}, decodeError("InsuranceFund.FreeBalanceFor", res.status, f.state.errDetail)
	}
	return i128FromC(res.value), nil
}

// SetEarmark reserves part of the free insurance balance for account, returning an intent if emitted.
func (f InsuranceFund) SetEarmark(account uint64, amount I128, intentID uint64) (Intent, bool, error) {
	if f.IsClosed() {
		return Intent{}, false, ErrClosed
	}
	res := C.liq_shim_insurance_fund_set_earmark(
		f.state.ptr,
		C.uint64_t(account),
		i128ToC(amount),
		C.uint64_t(intentID),
		f.state.errDetail,
	)
	if res.status != C.LIQ_STATUS_OK {
		return Intent{}, false, decodeError("InsuranceFund.SetEarmark", res.status, f.state.errDetail)
	}
	if res.has_intent == 0 {
		return Intent{}, false, nil
	}
	return decodeIntent(res.intent), true, nil
}

// ReleaseEarmark releases any active earmark for account, returning an intent if emitted.
func (f InsuranceFund) ReleaseEarmark(account uint64, intentID uint64) (Intent, bool, error) {
	if f.IsClosed() {
		return Intent{}, false, ErrClosed
	}
	res := C.liq_shim_insurance_fund_release_earmark(
		f.state.ptr,
		C.uint64_t(account),
		C.uint64_t(intentID),
		f.state.errDetail,
	)
	if res.status != C.LIQ_STATUS_OK {
		return Intent{}, false, decodeError("InsuranceFund.ReleaseEarmark", res.status, f.state.errDetail)
	}
	if res.has_intent == 0 {
		return Intent{}, false, nil
	}
	return decodeIntent(res.intent), true, nil
}

// ApplyDraw draws against FreeBalanceFor(account) to cover shortfall, returning the draw result and optional intent.
func (f InsuranceFund) ApplyDraw(account uint64, shortfall I128, intentID uint64) (InsuranceDraw, Intent, bool, error) {
	if f.IsClosed() {
		return InsuranceDraw{}, Intent{}, false, ErrClosed
	}
	res := C.liq_shim_insurance_fund_apply_draw(
		f.state.ptr,
		C.uint64_t(account),
		i128ToC(shortfall),
		C.uint64_t(intentID),
		f.state.errDetail,
	)
	if res.status != C.LIQ_STATUS_OK {
		return InsuranceDraw{}, Intent{}, false, decodeError("InsuranceFund.ApplyDraw", res.status, f.state.errDetail)
	}
	draw := insuranceDrawFromC(res.draw)
	if res.has_intent == 0 {
		return draw, Intent{}, false, nil
	}
	return draw, decodeIntent(res.intent), true, nil
}

// CreditInflow applies an optional inflow into the fund if AllowPenaltyInflows is enabled.
func (f InsuranceFund) CreditInflow(
	account uint64,
	amount I128,
	source InsuranceInflowSource,
	intentID uint64,
) (Intent, bool, error) {
	if f.IsClosed() {
		return Intent{}, false, ErrClosed
	}
	res := C.liq_shim_insurance_fund_credit_inflow(
		f.state.ptr,
		C.uint64_t(account),
		i128ToC(amount),
		C.uint32_t(source),
		C.uint64_t(intentID),
		f.state.errDetail,
	)
	if res.status != C.LIQ_STATUS_OK {
		return Intent{}, false, decodeError("InsuranceFund.CreditInflow", res.status, f.state.errDetail)
	}
	if res.has_intent == 0 {
		return Intent{}, false, nil
	}
	return decodeIntent(res.intent), true, nil
}
