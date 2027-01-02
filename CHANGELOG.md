# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **Tiered linear liquidation price (#180)**: Added `linear_liquidation_price_tiered` and `linear_liquidation_price_tiered_cross_ceteris_paribus`, with `TieredLinearPositionParams` and `MaintenanceMarginTier`, which apply the maintenance tier of the notional at the liquidation price. Maintenance is progressive and continuous at tier boundaries; rounding and result cases match `linear_liquidation_price`.

### Changed (Breaking)
- **Collateral priorities validated up front (#185)**: When there is a shortfall to cover, `plan_collateral_waterfall`, `plan_closeout_with_scratch` and `plan_closeout_for_phase_with_scratch` now return `InvalidParameters` if any collateral priority is invalid, including entries after the one that covers the shortfall. Such entries were ignored before.
- **Next intent ID after `u64::MAX` (#185)**: `plan_collateral_waterfall` and `plan_socialized_loss` can now emit an intent with ID `u64::MAX` instead of returning `ArithmeticOverflow`. The next intent ID then wraps to `0`, which means that no IDs are left. The C, Go and Python bindings report the same value.

### Fixed
- **No partial intents after an error (#185)**: When `plan_collateral_waterfall` or `plan_socialized_loss` fails, the intent buffer and the next intent ID keep the values they had before the call. When `plan_closeout_with_scratch` or `plan_closeout_for_phase_with_scratch` fails, `scratch.intents_buf` is empty.

## [0.6.0] - 2026-12-14

### Added
- **`liquidation-ffi` (C11 ABI `0.1`) and `liquidation-cpp` (C++20 RAII wrapper)**: Added workspace crate `liquidation-ffi` exposing the deterministic `liquidation-core` and `liquidation-backstop` engine via `cbindgen`-generated `liquidation-ffi/include/liquidation.h`, portable 128-bit `liq_u128_t`/`liq_i128_t`, 152-byte flat `liq_intent_t`, panic-poisoning handles, thread-local `liq_last_error_detail`, zero-allocation `liq_scratch_t` (`liq_scratch_copy_intents`/`liq_scratch_copy_batch_queue`), versioned `0.1` SONAME/`install_name`, and `liquidation_ffi.pc.in`; plus header-only `-fno-exceptions -fno-rtti` C++20 wrapper `liquidation-cpp/include/liquidation.hpp` and `make ffi-header`, `c-test`, `cpp-test`, `pkg-config-check` targets.
- **`liquidation-go` Go CGo bindings (`github.com/joaquinbejar/liquidation-rs/liquidation-go`)**: Added zero-dependency Go CGo module linking `liquidation-ffi` via `pkg-config: liquidation_ffi` (`go 1.22+`), with zero-allocation `U128`/`I128` (`math/big` conversions), copy-safe idempotent handles (`LinearModel`, `Scratch`, `StateTracker`, `InsuranceFund`), stateless health/price/auction/residual helpers, flat 15-variant `Intent` decoding (`HasAccount`), and `make go-test` (`GOEXPERIMENT=cgocheck2` + `-race`) and `make go-bench` targets.
- **`liquidation-py` Python bindings (`liquidation-rs` on PyPI / `liquidation_rs`)**: Added PyO3 `0.30.1` (`abi3-py310`, `#![deny(unsafe_code)]`) + maturin bindings covering `liquidation-core`, `liquidation-backstop`, and `liquidation-analytics`, including the full `LiquidationRsError` exception hierarchy (unwrapping `AnalyticsError::Core` to exact core exception subclasses), 15 frozen structural-matchable `LiquidationIntent` subclasses, parameterized `AdlPolicy` factories, `PerPositionLinearModel`, `PlanHeader.validate`, GIL-releasing analytics (`py.detach`), PEP 484/561 `.pyi` + `py.typed` stubs, `pytest` suite, and `make py-test`.
- **`PlanHeader::validate` and `PlanPreconditionField`**: Added `PlanHeader::validate` to check `account_id`, `expected_confirmed_seq`, `expected_open_orders`, and `expected_position_digest` in deterministic priority order, alongside closed enum `PlanPreconditionField` (re-exported in `liquidation-core`, `liquidation-core::prelude`, `liquidation-rs`, and `liquidation-rs::prelude`) and `LiquidationError::PlanPreconditionMismatch`.

### Changed (Breaking)
- **`plan_batch_with_scratch` checked intent IDs**: Changed `plan_batch_with_scratch` return type from `&'a [u64]` to `Result<&'a [u64], LiquidationError>` and replaced `saturating_add` on `start_intent_id` with `checked_add` after deduplicating due accounts, returning `Err(LiquidationError::ArithmeticOverflow)` with empty `scratch.due_accounts_buf` and `scratch.intents_buf` when sequential intent ID assignment would overflow `u64`.
- **`LiquidationError` marked `#[non_exhaustive]`**: Marked `LiquidationError` as `#[non_exhaustive]` so downstream match arms require a wildcard branch before adding `PlanPreconditionMismatch`.

## [0.5.0] - 2026-12-12

### Added
- Multi-crate Cargo workspace (`resolver = "3"`, Edition `2024`, MSRV `1.90`) composed of `liquidation-core`, `liquidation-backstop`, `liquidation-analytics`, `liquidation-rs` (facade), and `liquidation-examples` (`publish = false`).
- `prelude` module (`prelude::*`) across `liquidation-core`, `liquidation-backstop`, `liquidation-analytics`, and `liquidation-rs`.
- Five end-to-end runnable integration examples in `examples/src/bin/` (`health_and_liquidation_prices`, `partial_and_full_closeout_flow`, `collateral_waterfall_and_auction`, `insurance_fund_and_adl_waterfall`, `almgren_chriss_and_cascade_sim`) and automated test runner `examples/tests/run_all_examples.rs`.
- Repository engineering docs and hygiene tooling: `rules/global_rules.md`, `CONTRIBUTING.md`, `CHANGELOG.md`, `scripts/check_public_hygiene.sh`, per-crate `LICENSE` files, and expanded `Makefile` targets (`feature-matrix`, `release`, `package-check`, `hygiene`, `pre-push`).
- Documented topological crates.io publish order: `liquidation-core`, then `liquidation-backstop` and `liquidation-analytics`, then `liquidation-rs`.

### Changed
- Bumped workspace version to `0.5.0` across all workspace crates (`liquidation-core`, `liquidation-backstop`, `liquidation-analytics`, `liquidation-rs`).
- Decomposed monolithic library modules into focused, cohesive submodules across `liquidation-core`, `liquidation-backstop`, and `liquidation-analytics`, including splitting the closeout planner and its unit tests under `liquidation-core/src/closeout/`.
- Bumped workspace MSRV from Rust `1.88` to `1.90` to align the workspace baseline with `ordstate` and Edition 2024 dev/benchmark dependencies (`criterion 0.8`, `proptest 1.12`); all crates check cleanly under `cargo +1.90.0`.
- Moved cross-crate integration tests (`tests/*.rs`) and Criterion benchmarks (`benches/*.rs`) under `liquidation-rs/`, moved README doctest inclusion to `liquidation-examples`, and kept `alloc-tests/` updated against the facade crate.

## [0.4.0] - 2026-12-12

### Fixed & Improved
- Closeout affine solver stack-frame optimization (`#166`), zero-room rollback gating, span-8 probe handling, chunk prefix probing, and `u128` slack fast paths.
- MSRV alignment to Rust `1.88` (`#167`) prior to the `0.5.0` workspace refactor.

## [0.1.0] - 2026-12-10

### Added
- Initial deterministic sans-I/O liquidation, collateral waterfall, Dutch auction, insurance fund, ADL planner, and cascade analytics engine.

[Unreleased]: https://github.com/joaquinbejar/liquidation-rs/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/joaquinbejar/liquidation-rs/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/joaquinbejar/liquidation-rs/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/joaquinbejar/liquidation-rs/compare/v0.1.0...v0.4.0
[0.1.0]: https://github.com/joaquinbejar/liquidation-rs/releases/tag/v0.1.0
