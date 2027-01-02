//! Regression tests for `#184` and `#196`: functions that allocate what the caller asks for must return
//! a status, never abort, when memory runs out. They live in their own test binary because each test
//! re-executes itself under `ulimit -v`.
#![cfg(all(target_os = "linux", not(miri)))]

use std::process::Command;

use liquidation_ffi::*;

const CHILD_ENV: &str = "LIQ_MEMORY_LIMIT_CHILD";

/// Runs `sweep` in a child process limited to `limit_kb` of address space.
fn run_limited(test_name: &str, limit_kb: u32, sweep: fn()) {
    if std::env::var_os(CHILD_ENV).is_some() {
        sweep();
        return;
    }
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!("ulimit -v {limit_kb} && exec \"$0\" \"$@\""))
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", test_name])
        .env(CHILD_ENV, "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}\n{}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn scratch_create_returns_a_status() {
    run_limited("scratch_create_returns_a_status", 4_000_000, sweep_scratch);
}

#[test]
fn insurance_fund_create_returns_a_status() {
    run_limited(
        "insurance_fund_create_returns_a_status",
        1_000_000,
        sweep_insurance_fund,
    );
}

#[test]
fn linear_model_create_returns_a_status() {
    run_limited(
        "linear_model_create_returns_a_status",
        1_000_000,
        sweep_linear_model,
    );
}

#[test]
fn position_digest_returns_a_status() {
    run_limited(
        "position_digest_returns_a_status",
        1_000_000,
        sweep_position_digest,
    );
}

/// The input takes more than half of the limit, so a full copy of it cannot fit.
fn sweep_position_digest() {
    let max_len = 600_000_000 / core::mem::size_of::<liq_position_snapshot_t>();
    // SAFETY: every field is an integer, for which all zeroes is a valid value.
    let empty: liq_position_snapshot_t = unsafe { core::mem::zeroed() };
    let positions = vec![empty; max_len];
    let (mut ok, mut rejected) = (0, 0);
    for eighths in 1..=8 {
        let len = max_len * eighths / 8;
        let mut digest = 0_u64;
        // SAFETY: `positions` holds at least `len` readable entries and `digest` is a valid local.
        let st = unsafe { liq_position_digest(positions.as_ptr(), len, &mut digest) };
        if st == LIQ_STATUS_OK {
            ok += 1;
        } else {
            assert_eq!(st, LIQ_STATUS_INVALID_PARAMETERS, "{len} positions");
            rejected += 1;
        }
    }
    assert!(ok > 0 && rejected > 0, "{ok} ok, {rejected} rejected");
}

fn sweep_insurance_fund() {
    let (mut ok, mut rejected) = (0, 0);
    for shift in 10..=32_u32 {
        let mut fund: *mut liq_insurance_fund_t = core::ptr::null_mut();
        let balance = liq_i128_t { lo: 100, hi: 0 };
        // SAFETY: `NULL` selects the default config; `fund` is a valid aligned local pointer.
        let st = unsafe {
            liq_insurance_fund_create(balance, core::ptr::null(), 1 << shift, 0, &mut fund)
        };
        if st == LIQ_STATUS_OK {
            ok += 1;
            // SAFETY: `fund` was just created and is not used afterwards.
            unsafe { liq_insurance_fund_destroy(fund) };
        } else {
            assert_eq!(st, LIQ_STATUS_INVALID_PARAMETERS, "capacity 2^{shift}");
            assert!(fund.is_null());
            rejected += 1;
        }
    }
    assert!(ok > 0 && rejected > 0, "{ok} ok, {rejected} rejected");
}

/// The input takes about half of the limit, so the copy and any sort buffer compete for the rest.
fn sweep_linear_model() {
    let rate = |v: u64| liq_i128_t { lo: v, hi: 0 };
    let rates = liq_linear_instrument_rates_t {
        im_rate_num: rate(10),
        mm_rate_num: rate(5),
        rate_den: rate(100),
    };
    // Descending identifiers, so that sorting has work to do.
    let entries: Vec<_> = (0..9_000_000_u64)
        .rev()
        .map(|instrument_id| liq_linear_instrument_entry_t {
            instrument_id,
            rates,
        })
        .collect();
    let (mut ok, mut rejected) = (0, 0);
    for len in (1_000_000..=entries.len()).step_by(500_000) {
        let mut model: *mut liq_linear_model_t = core::ptr::null_mut();
        // SAFETY: `entries` holds at least `len` readable entries and the other pointers are valid.
        let st = unsafe { liq_linear_model_create(entries.as_ptr(), len, &rates, &mut model) };
        if st == LIQ_STATUS_OK {
            ok += 1;
            // SAFETY: `model` was just created and is not used afterwards.
            unsafe { liq_linear_model_destroy(model) };
        } else {
            assert_eq!(st, LIQ_STATUS_INVALID_PARAMETERS, "{len} entries");
            assert!(model.is_null());
            rejected += 1;
        }
    }
    assert!(ok > 0 && rejected > 0, "{ok} ok, {rejected} rejected");
}

/// Sweeps each capacity across the point where the total stops fitting in the limit.
fn sweep_scratch() {
    for axis in 0..3 {
        let (mut ok, mut rejected) = (0, 0);
        for step in 1..=120_usize {
            let mut caps = [0_usize; 3];
            caps[axis] = step * 500_000;
            let mut scratch: *mut liq_scratch_t = core::ptr::null_mut();
            // SAFETY: `scratch` is a valid aligned local pointer.
            let st = unsafe { liq_scratch_create(caps[0], caps[1], caps[2], &mut scratch) };
            if st == LIQ_STATUS_OK {
                ok += 1;
                // SAFETY: `scratch` was just created and is not used afterwards.
                unsafe { liq_scratch_destroy(scratch) };
            } else {
                assert_eq!(st, LIQ_STATUS_INVALID_PARAMETERS, "{caps:?}");
                assert!(scratch.is_null());
                rejected += 1;
            }
        }
        assert!(
            ok > 0 && rejected > 0,
            "axis {axis}: {ok} ok, {rejected} rejected"
        );
    }
}
