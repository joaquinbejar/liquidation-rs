# liquidation-rs

A deterministic, sans-I/O liquidation, insurance fund, auto-deleveraging (ADL), auction, and systemic stress-testing engine for exchanges and clearinghouses, written in pure Rust (`#![forbid(unsafe_code)]`).

## Current Scope (`v0.4.0`)

- **Account Health & Liquidation Lifecycle (`health`, `types`)**: Orthogonal stateless `AccountHealth` (`Healthy`, `ReduceOnly`, `Bankrupt` with unknown-mark and hysteresis rules) and stateful `LiquidationPhase` tracker (`grace_ns`, `cooldown_ns`, monotone timestamps, stale-plan sequence checks).
- **Exact `I256`/`U256` Math & Liquidation Prices (`prices`, `math`)**: Closed-form linear (isolated & cross ceteris paribus), inverse, and bounded/binary-search option liquidation & bankruptcy prices with tick/rounding safety.
- **Stepped Closeout & Collateral Waterfall (`closeout`, `waterfall`, `scratch`)**: Multi-strategy closeout planner (`LargestMaintenance`, `CashFirst`, `LowestSlippage`, `ProRata`, `ProRataPortfolio`) with full-predicate `MarginModel::monotone_domain`, reusable zero-allocation `LiquidationScratch`, global `plan_batch`, and sequential confirmed-ledger execution.
- **Insurance Fund, ADR 0014 ADL & CCP Waterfall (`insurance`, `adl`, `default_waterfall`)**: `decide_residual` (`XynthexAdr0014` & `DrawFirst`), earmark gates, `AdlPolicy::Adr0014` + `GenericProRata` (`N/N_all`, single `I256` flow division, `max_shift < 1`, validated `Adr0014Ranking`), floored `SocializedLoss`, and 4-stage TradFi CCP waterfall.
- **Dutch Auctions & Exact Penalty Split (`auction`)**: Stateless tick-aligned Dutch discount/buyback curves and `U256`-conserved `(liquidator, insurance, venue)` penalty splits.
- **Quantitative Analytics (`feature = "analytics"`)**: Almgren-Chriss optimal execution trajectory (`eta_tilde > 0` guard, exact TWAP limit, `libm` transcendentals), book temporary-impact calibration, and deterministic multi-round cascade/reflexivity simulator (`simulate_cascade`).

## Feature Flags

| Feature | Enables | Dependencies |
|---|---|---|
| `default` | Integer/fixed-point core (`closeout`, `adl`, `insurance`, `auction`) | `thiserror` |
| `serde` | Config & intent serialization | `serde` |
| `analytics` | Almgren-Chriss trajectory & `simulate_cascade` (`libm`, zero FMA) | `libm` |

## Benchmarks

See [`BENCHMARKS.md`](BENCHMARKS.md) for latency percentiles (`p50`/`p99`/`p99.9`), sustained throughput (`ops/sec`), Criterion microbenchmarks, and scaling notes.

```sh
cargo bench --all-features --bench throughput_bench   # Percentile latency and throughput suite
cargo bench --all-features --bench core_bench         # Criterion microbenchmarks
```

## License

Licensed under the MIT License. See [LICENSE](LICENSE) for details.
