# Benchmarks (`liquidation-rs`)

This document tracks latency and throughput baselines for `liquidation-rs` at `v0.4.0` (`a91d076`, post-Wave-1 `main`), documents benchmark methodology, and records honest status against design targets.

## Environment & Profile

- **CPU**: `Apple M5 Max` (`arm64`, `sysctl -n machdep.cpu.brand_string`)
- **Compiler**: `rustc 1.99.1` (`58cf8f9c3 2026-10-13`, Rust Edition 2024)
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

## Results (`v0.4.0`, `a91d076`, `Apple M5 Max`, `--all-features`)

### Per-Batch Mean Latency & Sustained Throughput (`throughput_bench`)

> **Methodology note**: Each sample in `throughput_bench` times a batch of `Batch` iterations (`t0.elapsed() / Batch`), so the percentile columns (`Batch p50`, `Batch p95`, `Batch p99`, `Batch p99.9`) report **per-batch means**, not single-call tail percentiles. Fast nanosecond paths use `Batch = 4,096`, `assess_health_*` passes `black_box`-wrapped `previous` states so hysteresis cannot constant-fold, and every planner, waterfall, insurance, and cascade benchmark asserts its expected outcome and counts before timing.

| Benchmark | Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Batch p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|---:|
| `assess_health_healthy` | 4096 | 0.71 | 0.72 | 0.73 | 1.05 | 0.71 | 1401.91 M ops/s |
| `assess_health_reduce_only` | 4096 | 0.72 | 0.73 | 0.75 | 0.78 | 0.73 | 1368.17 M ops/s |
| `assess_health_bankrupt_hysteresis` | 4096 | 0.60 | 0.62 | 0.63 | 0.66 | 0.61 | 1634.83 M ops/s |
| `assess_health_sweep_4096_accounts` | 8 | 3130.25 | 3156.25 | 3317.62 | 4145.88 | 3134.01 | 1305.67 M ops/s |
| `compute_insurance_draw_partial` | 4096 | 1.08 | 1.24 | 1.27 | 1.35 | 1.10 | 907.53 M ops/s |
| `linear_liquidation_price` | 4096 | 17.84 | 17.89 | 18.56 | 19.92 | 17.87 | 55.95 M ops/s |
| `inverse_liquidation_price` | 4096 | 15.70 | 16.55 | 17.74 | 19.70 | 15.83 | 63.16 M ops/s |
| `option_liquidation_price` | 256 | 143.55 | 153.65 | 170.08 | 201.99 | 144.48 | 6.92 M ops/s |
| `plan_batch_64_accounts` | 256 | 171.06 | 177.25 | 192.22 | 216.80 | 171.90 | 5.81 M ops/s |
| `plan_batch_4096_accounts` | 8 | 22416.62 | 23052.00 | 24187.50 | 26609.38 | 22482.41 | 0.04 M ops/s |
| `stepped_book_sweep_5pos_10lvl` | 64 | 489.59 | 502.61 | 514.33 | 689.45 | 492.08 | 2.03 M ops/s |
| `stepped_book_sweep_5pos_10lvl_full` | 16 | 1700.50 | 1765.62 | 1898.44 | 2562.50 | 1708.47 | 0.58 M ops/s |
| `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` | 16 | 1716.12 | 1778.62 | 1963.56 | 2726.56 | 1728.95 | 0.58 M ops/s |
| `adl_rank_and_allocate_1000_counterparties` | 8 | 31453.12 | 32364.62 | 33338.50 | 35526.00 | 31559.29 | 0.03 M ops/s |
| `plan_adl_1000_all_needed` | 4 | 51458.50 | 52770.75 | 56312.50 | 63885.50 | 51648.24 | 0.02 M ops/s |
| `flat_sweep_16pos_10lvl` | 4 | 1218.75 | 1250.00 | 1395.75 | 2198.00 | 1228.09 | 0.81 M ops/s |
| `flat_sweep_64pos_10lvl` | 4 | 4854.00 | 5020.75 | 5218.75 | 8552.00 | 4875.75 | 0.20 M ops/s |
| `flat_sweep_128pos_10lvl` | 4 | 9697.75 | 9989.75 | 10635.50 | 11489.50 | 9748.57 | 0.10 M ops/s |
| `flat_sweep_64pos_partial` | 4 | 5093.75 | 5281.25 | 5458.25 | 9208.25 | 5120.52 | 0.20 M ops/s |
| `insurance_fund_set_earmark_4096` | 4096 | 4.62 | 4.80 | 5.75 | 8.52 | 4.65 | 214.58 M ops/s |
| `insurance_fund_apply_draw_rolling_4096` | 4096 | 48.12 | 50.00 | 54.76 | 82.64 | 48.25 | 20.72 M ops/s |
| `waterfall_long_interval_nonmonotone` | 1024 | 496.75 | 507.85 | 514.00 | 535.12 | 497.90 | 2.01 M ops/s |
| `waterfall_credited_collateral_10lvl` | 256 | 298.99 | 312.82 | 387.21 | 501.46 | 302.08 | 3.31 M ops/s |
| `waterfall_credited_collateral_10lvl_distinct_prices` | 256 | 300.62 | 305.18 | 339.68 | 597.82 | 302.07 | 3.31 M ops/s |
| `cascade_simulator_500_accounts` | 1 | 10584.00 | 10917.00 | 11292.00 | 11416.00 | 10632.02 | 0.09 M ops/s |
| `cascade_simulator_multi_round_1000_accounts` | 1 | 23833.00 | 24708.00 | 28791.00 | 37792.00 | 24043.31 | 0.04 M ops/s |

