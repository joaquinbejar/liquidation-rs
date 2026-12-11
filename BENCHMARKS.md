# Benchmarks (`liquidation-rs`)

This document tracks latency and throughput baselines for `liquidation-rs` at `v0.4.0` (`e8f259e`), documents benchmark methodology, and records honest status against design targets.

## Environment & Profile

- **Architecture**: Apple Silicon (`arm64`)
- **Compiler**: Rust Edition 2024
- **Release Profile**: `lto = "thin"`, `codegen-units = 1`
- **Cargo Targets**:
  - `benches/throughput_bench.rs`: batched `Instant::now()` per-batch-mean percentile & sustained throughput suite (`>= 50 ms` time-based warm-up per benchmark; `BATCH = 4,096` for fast nanosecond paths to eliminate `Instant` tick quantization)
  - `benches/core_bench.rs`: Criterion microbenchmark suite (authoritative for sub-5 ns single-call distributions)
  - `alloc-tests`: companion zero-allocation guard crate (`make alloc-test`), wired into `make pre-push`

## Reproduction

```sh
cargo bench --all-features --bench throughput_bench
cargo bench --all-features --bench core_bench
make alloc-test
```

## Results (`v0.4.0`, `e8f259e`, `--all-features`)

### Per-Batch Mean Latency & Sustained Throughput (`throughput_bench`)

> **Methodology note**: Each sample in `throughput_bench` times a batch of `Batch` iterations (`t0.elapsed() / Batch`), so the percentile columns (`Batch p50`, `Batch p95`, `Batch p99`, `Batch p99.9`) report **per-batch means**, not single-call tail percentiles. Fast nanosecond paths use `Batch = 4,096`, `assess_health_*` passes `black_box`-wrapped `previous` states so hysteresis cannot constant-fold, and every planner benchmark asserts its expected outcome and intent count (or assigned ADL amount) before timing.

| Benchmark | Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Batch p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|---:|
| `assess_health_healthy` | 4096 | 0.71 | 0.74 | 0.76 | 1.07 | 0.71 | 1388.18 M ops/s |
| `assess_health_reduce_only` | 4096 | 0.72 | 0.75 | 0.87 | 1.07 | 0.72 | 1376.67 M ops/s |
| `assess_health_bankrupt_hysteresis` | 4096 | 0.62 | 0.65 | 0.78 | 2.59 | 0.62 | 1611.01 M ops/s |
| `assess_health_sweep_4096_accounts` | 8 | 2932.25 | 3453.12 | 3942.75 | 5484.38 | 3014.53 | 1357.41 M ops/s |
| `compute_insurance_draw_partial` | 4096 | 1.00 | 1.21 | 1.35 | 1.99 | 1.04 | 954.56 M ops/s |
| `linear_liquidation_price` | 4096 | 16.30 | 18.35 | 20.50 | 22.20 | 16.60 | 60.23 M ops/s |
| `inverse_liquidation_price` | 4096 | 14.62 | 16.74 | 18.51 | 19.53 | 14.98 | 66.73 M ops/s |
| `option_liquidation_price` | 256 | 134.44 | 161.30 | 180.66 | 205.41 | 138.60 | 7.21 M ops/s |
| `plan_batch_64_accounts` | 256 | 159.50 | 186.36 | 210.12 | 247.88 | 164.69 | 6.07 M ops/s |
| `plan_batch_4096_accounts` | 8 | 21177.12 | 23906.25 | 25948.00 | 27421.88 | 21620.69 | 0.05 M ops/s |
| `stepped_book_sweep_5pos_10lvl` | 64 | 546.88 | 566.41 | 632.81 | 695.97 | 548.27 | 1.82 M ops/s |
| `stepped_book_sweep_5pos_10lvl_full` | 16 | 2466.12 | 2697.88 | 3059.88 | 3390.62 | 2463.19 | 0.41 M ops/s |
| `adl_rank_and_allocate_1000_counterparties` | 8 | 33682.38 | 35395.75 | 36463.62 | 38838.62 | 33538.11 | 0.03 M ops/s |
| `plan_adl_1000_all_needed` | 4 | 62187.50 | 67333.25 | 71687.50 | 77531.25 | 62881.88 | 0.02 M ops/s |
| `flat_sweep_16pos_10lvl` | 4 | 1260.50 | 1364.75 | 1677.25 | 1708.50 | 1282.63 | 0.78 M ops/s |
| `flat_sweep_64pos_10lvl` | 4 | 5062.50 | 6010.50 | 6770.75 | 9166.50 | 5245.69 | 0.19 M ops/s |
| `flat_sweep_128pos_10lvl` | 4 | 10666.75 | 11625.00 | 13166.75 | 15437.50 | 10660.77 | 0.09 M ops/s |
| `flat_sweep_64pos_partial` | 4 | 5614.75 | 5698.00 | 6375.00 | 8479.25 | 5581.91 | 0.18 M ops/s |
| `cascade_simulator_500_accounts` | 1 | 10083.00 | 10291.00 | 12083.00 | 26250.00 | 9991.54 | 0.10 M ops/s |

