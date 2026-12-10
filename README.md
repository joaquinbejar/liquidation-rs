# liquidation-rs

A deterministic, sans-I/O liquidation, insurance fund, and auto-deleveraging (ADL) engine for exchanges and trading systems, written in pure Rust (`#![forbid(unsafe_code)]`).

## Current Scope (`v0.1.0`)

This initial release establishes the core domain types and pure deterministic liquidation primitives:

- **Account Health Assessment (`assess_health`)**: Evaluates `Healthy`, `ReduceOnly`, and `Bankrupt` states with hysteresis recovery.
- **Closeout & Deficit Policies**: Core definitions for `MarginMode`, `CloseoutTarget`, `CloseoutOrdering`, `DeficitResolution`, and `LiquidationIntent`.
- **Insurance Fund Draw (`compute_insurance_draw`)**: Exact integer calculation of covered draws and remaining shortfall.

## Benchmarks

See [`BENCHMARKS.md`](BENCHMARKS.md) for latency percentiles (`p50`/`p99`/`p99.9`), sustained throughput (`ops/sec`), Criterion microbenchmarks, and scaling notes.

```sh
make throughput   # Percentile latency and throughput suite
make bench        # Criterion microbenchmarks
```

## License

Licensed under the MIT License. See [LICENSE](LICENSE) for details.
