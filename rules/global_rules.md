# Global Rules (`liquidation-rs`)

Engineering rules and architectural invariants for the `liquidation-rs` Cargo workspace. Every change in this repository must uphold these boundaries.

---

## 1. Workspace Architecture

`liquidation-rs` is structured as a layered multi-crate Cargo workspace (`resolver = "3"`, Rust Edition `2024`, MSRV `1.90`):

1. **`liquidation-core`**: Integer-only deterministic core: `types`, `math` (`U256`, `I256`, `mul_div_i128`, `RoundingMode`), `traits` (`MarginModel`, `BookLiquidityView`, `PerPositionLinearModel`), `health` (`assess_health`, `compute_insurance_draw`, `LiquidationStateTracker`), `prices` (`linear_liquidation_price`, `inverse_liquidation_price`, `option_liquidation_price`), `scratch` (`LiquidationScratch`), `waterfall` (`plan_collateral_waterfall`, `CollateralPriority`, `WaterfallSummary`), `closeout` (`plan_batch_with_scratch`, `plan_closeout_with_scratch`), `adl` (`plan_adl_with_scratch`, `AdlPolicy`, `Adr0014Ranking`), and `prelude`.
2. **`liquidation-backstop`**: Integer-only backstop and default management depending on `liquidation-core`: `auction` (`dutch_auction_clearing_price`, `split_liquidation_penalty`), `insurance` (`InsuranceFund`, `InsuranceFundConfig`, `DefaultWaterfallPolicy`, `ResidualDecision`, `decide_residual`), `default_waterfall` (`evaluate_ccp_waterfall`, `plan_socialized_loss`), and `prelude`.
3. **`liquidation-analytics`** *(optional via `liquidation-rs` `analytics` feature)*: Deterministic IEEE-754 `f64` + `libm` analytics depending on `liquidation-core`, `libm`, and `thiserror`: `error` (`AnalyticsError`), `almgren_chriss` (`compute_optimal_schedule`, `calibrate_temporary_impact_eta`), `cascade` (`CascadeConfig`, `CascadeReport`, `SimulatedAccount`, `simulate_cascade`), and `prelude`.
4. **`liquidation-rs`**: Facade crate re-exporting all modules from `liquidation-core`, `liquidation-backstop`, optional `liquidation-analytics` (as `analytics`), top-level public symbols, and `prelude` (`liquidation_rs::prelude::*`). Owns cross-crate integration tests (`liquidation-rs/tests/`) and benchmarks (`liquidation-rs/benches/`).
5. **`examples`** (`liquidation-examples`, `publish = false`): Five runnable end-to-end integration binaries in `examples/src/bin/` plus `examples/tests/run_all_examples.rs` verifying all binaries exit with status `0`.
6. **`alloc-tests`** *(excluded from workspace to isolate `#[global_allocator]`)*: Deterministic zero-heap-allocation verification suite (`liquidation-alloc-tests`) for hot-path operations.
7. **`liquidation-ffi`**: Stable C11 ABI (`0.1`) bindings (`cdylib`, `staticlib`, `rlib`) over `liquidation-core` and `liquidation-backstop`, with `cbindgen`-generated `liquidation-ffi/include/liquidation.h` and companion header-only C++20 RAII wrapper (`liquidation-cpp/include/liquidation.hpp`).

### Dependency & Version Hygiene
- Pin workspace dependencies in root `Cargo.toml` using **`X.X`** precision (e.g., `thiserror = "2.0"`, `serde = { version = "1.0", features = ["derive"] }`, `libm = "0.2"`, `criterion = { version = "0.8", default-features = false }`, `proptest = "1.12"`).
- Keep dependency direction strictly acyclic: `liquidation-core` <- (`liquidation-backstop`, `liquidation-analytics`) <- `liquidation-rs` <- `examples` / `alloc-tests`, and (`liquidation-core`, `liquidation-backstop`) <- `liquidation-ffi`.

---

## 2. Determinism & Arithmetic Rules

- **Strict integer determinism in core & backstop**:
  - `liquidation-core`, `liquidation-backstop`, and `liquidation-rs` MUST enforce `[lints.clippy] float_arithmetic = "deny"`.
  - Use explicit integer rounding (`RoundingMode::Floor`, `Up`, `Down`, `TowardZero`, `HalfToEven`), `U256`/`I256`, and checked/overflow-reporting helpers instead of silent wrapping or unchecked truncation.
