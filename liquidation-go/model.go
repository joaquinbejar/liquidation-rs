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

type linearModelState struct {
	ptr    *C.liq_linear_model_t
	closed bool
}

// LinearModel is an immutable, copy-safe handle wrapping PerPositionLinearModel.
//
// After creation it is safe for concurrent read-only sharing across goroutines
// until Close() is called after all readers finish. LinearModel owns no mutable
// error buffer; query errors are returned via by-value C shims (or Scratch).
type LinearModel struct {
	state *linearModelState
}

// NewLinearModel allocates an immutable LinearModel with exact rational per-instrument
// rates and mandatory defaultRates fallback.
func NewLinearModel(entries []LinearInstrumentEntry, defaultRates LinearInstrumentRates) (LinearModel, error) {
	if err := checkABIVersion(); err != nil {
		return LinearModel{}, err
	}
	var cEntries *C.liq_linear_instrument_entry_t
	var cLen C.size_t
	if n := len(entries); n > 0 {
		if err := checkSliceAllocLen(n, C.sizeof_liq_linear_instrument_entry_t); err != nil {
			return LinearModel{}, err
		}
		cEntries = (*C.liq_linear_instrument_entry_t)(C.calloc(C.size_t(n), C.sizeof_liq_linear_instrument_entry_t))
		if cEntries == nil {
			return LinearModel{}, fmt.Errorf("liquidation: C.calloc failed for %d linear model entries", n)
		}
		defer C.free(unsafe.Pointer(cEntries))
		dst := unsafe.Slice(cEntries, n)
		for i := range entries {
			dst[i] = C.liq_linear_instrument_entry_t{
				instrument_id: C.uint64_t(entries[i].InstrumentID),
				rates:         entries[i].Rates.toC(),
			}
		}
		cLen = C.size_t(n)
	}
	res := C.liq_shim_linear_model_create(cEntries, cLen, defaultRates.toC())
	if res.status != C.LIQ_STATUS_OK {
		return LinearModel{}, decodeErrorVal("NewLinearModel", res.status, res.err_detail)
	}
	return LinearModel{
		state: &linearModelState{ptr: res.model},
	}, nil
}

// Close releases the underlying native LinearModel once.
// It is idempotent and safe to call on zero-value or copied handles.
func (m LinearModel) Close() error {
	if m.state == nil || m.state.closed {
		return nil
	}
	C.liq_linear_model_destroy(m.state.ptr)
	m.state.ptr = nil
	m.state.closed = true
	return nil
}

// IsClosed reports whether the handle is zero-value or has been closed.
func (m LinearModel) IsClosed() bool {
	return m.state == nil || m.state.closed
}

// RatesFor looks up the exact configured rates for instrumentID (falling back to defaultRates).
func (m LinearModel) RatesFor(instrumentID uint64) (LinearInstrumentRates, error) {
	if m.IsClosed() {
		return LinearInstrumentRates{}, ErrClosed
	}
	res := C.liq_shim_linear_model_rates_for(m.state.ptr, C.uint64_t(instrumentID))
	if res.status != C.LIQ_STATUS_OK {
		return LinearInstrumentRates{}, decodeErrorVal("LinearModel.RatesFor", res.status, res.err_detail)
	}
	return linearRatesFromC(res.rates), nil
}

// PositionMargin computes conservative (InitialMargin, MaintenanceMargin) for a single position.
func (m LinearModel) PositionMargin(pos PositionSnapshot) (MarginPair, error) {
	if m.IsClosed() {
		return MarginPair{}, ErrClosed
	}
	res := C.liq_shim_linear_model_position_margin(m.state.ptr, pos.toC())
	if res.status != C.LIQ_STATUS_OK {
		return MarginPair{}, decodeErrorVal("LinearModel.PositionMargin", res.status, res.err_detail)
	}
	return MarginPair{
		InitialMargin:     i128FromC(res.im),
		MaintenanceMargin: i128FromC(res.mm),
	}, nil
}

// MarginFor computes total (InitialMargin, MaintenanceMargin) across positions.
func (m LinearModel) MarginFor(positions []PositionSnapshot) (MarginPair, error) {
	if m.IsClosed() {
		return MarginPair{}, ErrClosed
	}
	cPos, cLen, err := allocPositionsC(positions)
	if err != nil {
		return MarginPair{}, err
	}
	if cPos != nil {
		defer C.free(unsafe.Pointer(cPos))
	}
	res := C.liq_shim_linear_model_margin_for(m.state.ptr, cPos, cLen)
	if res.status != C.LIQ_STATUS_OK {
		return MarginPair{}, decodeErrorVal("LinearModel.MarginFor", res.status, res.err_detail)
	}
	return MarginPair{
		InitialMargin:     i128FromC(res.im),
		MaintenanceMargin: i128FromC(res.mm),
	}, nil
}

// OptionLiquidationPrice runs the guarded single-leg short option liquidation price check.
func (m LinearModel) OptionLiquidationPrice(
	snapshot AccountSnapshot,
	positions []PositionSnapshot,
	params OptionLiqParams,
) (PriceResult, error) {
	if m.IsClosed() {
		return PriceResult{}, ErrClosed
	}
	cPos, cLen, err := allocPositionsC(positions)
	if err != nil {
		return PriceResult{}, err
	}
	if cPos != nil {
		defer C.free(unsafe.Pointer(cPos))
	}
	res := C.liq_shim_option_liquidation_price(m.state.ptr, snapshot.toC(), cPos, cLen, params.toC())
	if res.status != C.LIQ_STATUS_OK {
		return PriceResult{}, decodeErrorVal("LinearModel.OptionLiquidationPrice", res.status, res.err_detail)
	}
	return priceResultFromC(res.result), nil
}
