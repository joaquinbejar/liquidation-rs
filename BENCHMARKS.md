# Benchmarks (`liquidation-rs`)

This document tracks latency and throughput baselines for `liquidation-rs` and records hot-path optimization findings.

## Environment & Profile

- **Architecture**: Apple Silicon (`arm64`, macOS `27.2.1`)
- **Compiler**: `rustc 1.99.1 (58cf8f9c3 2026-10-13)`
- **Release Profile**: `lto = "thin"`, `codegen-units = 1`
- **Cargo Targets**:
  - `benches/throughput_bench.rs`: batched `Instant::now()` percentile & sustained throughput suite
  - `benches/core_bench.rs`: Criterion microbenchmark suite

## Reproduction

```sh
make throughput   # cargo bench --bench throughput_bench
make bench        # cargo bench --bench core_bench
```

## Baseline Results (`v0.1.0`)

### Percentile Latency & Sustained Throughput (`throughput_bench`)

| Benchmark | p50 (ns) | p95 (ns) | p99 (ns) | p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|
| `assess_health_healthy` | 0.7 | 0.7 | 0.7 | 2.6 | 0.5 | 1079.30 M ops/s |
| `assess_health_reduce_only` | 0.7 | 0.7 | 0.7 | 2.0 | 0.5 | 1080.32 M ops/s |
| `assess_health_bankrupt_hysteresis` | 0.7 | 0.7 | 0.7 | 1.3 | 0.5 | 1102.06 M ops/s |
| `assess_health_sweep_4096_accounts` | 2812.5 | 4421.9 | 6166.8 | 13390.6 | 3101.1 | 1319.45 M ops/s |
| `compute_insurance_draw_partial` | 1.3 | 1.3 | 1.3 | 3.2 | 1.1 | 641.24 M ops/s |
| `compute_insurance_draw_full` | 0.7 | 1.3 | 1.3 | 3.2 | 1.0 | 703.25 M ops/s |

### Criterion Microbenchmarks (`core_bench`)

| Benchmark | Median Estimate | Confidence Interval |
|---|---:|---|
| `assess_health_healthy` | **688.5 ps** | `[687.01 ps, 690.11 ps]` |
| `assess_health_reduce_only` | **707.9 ps** | `[701.75 ps, 715.77 ps]` |
| `assess_health_bankrupt_hysteresis` | **742.4 ps** | `[729.65 ps, 756.38 ps]` |
| `assess_health_sweep_4096_accounts` | **3.02 µs** | `[2.9778 µs, 3.0778 µs]` |
| `compute_insurance_draw_partial` | **781.0 ps** | `[778.33 ps, 783.86 ps]` |
| `compute_insurance_draw_full` | **769.2 ps** | `[767.42 ps, 771.30 ps]` |

## Optimization & Scaling Notes

1. **Branchless/inline health assessment**: `assess_health` and `compute_insurance_draw` are `const fn` + `#[inline]`, scanning 4,096 mixed accounts in **~3.02 µs** (**~0.74 ns/account**, **1.32 B accounts/s**).
2. **Future closeout & ADL engines**: When adding stepped closeout planning, collateral waterfalls, and ADL ranking, avoid per-account heap allocations on hot sweeps (reuse scratch buffers) and benchmark both small (5–20 positions) and stressed (1,000+ accounts) passes against this baseline.