### Criterion Microbenchmarks (`core_bench`, `v0.4.0`, `e8f259e`, `--all-features`)

| Benchmark | Point Estimate | 95% Confidence Interval |
|---|---:|---|
| `assess_health_healthy` | **989.50 ps** | `[986.35 ps, 992.97 ps]` |
| `assess_health_reduce_only` | **1.0296 ns** | `[1.0247 ns, 1.0352 ns]` |
| `assess_health_bankrupt_hysteresis` | **751.32 ps** | `[748.53 ps, 754.42 ps]` |
| `assess_health_sweep_4096_accounts` | **3.0465 µs** | `[3.0375 µs, 3.0562 µs]` |
| `compute_insurance_draw_partial` | **845.52 ps** | `[799.78 ps, 910.98 ps]` |
| `linear_liquidation_price` | **17.227 ns** | `[17.122 ns, 17.330 ns]` |
| `inverse_liquidation_price` | **15.823 ns** | `[15.788 ns, 15.859 ns]` |
| `option_liquidation_price` | **140.35 ns** | `[139.94 ns, 140.79 ns]` |
| `plan_batch_64_accounts` | **165.15 ns** | `[164.60 ns, 165.78 ns]` |
| `plan_batch_4096_accounts` | **22.090 µs** | `[21.928 µs, 22.297 µs]` |
| `stepped_book_sweep_5pos_10lvl` | **539.21 ns** | `[537.89 ns, 540.60 ns]` |
| `stepped_book_sweep_5pos_10lvl_full` | **2.5318 µs** | `[2.5289 µs, 2.5349 µs]` |
| `flat_sweep_16pos_10lvl` | **1.4300 µs** | `[1.3428 µs, 1.5985 µs]` |
| `flat_sweep_64pos_10lvl` | **5.4677 µs** | `[5.4600 µs, 5.4780 µs]` |
| `flat_sweep_128pos_10lvl` | **11.052 µs** | `[10.976 µs, 11.145 µs]` |
| `flat_sweep_64pos_partial` | **5.6018 µs** | `[5.5832 µs, 5.6218 µs]` |
| `adl_rank_and_allocate_1000_counterparties` | **30.975 µs** | `[30.906 µs, 31.045 µs]` |
| `plan_adl_1000_all_needed` | **56.526 µs** | `[53.595 µs, 59.660 µs]` |
| `cascade_simulator_500_accounts` | **9.8313 µs** | `[9.7754 µs, 9.8939 µs]` |

## Baseline Comparison vs Design Targets

