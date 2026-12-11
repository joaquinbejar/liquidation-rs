# Benchmarks (`liquidation-rs`)

This document tracks latency and throughput baselines for `liquidation-rs` and records hot-path optimization findings.

## Environment & Profile

- **Architecture**: Apple Silicon (`arm64`)
- **Compiler**: Rust Edition 2024
- **Release Profile**: `lto = "thin"`, `codegen-units = 1`
- **Cargo Targets**:
  - `benches/throughput_bench.rs`: batched `Instant::now()` percentile & sustained throughput suite
  - `benches/core_bench.rs`: Criterion microbenchmark suite

## Reproduction

```sh
cargo bench --all-features --bench throughput_bench
cargo bench --all-features --bench core_bench
```

## Results (`v0.4.0`, `--all-features`)

### Percentile Latency & Sustained Throughput (`throughput_bench`)

| Benchmark | p50 (ns) | p95 (ns) | p99 (ns) | p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|
| `assess_health_healthy` | 0.7 | 1.3 | 2.0 | 2.0 | 0.8 | 851.47 M ops/s |
| `assess_health_reduce_only` | 0.7 | 1.3 | 2.0 | 2.0 | 0.8 | 861.59 M ops/s |
| `assess_health_bankrupt_hysteresis` | 0.7 | 1.3 | 1.3 | 2.0 | 0.8 | 858.22 M ops/s |
| `assess_health_sweep_4096_accounts` | 3494.9 | 3838.5 | 6812.5 | 39588.5 | 3644.2 | 1122.68 M ops/s |
| `compute_insurance_draw_partial` | 1.3 | 1.3 | 2.0 | 2.6 | 1.3 | 578.59 M ops/s |
| `linear_liquidation_price` | 23.4 | 25.4 | 29.3 | 144.5 | 24.4 | 40.42 M ops/s |
| `inverse_liquidation_price` | 22.1 | 23.4 | 24.1 | 283.9 | 20.6 | 47.68 M ops/s |
| `plan_batch_64_accounts` | 88.6 | 96.4 | 106.8 | 986.9 | 86.9 | 11.30 M ops/s |
| `stepped_book_sweep_5pos_10lvl` | 1197.9 | 1726.6 | 2171.9 | 2710.9 | 1344.5 | 0.74 M ops/s |
| `adl_rank_and_allocate_1000_counterparties` | 45250.0 | 80875.0 | 82812.5 | 168416.6 | 52646.3 | 0.02 M ops/s |
| `cascade_simulator_500_accounts` | 10792.0 | 11041.0 | 20958.0 | 36458.0 | 11040.3 | 0.09 M ops/s |

### Baseline Criterion (`v0.1.0`)

| Benchmark | Median Estimate | Confidence Interval |
|---|---:|---|
| `assess_health_healthy` | **688.5 ps** | `[687.01 ps, 690.11 ps]` |
| `assess_health_reduce_only` | **707.9 ps** | `[701.75 ps, 715.77 ps]` |
| `assess_health_bankrupt_hysteresis` | **742.4 ps** | `[729.65 ps, 756.38 ps]` |
| `assess_health_sweep_4096_accounts` | **3.02 µs** | `[2.9778 µs, 3.0778 µs]` |
| `compute_insurance_draw_partial` | **781.0 ps** | `[778.33 ps, 783.86 ps]` |
| `compute_insurance_draw_full` | **769.2 ps** | `[767.42 ps, 771.30 ps]` |

## Optimization & Scaling Notes

1. **Zero-allocation scratch reuse (`alloc-tests`)**:
   - `plan_batch_with_scratch` (64 accounts: **88.6 ns**), `plan_closeout_with_scratch` (5 positions × 10 book levels: **~1.20 µs**), and `plan_adl_with_scratch` (1,000 counterparties with `sort_unstable_by`: **~45.3 µs**) execute with **0 heap allocations** after initial scratch warmup.
2. **Exact `I256`/`U256` liquidation prices**:
   - Wide-integer closed-form linear and inverse liquidation price calculation settles in **22–23 ns** (**>40 M ops/s**).
3. **Systemic contagion simulation**:
   - Multi-round reflexive cascade across 500 leveraged accounts executes in **~10.8 µs** (`cascade_simulator_500_accounts`).
