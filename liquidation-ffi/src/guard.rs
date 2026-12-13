//! Panic boundaries, handle poisoning, pointer/alignment/slice validation, and non-overlap checks.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::error::{
    FfiError, LIQ_STATUS_INTERNAL_PANIC, LIQ_STATUS_INVALID_ALIGNMENT, LIQ_STATUS_INVALID_ENUM,
    LIQ_STATUS_INVALID_PARAMETERS, LIQ_STATUS_INVALID_STRUCT_SIZE, LIQ_STATUS_NULL_POINTER,
    LIQ_STATUS_OK, LIQ_STATUS_POISONED, liq_status_t, tls_record_error, tls_record_ok,
};

/// Validates `actual == sizeof(T)`.
#[inline]
pub(crate) fn check_struct_size<T>(actual: u32) -> Result<(), FfiError> {
    if actual as usize != core::mem::size_of::<T>() {
        return Err(FfiError::from(LIQ_STATUS_INVALID_STRUCT_SIZE));
    }
    Ok(())
}

/// Validates a C boolean byte (`0` or `1`).
#[inline]
pub(crate) fn check_bool(raw: u8) -> Result<bool, FfiError> {
    match raw {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(FfiError::simple(
            LIQ_STATUS_INVALID_ENUM,
            "boolean byte must be 0 or 1",
        )),
    }
}

/// Checks whether a pointer is aligned for `T`.
#[inline]
pub(crate) fn check_align<T>(ptr: *const T) -> Result<(), FfiError> {
    #[allow(clippy::manual_is_multiple_of)]
    if (ptr as usize) % core::mem::align_of::<T>() != 0 {
        return Err(FfiError::from(LIQ_STATUS_INVALID_ALIGNMENT));
    }
    Ok(())
}

/// Validates a non-null, aligned `const T *` and returns `&T`.
///
/// # Safety
/// Caller must ensure `ptr` points to a valid initialized `T` for the duration of the call.
#[inline]
pub(crate) unsafe fn read_ref<'a, T>(ptr: *const T) -> Result<&'a T, FfiError> {
    if ptr.is_null() {
        return Err(FfiError::from(LIQ_STATUS_NULL_POINTER));
    }
    check_align(ptr)?;
    // SAFETY: Non-null and aligned checked above; caller guarantees valid readable `T`.
    Ok(unsafe { &*ptr })
}

/// Validates a non-null, aligned `T *` and returns `&mut T`.
///
/// # Safety
/// Caller must ensure `ptr` points to valid writable memory for `T` with exclusive access
/// for the duration of the call.
#[inline]
pub(crate) unsafe fn write_ref<'a, T>(ptr: *mut T) -> Result<&'a mut T, FfiError> {
    if ptr.is_null() {
        return Err(FfiError::from(LIQ_STATUS_NULL_POINTER));
    }
    check_align(ptr)?;
    // SAFETY: Non-null and aligned checked above; caller guarantees exclusive writable `T`.
    Ok(unsafe { &mut *ptr })
}

/// Validates a C array `(ptr, len)` allowing `(NULL, 0)` and rejecting `(NULL, len > 0)`,
/// misalignment, or `len * sizeof(T) > isize::MAX`.
///
/// # Safety
/// When `len > 0`, `ptr` must point to `len` initialized `T` elements valid for the call.
#[inline]
pub(crate) unsafe fn decode_slice<'a, T>(ptr: *const T, len: usize) -> Result<&'a [T], FfiError> {
    if len == 0 {
        if !ptr.is_null() {
            check_align(ptr)?;
        }
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(FfiError::from(LIQ_STATUS_NULL_POINTER));
    }
    check_align(ptr)?;
    let bytes = len
        .checked_mul(core::mem::size_of::<T>())
        .ok_or_else(|| FfiError::from(LIQ_STATUS_INVALID_ALIGNMENT))?;
    if bytes > isize::MAX as usize {
        return Err(FfiError::from(LIQ_STATUS_INVALID_ALIGNMENT));
    }
    // SAFETY: Non-null, aligned, and byte-length <= `isize::MAX` verified above; caller
    // guarantees `len` initialized readable elements for the duration of the call.
    Ok(unsafe { core::slice::from_raw_parts(ptr, len) })
}

