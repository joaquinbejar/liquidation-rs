//! Stable C11 ABI (`0.1`) bindings for `liquidation-core` and `liquidation-backstop`.
//!
//! This crate is the sole workspace crate permitted to contain `unsafe` code for the
//! `extern "C"` boundary (`unsafe_op_in_unsafe_fn = "deny"`, `undocumented_unsafe_blocks = "deny"`).
//! `liquidation-core`, `liquidation-backstop`, `liquidation-analytics`, and `liquidation-rs`
//! retain `#![forbid(unsafe_code)]`.

#![allow(non_camel_case_types)]

use core::ffi::c_char;

pub mod adl;
pub mod backstop;
pub mod closeout;
pub mod error;
mod guard;
pub mod health;
pub mod intent;
pub mod model;
pub mod prices;
pub mod scratch;
pub mod types;

pub use adl::*;
pub use backstop::*;
pub use closeout::*;
pub use error::*;
pub use health::*;
pub use intent::*;
pub use model::*;
pub use prices::*;
pub use scratch::*;
pub use types::*;

/// C ABI major version (`0` while pre-1.0; minor bumps are breaking while `major == 0`).
pub const LIQ_ABI_MAJOR: u32 = 0;

/// C ABI minor version (`1` for ABI `0.1`).
pub const LIQ_ABI_MINOR: u32 = 1;

/// C ABI patch version (`0` for ABI `0.1.0`).
pub const LIQ_ABI_PATCH: u32 = 0;

/// C ABI version descriptor returned by [`liq_abi_version`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_abi_version_t {
    /// ABI major version (`LIQ_ABI_MAJOR`).
    pub major: u32,
    /// ABI minor version (`LIQ_ABI_MINOR`).
    pub minor: u32,
    /// ABI patch version (`LIQ_ABI_PATCH`).
    pub patch: u32,
    /// Reserved capability bitmask (`0` in ABI `0.1`).
    pub feature_flags: u32,
}

/// Returns the C ABI version descriptor (`0.1.0`, `feature_flags = 0`).
#[must_use]
#[unsafe(no_mangle)]
pub extern "C" fn liq_abi_version() -> liq_abi_version_t {
    liq_abi_version_t {
        major: LIQ_ABI_MAJOR,
        minor: LIQ_ABI_MINOR,
        patch: LIQ_ABI_PATCH,
        feature_flags: 0,
    }
}

