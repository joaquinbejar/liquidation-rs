//! C ABI status codes, thread-local structured error details, and [`LiquidationError`] mapping.

use core::cell::UnsafeCell;
use core::ffi::c_char;
use core::fmt::Write as _;

use liquidation_core::types::{LiquidationError, PlanPreconditionField};

/// Signed 32-bit C ABI status code returned by all fallible `liq_*` functions.
pub type liq_status_t = i32;

/// Operation succeeded.
pub const LIQ_STATUS_OK: liq_status_t = 0;
/// Required pointer argument was `NULL` (or `(NULL, len > 0)`).
pub const LIQ_STATUS_NULL_POINTER: liq_status_t = -1;
/// `struct_size` did not match the accepted size for this ABI version.
pub const LIQ_STATUS_INVALID_STRUCT_SIZE: liq_status_t = -2;
/// Caller-supplied output buffer capacity was smaller than required (`*out_len` written).
pub const LIQ_STATUS_BUFFER_TOO_SMALL: liq_status_t = -3;
/// Raw C enum discriminant or boolean byte was outside its valid domain.
pub const LIQ_STATUS_INVALID_ENUM: liq_status_t = -4;
/// Pointer did not satisfy required alignment or `len * sizeof(T)` overflowed `isize::MAX`.
pub const LIQ_STATUS_INVALID_ALIGNMENT: liq_status_t = -5;
/// Division by zero in exact integer or rational arithmetic.
pub const LIQ_STATUS_DIVISION_BY_ZERO: liq_status_t = -10;
/// Checked integer arithmetic overflowed representable bounds.
pub const LIQ_STATUS_ARITHMETIC_OVERFLOW: liq_status_t = -11;
/// Invalid configuration, book ordering, or input parameters.
pub const LIQ_STATUS_INVALID_PARAMETERS: liq_status_t = -12;
/// Timestamp decreased strictly below the previously observed monotonic timestamp.
pub const LIQ_STATUS_NON_MONOTONIC_TIMESTAMP: liq_status_t = -13;
/// Confirmed sequence mismatch (`LiquidationError::StalePlan`).
pub const LIQ_STATUS_STALE_PLAN: liq_status_t = -14;
/// Margin model failure (`LiquidationError::MarginModel`).
pub const LIQ_STATUS_MARGIN_MODEL_ERROR: liq_status_t = -15;
/// Non-monotone predicate encountered where monotonicity is required.
pub const LIQ_STATUS_UNSUPPORTED_NON_MONOTONE: liq_status_t = -16;
/// Confirmed-ledger precondition mismatch (`LiquidationError::PlanPreconditionMismatch`).
pub const LIQ_STATUS_PLAN_PRECONDITION_MISMATCH: liq_status_t = -17;
/// No matching pending result stored in `liq_scratch_t` for the supplied `result_gen`.
pub const LIQ_STATUS_NO_PENDING_RESULT: liq_status_t = -20;
/// Mutable handle caught an internal Rust panic on an earlier call and is poisoned.
pub const LIQ_STATUS_POISONED: liq_status_t = -98;
/// Internal Rust panic caught at the FFI boundary during this call (handle is now poisoned).
pub const LIQ_STATUS_INTERNAL_PANIC: liq_status_t = -99;

/// Closed enumeration of [`crate::types::liq_plan_header_t`] precondition fields checked by
/// [`crate::health::liq_plan_header_validate`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_precondition_field_t {
    /// Not a precondition-mismatch error.
    LIQ_PRECONDITION_NONE = 0,
    /// Target account identifier (`PlanHeader::account_id`).
    LIQ_PRECONDITION_ACCOUNT_ID = 1,
    /// Open resting order count (`PlanHeader::expected_open_orders`).
    LIQ_PRECONDITION_OPEN_ORDERS = 2,
    /// Deterministic open-position digest (`PlanHeader::expected_position_digest`).
    LIQ_PRECONDITION_POSITION_DIGEST = 3,
}

