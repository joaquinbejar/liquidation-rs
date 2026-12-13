//! Rust-side ABI layout canaries, 128-bit edge cases, error detail checks, and cbindgen header-drift verification.

use core::ffi::CStr;
use core::mem::{align_of, offset_of, size_of};

use liquidation_ffi::*;

#[test]
fn abi_version_and_crate_version() {
    let ver = liq_abi_version();
    assert_eq!(ver.major, LIQ_ABI_MAJOR);
    assert_eq!(ver.minor, LIQ_ABI_MINOR);
    assert_eq!(ver.patch, LIQ_ABI_PATCH);
    assert_eq!(ver.major, 0);
    assert_eq!(ver.minor, 1);
    assert_eq!(ver.feature_flags, 0);

    // SAFETY: `liq_crate_version()` returns a static NUL-terminated UTF-8 string.
    let cstr = unsafe { CStr::from_ptr(liq_crate_version()) };
    assert_eq!(cstr.to_str().unwrap(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn abi_layout_canaries() {
    assert_eq!(size_of::<liq_u128_t>(), 16);
    assert_eq!(align_of::<liq_u128_t>(), 8);
    assert_eq!(size_of::<liq_i128_t>(), 16);
    assert_eq!(align_of::<liq_i128_t>(), 8);

    assert_eq!(size_of::<liq_intent_t>(), 152);
    assert_eq!(align_of::<liq_intent_t>(), 8);
    assert_eq!(offset_of!(liq_intent_t, price_ticks), 88);
    assert_eq!(offset_of!(liq_intent_t, amount), 104);
    assert_eq!(offset_of!(liq_intent_t, amount2), 120);
    assert_eq!(offset_of!(liq_intent_t, tif), 136);

    assert_eq!(size_of::<liq_plan_header_t>(), 40);
    assert_eq!(align_of::<liq_plan_header_t>(), 8);
    assert_eq!(size_of::<liq_linear_instrument_rates_t>(), 48);
    assert_eq!(align_of::<liq_linear_instrument_rates_t>(), 8);
    assert_eq!(size_of::<liq_error_detail_t>(), 320);
    assert_eq!(align_of::<liq_error_detail_t>(), 8);
}

#[test]
fn i128_and_u128_two_limb_edge_cases() {
    let i_cases: [i128; 11] = [
        0,
        1,
        -1,
        i128::from(i64::MIN),
        i128::from(i64::MAX),
        1_i128 << 64,
        -(1_i128 << 64),
        (1_i128 << 64) - 1,
        -((1_i128 << 64) + 1),
        i128::MIN,
        i128::MAX,
    ];
    for val in i_cases {
        let c: liq_i128_t = val.into();
        let back: i128 = c.into();
        assert_eq!(back, val, "i128 round-trip failed for {val}");
    }

    let u_cases: [u128; 7] = [
        0,
        1,
        u128::from(u64::MAX),
        1_u128 << 64,
        (1_u128 << 64) + 12345,
        u128::MAX - 1,
        u128::MAX,
    ];
    for val in u_cases {
        let c: liq_u128_t = val.into();
        let back: u128 = c.into();
        assert_eq!(back, val, "u128 round-trip failed for {val}");
    }
}

#[test]
fn huge_capacity_returns_error_not_abort() {
    let mut scratch: *mut liq_scratch_t = core::ptr::null_mut();
    // SAFETY: `scratch` is a valid aligned local pointer.
    let st = unsafe { liq_scratch_create(usize::MAX, 16, 16, &mut scratch) };
    assert_eq!(st, LIQ_STATUS_INVALID_PARAMETERS);
    assert!(scratch.is_null());

    let mut fund: *mut liq_insurance_fund_t = core::ptr::null_mut();
    // SAFETY: `NULL` config selects default; `fund` is a valid aligned local pointer.
    let st2 = unsafe {
        liq_insurance_fund_create(
            liq_i128_t { lo: 100, hi: 0 },
            core::ptr::null(),
            usize::MAX,
            0,
            &mut fund,
        )
    };
    assert_eq!(st2, LIQ_STATUS_INVALID_PARAMETERS);
    assert!(fund.is_null());
}

#[test]
fn plan_header_validate_and_error_detail() {
    let header = liq_plan_header_t {
        plan_id: 7,
        account_id: 42,
        expected_confirmed_seq: 100,
        expected_position_digest: 0xDEAD_BEEF,
        expected_open_orders: 3,
        _pad0: 0,
    };
    // SAFETY: `header` is a valid aligned local reference.
    let rc = unsafe { liq_plan_header_validate(&header, 42, 100, 3, 0xDEAD_BEEF) };
    assert_eq!(rc, LIQ_STATUS_OK);

    // SAFETY: `header` is a valid aligned local reference.
    let rc = unsafe { liq_plan_header_validate(&header, 42, 101, 3, 0xDEAD_BEEF) };
    assert_eq!(rc, LIQ_STATUS_STALE_PLAN);
    let mut detail = liq_error_detail_t {
        struct_size: size_of::<liq_error_detail_t>() as u32,
        status: 0,
        precondition_field: 0,
        _pad0: 0,
        stale_expected_seq: 0,
        stale_actual_seq: 0,
        precondition_expected: 0,
        precondition_actual: 0,
        non_mono_prev_ns: 0,
        non_mono_now_ns: 0,
        message: [0; 256],
    };
    // SAFETY: `detail` is a valid aligned local struct with `struct_size` set.
    let rc = unsafe { liq_last_error_detail(&mut detail) };
    assert_eq!(rc, LIQ_STATUS_OK);
    assert_eq!(detail.status, LIQ_STATUS_STALE_PLAN);
    assert_eq!(detail.stale_expected_seq, 100);
    assert_eq!(detail.stale_actual_seq, 101);

    // SAFETY: `header` is a valid aligned local reference.
    let rc = unsafe { liq_plan_header_validate(&header, 42, 100, 9, 0xDEAD_BEEF) };
    assert_eq!(rc, LIQ_STATUS_PLAN_PRECONDITION_MISMATCH);
    // SAFETY: `detail` is a valid aligned local struct with `struct_size` set.
    let rc = unsafe { liq_last_error_detail(&mut detail) };
    assert_eq!(rc, LIQ_STATUS_OK);
    assert_eq!(detail.status, LIQ_STATUS_PLAN_PRECONDITION_MISMATCH);
    assert_eq!(
        detail.precondition_field,
        liq_precondition_field_t::LIQ_PRECONDITION_OPEN_ORDERS as u32
    );
    assert_eq!(detail.precondition_expected, 3);
    assert_eq!(detail.precondition_actual, 9);
}

#[cfg(not(miri))]
#[test]
fn cbindgen_header_has_zero_drift() {
    use std::path::PathBuf;
    use std::process::Command;

    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg_path = crate_dir.join("cbindgen.toml");
    let header_path = crate_dir.join("include/liquidation.h");

    let Ok(output) = Command::new("cbindgen")
        .arg("--config")
        .arg(&cfg_path)
        .arg("--crate")
        .arg("liquidation-ffi")
        .current_dir(crate_dir.parent().unwrap())
        .output()
    else {
        // cbindgen binary not installed in this environment; Makefile `ffi-header-check` enforces CI.
        return;
    };
    assert!(
        output.status.success(),
        "cbindgen failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let generated = String::from_utf8(output.stdout).expect("cbindgen stdout utf8");
    let checked_in = std::fs::read_to_string(&header_path).expect("read include/liquidation.h");
    assert_eq!(
        generated, checked_in,
        "liquidation-ffi/include/liquidation.h drifted from cbindgen output"
    );
}