### Criterion Microbenchmarks (`core_bench`, `v0.4.0`, `a91d076`, `Apple M5 Max`, `--all-features`)

| Benchmark | Point Estimate | 95% Confidence Interval |
|---|---:|---|
| `assess_health_healthy` | **1.0062 ns** | `[1.0054 ns, 1.0072 ns]` |
| `assess_health_reduce_only` | **1.0308 ns** | `[1.0301 ns, 1.0317 ns]` |
| `assess_health_bankrupt_hysteresis` | **792.04 ps** | `[781.63 ps, 806.55 ps]` |
| `assess_health_sweep_4096_accounts` | **3.4582 µs** | `[3.4444 µs, 3.4705 µs]` |
| `compute_insurance_draw_partial` | **1.0388 ns** | `[1.0221 ns, 1.0540 ns]` |
| `linear_liquidation_price` | **21.404 ns** | `[20.785 ns, 22.042 ns]` |
| `inverse_liquidation_price` | **18.455 ns** | `[17.965 ns, 18.986 ns]` |
| `option_liquidation_price` | **151.63 ns** | `[150.85 ns, 152.48 ns]` |
| `plan_batch_64_accounts` | **199.39 ns** | `[193.60 ns, 204.83 ns]` |
| `plan_batch_4096_accounts` | **24.084 µs** | `[23.852 µs, 24.328 µs]` |
| `stepped_book_sweep_5pos_10lvl` | **501.09 ns** | `[499.12 ns, 503.36 ns]` |
| `stepped_book_sweep_5pos_10lvl_full` | **1.7777 µs** | `[1.7690 µs, 1.7863 µs]` |
| `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` | **1.7537 µs** | `[1.7525 µs, 1.7550 µs]` |
| `flat_sweep_16pos_10lvl` | **1.2476 µs** | `[1.2464 µs, 1.2490 µs]` |
| `flat_sweep_64pos_10lvl` | **4.9708 µs** | `[4.9616 µs, 4.9839 µs]` |
| `flat_sweep_128pos_10lvl` | **9.9342 µs** | `[9.9233 µs, 9.9459 µs]` |
| `flat_sweep_64pos_partial` | **5.1926 µs** | `[5.1885 µs, 5.1967 µs]` |
| `adl_rank_and_allocate_1000_counterparties` | **32.451 µs** | `[32.372 µs, 32.537 µs]` |
| `plan_adl_1000_all_needed` | **52.827 µs** | `[52.781 µs, 52.877 µs]` |
| `insurance_fund_set_earmark_4096` | **5.1415 ns** | `[5.0928 ns, 5.1945 ns]` |
| `insurance_fund_apply_draw_rolling_4096` | **49.266 ns** | `[49.209 ns, 49.324 ns]` |
| `waterfall_long_interval_nonmonotone` | **503.50 ns** | `[503.12 ns, 503.86 ns]` |
| `waterfall_credited_collateral_10lvl` | **296.66 ns** | `[296.28 ns, 297.11 ns]` |
| `waterfall_credited_collateral_10lvl_distinct_prices` | **320.84 ns** | `[315.18 ns, 328.37 ns]` |
| `cascade_simulator_500_accounts` | **10.562 µs** | `[10.547 µs, 10.580 µs]` |
| `cascade_simulator_multi_round_1000_accounts` | **24.087 µs** | `[24.063 µs, 24.119 µs]` |

## Baseline Comparison vs Design Targets

