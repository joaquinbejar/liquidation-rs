# Benchmarks (`liquidation-rs`)

This document tracks latency and throughput baselines for `liquidation-rs`, documents benchmark methodology, and records honest status against design targets (`v0.4.0` `main` baseline prior to sibling optimization PRs).

## Environment & Profile

- **Architecture**: Apple Silicon (`arm64`)
- **Compiler**: Rust Edition 2024
- **Release Profile**: `lto = "thin"`, `codegen-units = 1`
- **Cargo Targets**:
  - `benches/throughput_bench.rs`: batched `Instant::now()` per-batch-mean percentile & sustained throughput suite (`>= 50 ms` time-based warm-up per benchmark; `BATCH = 4,096` for fast nanosecond paths to eliminate `~41 ns` `Instant` tick quantization)
  - `benches/core_bench.rs`: Criterion microbenchmark suite (authoritative for sub-5 ns single-call distributions)
  - `alloc-tests`: companion zero-allocation guard crate (`make alloc-test`), wired into `make pre-push`

## Reproduction

```sh
cargo bench --all-features --bench throughput_bench
cargo bench --all-features --bench core_bench
make alloc-test
```

## Results (`v0.4.0`, `--all-features`)

### Per-Batch Mean Latency & Sustained Throughput (`throughput_bench`)

> **Methodology note**: Each sample in `throughput_bench` times a batch of `Batch` iterations (`t0.elapsed() / Batch`), so the percentile columns (`Batch p50`, `Batch p95`, `Batch p99`, `Batch p99.9`) report **per-batch means**, not single-call tail percentiles. Fast nanosecond paths use `Batch = 4,096` (~`0.01 ns/op` timer granularity) and `assess_health_*` passes `black_box`-wrapped `previous` states so hysteresis cannot constant-fold. For sub-5 ns single-call medians, see the Criterion table below.

| Benchmark | Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Batch p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|---:|
| `assess_health_healthy` | 4096 | 0.68 | 0.97 | 2.43 | 15.89 | 0.77 | 1290.43 M ops/s |
| `assess_health_reduce_only` | 4096 | 0.73 | 0.82 | 2.18 | 16.08 | 0.78 | 1263.61 M ops/s |
| `assess_health_bankrupt_hysteresis` | 4096 | 0.60 | 0.63 | 1.98 | 5.35 | 0.64 | 1545.99 M ops/s |
| `assess_health_sweep_4096_accounts` | 8 | 3484.38 | 5645.88 | 8927.00 | 47651.00 | 3833.13 | 1067.48 M ops/s |
| `compute_insurance_draw_partial` | 4096 | 1.26 | 1.30 | 2.79 | 4.92 | 1.27 | 786.23 M ops/s |
| `linear_liquidation_price` | 4096 | 15.50 | 24.18 | 29.76 | 58.04 | 18.43 | 54.25 M ops/s |
| `inverse_liquidation_price` | 4096 | 13.99 | 22.85 | 24.81 | 36.21 | 15.83 | 63.14 M ops/s |
| `option_liquidation_price` | 256 | 152.02 | 169.11 | 215.50 | 348.14 | 153.63 | 6.50 M ops/s |
| `plan_batch_64_accounts` | 256 | 175.95 | 246.26 | 278.65 | 415.69 | 202.15 | 4.94 M ops/s |
| `plan_batch_4096_accounts` | 8 | 26979.12 | 28328.12 | 30812.50 | 39468.75 | 25691.83 | 0.04 M ops/s |
| `stepped_book_sweep_5pos_10lvl` | 64 | 1100.27 | 1658.20 | 1775.39 | 2895.83 | 1285.05 | 0.78 M ops/s |
| `stepped_book_sweep_5pos_10lvl_full` | 16 | 4369.81 | 6796.88 | 7221.38 | 12283.88 | 4894.51 | 0.20 M ops/s |
| `adl_rank_and_allocate_1000_counterparties` | 8 | 43713.62 | 51875.00 | 67192.75 | 95213.50 | 45256.60 | 0.02 M ops/s |
| `plan_adl_1000_all_needed` | 4 | 109093.75 | 119729.25 | 140583.25 | 178531.25 | 110664.13 | 0.01 M ops/s |
| `flat_sweep_16pos_10lvl` | 4 | 1958.25 | 2135.50 | 2166.75 | 3343.75 | 1974.08 | 0.51 M ops/s |
| `flat_sweep_64pos_10lvl` | 4 | 9458.50 | 10500.00 | 11729.25 | 22718.75 | 9605.95 | 0.10 M ops/s |
| `flat_sweep_128pos_10lvl` | 4 | 24666.75 | 26364.50 | 28937.50 | 64458.25 | 24935.39 | 0.04 M ops/s |
| `flat_sweep_64pos_partial` | 4 | 9770.75 | 10166.75 | 12052.00 | 31833.25 | 9883.37 | 0.10 M ops/s |
| `cascade_simulator_500_accounts` | 1 | 10667.00 | 11500.00 | 15167.00 | 27292.00 | 10851.06 | 0.09 M ops/s |