/// Validates a mutable C output array `(ptr, len)` allowing `(NULL, 0)` and rejecting
/// `(NULL, len > 0)`, misalignment, or `len * sizeof(T) > isize::MAX`.
///
/// # Safety
/// When `len > 0`, `ptr` must point to `len` writable `T` elements with exclusive access.
#[inline]
pub(crate) unsafe fn decode_mut_slice<'a, T>(
    ptr: *mut T,
    len: usize,
) -> Result<&'a mut [T], FfiError> {
    if len == 0 {
        if !ptr.is_null() {
            check_align(ptr)?;
        }
        return Ok(&mut []);
    }
    if ptr.is_null() {
        return Err(FfiError::from(LIQ_STATUS_NULL_POINTER));
    }
    check_align(ptr)?;
    let bytes = len
        .checked_mul(core::mem::size_of::<T>())
        .ok_or_else(|| FfiError::from(LIQ_STATUS_INVALID_ALIGNMENT))?;
    if bytes > isize::MAX as usize {
        return Err(FfiError::from(LIQ_STATUS_INVALID_ALIGNMENT));
    }
    // SAFETY: Non-null, aligned, and byte-length <= `isize::MAX` verified above; caller
    // guarantees exclusive writable memory for `len` elements.
    Ok(unsafe { core::slice::from_raw_parts_mut(ptr, len) })
}

/// Checks that two non-empty byte ranges do not overlap.
#[inline]
pub(crate) fn check_non_overlap<A, B>(
    a: *const A,
    a_len: usize,
    b: *const B,
    b_len: usize,
) -> Result<(), FfiError> {
    let a_bytes = a_len.saturating_mul(core::mem::size_of::<A>());
    let b_bytes = b_len.saturating_mul(core::mem::size_of::<B>());
    if a_bytes == 0 || b_bytes == 0 {
        return Ok(());
    }
    let a_start = a as usize;
    let b_start = b as usize;
    let a_end = a_start.saturating_add(a_bytes);
    let b_end = b_start.saturating_add(b_bytes);
    if a_start < b_end && b_start < a_end {
        return Err(FfiError::simple(
            LIQ_STATUS_INVALID_PARAMETERS,
            "input and output buffers must not overlap",
        ));
    }
    Ok(())
}

/// Executes a stateless or handle-creating FFI closure inside `catch_unwind`.
#[inline]
pub(crate) fn ffi_guard<F>(f: F) -> liq_status_t
where
    F: FnOnce() -> Result<(), FfiError>,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => {
            tls_record_ok();
            LIQ_STATUS_OK
        }
        Ok(Err(err)) => {
            tls_record_error(&err);
            err.status()
        }
        Err(_) => {
            let err = FfiError::simple(
                LIQ_STATUS_INTERNAL_PANIC,
                "internal Rust panic caught at FFI boundary",
            );
            tls_record_error(&err);
            LIQ_STATUS_INTERNAL_PANIC
        }
    }
}

/// Trait implemented by mutable opaque handles that support panic-poisoning.
pub(crate) trait Poisonable {
    fn is_poisoned(&self) -> bool;
    fn set_poisoned(&mut self);
}

/// Validates `ptr`, checks poisoning, and executes a mutating FFI closure inside `catch_unwind`.
///
/// # Safety
/// If `ptr` is non-null and aligned, it must point to a live, exclusively accessible `T`.
#[inline]
pub(crate) unsafe fn ffi_guard_ptr_mut<T: Poisonable, F>(ptr: *mut T, f: F) -> liq_status_t
where
    F: FnOnce(&mut T) -> Result<(), FfiError>,
{
    // SAFETY: Caller guarantees valid pointer when non-null and aligned.
    let handle = match unsafe { write_ref(ptr) } {
        Ok(h) => h,
        Err(err) => {
            tls_record_error(&err);
            return err.status();
        }
    };
    if handle.is_poisoned() {
        let err = FfiError::from(LIQ_STATUS_POISONED);
        tls_record_error(&err);
        return LIQ_STATUS_POISONED;
    }
    match catch_unwind(AssertUnwindSafe(|| f(handle))) {
        Ok(Ok(())) => {
            tls_record_ok();
            LIQ_STATUS_OK
        }
        Ok(Err(err)) => {
            tls_record_error(&err);
            err.status()
        }
        Err(_) => {
            handle.set_poisoned();
            let err = FfiError::simple(
                LIQ_STATUS_INTERNAL_PANIC,
                "internal Rust panic caught at FFI boundary; handle is now poisoned",
            );
            tls_record_error(&err);
            LIQ_STATUS_INTERNAL_PANIC
        }
    }
}

/// Validates `ptr`, checks poisoning, and executes a read-only FFI closure inside `catch_unwind`.
///
/// # Safety
/// If `ptr` is non-null and aligned, it must point to a live `T` for the duration of the call.
#[inline]
pub(crate) unsafe fn ffi_guard_ptr_read<T: Poisonable, F>(ptr: *const T, f: F) -> liq_status_t
where
    F: FnOnce(&T) -> Result<(), FfiError>,
{
    // SAFETY: Caller guarantees valid pointer when non-null and aligned.
    let handle = match unsafe { read_ref(ptr) } {
        Ok(h) => h,
        Err(err) => {
            tls_record_error(&err);
            return err.status();
        }
    };
    if handle.is_poisoned() {
        let err = FfiError::from(LIQ_STATUS_POISONED);
        tls_record_error(&err);
        return LIQ_STATUS_POISONED;
    }
    ffi_guard(|| f(handle))
}
