package liquidation

/*
#include "liquidation.h"
*/
import "C"

import (
	"errors"
	"fmt"
)

// Sentinel errors returned by liquidation operations.
var (
	ErrDivisionByZero           = errors.New("liquidation: division by zero")
	ErrArithmeticOverflow       = errors.New("liquidation: arithmetic overflow")
	ErrInvalidParameters        = errors.New("liquidation: invalid parameters")
	ErrNonMonotonicTimestamp    = errors.New("liquidation: non-monotonic timestamp")
	ErrStalePlan                = errors.New("liquidation: stale plan")
	ErrPlanPreconditionMismatch = errors.New("liquidation: plan precondition mismatch")
	ErrMarginModel              = errors.New("liquidation: margin model error")
	ErrUnsupportedNonMonotone   = errors.New("liquidation: unsupported non-monotone predicate")
	ErrNoPendingResult          = errors.New("liquidation: no pending result")
	ErrPoisoned                 = errors.New("liquidation: handle is poisoned")
	ErrInternalPanic            = errors.New("liquidation: internal Rust panic")
	ErrClosed                   = errors.New("liquidation: handle is closed")
	ErrABIMismatch              = errors.New("liquidation: incompatible C ABI version")
)

// StalePlanError describes a confirmed-sequence mismatch returned by PlanHeader.Validate.
type StalePlanError struct {
	Op          string
	ExpectedSeq uint64
	ActualSeq   uint64
	Message     string
}

func (e *StalePlanError) Error() string {
	if e.Message != "" {
		return fmt.Sprintf("liquidation: %s: %s", e.Op, e.Message)
	}
	return fmt.Sprintf("liquidation: %s: stale plan (expected seq %d, actual %d)", e.Op, e.ExpectedSeq, e.ActualSeq)
}

// Is reports whether target matches ErrStalePlan.
func (e *StalePlanError) Is(target error) bool {
	return target == ErrStalePlan
}

// Unwrap returns ErrStalePlan.
func (e *StalePlanError) Unwrap() error {
	return ErrStalePlan
}

// PlanPreconditionMismatchError describes a confirmed-ledger precondition mismatch.
type PlanPreconditionMismatchError struct {
	Op       string
	Field    PreconditionField
	Expected uint64
	Actual   uint64
	Message  string
}

func (e *PlanPreconditionMismatchError) Error() string {
	if e.Message != "" {
		return fmt.Sprintf("liquidation: %s: %s", e.Op, e.Message)
	}
	return fmt.Sprintf("liquidation: %s: plan precondition mismatch on field %d (expected %d, actual %d)",
		e.Op, e.Field, e.Expected, e.Actual)
}

// Is reports whether target matches ErrPlanPreconditionMismatch.
func (e *PlanPreconditionMismatchError) Is(target error) bool {
	return target == ErrPlanPreconditionMismatch
}

// Unwrap returns ErrPlanPreconditionMismatch.
func (e *PlanPreconditionMismatchError) Unwrap() error {
	return ErrPlanPreconditionMismatch
}

// NonMonotonicTimestampError describes a timestamp regression rejected by StateTracker.
type NonMonotonicTimestampError struct {
	Op         string
	PreviousNs uint64
	NowNs      uint64
	Message    string
}

func (e *NonMonotonicTimestampError) Error() string {
	if e.Message != "" {
		return fmt.Sprintf("liquidation: %s: %s", e.Op, e.Message)
	}
	return fmt.Sprintf("liquidation: %s: non-monotonic timestamp (prev=%d, now=%d)", e.Op, e.PreviousNs, e.NowNs)
}

// Is reports whether target matches ErrNonMonotonicTimestamp.
func (e *NonMonotonicTimestampError) Is(target error) bool {
	return target == ErrNonMonotonicTimestamp
}

// Unwrap returns ErrNonMonotonicTimestamp.
func (e *NonMonotonicTimestampError) Unwrap() error {
	return ErrNonMonotonicTimestamp
}

// StatusError represents an operational or FFI boundary error with an owned diagnostic message.
type StatusError struct {
	Op       string
	Status   int32
	Sentinel error
	Message  string
}

func (e *StatusError) Error() string {
	if e.Message != "" {
		return fmt.Sprintf("liquidation: %s (%s): %s", e.Op, StatusName(e.Status), e.Message)
	}
	return fmt.Sprintf("liquidation: %s failed with %s (%d)", e.Op, StatusName(e.Status), e.Status)
}

// Unwrap returns the matching sentinel error, if any.
func (e *StatusError) Unwrap() error {
	return e.Sentinel
}

//go:noinline
func decodeErrorVal(op string, status C.liq_status_t, detail C.liq_error_detail_t) error {
	return decodeError(op, status, &detail)
}

func decodeError(op string, status C.liq_status_t, detail *C.liq_error_detail_t) error {
	var msg string
	if detail != nil {
		// Copy into an owned Go string immediately so subsequent buffer reuse never mutates this error.
		msg = C.GoString(&detail.message[0])
	}
	switch status {
	case C.LIQ_STATUS_STALE_PLAN:
		var expSeq, actSeq uint64
		if detail != nil {
			expSeq = uint64(detail.stale_expected_seq)
			actSeq = uint64(detail.stale_actual_seq)
		}
		return &StalePlanError{
			Op:          op,
			ExpectedSeq: expSeq,
			ActualSeq:   actSeq,
			Message:     msg,
		}
	case C.LIQ_STATUS_PLAN_PRECONDITION_MISMATCH:
		var field PreconditionField
		var exp, act uint64
		if detail != nil {
			field = PreconditionField(detail.precondition_field)
			exp = uint64(detail.precondition_expected)
			act = uint64(detail.precondition_actual)
		}
		return &PlanPreconditionMismatchError{
			Op:       op,
			Field:    field,
			Expected: exp,
			Actual:   act,
			Message:  msg,
		}
	case C.LIQ_STATUS_NON_MONOTONIC_TIMESTAMP:
		var prevNs, nowNs uint64
		if detail != nil {
			prevNs = uint64(detail.non_mono_prev_ns)
			nowNs = uint64(detail.non_mono_now_ns)
		}
		return &NonMonotonicTimestampError{
			Op:         op,
			PreviousNs: prevNs,
			NowNs:      nowNs,
			Message:    msg,
		}
	}

	var sentinel error
	switch status {
	case C.LIQ_STATUS_DIVISION_BY_ZERO:
		sentinel = ErrDivisionByZero
	case C.LIQ_STATUS_ARITHMETIC_OVERFLOW:
		sentinel = ErrArithmeticOverflow
	case C.LIQ_STATUS_INVALID_PARAMETERS:
		sentinel = ErrInvalidParameters
	case C.LIQ_STATUS_MARGIN_MODEL_ERROR:
		sentinel = ErrMarginModel
	case C.LIQ_STATUS_UNSUPPORTED_NON_MONOTONE:
		sentinel = ErrUnsupportedNonMonotone
	case C.LIQ_STATUS_NO_PENDING_RESULT:
		sentinel = ErrNoPendingResult
	case C.LIQ_STATUS_POISONED:
		sentinel = ErrPoisoned
	case C.LIQ_STATUS_INTERNAL_PANIC:
		sentinel = ErrInternalPanic
	}
	return &StatusError{
		Op:       op,
		Status:   int32(status),
		Sentinel: sentinel,
		Message:  msg,
	}
}