/// Returns a static NUL-terminated UTF-8 string containing the `liquidation-ffi` crate version.
#[must_use]
#[unsafe(no_mangle)]
pub extern "C" fn liq_crate_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0")
        .as_ptr()
        .cast::<c_char>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::{ffi_guard_ptr_mut, ffi_guard_ptr_read};

    #[test]
    fn panic_poisons_scratch_tracker_and_insurance_fund_with_safe_destroy() {
        // 1. liq_scratch_t
        let mut scratch: *mut liq_scratch_t = core::ptr::null_mut();
        // SAFETY: `scratch` is a valid aligned local pointer.
        let rc = unsafe { liq_scratch_create(4, 8, 4, &mut scratch) };
        assert_eq!(rc, LIQ_STATUS_OK);
        assert!(!scratch.is_null());

        let mut poisoned_flag: u8 = 99;
        // SAFETY: `scratch` is live and `poisoned_flag` is valid writable memory.
        let rc = unsafe { liq_scratch_is_poisoned(scratch, &mut poisoned_flag) };
        assert_eq!(rc, LIQ_STATUS_OK);
        assert_eq!(poisoned_flag, 0);

        // SAFETY: `scratch` is live; panicking inside `ffi_guard_ptr_mut` tests poisoning.
        let st = unsafe {
            ffi_guard_ptr_mut(scratch, |_| -> Result<(), crate::error::FfiError> {
                panic!("injected scratch panic");
            })
        };
        assert_eq!(st, LIQ_STATUS_INTERNAL_PANIC);

        // SAFETY: `scratch` is still live (poisoned) and `poisoned_flag` is writable.
        let rc = unsafe { liq_scratch_is_poisoned(scratch, &mut poisoned_flag) };
        assert_eq!(rc, LIQ_STATUS_OK);
        assert_eq!(poisoned_flag, 1);

        // Subsequent mutating & reading calls return LIQ_STATUS_POISONED.
        // SAFETY: `scratch` is live; poisoned handle returns `LIQ_STATUS_POISONED`.
        let rc = unsafe { liq_scratch_clear(scratch) };
        assert_eq!(rc, LIQ_STATUS_POISONED);
        let mut out_len: usize = 99;
        // SAFETY: `scratch` and `out_len` are valid; `cap == 0` allows NULL `out_intents`.
        let rc = unsafe {
            liq_scratch_copy_intents(
                scratch,
                1,
                core::ptr::null_mut(),
                0,
                &mut out_len,
                core::ptr::null_mut(),
            )
        };
        assert_eq!(rc, LIQ_STATUS_POISONED);
        // SAFETY: `scratch` was allocated by `liq_scratch_create` and is destroyed once.
        unsafe { liq_scratch_destroy(scratch) };

        // 2. liq_state_tracker_t
        let mut tracker: *mut liq_state_tracker_t = core::ptr::null_mut();
        // SAFETY: `NULL` config selects default; `tracker` is valid writable pointer.
        let rc = unsafe { liq_state_tracker_create(core::ptr::null(), &mut tracker) };
        assert_eq!(rc, LIQ_STATUS_OK);
        // SAFETY: `tracker` is live; panicking inside `ffi_guard_ptr_mut` tests poisoning.
        let st = unsafe {
            ffi_guard_ptr_mut(tracker, |_| -> Result<(), crate::error::FfiError> {
                panic!("injected tracker panic");
            })
        };
        assert_eq!(st, LIQ_STATUS_INTERNAL_PANIC);
        let mut target: u32 = 0;
        // SAFETY: `tracker` and `target` are valid; poisoned handle returns `LIQ_STATUS_POISONED`.
        let rc = unsafe { liq_state_tracker_cure_target(tracker, &mut target) };
        assert_eq!(rc, LIQ_STATUS_POISONED);
        // SAFETY: `tracker` is live; poisoned handle returns `LIQ_STATUS_POISONED`.
        let rc = unsafe { liq_state_tracker_on_auction_started(tracker, 1, 100) };
        assert_eq!(rc, LIQ_STATUS_POISONED);
        // SAFETY: `tracker` was allocated by `liq_state_tracker_create` and is destroyed once.
        unsafe { liq_state_tracker_destroy(tracker) };

        // 3. liq_insurance_fund_t
        let mut fund: *mut liq_insurance_fund_t = core::ptr::null_mut();
        // SAFETY: `NULL` config selects default; `fund` is valid writable pointer.
        let rc = unsafe {
            liq_insurance_fund_create(
                liq_i128_t { lo: 1000, hi: 0 },
                core::ptr::null(),
                8,
                0,
                &mut fund,
            )
        };
        assert_eq!(rc, LIQ_STATUS_OK);
        // SAFETY: `fund` is live; panicking inside `ffi_guard_ptr_mut` tests poisoning.
        let st = unsafe {
            ffi_guard_ptr_mut(fund, |_| -> Result<(), crate::error::FfiError> {
                panic!("injected fund panic");
            })
        };
        assert_eq!(st, LIQ_STATUS_INTERNAL_PANIC);
        let mut bal = liq_i128_t::default();
        // SAFETY: `fund` and `bal` are valid; poisoned handle returns `LIQ_STATUS_POISONED`.
        let rc = unsafe { liq_insurance_fund_balance(fund, &mut bal) };
        assert_eq!(rc, LIQ_STATUS_POISONED);
        // SAFETY: `fund` is live; poisoned handle returns `LIQ_STATUS_POISONED`.
        let rc = unsafe { ffi_guard_ptr_read(fund, |_| Ok(())) };
        assert_eq!(rc, LIQ_STATUS_POISONED);
        // SAFETY: `fund` was allocated by `liq_insurance_fund_create` and is destroyed once.
        unsafe { liq_insurance_fund_destroy(fund) };

        // NULL destroys are safe no-ops.
        // SAFETY: All `liq_*_destroy` entry points explicitly accept `NULL`.
        unsafe {
            liq_scratch_destroy(core::ptr::null_mut());
            liq_state_tracker_destroy(core::ptr::null_mut());
            liq_insurance_fund_destroy(core::ptr::null_mut());
            liq_linear_model_destroy(core::ptr::null_mut());
        }
    }
}