| Path & Target (`v0.2+` / `v0.4` design budget) | Measured (`a91d076`, `Apple M5 Max`) | Status |
|---|---|---|
| `assess_health` (`< 1.0 ns` p50, `> 1,000 M ops/s`) | `0.60–0.72 ns` batch p50 (`792 ps–1.03 ns` Criterion), `1,368–1,635 M ops/s` | Meets throughput & batch p50; Criterion single-call `assess_health_healthy` / `_reduce_only` sit at `1.01–1.03 ns` |
| `assess_health` sweep 4,096 (`< 4.0 µs` p50, `< 8.0 µs` p99, `> 1,000 M accts/s`) | `3.13 µs` batch p50 (`3.46 µs` Criterion), `3.32 µs` batch p99, `1,306 M ops/s` | Meets all targets |
| `compute_insurance_draw` (`< 1.5 ns` p50, `< 3.0 ns` p99, `> 600 M ops/s`) | `1.08 ns` batch p50 (`1.04 ns` Criterion), `1.27 ns` batch p99, `908 M ops/s` | Meets all targets |
| `InsuranceFund` earmark / rolling draw (`E = 4,096`, `O(1)`, 0 allocs) | `set_earmark`: `4.62 ns` batch p50 (`5.14 ns` Criterion, `215 M ops/s`); rolling `apply_draw` + `set_earmark`: `48.12 ns` batch p50 (`49.27 ns` Criterion, `20.7 M ops/s`) | Meets `O(1)` & zero-allocation target |
| Analytical `liquidation_price` (`< 15 ns` p50, `< 30 ns` p99, `> 50 M ops/s`) | Inverse `15.70 ns` batch p50 (`18.46 ns` Criterion), `63.16 M ops/s`; Linear `17.84 ns` batch p50 (`21.40 ns` Criterion), `55.95 M ops/s` | Meets p99 (`< 30 ns`) & throughput (`> 50 M ops/s`); **misses `< 15 ns` p50** due to wide 256-bit multiplication & tick rounding (`U256` `ceil_to_tick` / `floor_to_tick`) |
| Option `liquidation_price` bisection (`< 1.5 µs` p50, `< 3.0 µs` p99, `> 500 k ops/s`) | `143.55 ns` batch p50 (`151.63 ns` Criterion), `170.08 ns` p99, `6.92 M ops/s` | Meets all targets (with cheap `is_underwater_at_index` predicate) |
| `SteppedBookSweep` 5 pos × 10 lvls (`< 3.0 µs` p50, `< 6.0 µs` p99, `> 250 k plans/s`) | Early-cure `490 ns` (`501 ns` Criterion); true never-curing `5×10` (`_full`, 50 intents): **`1.70 µs` batch p50 / `1.90 µs` batch p99 (`1.78 µs` Criterion), `580 k plans/s`**; gapped non-increasing book (`_gapped_not_guaranteed`, 50 intents, `0` evals): **`1.72 µs` batch p50 (`1.75 µs` Criterion), `580 k plans/s`** | **Meets all targets** |
| Stage-2 `plan_collateral_waterfall` (positive `credited_collateral_per_lot`) | 10M-lot non-monotone curing level: **`496.75 ns` batch p50 (`503.50 ns` Criterion), `2.01 M ops/s`**; 10 same-price near-break-even thin levels (`_credited_collateral_10lvl`, 0 intents): **`298.99 ns` batch p50 (`296.66 ns` Criterion), `3.31 M ops/s`**; 10 distinct-price 1-tick-apart thin levels (`_credited_collateral_10lvl_distinct_prices`, 0 intents): **`300.62 ns` batch p50 (`320.84 ns` Criterion), `3.31 M ops/s`** | Meets `O(log D)` & monotone price-bound cache efficiency |
| `AdlEngine` 1,000 counterparties (`< 15 µs` p50, `< 28 µs` p99, `> 50 k passes/s`) | **200 needed: `31.45 µs` batch p50 (`32.45 µs` Criterion), `30 k passes/s`; 1,000 needed: `51.46 µs` batch p50 (`52.83 µs` Criterion), `20 k passes/s`** | **Still misses `< 15 µs` p50 / `< 28 µs` p99 / `> 50 k passes/s` target by ~2–3.5×** (validation, ranking-key construction, and selection across 1,000 candidates) |
| `CascadeSimulator` (`< 500 µs` p50 provisional, `> 1.5 k sims/s`) | 500 accounts (3 rounds): `10.58 µs` batch p50 (`10.56 µs` Criterion), `90 k sims/s`; 1,000 accounts multi-round (501 rounds + 500 dust longs): **`23.83 µs` batch p50 (`24.09 µs` Criterion), `40 k sims/s`** | Meets provisional target across both shallow and 501-round cascades |

## Architecture & Verification Notes