/// Thread-local structured diagnostic detail populated when any FFI call fails.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct liq_error_detail_t {
    /// Must equal `sizeof(liq_error_detail_t)`.
    pub struct_size: u32,
    /// Last `liq_status_t` recorded on the calling thread (`0` if last call succeeded).
    pub status: liq_status_t,
    /// Precondition field discriminant when `status == LIQ_STATUS_PLAN_PRECONDITION_MISMATCH`.
    pub precondition_field: u32,
    /// Reserved padding (always `0`).
    pub _pad0: u32,
    /// Expected confirmed sequence when `status == LIQ_STATUS_STALE_PLAN`.
    pub stale_expected_seq: u64,
    /// Actual confirmed sequence when `status == LIQ_STATUS_STALE_PLAN`.
    pub stale_actual_seq: u64,
    /// Expected precondition value when `status == LIQ_STATUS_PLAN_PRECONDITION_MISMATCH`.
    pub precondition_expected: u64,
    /// Actual precondition value when `status == LIQ_STATUS_PLAN_PRECONDITION_MISMATCH`.
    pub precondition_actual: u64,
    /// Previous monotonic timestamp when `status == LIQ_STATUS_NON_MONOTONIC_TIMESTAMP`.
    pub non_mono_prev_ns: u64,
    /// Rejected timestamp when `status == LIQ_STATUS_NON_MONOTONIC_TIMESTAMP`.
    pub non_mono_now_ns: u64,
    /// Inline NUL-terminated UTF-8 diagnostic message.
    pub message: [c_char; 256],
}

/// Internal compact error captured before formatting into thread-local storage.
#[derive(Debug, Clone)]
pub(crate) enum FfiError {
    Simple(liq_status_t, &'static str),
    Core(LiquidationError),
}

impl FfiError {
    #[inline]
    pub(crate) const fn simple(status: liq_status_t, msg: &'static str) -> Self {
        Self::Simple(status, msg)
    }

    #[inline]
    pub(crate) const fn status(&self) -> liq_status_t {
        match self {
            Self::Simple(status, _) => *status,
            Self::Core(err) => map_core_error(err),
        }
    }
}

impl From<liq_status_t> for FfiError {
    #[inline]
    fn from(status: liq_status_t) -> Self {
        Self::Simple(status, status_default_msg(status))
    }
}

impl From<LiquidationError> for FfiError {
    #[inline]
    fn from(err: LiquidationError) -> Self {
        Self::Core(err)
    }
}

/// Maps a [`LiquidationError`] to its exact [`liq_status_t`] code.
#[inline]
#[must_use]
pub const fn map_core_error(err: &LiquidationError) -> liq_status_t {
    match err {
        LiquidationError::DivisionByZero => LIQ_STATUS_DIVISION_BY_ZERO,
        LiquidationError::ArithmeticOverflow => LIQ_STATUS_ARITHMETIC_OVERFLOW,
        LiquidationError::InvalidParameters(_) => LIQ_STATUS_INVALID_PARAMETERS,
        LiquidationError::NonMonotonicTimestamp { .. } => LIQ_STATUS_NON_MONOTONIC_TIMESTAMP,
        LiquidationError::StalePlan { .. } => LIQ_STATUS_STALE_PLAN,
        LiquidationError::PlanPreconditionMismatch { .. } => LIQ_STATUS_PLAN_PRECONDITION_MISMATCH,
        LiquidationError::MarginModel(_) => LIQ_STATUS_MARGIN_MODEL_ERROR,
        LiquidationError::UnsupportedNonMonotone => LIQ_STATUS_UNSUPPORTED_NON_MONOTONE,
        _ => LIQ_STATUS_INVALID_PARAMETERS,
    }
}

const fn status_default_msg(status: liq_status_t) -> &'static str {
    match status {
        LIQ_STATUS_OK => "ok",
        LIQ_STATUS_NULL_POINTER => "null pointer",
        LIQ_STATUS_INVALID_STRUCT_SIZE => "invalid struct_size",
        LIQ_STATUS_BUFFER_TOO_SMALL => "output buffer too small",
        LIQ_STATUS_INVALID_ENUM => "invalid enum or boolean discriminant",
        LIQ_STATUS_INVALID_ALIGNMENT => "invalid pointer alignment or byte-length overflow",
        LIQ_STATUS_DIVISION_BY_ZERO => "division by zero",
        LIQ_STATUS_ARITHMETIC_OVERFLOW => "arithmetic overflow",
        LIQ_STATUS_INVALID_PARAMETERS => "invalid parameters",
        LIQ_STATUS_NON_MONOTONIC_TIMESTAMP => "non-monotonic timestamp",
        LIQ_STATUS_STALE_PLAN => "stale plan",
        LIQ_STATUS_MARGIN_MODEL_ERROR => "margin model error",
        LIQ_STATUS_UNSUPPORTED_NON_MONOTONE => "unsupported non-monotone predicate",
        LIQ_STATUS_PLAN_PRECONDITION_MISMATCH => "plan precondition mismatch",
        LIQ_STATUS_NO_PENDING_RESULT => "no pending result for requested result_gen",
        LIQ_STATUS_POISONED => "handle is poisoned",
        LIQ_STATUS_INTERNAL_PANIC => "internal panic caught at FFI boundary",
        _ => "unknown status",
    }
}

