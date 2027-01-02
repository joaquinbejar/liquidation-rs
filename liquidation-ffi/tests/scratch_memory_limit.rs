//! Regression test for `#184`: `liq_scratch_create` must return a status, never abort, when memory
//! runs out. Lives in its own test binary because it re-executes itself under `ulimit -v`.
#![cfg(all(target_os = "linux", not(miri)))]

use std::process::Command;

use liquidation_ffi::*;

const CHILD_ENV: &str = "LIQ_SCRATCH_MEMORY_LIMIT_CHILD";

#[test]
fn scratch_create_returns_a_status_under_a_memory_limit() {
    if std::env::var_os(CHILD_ENV).is_some() {
        sweep_capacities();
        return;
    }
    let out = Command::new("sh")
        .args(["-c", "ulimit -v 4000000 && exec \"$0\" \"$@\""])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "scratch_create_returns_a_status_under_a_memory_limit",
        ])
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

/// Sweeps each capacity across the point where the total stops fitting in the limit.
fn sweep_capacities() {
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