| Path & Target (`v0.2+` / `v0.4` design budget) | Measured (`e8f259e`) | Status |
|---|---|---|
| `assess_health` (`< 1.0 ns` p50, `> 1,000 M ops/s`) | `0.62–0.72 ns` batch p50 (`751 ps–1.03 ns` Criterion), `1,377–1,611 M ops/s` | Meets throughput & batch p50; `assess_health_reduce_only` Criterion sits just at `1.03 ns` |
| `assess_health` sweep 4,096 (`< 4.0 µs` p50, `< 8.0 µs` p99, `> 1,000 M accts/s`) | `2.93 µs` batch p50 (`3.05 µs` Criterion), `3.94 µs` batch p99, `1,357 M ops/s` | Meets all targets |
| `compute_insurance_draw` (`< 1.5 ns` p50, `< 3.0 ns` p99, `> 600 M ops/s`) | `1.00 ns` batch p50 (`846 ps` Criterion), `1.35 ns` batch p99, `955 M ops/s` | Meets all targets |
| Analytical `liquidation_price` (`< 15 ns` p50, `< 30 ns` p99, `> 50 M ops/s`) | Inverse `14.62 ns` batch p50 (`15.82 ns` Criterion), `66.73 M ops/s`; Linear `16.30 ns` batch p50 (`17.23 ns` Criterion), `60.23 M ops/s` | Meets p99 (`< 30 ns`) & throughput (`> 50 M ops/s`); **misses `< 15 ns` p50 on Linear (`16.3–17.2 ns`) and Inverse Criterion (`15.8 ns`)** due to wide 256-bit multiplication & tick rounding (`U256` `ceil_to_tick` / `floor_to_tick`) |
| Option `liquidation_price` bisection (`< 1.5 µs` p50, `< 3.0 µs` p99, `> 500 k ops/s`) | `134.44 ns` batch p50 (`140.35 ns` Criterion), `180.66 ns` p99, `7.21 M ops/s` | Meets all targets (with cheap `is_underwater_at_index` predicate) |
| `SteppedBookSweep` 5 pos × 10 lvls (`< 3.0 µs` p50, `< 6.0 µs` p99, `> 250 k plans/s`) | Early-cure `547 ns` (`539 ns` Criterion); true never-curing `5×10` (`_full`, 50 intents): **`2.47 µs` batch p50 / `3.06 µs` batch p99 (`2.53 µs` Criterion), `410 k plans/s`** | **Meets all targets** |
| `AdlEngine` 1,000 counterparties (`< 15 µs` p50, `< 28 µs` p99, `> 50 k passes/s`) | **200 needed: `33.68 µs` batch p50 (`30.98 µs` Criterion), `30 k passes/s`; 1,000 needed: `62.19 µs` batch p50 (`56.53 µs` Criterion), `20 k passes/s`** | **Still misses `< 15 µs` p50 / `< 28 µs` p99 / `> 50 k passes/s` target by ~2–4×** (validation, ranking-key construction, and selection across 1,000 candidates) |
| `CascadeSimulator` 500 accounts (`< 500 µs` p50 provisional, `> 1.5 k sims/s`) | `10.08 µs` batch p50 (`9.83 µs` Criterion), `100 k sims/s` | Meets provisional target |

## Architecture & Verification Notes

1. **Zero-allocation scratch & table reuse (`alloc-tests`, `make alloc-test`)**:
   - `plan_batch_with_scratch` (64 shuffled accounts: **159.5 ns** batch p50 / **165.2 ns** Criterion; 4,096 shuffled accounts: **21.18 µs** batch p50 / **22.09 µs** Criterion), `plan_closeout_with_scratch` (`SteppedBookSweep` 5×10 curable & never-curing, `Flat`, `FullFlatten`, `ProRataPortfolio`, Stage-2 collateral waterfall), `plan_adl_with_scratch` (`Adr0014` and `GenericProRata`), `plan_socialized_loss`, `evaluate_ccp_waterfall`, `option_liquidation_price`, and `InsuranceFund::with_capacity` / `with_config_and_capacity` (preallocated open-addressing hash table across initial population, 10-wave 256-account drain-and-refill, and 10,000-step 64-account rolling windows) all execute with **0 heap allocations**.
   - `make pre-push` runs `fmt`, `clippy` (both default and `--all-features`), `test` (both default and `--all-features`), `alloc-test`, `doc`, and `bench --no-run` (both default and `--all-features`).
2. **Pre-timing correctness invariants in benchmarks**:
   - All planner benchmarks assert expected `outcome` and `intents_count` (or `y_requested` / `actual_assigned`) once before timing. `stepped_book_sweep_5pos_10lvl_full` uses a positive-cash, short-collateral snapshot that genuinely sweeps all 5 positions × 10 levels (`PartialCloseout`, 50 intents), and `flat_sweep_*` uses unhealthy `ReduceOnly` snapshots (`64`, `256`, `512`, and `262` intents).
3. **Key performance optimizations present at `e8f259e`**:
   - **Linear-time `SteppedBookSweep`**: `PerPositionLinearModel` provides additive running margin tracking, position-indexed `single_leg_monotone_for_position`, and $O(1)$ open-position tracking (`flat_sweep_128pos_10lvl`: **10.67–11.05 µs**; `stepped_book_sweep_5pos_10lvl_full`: **2.47–2.53 µs**).
   - **Geometric chunk ADL selection & compact ranking keys**: `plan_adl_with_scratch` precomputes compact `(tier, num, den, account_id)` keys and expands selection with geometric chunk doubling (`plan_adl_1000_all_needed`: **56.5–62.2 µs**).
   - **Wide division & cascade cursors**: `U256::div_rem_u256` uses normalized Knuth Algorithm D for 2–4 limb divisors, and `simulate_cascade` uses sorted trigger cursors and cumulative book-depth indexing (**9.8–10.1 µs** for 500 accounts).