pub(crate) fn write_msg_bytes(dst: &mut [u8; 256], msg: &str) {
    dst.fill(0);
    let bytes = msg.as_bytes();
    let n = bytes.len().min(255);
    dst[..n].copy_from_slice(&bytes[..n]);
    dst[n] = 0;
}

struct FixedWriter<'a> {
    buf: &'a mut [u8; 256],
    len: usize,
}

impl core::fmt::Write for FixedWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let avail = 255usize.saturating_sub(self.len);
        let bytes = s.as_bytes();
        let n = bytes.len().min(avail);
        self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
        self.len += n;
        Ok(())
    }
}

fn write_fmt_msg(dst: &mut [u8; 256], args: core::fmt::Arguments<'_>) {
    dst.fill(0);
    let mut w = FixedWriter { buf: dst, len: 0 };
    let _ = w.write_fmt(args);
    dst[w.len] = 0;
}

#[repr(C)]
struct TlsErrorState {
    status: liq_status_t,
    precondition_field: u32,
    stale_expected_seq: u64,
    stale_actual_seq: u64,
    precondition_expected: u64,
    precondition_actual: u64,
    non_mono_prev_ns: u64,
    non_mono_now_ns: u64,
    message: [u8; 256],
}

impl TlsErrorState {
    const fn ok() -> Self {
        let mut message = [0u8; 256];
        message[0] = b'o';
        message[1] = b'k';
        Self {
            status: LIQ_STATUS_OK,
            precondition_field: 0,
            stale_expected_seq: 0,
            stale_actual_seq: 0,
            precondition_expected: 0,
            precondition_actual: 0,
            non_mono_prev_ns: 0,
            non_mono_now_ns: 0,
            message,
        }
    }
}

thread_local! {
    static LAST_ERROR: UnsafeCell<TlsErrorState> = const { UnsafeCell::new(TlsErrorState::ok()) };
}

#[inline]
pub(crate) fn tls_record_ok() {
    LAST_ERROR.with(|cell| {
        // SAFETY: Thread-local `UnsafeCell` is accessed solely on the owning thread with no
        // overlapping borrows (`tls_record_ok` writes fields inline without re-entrancy).
        let state = unsafe { &mut *cell.get() };
        state.status = LIQ_STATUS_OK;
        state.precondition_field = 0;
        state.stale_expected_seq = 0;
        state.stale_actual_seq = 0;
        state.precondition_expected = 0;
        state.precondition_actual = 0;
        state.non_mono_prev_ns = 0;
        state.non_mono_now_ns = 0;
        state.message[0] = b'o';
        state.message[1] = b'k';
        state.message[2] = 0;
    });
}

