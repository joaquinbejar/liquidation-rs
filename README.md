[![License](https://img.shields.io/badge/license-MIT-blue)](./LICENSE)
[![Crates.io](https://img.shields.io/crates/v/liquidation-rs.svg)](https://crates.io/crates/liquidation-rs)
[![Downloads](https://img.shields.io/crates/d/liquidation-rs.svg)](https://crates.io/crates/liquidation-rs)
[![Stars](https://img.shields.io/github/stars/joaquinbejar/liquidation-rs.svg)](https://github.com/joaquinbejar/liquidation-rs/stargazers)
[![Issues](https://img.shields.io/github/issues/joaquinbejar/liquidation-rs.svg)](https://github.com/joaquinbejar/liquidation-rs/issues)
[![PRs](https://img.shields.io/github/issues-pr/joaquinbejar/liquidation-rs.svg)](https://github.com/joaquinbejar/liquidation-rs/pulls)
[![Documentation](https://img.shields.io/docsrs/liquidation-rs)](https://docs.rs/liquidation-rs)

# liquidation-rs

A deterministic, sans-I/O liquidation, collateral waterfall, insurance fund, auto-deleveraging (ADL), Dutch auction, and systemic stress-testing engine for exchanges, clearinghouses, and trading systems, written in pure Rust (`#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`). `liquidation-rs` models account health, margin-call lifecycles, closed-form and bounded liquidation prices, multi-stage closeout plans, and post-closeout deficit resolution using exact wide integer arithmetic without performing I/O, reading wall clocks, or allocating on the hot path.

## Key Features

- **Account Health & Liquidation Lifecycle (`health`, `types`)**:
  - **Stateless Health Assessment (`assess_health`)**: Pure `const fn` classification into `AccountHealth::{Healthy, ReduceOnly, Bankrupt}` with strict `!marks_known` never-healthy enforcement and `Bankrupt` recovery hysteresis.
  - **Stateful Operational Tracker (`LiquidationStateTracker`)**: Models `LiquidationPhase` (`Inactive`, `MarginCall`, `Active`, `AuctionPending`, `DeficitResolution`, `Closed(CloseOutcome)`), caller-injected monotonic `TimestampNs`, `MarginCallConfig` grace windows and `hard_mm_bps` hard-breach overrides, and canonical `XynthexOutcome` mapping.
- **Exact `I256` / `U256` Math & Liquidation/Bankruptcy Prices (`prices`, `math`)**:
  - Custom 256-bit integer arithmetic (`U256`, `I256`, `mul_div_i128`, `ceil_to_tick`, `floor_to_tick`, `RoundingMode`) with zero binary floating-point arithmetic in core modules.
  - Closed-form `linear_liquidation_price`, `linear_bankruptcy_price`, `linear_liquidation_price_cross`, `linear_liquidation_price_cross_ceteris_paribus`, `inverse_liquidation_price`, and `inverse_bankruptcy_price` with conservative tick rounding (long UP, short DOWN) and explicit `LiquidationPriceResult::Unliquidatable` (never silently clamped to `0`).
  - Strictly guarded single-leg short option bisection (`option_liquidation_price`) gated by `MarginModel::monotone_domain`.
- **Stepped Closeout & Collateral Waterfall (`closeout`, `waterfall`, `traits`)**:
  - **Phase 1 Global Batch Cancel (`plan_batch_with_scratch`)**: Deterministic ascending `AccountId` ordering emitting `LiquidationIntent::CancelRestingOrders`.
  - **Stage 2 Collateral Waterfall (`plan_collateral_waterfall`)**: Exact minimum whole-lot liquidation across prioritized spot collateral (`CollateralPriority`) using an `O(log D)` Euclidean first-crossing solver and monotone price-bound caching.
  - **Stage 3 Position Closeout (`plan_closeout_with_scratch`, `plan_closeout_for_phase_with_scratch`)**: Supports `SteppedBookSweep` (with `AffineBand` fractional-mark Euclidean plateau solver, `BoundedStep`, `PredicateMonotone`, and `MarginOnlyMonotone` fast paths), `FullFlatten`, `ProRataPortfolio`, `StartDutchAuction`, and `TransferToBackstop`.
- **Insurance Fund, ADR 0014 ADL, Socialized Loss & 4-Stage CCP Waterfall (`insurance`, `adl`, `default_waterfall`)**:
  - **`InsuranceFund`**: 2-choice 8-slot buckets (`O(1)` primary lookup and swap-remove) plus an arena-backed AVL `OverflowTree` gated by per-bucket `overflow_count`, concurrent per-account earmarks (`set_earmark`, `release_earmark`, `apply_draw`), optional inflows, and pure post-closeout `decide_residual` (`DefaultWaterfallPolicy::{XynthexAdr0014, DrawFirst}`).
  - **Auto-Deleveraging (`plan_adl_with_scratch`)**: Supports `AdlPolicy::Adr0014` (exact `N / N_all`, single `I256` division per flow, `max_shift < 1`, `CcpAdlTopUp` when `Y' == Y`) and `AdlPolicy::GenericProRata` (`LeftoverQuantaPolicy`), with `Adr0014Ranking` (`in_liquidation` / `u > 0` partitioning and exact `I256` 4-factor cross-multiplication).
  - **Socialized Loss & TradFi CCP Default Waterfall (`default_waterfall`)**: Floored proportional haircuts via `plan_socialized_loss` (`SocializedResidualPolicy::{RemainUncovered, CcpAbsorbs}`) and 4-stage `evaluate_ccp_waterfall` (`DefaulterIm`, `DefaulterDf`, `CcpSitg`, `SurvivorsDfProRata`).
- **Dutch Auctions & Conserved Penalty Splits (`auction`)**:
  - Stateless tick-aligned Dutch discount/buyback pricing (`dutch_auction_discount_bps`, `dutch_auction_clearing_price`, `settle_auction_bid`, `cancel_auction_intent`) and `U256`-conserved `(liquidator, insurance, venue)` penalty splits (`split_liquidation_penalty`).
- **Reusable Zero-Allocation `LiquidationScratch` (`scratch`)**:
  - Caller-owned workspace retaining heap capacity across accounts for positions, ranked candidates, intents, depth cursors, pro-rata legs/levels, ADL ranking keys/matches, and Euclid plateau solver frames/queries—delivering **0 heap allocations** on warmed native paths.
- **Optional Quantitative Analytics (`feature = "analytics"`)**:
  - Deterministic Almgren-Chriss optimal execution trajectory (`compute_optimal_schedule`, `calibrate_temporary_impact_eta` routed through `libm` with zero FMA) and multi-round reflexive cascade simulator (`simulate_cascade`) with `O(1)` zero-level book consumption and sorted trigger cursors.

## Design Goals

1. **Deterministic & Reproducible**: Identical snapshots, parameters, and logical timestamps always produce bit-for-bit identical liquidation plans, price outputs, insurance draws, and ADL records across platforms (zero `HashMap`/`HashSet`, deterministic `account_id`/`instrument_id` tie-breaking).
2. **Zero Hot-Path Heap Allocations**: All per-pass working vectors (`LiquidationScratch`) and insurance earmark buckets/overflow nodes (`InsuranceFund::with_capacity`) can be pre-allocated upfront so warmed planning and earmark operations execute with **0 heap allocations**.
3. **Exact Wide-Integer Arithmetic**: Core modules enforce `[lints.clippy] float_arithmetic = "deny"` and compute all margin, price, fee, cashflow, and rounding steps using `i128`, `u128`, `I256`, and `U256` checked arithmetic with explicit `RoundingMode`.
4. **Sans-I/O & Explicit State Separation**: Separates pure stateless `AccountHealth` from stateful `LiquidationPhase`, and separates Phase A projected planning (`CloseoutPlan` with `PlanHeader` preconditions) from Phase B confirmed-ledger deficit resolution (`decide_residual`, `InsuranceFund`, `plan_adl_with_scratch`).
5. **Minimal Dependency Footprint**: Default builds depend solely on `thiserror`; `serde` and `libm` are strictly opt-in via feature flags.

## Use Cases

- **Derivatives & Perpetual Exchanges**: Run deterministic batch cancellations, stepped or pro-rata closeouts, insurance earmarking, and ADR 0014 auto-deleveraging inside matching-engine risk loops.
- **Clearinghouses & CCP Risk Engines**: Evaluate 4-stage default waterfalls (`DefaulterIm` → `DefaulterDf` → `CcpSitg` → `SurvivorsDfProRata`), floored socialized loss haircuts, and conserved penalty splits.
- **Trading Risk Monitors & Pre-Liquidation Engines**: Compute exact linear (isolated/cross), inverse, and monotone short-option liquidation and bankruptcy prices at tens of millions of checks per second.
- **Systemic Stress-Testing & Execution Research (`analytics`)**: Calibrate Almgren-Chriss liquidation schedules and simulate multi-round reflexive order-book cascades deterministically offline.

### Scope & Non-Goals

`liquidation-rs` is deliberately focused on deterministic liquidation math, planning, and waterfall accounting. It does **not** include:

- Order books, matching engines, or market data feeds (hosts supply a read-only `BookLiquidityView`).
- Network protocols, FIX/WebSocket framing, broker adapters, or persistence/WAL storage.
- Direct host balance, position, or ledger mutations (`liquidation-rs` emits side-effect-free `LiquidationIntent` plans guarded by `PlanHeader::validate_confirmed_seq`).
- Wall clocks, async runtimes, threads, internal locks, or global mutable state (timestamps are injected via `TimestampNs`).

## Domain Model & Subsystems

### Orthogonal Health (`AccountHealth`) & Lifecycle Phase (`LiquidationPhase`)

`liquidation-rs` separates instantaneous solvency classification (`AccountHealth`) from episode lifecycle progression (`LiquidationPhase`):

| Type | Variant | Semantics & Transition Rules |
|---|---|---|
| `AccountHealth` | `Healthy` | `marks_known == true && cash >= 0 && equity >= 0 && collateral >= maintenance_margin` (including equality). |
| `AccountHealth` | `ReduceOnly` | `!marks_known` (when not previously `Bankrupt` with shortfall/stale marks) or `collateral < maintenance_margin` with non-negative `cash` and `equity`. |
| `AccountHealth` | `Bankrupt` | `cash < 0 \|\| equity < 0`, or previously `Bankrupt` until `marks_known && cash >= 0 && equity >= 0 && collateral >= maintenance_margin` (hysteresis). |
| `LiquidationPhase` | `Inactive` | No active margin call or liquidation; resets when `cure_target` (`Maintenance`, `Initial`, or `Flat`) is satisfied. |
| `LiquidationPhase` | `MarginCall { since, deadline }` | Active grace window (`grace_duration_ns`); escalates immediately to `Active` on `Bankrupt`, `hard_mm_bps` hard breach, or `now >= deadline`. |
| `LiquidationPhase` | `AuctionPending { auction_id, deadline }` | Waiting for an active Dutch auction (`on_auction_started`) to settle or expire (`now >= deadline` → `Active`). |
| `LiquidationPhase` | `Active` | Active closeout / collateral waterfall execution; honored by `plan_closeout_for_phase_with_scratch` for `Initial`/`Flat` curing. |
| `LiquidationPhase` | `DeficitResolution` | Awaiting confirmed-ledger residual resolution (insurance draw, ADL, or socialized loss). |
| `LiquidationPhase` | `Closed(CloseOutcome)` | Terminal episode state (`Recovered`, `FlatCovered`, `FlatByAdl`, `Uncovered`), mapped 1:1 with `XynthexOutcome`. |

### Liquidation & Bankruptcy Price Solvers (`prices`)

| Solver Function | Contract / Scope | Conservative Tick Rounding | Edge-Case Handling |
|---|---|---|---|
| `linear_liquidation_price` / `linear_bankruptcy_price` | Linear `Isolated` (`m > 0` or `m = 0`), `LinearPositionParams` | Long **UP** (`ceil_to_tick`), Short **DOWN** (`floor_to_tick`) | Validates `1 - m - f > 0`; returns `Unliquidatable` when collateral covers long entry notional (never clamps to `0`). |
| `linear_liquidation_price_cross` / `linear_liquidation_price_cross_ceteris_paribus` | Single-instrument `Cross` linear using explicit `available_cross_buffer` or `account_collateral - other_positions_mm` | Long **UP**, Short **DOWN** | Checked `account_collateral - other_positions_mm` returns `LiquidationError::ArithmeticOverflow` on overflow. |
| `linear_liquidation_price_tiered` / `linear_liquidation_price_tiered_cross_ceteris_paribus` | Linear with a progressive maintenance tier table (`TieredLinearPositionParams`, `MaintenanceMarginTier`) | Long **UP**, Short **DOWN** | Uses the tier of the notional at the liquidation price; an invalid table returns `InvalidParameters`. |
| `inverse_liquidation_price` / `inverse_bankruptcy_price` | Coin-margined inverse contracts (`InversePositionParams`, `m > 0` or `m = 0`) | Long **UP**, Short **DOWN** | Returns `Unliquidatable` for a short when coin collateral covers full short notional. |
| `option_liquidation_price` | Single-leg short option (`OptionLiqParams`) via bounded bisection | Grid step `tick_size` | Gated by `MarginModel::monotone_domain`; returns `UnsupportedNonMonotone`, `NoCrossingProven`, or `BudgetExhausted` explicitly. |

For shorts, the linear, tiered and inverse solvers never return a price below one tick. When the exact liquidation or bankruptcy price is lower, they return `Found(tick_size)`: the short is already liquidatable at any positive tick.

### Closeout Policies, Orderings & Targets (`closeout`, `types`, `traits`)

| Category | Variants | Behavior |
|---|---|---|
| **`CloseoutPolicy`** | `SteppedBookSweep { ordering, target }`, `FullFlatten`, `ProRataPortfolio { target, non_monotone_grid_steps }`, `StartDutchAuction { auction_id, reserve_price_ticks, duration_ns }`, `TransferToBackstop { backstop_pool_id }` | Selects Stage-3 liquidation execution strategy; Stage-2 spot collateral waterfall (`plan_collateral_waterfall`) runs prior to Stage 3 when `collateral_priorities` are supplied. |
| **`CloseoutOrdering`** | `LargestMaintenance`, `CashFirst`, `LowestSlippage`, `HighestDeltaRisk`, `ProRata` | Ranks open positions for `SteppedBookSweep` with deterministic tie-breaking by `instrument_id` ascending (`ProRata` is reserved for `ProRataPortfolio`). |
| **`CloseoutTarget`** | `Maintenance`, `Initial`, `Flat` | Target health/margin stopping condition for closeout and `MarginCallConfig::cure_target`. |
| **`SingleLegStepCertificate`** | `PredicateMonotone`, `MarginOnlyMonotone`, `BoundedStep`, `AffineBand`, `NotGuaranteed`, `Unknown` | Model-supplied monotonicity/slope certificate enabling `O(log k)` bisection, `O(log D)` Euclidean fractional-mark plateau solving (`AffineBand`), or `0`-eval pruning on provably non-curing levels. |

### Default Resolution Waterfall, Insurance, ADL & CCP Waterfall (`insurance`, `adl`, `default_waterfall`)

| Subsystem | Policies & Mechanisms | Guarantees |
|---|---|---|
| **Residual Decision (`decide_residual`)** | `DefaultWaterfallPolicy::XynthexAdr0014` vs `DefaultWaterfallPolicy::DrawFirst` | Pure post-closeout decision (`Recovered`, `OpenNoDraw`, `Draw { amount }`, `RunAdl { y, postpone_draw_if_sellable, insurance_draw_after_adl }`). |
| **Insurance Fund (`InsuranceFund`)** | 2-choice 8-slot primary buckets + `overflow_count`-gated AVL `OverflowTree` | `O(1)` primary earmark lookup/swap-remove, `free_balance_for(account)` accounting, and `apply_draw` / `release_earmark` / optional `credit_inflow`. |
| **ADL (`plan_adl_with_scratch`)** | `AdlPolicy::Adr0014` (`0 <= max_shift < 1`, `CcpAdlTopUp` when `Y' == Y`) vs `AdlPolicy::GenericProRata` (`LeftoverQuantaPolicy`) | `Adr0014Ranking` partitions `in_liquidation` and `u > 0`, compares via exact `I256` 4-factor cross-multiplication, ties broken by `account_id` ascending; zero-sum CCP conservation. |
| **Socialized Loss (`plan_socialized_loss`)** | `SocializedResidualPolicy::RemainUncovered` vs `SocializedResidualPolicy::CcpAbsorbs` | Floored proportional haircuts (`sum(haircut_k) <= y_deficit`) sorted deterministically by `account_id` ascending. |
| **TradFi CCP Waterfall (`evaluate_ccp_waterfall`)** | `CcpWaterfallStage`: `[DefaulterIm, DefaulterDf, CcpSitg, SurvivorsDfProRata]` | Sequential tranche exhaustion with floored pro-rata survivor default-fund debits sorted by `account_id` ascending. |

## Crate Architecture

```text
liquidation-rs/                  # Multi-crate Cargo workspace (resolver = "3", MSRV 1.90)
├── Cargo.toml                   # Virtual workspace manifest & shared dependency versions
├── Makefile                     # Verification targets (fmt, clippy, msrv, feature-matrix, test, release, doc, alloc-test, hygiene, bench, pre-push)
├── rules/global_rules.md        # Workspace architecture, determinism, and safety invariants
├── scripts/check_public_hygiene.sh # Public repository hygiene verification script
├── liquidation-core/            # Integer-only core (`float_arithmetic = "deny"`)
│   └── src/
│       ├── lib.rs & prelude.rs  # Core crate root & ergonomics prelude
│       ├── types/               # Domain types, snapshots, intents, phases, outcomes, errors
│       ├── math/                # U256, I256, RoundingMode, mul_div_i128, tick rounding
│       ├── traits/              # BookLiquidityView, MarginModel, PerPositionLinearModel
│       ├── health/              # assess_health, compute_insurance_draw, LiquidationStateTracker
│       ├── prices/              # Linear, inverse, and guarded option liquidation prices
│       ├── scratch/             # Reusable LiquidationScratch & Euclid buffers
│       ├── waterfall/           # Stage-2 multi-asset spot collateral waterfall
│       ├── closeout/            # Ranked/affine/pro-rata closeout planner & split test modules
│       └── adl/                 # Adr0014Ranking, AdlPolicy, plan_adl_with_scratch
├── liquidation-backstop/        # Integer-only backstop (`float_arithmetic = "deny"`)
│   └── src/
│       ├── lib.rs & prelude.rs  # Backstop crate root & prelude
│       ├── auction/             # Dutch auction pricing & U256-conserved penalty splits
│       ├── insurance/           # InsuranceFund (2-choice 8-slot buckets + AVL OverflowTree)
│       └── default_waterfall/   # Residual decision, socialized loss, TradFi CCP waterfall
├── liquidation-analytics/       # Deterministic IEEE-754 f64 + libm analytics (zero f64::mul_add)
│   └── src/
│       ├── lib.rs & prelude.rs  # Analytics crate root & prelude
│       ├── error.rs             # AnalyticsError
│       ├── almgren_chriss.rs    # Almgren-Chris optimal schedule & impact calibration
│       └── cascade/             # Multi-round reflexive cascade simulator & watch queues
├── liquidation-rs/              # Facade crate re-exporting all layers + `prelude::*`
│   ├── src/{lib.rs,prelude.rs}  # Facade exports & optional `analytics` module
│   ├── benches/                 # Criterion microbenchmark & batched throughput suites
│   └── tests/                   # Cross-crate acceptance, property, analytics, and regression suites
├── liquidation-ffi/             # Stable C11 ABI (`0.1`) cdylib/staticlib + `cbindgen` header & `pkg-config`
├── liquidation-cpp/             # Header-only `-fno-exceptions -fno-rtti` C++20 RAII wrapper
├── liquidation-go/              # Zero-dependency Go CGo module (`github.com/joaquinbejar/liquidation-rs/liquidation-go`)
├── liquidation-py/              # Excluded PyO3 (`abi3-py310`) + maturin Python bindings (`liquidation-rs` / `liquidation_rs`)
├── examples/                    # `liquidation-examples` (`publish = false`): 5 end-to-end binaries + runner test
└── alloc-tests/                 # Excluded global-allocator zero-allocation verification crate
```

### Workspace Crates

| Crate | Role | `unsafe` Policy | Publishable |
|---|---|---|---|
| `liquidation-core` | Integer-only health, pricing, closeout, waterfall & ADL engine | `#![forbid(unsafe_code)]` | Yes |
| `liquidation-backstop` | Insurance fund, residual waterfall, CCP default waterfall & Dutch auctions | `#![forbid(unsafe_code)]` | Yes |
| `liquidation-analytics` | Deterministic IEEE-754 `f64` + `libm` Almgren-Chriss & cascade simulator | `#![forbid(unsafe_code)]` | Yes |
| `liquidation-rs` | Facade crate re-exporting core, backstop, optional `analytics` & `prelude` | `#![forbid(unsafe_code)]` | Yes |
| `liquidation-ffi` | Stable C11 ABI (`0.1`) `cdylib`/`staticlib`/`rlib` bindings for core & backstop | `unsafe_op_in_unsafe_fn = "deny"` | Yes |
| `liquidation-examples` | Runnable end-to-end integration binaries & test runner | `#![forbid(unsafe_code)]` | No |

### Feature Flags

| Feature | Default | Enables | Extra Dependencies |
|---|---|---|---|
| `default` | Yes | Re-exports `liquidation-core` and `liquidation-backstop` (`health`, `prices`, `closeout`, `waterfall`, `insurance`, `adl`, `default_waterfall`, `auction`, `scratch`, `prelude`) | `liquidation-core`, `liquidation-backstop`, `thiserror` |
| `serde` | No | `Serialize` / `Deserialize` derives across configs, snapshots, plans, intents, and `InsuranceFund` | `serde` |
| `analytics` | No | Re-exports `liquidation-analytics` as `liquidation_rs::analytics` (`compute_optimal_schedule`, `calibrate_temporary_impact_eta`, `simulate_cascade`) | `liquidation-analytics`, `libm` |

Enable optional features in `Cargo.toml` as needed (all core types and functions can be imported directly from `liquidation_rs::prelude::*`):

```toml
[dependencies]
liquidation-rs = { version = "0.6", features = ["serde", "analytics"] }
```

### Publishing Order

Publishable workspace crates follow a strict topological dependency order on crates.io:

1. `liquidation-core`
2. `liquidation-backstop` and `liquidation-analytics`
3. `liquidation-rs` and `liquidation-ffi`

## Polyglot Bindings (C11, C++20, Go, Python)

In addition to the pure-Rust crates, `liquidation-rs` ships first-class polyglot bindings sharing the exact deterministic integer engine:

| Binding | Directory | Distribution / Import | Scope & Verification |
|---|---|---|---|
| **C11 ABI (`0.1`)** | [`liquidation-ffi`](liquidation-ffi/Cargo.toml) | `liquidation-ffi` crate (`cdylib`, `staticlib`, `rlib`), `liquidation.h`, `liquidation_ffi.pc.in` | Exposes `liquidation-core` & `liquidation-backstop` with `U128`/`I128`, 152-byte `liq_intent_t`, panic-poisoning handles, and `liq_scratch_t` (`make ffi-header-check c-test pkg-config-check`) |
| **C++20 RAII** | [`liquidation-cpp`](liquidation-cpp/include/liquidation.hpp) | Header-only `liquidation-cpp/include/liquidation.hpp` | Zero-overhead `-fno-exceptions -fno-rtti` RAII handles and `std::span` views over `liquidation.h` (`make cpp-test`) |
| **Go (CGo)** | [`liquidation-go`](liquidation-go/README.md) | `go get github.com/joaquinbejar/liquidation-rs/liquidation-go@v0.6.0` | Zero-dependency CGo module linking via `#cgo pkg-config: liquidation_ffi`, `U128`/`I128`, copy-safe handles, and 15-variant `Intent` decoding (`make go-test`) |
| **Python (PyO3)** | [`liquidation-py`](liquidation-py/README.md) | `pip install liquidation-rs` (`import liquidation_rs`) | PyO3 `abi3-py310` + maturin bindings covering `liquidation-core`, `liquidation-backstop`, and GIL-releasing `liquidation-analytics` with `.pyi` stubs (`make py-test`) |

## Status

`liquidation-rs` is at **`v0.6.0`** using Rust Edition **2024** with MSRV **`1.90`** across a layered multi-crate workspace. Pure-Rust workspace crates (`liquidation-core`, `liquidation-backstop`, `liquidation-analytics`, `liquidation-rs`, and `liquidation-examples`) enforce `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`; `liquidation-ffi` isolates the C11 `extern "C"` boundary (`unsafe_op_in_unsafe_fn = "deny"`, `undocumented_unsafe_blocks = "deny"`), and `liquidation-py` enforces `#![deny(unsafe_code)]`. The integer crates (`liquidation-core`, `liquidation-backstop`, `liquidation-rs`, and `liquidation-ffi`) enforce `[lints.clippy] float_arithmetic = "deny"`, while `liquidation-analytics` isolates deterministic IEEE-754 `f64` + `libm` computations without `f64::mul_add`. The workspace uses zero `HashMap`/`HashSet` and passes unit, property, acceptance, example-runner, doc-warning, hygiene, FFI/C/C++/Go/Python, and zero-allocation (`alloc-tests`) verification gates. See [rules/global_rules.md](rules/global_rules.md), [CONTRIBUTING.md](CONTRIBUTING.md), and [CHANGELOG.md](CHANGELOG.md).

## Quick Start

### Installation

Add `liquidation-rs` to your `Cargo.toml`:

```toml
[dependencies]
liquidation-rs = "0.6"
```

### 1. Health Assessment, Phase Tracking & Liquidation Prices

```rust
use liquidation_rs::{
    AccountHealth, AccountSnapshot, CloseoutTarget, LinearPositionParams, LiquidationError,
    LiquidationPhase, LiquidationPriceResult, LiquidationStateTracker, MarginCallConfig,
    TimestampNs, assess_health, linear_bankruptcy_price, linear_liquidation_price,
};

fn main() -> Result<(), LiquidationError> {
    // 1. Pure stateless health check (unknown marks are never Healthy).
    let healthy = AccountSnapshot::new(1_000, 1_000, 1_000, 200, 100);
    assert_eq!(assess_health(&healthy, None), AccountHealth::Healthy);

    // 2. Stateful phase tracker with a 1,000 ns grace window.
    let mut tracker = LiquidationStateTracker::new(MarginCallConfig {
        grace_duration_ns: Some(1_000),
        cure_target: CloseoutTarget::Maintenance,
        hard_mm_bps: Some(5_000),
    });
    let soft_breach = AccountSnapshot::new(500, 500, 90, 200, 100);
    assert_eq!(
        tracker.on_snapshot(&soft_breach, TimestampNs(10_000))?,
        LiquidationPhase::MarginCall {
            since: TimestampNs(10_000),
            deadline: TimestampNs(11_000),
        }
    );
    assert_eq!(
        tracker.on_snapshot(&soft_breach, TimestampNs(11_000))?,
        LiquidationPhase::Active
    );

    // 3. Exact linear liquidation & bankruptcy prices (long rounds UP to tick).
    let params = LinearPositionParams {
        quantity_lots: 10,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        entry_price_ticks: 10_000,
        allocated_collateral: 10_000, // 10x leverage on 100,000 notional
        maintenance_rate_num: 50,    // 0.50%
        fee_rate_num: 10,            // 0.10%
        rate_den: 10_000,
        tick_size: 1,
    };
    let liq = linear_liquidation_price(&params)?;
    let bkr = linear_bankruptcy_price(&params)?;
    assert_eq!(liq, LiquidationPriceResult::Found(9_055));
    assert_eq!(bkr, LiquidationPriceResult::Found(9_010));
    Ok(())
}
```

### 2. Zero-Allocation Stepped Closeout Planning

```rust
use liquidation_rs::{
    AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOrdering,
    CloseoutOutcome, CloseoutPolicy, CloseoutTarget, LinearInstrumentRates, LiquidationError,
    LiquidationIntent, LiquidationScratch, LiquidityLevel, PerPositionLinearModel,
    PositionSnapshot, ReferencePriceMode, plan_closeout_with_scratch,
};

struct StaticBook {
    bids: [LiquidityLevel; 1],
}

impl BookLiquidityView for StaticBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if instrument_id == 1 && is_sell_close {
            &self.bids
        } else {
            &[]
        }
    }
}

fn main() -> Result<(), LiquidationError> {
    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )?;
    let book = StaticBook {
        bids: [LiquidityLevel {
            price_ticks: 100,
            qty_lots: 20,
        }],
    };
    let pos = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 20,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: 200,
        maintenance_margin: 100,
        estimated_cash_release_per_lot: 0,
        delta_notional: 2_000,
        estimated_slippage_bps: 10,
    };

    // Collateral = 70 < MM(100). Closing 6 lots at 100 reduces MM to 70, curing to Maintenance.
    let snap = AccountSnapshot::new(100, 70, 70, 200, 100);
    let cfg = CloseoutConfig {
        policy: CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 50,
        max_slippage_den: 1_000,
        max_levels: 10,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 64,
        allow_non_monotone_fallback: false,
        tif: CloseTimeInForce::Ioc,
    };

    let mut scratch = LiquidationScratch::with_capacity(8, 16, 4);
    let plan = plan_closeout_with_scratch(
        1,
        42,
        7,
        0,
        &snap,
        None,
        &[pos],
        &[],
        &cfg,
        &model,
        &book,
        &mut scratch,
    )?;

    plan.header.validate_confirmed_seq(7)?;
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan.intents_count, 1);
    assert!(matches!(
        scratch.intents_buf[0],
        LiquidationIntent::SubmitCloseOrder {
            qty_lots: 6,
            is_sell: true,
            reduce_only: true,
            ..
        }
    ));
    Ok(())
}
```

### 3. Insurance Earmarks, Residual Decisions & ADR 0014 ADL

```rust
use liquidation_rs::{
    AccountHealth, AdlInstrumentInput, AdlPolicy, Adr0014Ranking, CounterpartyCandidate,
    DefaultWaterfallPolicy, InsuranceFund, LiquidationError, LiquidationScratch, ResidualDecision,
    decide_residual, plan_adl_with_scratch,
};

fn main() -> Result<(), LiquidationError> {
    let mut fund = InsuranceFund::with_capacity(500, 16)?;

    // Confirmed shortfall X = 800 exceeds free insurance (500) -> ADL for Y = 300.
    let decision = decide_residual(
        AccountHealth::Bankrupt,
        800,
        fund.free_balance_for(99),
        true,
        false,
        DefaultWaterfallPolicy::XynthexAdr0014,
    );
    assert_eq!(
        decision,
        ResidualDecision::RunAdl {
            y: 300,
            postpone_draw_if_sellable: false,
            insurance_draw_after_adl: 500,
        }
    );

    let candidates = [CounterpartyCandidate {
        account_id: 7,
        position_lots: -10,
        mark_value_quanta: 1_000,
        basis_quanta: 500,
        upnl_quanta: 500,
        collateral_quanta: 500,
        equity_quanta: 1_000,
        margin_quanta: 100,
        in_liquidation: false,
        shortfall_x_quanta: 0,
    }];
    let inst = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: 10,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &candidates,
    }];

    let mut scratch = LiquidationScratch::with_capacity(4, 8, 4);
    let adl_plan = plan_adl_with_scratch(
        2,
        99,
        8,
        0,
        &[],
        300,
        &inst,
        AdlPolicy::Adr0014 {
            max_shift_num: 1,
            max_shift_den: 2, // 50% max shift
        },
        &Adr0014Ranking,
        &mut scratch,
    )?;
    assert_eq!(adl_plan.record.y_prime, 300);
    assert_eq!(adl_plan.record.actual_assigned, 300);

    let (draw, _intent) = fund.apply_draw(99, 500, 1);
    assert_eq!(draw.drawn, 500);
    assert_eq!(draw.remaining_shortfall, 0);
    assert_eq!(fund.balance(), 0);
    Ok(())
}
```

## Performance Analysis

Full per-batch percentile latency (`Batch p50`, `Batch p95`, `Batch p99`, `Batch p99.9`), sustained throughput (`ops/sec`), Criterion point estimates with 95% confidence intervals, methodology, and reproduction commands live in [**`BENCHMARKS.md`**](BENCHMARKS.md).

Representative single-threaded baselines on Apple Silicon (`Apple M5 Max`, `rustc 1.100.1`, release profile with `lto = "thin"`, `codegen-units = 1`, `--all-features`; absolute numbers are hardware- and workload-dependent):

| Benchmark | `throughput_bench` Batch | Batch p50 (ns) | Sustained Throughput | Criterion Point Estimate |
|---|---:|---:|---:|---:|
| `assess_health_healthy` | 4096 | 0.75 ns | **1,313.90 M ops/s** | **1.0059 ns** |
| `assess_health_bankrupt_hysteresis` | 4096 | 0.65 ns | **1,511.20 M ops/s** | **763.33 ps** |
| `assess_health_sweep_4096_accounts` | 8 | 3,093.75 ns | **1,322.19 M ops/s** | **3.1350 µs** |
| `compute_insurance_draw_partial` | 4096 | 1.07 ns | **932.36 M ops/s** | **780.06 ps** |
| `linear_liquidation_price` | 4096 | 17.46 ns | **57.02 M ops/s** | **17.360 ns** |
| `inverse_liquidation_price` | 4096 | 15.58 ns | **63.76 M ops/s** | **15.758 ns** |
| `option_liquidation_price` | 256 | 149.25 ns | **6.65 M ops/s** | **149.71 ns** |
| `plan_batch_64_accounts` | 256 | 172.85 ns | **5.79 M ops/s** | **193.32 ns** |
| `stepped_book_sweep_5pos_10lvl` | 64 | 554.69 ns | **1.80 M ops/s** | **584.99 ns** |
| `flat_sweep_64pos_10lvl` | 4 | 6,416.50 ns | **0.16 M ops/s** | **6.0743 µs** |
| `pro_rata_portfolio_flat_r128_l64` | 4 | 4,958.25 ns | **0.20 M ops/s** | **4.9061 µs** |
| `waterfall_credited_collateral_10lvl` | 256 | 295.41 ns | **3.37 M ops/s** | **289.18 ns** |
| `insurance_fund_set_earmark_4096` | 4096 | 5.85 ns | **170.04 M ops/s** | **7.6646 ns** |
| `insurance_fund_apply_draw_rolling_4096` | 4096 | 42.54 ns | **23.48 M ops/s** | **40.126 ns** |
| `adl_rank_and_allocate_1000_counterparties` | 8 | 31,323.00 ns | **0.03 M ops/s** | **31.665 µs** |
| `plan_adl_1000_all_needed` | 4 | 51,500.00 ns | **0.02 M ops/s** | **53.263 µs** |
| `cascade_simulator_500_accounts` | 1 | 10,834.00 ns | **0.09 M ops/s** | **10.966 µs** |
| `cascade_simulator_multi_round_1000_accounts` | 1 | 24,792.00 ns | **0.04 M ops/s** | **24.962 µs** |

### Memory & Allocation Guarantees

- **Zero Hot-Path Heap Allocations**: Verified by the companion [`alloc-tests`](alloc-tests/src/lib.rs) crate (`make alloc-test`) using a custom `#[global_allocator]` counting wrapper across `plan_batch_with_scratch`, `plan_closeout_with_scratch` (`SteppedBookSweep` including cold `Default` Euclid plateau solver paths, `FullFlatten`, `ProRataPortfolio`, and Stage-2 `plan_collateral_waterfall`), `plan_adl_with_scratch` (`Adr0014` and `GenericProRata`), `plan_socialized_loss`, `evaluate_ccp_waterfall`, `option_liquidation_price`, and `InsuranceFund` warm/load-`0.75`/overflow-tree churn—each executing with **0 heap allocations**.
- **Predictable Storage Layout**: Pre-sized `LiquidationScratch` buffers and 2-choice 8-slot `InsuranceFund` buckets with an arena-backed `OverflowTree` eliminate `HashMap` hashing overhead and runtime reallocations.

## Makefile Commands

This project includes a `Makefile` with workspace targets for formatting, linting, MSRV verification, per-crate feature matrix checks, testing, zero-allocation verification, documentation, hygiene checks, benchmarking, and pre-push gating:

```sh
make fmt              # Check rustfmt formatting (cargo fmt --all -- --check)
make clippy           # Run clippy across workspace (plus liquidation-rs --no-default-features) (-D warnings)
make msrv             # Check workspace compilation on MSRV (1.90.0)
make feature-matrix   # Check each workspace crate across isolated feature combinations
make test             # Run workspace tests (--all-features) + --no-default-features tests on core crates
make release          # Run workspace test suite in --release mode (--no-fail-fast)
make doc              # Build workspace documentation with RUSTDOCFLAGS="-D warnings"
make alloc-test       # Run zero-allocation test suite (alloc-tests, --release)
make ffi-header-check # Verify cbindgen header matches liquidation-ffi/include/liquidation.h
make c-test           # Run C11 ABI tests (static & shared) with ASan/UBSan
make cpp-test         # Run C++20 RAII wrapper tests (-fno-exceptions -fno-rtti) with ASan/UBSan
make pkg-config-check # Verify pkg-config static linking against liquidation_ffi
make go-test          # Run Go CGo tests with GOEXPERIMENT=cgocheck2 and -race
make py-test          # Build maturin Python extension and run pytest + mypy
make hygiene          # Verify public repository hygiene (./scripts/check_public_hygiene.sh)
make package-check    # Verify cargo package --list for all publishable crates (LICENSE present, no private files)
make bench            # Compile Criterion benchmarks (--workspace --all-features --no-run)
make throughput       # Run batched throughput benchmarks (-p liquidation-rs --bench throughput_bench)
make pre-push         # Full local gate (fmt, clippy, msrv, feature-matrix, test, doc, alloc-test, ffi-header-check, c-test, cpp-test, pkg-config-check, go-test, hygiene, package-check, bench)
```

## Contribution and Contact

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) and [rules/global_rules.md](rules/global_rules.md) before opening a pull request:

1. Fork the repository.
2. Create a feature or bug-fix branch.
3. Make your changes, update [CHANGELOG.md](CHANGELOG.md), and run `make pre-push` plus `make release` to verify formatting, lints, MSRV, feature combinations, tests, zero-allocation checks, docs, hygiene, and benchmark compilation.
4. Commit your changes and push your branch to your fork.
5. Open a pull request against `main`.

### Contact Information

- **Author**: Joaquín Béjar García
- **Email**: jb@taunais.com
- **Telegram**: [@joaquin_bejar](https://t.me/joaquin_bejar)
- **Repository**: <https://github.com/joaquinbejar/liquidation-rs>
- **Documentation**: <https://docs.rs/liquidation-rs>
- **License**: MIT