### Criterion Microbenchmarks (`core_bench`, `v0.4.0`, `--all-features`)

| Benchmark | Mean Estimate | 95% Confidence Interval |
|---|---:|---|
| `assess_health_healthy` | **1.0134 ns** | `[1.0107 ns, 1.0167 ns]` |
| `assess_health_reduce_only` | **1.0366 ns** | `[1.0323 ns, 1.0417 ns]` |
| `assess_health_bankrupt_hysteresis` | **780.95 ps** | `[775.60 ps, 787.47 ps]` |
| `assess_health_sweep_4096_accounts` | **3.2059 µs** | `[3.1817 µs, 3.2341 µs]` |
| `compute_insurance_draw_partial` | **794.95 ps** | `[788.75 ps, 802.02 ps]` |
| `linear_liquidation_price` | **15.690 ns** | `[15.606 ns, 15.796 ns]` |
| `inverse_liquidation_price` | **14.083 ns** | `[14.030 ns, 14.146 ns]` |
| `option_liquidation_price` | **151.61 ns** | `[151.11 ns, 152.15 ns]` |
| `plan_batch_64_accounts` | **192.23 ns** | `[188.63 ns, 196.25 ns]` |
| `plan_batch_4096_accounts` | **23.893 µs** | `[23.660 µs, 24.141 µs]` |
| `stepped_book_sweep_5pos_10lvl` | **1.4609 µs** | `[1.3916 µs, 1.5414 µs]` |
| `stepped_book_sweep_5pos_10lvl_full` | **5.0325 µs** | `[4.8670 µs, 5.2323 µs]` |
| `flat_sweep_16pos_10lvl` | **2.1013 µs** | `[2.0815 µs, 2.1211 µs]` |
| `flat_sweep_64pos_10lvl` | **10.458 µs** | `[10.264 µs, 10.680 µs]` |
| `flat_sweep_128pos_10lvl` | **27.543 µs** | `[27.094 µs, 27.990 µs]` |
| `flat_sweep_64pos_partial` | **10.439 µs** | `[10.328 µs, 10.582 µs]` |
| `adl_rank_and_allocate_1000_counterparties` | **50.448 µs** | `[47.871 µs, 53.110 µs]` |
| `plan_adl_1000_all_needed` | **138.71 µs** | `[133.99 µs, 143.56 µs]` |
| `cascade_simulator_500_accounts` | **13.034 µs** | `[12.388 µs, 13.751 µs]` |

## Baseline Comparison vs Design Targets