#[inline(never)]
pub(crate) fn tls_record_error(err: &FfiError) {
    LAST_ERROR.with(|cell| {
        // SAFETY: Thread-local `UnsafeCell` is accessed solely on the owning thread with no
        // overlapping borrows.
        let state = unsafe { &mut *cell.get() };
        state.precondition_field = liq_precondition_field_t::LIQ_PRECONDITION_NONE as u32;
        state.stale_expected_seq = 0;
        state.stale_actual_seq = 0;
        state.precondition_expected = 0;
        state.precondition_actual = 0;
        state.non_mono_prev_ns = 0;
        state.non_mono_now_ns = 0;
        match err {
            FfiError::Simple(status, msg) => {
                state.status = *status;
                write_msg_bytes(&mut state.message, msg);
            }
            FfiError::Core(core_err) => {
                state.status = map_core_error(core_err);
                match core_err {
                    LiquidationError::DivisionByZero => {
                        write_msg_bytes(&mut state.message, "division by zero");
                    }
                    LiquidationError::ArithmeticOverflow => {
                        write_msg_bytes(&mut state.message, "arithmetic overflow");
                    }
                    LiquidationError::InvalidParameters(msg) => {
                        write_msg_bytes(&mut state.message, msg);
                    }
                    LiquidationError::NonMonotonicTimestamp {
                        previous_ns,
                        now_ns,
                    } => {
                        state.non_mono_prev_ns = *previous_ns;
                        state.non_mono_now_ns = *now_ns;
                        write_fmt_msg(
                            &mut state.message,
                            format_args!("non-monotonic timestamp: prev={previous_ns}, now={now_ns}"),
                        );
                    }
                    LiquidationError::StalePlan {
                        expected_seq,
                        actual_seq,
                    } => {
                        state.stale_expected_seq = *expected_seq;
                        state.stale_actual_seq = *actual_seq;
                        write_fmt_msg(
                            &mut state.message,
                            format_args!(
                                "stale plan: expected confirmed seq {expected_seq}, actual {actual_seq}"
                            ),
                        );
                    }
                    LiquidationError::PlanPreconditionMismatch {
                        field,
                        expected,
                        actual,
                    } => {
                        state.precondition_field = match field {
                            PlanPreconditionField::AccountId => {
                                liq_precondition_field_t::LIQ_PRECONDITION_ACCOUNT_ID as u32
                            }
                            PlanPreconditionField::OpenOrders => {
                                liq_precondition_field_t::LIQ_PRECONDITION_OPEN_ORDERS as u32
                            }
                            PlanPreconditionField::PositionDigest => {
                                liq_precondition_field_t::LIQ_PRECONDITION_POSITION_DIGEST as u32
                            }
                        };
                        state.precondition_expected = *expected;
                        state.precondition_actual = *actual;
                        write_fmt_msg(
                            &mut state.message,
                            format_args!(
                                "plan precondition mismatch on {field:?}: expected {expected}, actual {actual}"
                            ),
                        );
                    }
                    LiquidationError::MarginModel(msg) => {
                        write_fmt_msg(
                            &mut state.message,
                            format_args!("margin model failure: {msg}"),
                        );
                    }
                    LiquidationError::UnsupportedNonMonotone => {
                        write_msg_bytes(
                            &mut state.message,
                            "non-monotone predicate does not permit bisection",
                        );
                    }
                    _ => {
                        write_msg_bytes(&mut state.message, "unknown liquidation error");
                    }
                }
            }
        }
    });
}

/// Copies the calling thread's most recent error detail into `*out`.
///
/// Does not overwrite the stored thread-local error state if `out` validation fails.
///
/// # Safety
/// `out` must be a valid, aligned, writable `liq_error_detail_t` with `out->struct_size == sizeof(liq_error_detail_t)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_last_error_detail(out: *mut liq_error_detail_t) -> liq_status_t {
    if out.is_null() {
        return LIQ_STATUS_NULL_POINTER;
    }
    #[allow(clippy::manual_is_multiple_of)]
    if (out as usize) % core::mem::align_of::<liq_error_detail_t>() != 0 {
        return LIQ_STATUS_INVALID_ALIGNMENT;
    }
    // SAFETY: Non-null and aligned checked above; caller guarantees writable `liq_error_detail_t`.
    let out_ref = unsafe { &mut *out };
    if out_ref.struct_size as usize != core::mem::size_of::<liq_error_detail_t>() {
        return LIQ_STATUS_INVALID_STRUCT_SIZE;
    }
    LAST_ERROR.with(|cell| {
        // SAFETY: Thread-local `UnsafeCell` is read solely on the owning thread with no active mutable borrow.
        let state = unsafe { &*cell.get() };
        out_ref.status = state.status;
        out_ref.precondition_field = state.precondition_field;
        out_ref._pad0 = 0;
        out_ref.stale_expected_seq = state.stale_expected_seq;
        out_ref.stale_actual_seq = state.stale_actual_seq;
        out_ref.precondition_expected = state.precondition_expected;
        out_ref.precondition_actual = state.precondition_actual;
        out_ref.non_mono_prev_ns = state.non_mono_prev_ns;
        out_ref.non_mono_now_ns = state.non_mono_now_ns;
        for (dst, &src) in out_ref.message.iter_mut().zip(state.message.iter()) {
            *dst = src as c_char;
        }
    });
    LIQ_STATUS_OK
}

