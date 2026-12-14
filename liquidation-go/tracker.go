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

type stateTrackerState struct {
	ptr       *C.liq_state_tracker_t
	errDetail *C.liq_error_detail_t
	closed    bool
}

// StateTracker is a copy-safe handle owning a stateful LiquidationStateTracker.
// Callers must synchronize concurrent accesses to the same StateTracker externally.
type StateTracker struct {
	state *stateTrackerState
}

// NewStateTracker creates a StateTracker initialized in PhaseInactive.
// Passing nil for config uses MarginCallConfig defaults.
func NewStateTracker(config *MarginCallConfig) (StateTracker, error) {
	if err := checkABIVersion(); err != nil {
		return StateTracker{}, err
	}
	errDetail := (*C.liq_error_detail_t)(C.calloc(1, C.sizeof_liq_error_detail_t))
	if errDetail == nil {
		return StateTracker{}, fmt.Errorf("liquidation: C.calloc failed for StateTracker errDetail")
	}
	var hasCfg C.uint8_t
	var cfgC C.liq_margin_call_config_t
	if config != nil {
		hasCfg = 1
		cfgC = config.toC()
	}
	var raw *C.liq_state_tracker_t
	st := C.liq_shim_state_tracker_create(hasCfg, cfgC, &raw, errDetail)
	if st != C.LIQ_STATUS_OK {
		err := decodeError("NewStateTracker", st, errDetail)
		C.free(unsafe.Pointer(errDetail))
		return StateTracker{}, err
	}
	return StateTracker{
		state: &stateTrackerState{
			ptr:       raw,
			errDetail: errDetail,
		},
	}, nil
}

// Close releases native StateTracker resources once.
// It is idempotent and safe to call on zero-value or copied handles.
func (t StateTracker) Close() error {
	if t.state == nil || t.state.closed {
		return nil
	}
	C.liq_state_tracker_destroy(t.state.ptr)
	t.state.ptr = nil
	if t.state.errDetail != nil {
		C.free(unsafe.Pointer(t.state.errDetail))
		t.state.errDetail = nil
	}
	t.state.closed = true
	return nil
}

// IsClosed reports whether the handle is zero-value or has been closed.
func (t StateTracker) IsClosed() bool {
	return t.state == nil || t.state.closed
}

// Phase reads the current operational PhaseState.
func (t StateTracker) Phase() (PhaseState, error) {
	if t.IsClosed() {
		return PhaseState{}, ErrClosed
	}
	res := C.liq_shim_state_tracker_phase(t.state.ptr, t.state.errDetail)
	if res.status != C.LIQ_STATUS_OK {
		return PhaseState{}, decodeError("StateTracker.Phase", res.status, t.state.errDetail)
	}
	return phaseStateFromC(res.phase), nil
}

// LastHealth reads the most recently assessed AccountHealth and whether one exists.
func (t StateTracker) LastHealth() (AccountHealth, bool, error) {
	if t.IsClosed() {
		return 0, false, ErrClosed
	}
	res := C.liq_shim_state_tracker_last_health(t.state.ptr, t.state.errDetail)
	if res.status != C.LIQ_STATUS_OK {
		return 0, false, decodeError("StateTracker.LastHealth", res.status, t.state.errDetail)
	}
	if res.has_health == 0 {
		return 0, false, nil
	}
	return AccountHealth(res.health), true, nil
}

// CureTarget reads the configured CloseoutTarget.
func (t StateTracker) CureTarget() (CloseoutTarget, error) {
	if t.IsClosed() {
		return 0, ErrClosed
	}
	res := C.liq_shim_state_tracker_cure_target(t.state.ptr, t.state.errDetail)
	if res.status != C.LIQ_STATUS_OK {
		return 0, decodeError("StateTracker.CureTarget", res.status, t.state.errDetail)
	}
	return CloseoutTarget(res.value), nil
}

// OnSnapshot updates phase state from snapshot and monotonic timestamp nowNs.
func (t StateTracker) OnSnapshot(snapshot AccountSnapshot, nowNs uint64) (PhaseState, error) {
	if t.IsClosed() {
		return PhaseState{}, ErrClosed
	}
	res := C.liq_shim_state_tracker_on_snapshot(t.state.ptr, snapshot.toC(), C.uint64_t(nowNs), t.state.errDetail)
	if res.status != C.LIQ_STATUS_OK {
		return PhaseState{}, decodeError("StateTracker.OnSnapshot", res.status, t.state.errDetail)
	}
	return phaseStateFromC(res.phase), nil
}

// OnSnapshotWithOpenPositions updates phase state using explicit hasOpenPositions knowledge.
func (t StateTracker) OnSnapshotWithOpenPositions(
	snapshot AccountSnapshot,
	nowNs uint64,
	hasOpenPositions bool,
) (PhaseState, error) {
	if t.IsClosed() {
		return PhaseState{}, ErrClosed
	}
	res := C.liq_shim_state_tracker_on_snapshot_with_open_positions(
		t.state.ptr,
		snapshot.toC(),
		C.uint64_t(nowNs),
		boolToU8(hasOpenPositions),
		t.state.errDetail,
	)
	if res.status != C.LIQ_STATUS_OK {
		return PhaseState{}, decodeError("StateTracker.OnSnapshotWithOpenPositions", res.status, t.state.errDetail)
	}
	return phaseStateFromC(res.phase), nil
}

// OnAuctionStarted transitions StateTracker into PhaseAuctionPending.
func (t StateTracker) OnAuctionStarted(auctionID uint64, deadlineNs uint64) error {
	if t.IsClosed() {
		return ErrClosed
	}
	st := C.liq_shim_state_tracker_on_auction_started(
		t.state.ptr,
		C.uint64_t(auctionID),
		C.uint64_t(deadlineNs),
		t.state.errDetail,
	)
	if st != C.LIQ_STATUS_OK {
		return decodeError("StateTracker.OnAuctionStarted", st, t.state.errDetail)
	}
	return nil
}

// OnCloseoutResult applies a Stage-2/3 CloseoutOutcome and returns the resulting XynthexOutcome.
func (t StateTracker) OnCloseoutResult(
	outcome CloseoutOutcome,
	hasOpenPositionsOrSellable bool,
	hasDeficit bool,
) (XynthexOutcome, error) {
	if t.IsClosed() {
		return 0, ErrClosed
	}
	res := C.liq_shim_state_tracker_on_closeout_result(
		t.state.ptr,
		C.uint32_t(outcome),
		boolToU8(hasOpenPositionsOrSellable),
		boolToU8(hasDeficit),
		t.state.errDetail,
	)
	if res.status != C.LIQ_STATUS_OK {
		return 0, decodeError("StateTracker.OnCloseoutResult", res.status, t.state.errDetail)
	}
	return XynthexOutcome(res.value), nil
}

// OnDeficitResolved records a terminal confirmed deficit resolution outcome.
func (t StateTracker) OnDeficitResolved(outcome CloseOutcome) (XynthexOutcome, error) {
	if t.IsClosed() {
		return 0, ErrClosed
	}
	res := C.liq_shim_state_tracker_on_deficit_resolved(
		t.state.ptr,
		C.uint32_t(outcome),
		t.state.errDetail,
	)
	if res.status != C.LIQ_STATUS_OK {
		return 0, decodeError("StateTracker.OnDeficitResolved", res.status, t.state.errDetail)
	}
	return XynthexOutcome(res.value), nil
}
