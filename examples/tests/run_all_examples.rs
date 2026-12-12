//! Integration test suite that executes all 5 compiled example binaries in
//! `examples/src/bin/` and asserts exit code 0.

#![forbid(unsafe_code)]

use std::process::Command;

fn run_bin(name: &str, bin_path: &str) {
    let output = Command::new(bin_path)
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn example '{name}' at {bin_path}: {e}"));
    assert!(
        output.status.success(),
        "example '{name}' failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn example_01_health_and_liquidation_prices() {
    run_bin(
        "health_and_liquidation_prices",
        env!("CARGO_BIN_EXE_health_and_liquidation_prices"),
    );
}

#[test]
fn example_02_partial_and_full_closeout_flow() {
    run_bin(
        "partial_and_full_closeout_flow",
        env!("CARGO_BIN_EXE_partial_and_full_closeout_flow"),
    );
}

#[test]
fn example_03_collateral_waterfall_and_auction() {
    run_bin(
        "collateral_waterfall_and_auction",
        env!("CARGO_BIN_EXE_collateral_waterfall_and_auction"),
    );
}

#[test]
fn example_04_insurance_fund_and_adl_waterfall() {
    run_bin(
        "insurance_fund_and_adl_waterfall",
        env!("CARGO_BIN_EXE_insurance_fund_and_adl_waterfall"),
    );
}

#[test]
fn example_05_almgren_chriss_and_cascade_sim() {
    run_bin(
        "almgren_chriss_and_cascade_sim",
        env!("CARGO_BIN_EXE_almgren_chriss_and_cascade_sim"),
    );
}