| Path & Target (`v0.2+` / `v0.4` design budget) | Measured (`v0.4.0` `main`) | Status & Tracked Follow-Up |
|---|---|---|
| `assess_health` (`< 1.0 ns` p50, `> 1,000 M ops/s`) | `0.60–0.73 ns` batch p50 (`781 ps–1.04 ns` Criterion), `1,264–1,546 M ops/s` | Meets throughput & batch p50; dynamic `previous` Criterion sits at ~1.0 ns |
| `assess_health` sweep 4,096 (`< 4.0 µs` p50, `< 8.0 µs` p99, `> 1,000 M accts/s`) | `3.48 µs` batch p50 (`3.21 µs` Criterion), `8.93 µs` batch p99, `1,067 M ops/s` | Meets p50 & throughput; batch p99 slightly above `8.0 µs` |
| `compute_insurance_draw` (`< 1.5 ns` p50, `< 3.0 ns` p99, `> 600 M ops/s`) | `1.26 ns` batch p50 (`795 ps` Criterion), `2.79 ns` batch p99, `786 M ops/s` | Meets all targets |
| Analytical `liquidation_price` (`< 15 ns` p50, `< 30 ns` p99, `> 50 M ops/s`) | Inverse `13.99 ns` (meets); Linear `15.50 ns` p50 / `15.69 ns` Criterion | **Misses `< 15 ns` on linear** (`mul_div_i128` performs two u128 divisions without `d == 1` / `u64` fast path; tracked in #21) |
| Option `liquidation_price` bisection (`< 1.5 µs` p50, `< 3.0 µs` p99, `> 500 k ops/s`) | `152.02 ns` batch p50 (`151.61 ns` Criterion), `6.50 M ops/s` | Meets all targets (with cheap `is_underwater_at_index` predicate) |
| `SteppedBookSweep` 5 pos × 10 lvls (`< 3.0 µs` p50, `< 6.0 µs` p99, `> 250 k plans/s`) | Early-cure `1.10 µs` (2 pos); **never-curing `5×10` (`_full`): `4.37 µs` batch p50 / `7.22 µs` p99 (`5.03 µs` Criterion)** | **Misses `< 3.0 µs` p50, `< 6.0 µs` p99, `> 250 k plans/s`** (`O(P^2 × L)` full `margin_for` per level; tracked in #18) |
| `AdlEngine` 1,000 counterparties (`< 15 µs` p50, `< 28 µs` p99, `> 50 k passes/s`) | **200 needed: `43.71 µs` (`50.45 µs` Criterion); 1,000 needed: `109.09 µs` (`138.71 µs` Criterion)** | **Misses `< 15 µs` target by 3–9×** (`O(N^2 / 64)` fixed-chunk selection + comparator `i128` recomputation; tracked in #17) |
| `CascadeSimulator` 500 accounts (`< 500 µs` p50 provisional, `> 1.5 k sims/s`) | `10.67 µs` batch p50 (`13.03 µs` Criterion), `90 k ops/s` | Meets provisional target (deep-book level rescanning tracked in #22) |

## Optimization & Scaling Notes

1. **Zero-allocation scratch reuse (`alloc-tests`, `make alloc-test`)**:
   - `plan_batch_with_scratch` (64 shuffled accounts: **176.0 ns**; 4,096 shuffled accounts: **27.0 µs**), `plan_closeout_with_scratch` (`SteppedBookSweep` 5×10 curable & never-curing, `Flat`, `FullFlatten`, `ProRataPortfolio`, Stage-2 collateral waterfall), `plan_adl_with_scratch` (`Adr0014` and `GenericProRata`), `plan_socialized_loss`, `evaluate_ccp_waterfall`, `option_liquidation_price`, and warm `InsuranceFund` earmark/draw/release paths execute with **0 heap allocations** after buffer warmup.
   - `make pre-push` runs `make alloc-test` automatically.
2. **Known `v0.4.0` baseline bottlenecks (tracked in #2, #17, #18, #21, #22)**:
   - **ADL chunked top-K (`#17`)**: `plan_adl_with_scratch` runs fixed 64-candidate `select_nth_unstable_by` chunks across the remaining suffix, degrading to $O(N^2 / 64)$ when most candidates are needed (`plan_adl_1000_all_needed`: **109–139 µs**).
   - **`SteppedBookSweep` margin & open-position scans (`#2`, `#18`)**: `SteppedBookSweep` calls `model.margin_for` over all positions on every level (`5×10` full sweep: **4.37–5.03 µs** vs `< 3.0 µs` target), and `CloseoutTarget::Flat` calls `count_open` after every fill (`flat_sweep_128pos_10lvl`: **24.7–27.5 µs**).
   - **Input-order sensitivity (`plan_batch_with_scratch`)**: Switching `plan_batch_64_accounts` from a best-case pre-reversed slice (`88.6 ns`) to a deterministically shuffled slice reports the realistic sorting cost (**176.0 ns** batch p50 / **192.2 ns** Criterion).
   - **Wide integer arithmetic (`#21`)**: Linear and inverse liquidation prices execute in **14–16 ns** (**54–63 M ops/s**); `linear_liquidation_price` sits ~0.6 ns above the `15 ns` target due to dual division in `mul_div_i128`.
3. **Systemic contagion simulation**:
   - Multi-round reflexive cascade across 500 leveraged accounts executes in **~10.7 µs** (`cascade_simulator_500_accounts`).