- **Deterministic analytics (`liquidation-analytics`)**:
  - `liquidation-analytics` does NOT set `float_arithmetic = "deny"`, because it implements IEEE-754 `f64` Almgren-Chris optimal execution schedules and multi-round cascade simulations.
  - All transcendental/rounding operations in `liquidation-analytics` MUST use `libm` (`libm::sqrt`, `libm::sinh`, `libm::cosh`, `libm::round`, etc.) rather than platform-dependent `std` float methods.
  - NEVER use `f64::mul_add` (FMA hardware variance across targets breaks bit-identical determinism).
- **Sans-I/O design**:
  - No wall-clock timers, random number generators, network/filesystem calls, or environment reads in library crates.
  - Caller-supplied timestamps/rounds, snapshots, and trait views make every decision pure and reproducible.

---

## 3. Safety, Lints & Zero-Allocation Invariants

- Every pure-Rust library and example crate (`liquidation-core`, `liquidation-backstop`, `liquidation-analytics`, `liquidation-rs`, `examples`) MUST enforce:
  - `unsafe_code = "forbid"`
  - `missing_docs = "deny"`
- **`liquidation-ffi`-only `unsafe` exception**:
  - `liquidation-ffi` is the sole workspace crate permitted to contain `unsafe` code for the `extern "C"` ABI boundary.
  - `liquidation-ffi` MUST enforce `unsafe_op_in_unsafe_fn = "deny"`, `undocumented_unsafe_blocks = "deny"`, `missing_docs = "deny"`, and `float_arithmetic = "deny"`.
  - Every `unsafe` block MUST carry a `// SAFETY:` justification comment, and every `unsafe fn` MUST document a `# Safety` section.
  - Every `extern "C"` entry point MUST run inside `std::panic::catch_unwind`, validate `struct_size` / pointers / alignment / enums before forming Rust references or slices, and poison mutable handles on caught panics.
- **Zero-allocation hot paths**:
  - Steady-state closeout, health, collateral waterfall, auction, and ADL operations reuse caller-owned `LiquidationScratch` buffers and preallocated structures.
  - Changes touching hot paths MUST pass `make alloc-test` (confirming `0` unexpected heap allocations in `alloc-tests`).
- **Stack-frame discipline**:
  - Keep closeout branch evaluation frames minimal (preserve the labeled `'fresh` block structure in `liquidation-core/src/closeout/affine.rs` and release stack-frame assertions).

---

## 4. Code Organization & Modularity

- Keep source files focused and small by decomposing large domains into cohesive submodules (`mod.rs` plus domain files and focused `tests/` modules).
- Keep `src/prelude.rs` minimal and ergonomics-focused across every library crate (`liquidation-core`, `liquidation-backstop`, `liquidation-analytics`, `liquidation-rs`).
- All public items (crates, modules, structs, enums, variants, fields, functions, traits, methods, errors) require clear rustdoc comments (`#![deny(missing_docs)]`) with `# Errors` where `Result` is returned.

---

## 5. Verification Gates

Before pushing or opening a pull request, run:

```bash
make pre-push
```

This runs formatting (`fmt`), strict linting (`clippy`), MSRV verification (`1.90.0`), isolated per-crate feature checks (`feature-matrix`), workspace tests (`test`), zero-warning rustdoc (`doc`), release zero-allocation tests (`alloc-test`), public hygiene checks (`hygiene`), and benchmark compilation (`bench`).

Additionally, verify release performance/stack tests and runnable examples:

```bash
cargo test --release --all-features --workspace --no-fail-fast
cargo test -p liquidation-examples --all-features
```

---

## 6. Repository Hygiene & Documentation

- Local planning notes under `.docs/` are private/gitignored and MUST NEVER be staged, committed, pushed, or included in published crate tarballs (`cargo package --list` must contain zero `.docs/` entries).
- Update `CHANGELOG.md` under `[Unreleased]` following Keep a Changelog format for user-visible changes.
- Verify `./scripts/check_public_hygiene.sh` exits `0` before committing.