1. **Zero-allocation scratch & table reuse (`alloc-tests`, `make alloc-test`)**:
   - `plan_batch_with_scratch` (64 shuffled accounts: **171.1 ns** batch p50 / **199.4 ns** Criterion; 4,096 shuffled accounts: **22.42 µs** batch p50 / **24.08 µs** Criterion), `plan_closeout_with_scratch` (`SteppedBookSweep` 5×10 curable, never-curing, and gapped non-increasing, `Flat`, `FullFlatten`, `ProRataPortfolio`, Stage-2 collateral waterfall), `plan_adl_with_scratch` (`Adr0014` and `GenericProRata`), `plan_socialized_loss`, `evaluate_ccp_waterfall`, `option_liquidation_price`, and `InsuranceFund::with_capacity` / `with_config_and_capacity` (preallocated open-addressing hash table across initial population, 10-wave 256-account drain-and-refill, and 10,000-step 64-account rolling windows) all execute with **0 heap allocations**.
   - `make pre-push` runs `fmt`, `clippy` (both default and `--all-features`), `test` (both default and `--all-features`), `alloc-test`, `doc`, and `bench --no-run` (both default and `--all-features`).
2. **Pre-timing correctness invariants in benchmarks**:
   - Every planner, waterfall, insurance, and cascade benchmark asserts its expected outcome and counts once before timing:
     - `stepped_book_sweep_5pos_10lvl_full` asserts `PartialCloseout` and `50` intents; `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` asserts `PartialCloseout`, `50` intents, and `evals_used == 0`; `flat_sweep_*` asserts `64`, `256`, `512`, and `262` intents.
     - `insurance_fund_set_earmark_4096` and `insurance_fund_apply_draw_rolling_4096` assert active earmarks, free balance, and `drawn == 1` at `E = 4,096`.
     - `waterfall_long_interval_nonmonotone` asserts `intents_emitted == 1` and `net_collateral_gain == 3`; `waterfall_credited_collateral_10lvl` and `waterfall_credited_collateral_10lvl_distinct_prices` assert `level_proceeds` crossing (`0` at `4,998` lots, `1` at `4,999` lots), `intents_emitted == 0`, and `net_collateral_gain == 0`.
     - `cascade_simulator_500_accounts` asserts `accounts_liquidated == 275` and `rounds_to_converge == 3`; `cascade_simulator_multi_round_1000_accounts` asserts `accounts_liquidated == 500` and `rounds_to_converge == 501`.
3. **Key performance optimizations present at `a91d076`**:
   - **Linear-time `SteppedBookSweep` & position-wide certificates**: `PerPositionLinearModel` provides additive running margin tracking, position-indexed `SingleLegCloseAtIndex` hooks (including blanket `&M` / `Box<M>` delegation), position-wide `SingleLegStepCertificate` across `[worst_px, best_px]`, `BoundedStep` skipping provably non-increasing gapped levels with `0` search evals (**1.72–1.75 µs**), word-wise `position_digest`, and $O(1)$ open-position tracking (`flat_sweep_128pos_10lvl`: **9.70–9.93 µs**; `stepped_book_sweep_5pos_10lvl_full`: **1.70–1.78 µs**).
   - **Keyed `InsuranceFund` earmark table**: Deterministic open-addressing table with keyed 2-round `SplitMix64` mixer (`hash_seed`), power-of-two capacity, and backward-shift deletion (**4.6–5.1 ns** `set_earmark`, **48.1–49.3 ns** rolling `apply_draw` + `set_earmark` at `E = 4,096`).
   - **Exact `O(log D)` Stage-2 waterfall & monotone price-bound cache**: `plan_collateral_waterfall` uses an `O(log D)` Euclidean first-crossing solver (`496.8–503.5 ns` on a 10M-lot non-monotone interval) and caches per-asset `(best_no_pos_col_price_ticks, no_pos_col_max_k)` bounds across both identical-price (**296.66–298.99 ns**) and distinct descending-price (**300.62–320.84 ns**) thin levels (`rustc 1.99.1`, `Apple M5 Max`).
   - **Geometric chunk ADL selection & compact ranking keys**: `plan_adl_with_scratch` precomputes compact `(tier, num, den, account_id)` keys and expands selection with geometric chunk doubling (`plan_adl_1000_all_needed`: **51.5–52.8 µs**).
   - **Wide division & cascade cursors with dust pruning**: `U256::div_rem_u256` uses normalized Knuth Algorithm D for 2–4 limb divisors, and `simulate_cascade` uses sorted trigger cursors, cumulative book-depth indexing, extreme-mark dust pruning, and sorted tight-threshold band queues (**10.56–10.58 µs** for 500 accounts / 3 rounds; **23.83–24.09 µs** for 1,000 accounts / 501 rounds).