/// Returns a pointer to the calling thread's most recent NUL-terminated error message.
///
/// # Lifetime & Thread Safety
/// The returned pointer remains valid on the calling thread until the next `liq_*` FFI call
/// on that same thread. For cross-thread or owned capture, prefer [`liq_last_error_detail`].
#[must_use]
#[unsafe(no_mangle)]
pub extern "C" fn liq_last_error_message() -> *const c_char {
    LAST_ERROR.with(|cell| {
        // SAFETY: Thread-local `UnsafeCell` holds a fixed inline `[u8; 256]` NUL-terminated buffer
        // that never reallocates or moves for the lifetime of the thread.
        let state = unsafe { &*cell.get() };
        state.message.as_ptr().cast::<c_char>()
    })
}

/// Returns a static NUL-terminated string name for `status`.
#[must_use]
#[unsafe(no_mangle)]
pub extern "C" fn liq_status_name(status: liq_status_t) -> *const c_char {
    let s: &'static [u8] = match status {
        LIQ_STATUS_OK => b"LIQ_STATUS_OK\0",
        LIQ_STATUS_NULL_POINTER => b"LIQ_STATUS_NULL_POINTER\0",
        LIQ_STATUS_INVALID_STRUCT_SIZE => b"LIQ_STATUS_INVALID_STRUCT_SIZE\0",
        LIQ_STATUS_BUFFER_TOO_SMALL => b"LIQ_STATUS_BUFFER_TOO_SMALL\0",
        LIQ_STATUS_INVALID_ENUM => b"LIQ_STATUS_INVALID_ENUM\0",
        LIQ_STATUS_INVALID_ALIGNMENT => b"LIQ_STATUS_INVALID_ALIGNMENT\0",
        LIQ_STATUS_DIVISION_BY_ZERO => b"LIQ_STATUS_DIVISION_BY_ZERO\0",
        LIQ_STATUS_ARITHMETIC_OVERFLOW => b"LIQ_STATUS_ARITHMETIC_OVERFLOW\0",
        LIQ_STATUS_INVALID_PARAMETERS => b"LIQ_STATUS_INVALID_PARAMETERS\0",
        LIQ_STATUS_NON_MONOTONIC_TIMESTAMP => b"LIQ_STATUS_NON_MONOTONIC_TIMESTAMP\0",
        LIQ_STATUS_STALE_PLAN => b"LIQ_STATUS_STALE_PLAN\0",
        LIQ_STATUS_MARGIN_MODEL_ERROR => b"LIQ_STATUS_MARGIN_MODEL_ERROR\0",
        LIQ_STATUS_UNSUPPORTED_NON_MONOTONE => b"LIQ_STATUS_UNSUPPORTED_NON_MONOTONE\0",
        LIQ_STATUS_PLAN_PRECONDITION_MISMATCH => b"LIQ_STATUS_PLAN_PRECONDITION_MISMATCH\0",
        LIQ_STATUS_NO_PENDING_RESULT => b"LIQ_STATUS_NO_PENDING_RESULT\0",
        LIQ_STATUS_POISONED => b"LIQ_STATUS_POISONED\0",
        LIQ_STATUS_INTERNAL_PANIC => b"LIQ_STATUS_INTERNAL_PANIC\0",
        _ => b"LIQ_STATUS_UNKNOWN\0",
    };
    s.as_ptr().cast::<c_char>()
}
