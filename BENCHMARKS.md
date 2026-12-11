# Benchmarks (`liquidation-rs`)

This document tracks latency and throughput baselines for `liquidation-rs` at `v0.4.0` (post-Wave-1 `main` `1770d78` with `#80` bench & alloc coverage), documents benchmark methodology, and records honest status against design targets.

## Environment & Profile

- **CPU**: `Apple M5 Max` (`arm64`, `sysctl -n machdep.cpu.brand_string`)
- **Compiler**: `rustc 1.100.1` (`20ddd0171 2026-11-25`, Rust Edition 2024)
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

## Results (`v0.4.0`, `1770d78` + `#80`, `Apple M5 Max`, `--all-features`)

### Per-Batch Mean Latency & Sustained Throughput (`throughput_bench`)

> **Methodology note**: Each sample in `throughput_bench` times a batch of `Batch` iterations (`t0.elapsed() / Batch`), so the percentile columns (`Batch p50`, `Batch p95`, `Batch p99`, `Batch p99.9`) report **per-batch means**, not single-call tail percentiles. Fast nanosecond paths use `Batch = 4,096`, `assess_health_*` passes `black_box`-wrapped `previous` states so hysteresis cannot constant-fold, and every planner, waterfall, insurance, and cascade benchmark asserts its expected outcome and counts before timing.

| Benchmark | Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Batch p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|---:|
| `assess_health_healthy` | 4096 | 0.74 | 0.77 | 0.84 | 0.91 | 0.75 | 1330.52 M ops/s |
| `assess_health_reduce_only` | 4096 | 0.71 | 0.73 | 0.79 | 1.01 | 0.72 | 1381.54 M ops/s |
| `assess_health_bankrupt_hysteresis` | 4096 | 0.65 | 0.71 | 0.74 | 0.81 | 0.66 | 1490.71 M ops/s |
| `assess_health_sweep_4096_accounts` | 8 | 3098.88 | 3229.25 | 3286.50 | 4666.75 | 3110.16 | 1315.46 M ops/s |
| `compute_insurance_draw_partial` | 4096 | 1.17 | 1.20 | 1.31 | 1.43 | 1.17 | 852.04 M ops/s |
| `linear_liquidation_price` | 4096 | 16.88 | 17.56 | 18.62 | 20.08 | 17.01 | 58.76 M ops/s |
| `inverse_liquidation_price` | 4096 | 15.46 | 16.14 | 17.42 | 18.87 | 15.57 | 64.20 M ops/s |
| `option_liquidation_price` | 256 | 148.60 | 152.83 | 164.39 | 205.08 | 148.06 | 6.75 M ops/s |
| `plan_batch_64_accounts` | 256 | 175.78 | 181.64 | 199.71 | 234.70 | 176.76 | 5.65 M ops/s |
| `plan_batch_4096_accounts` | 8 | 22343.75 | 22864.62 | 24296.88 | 27281.25 | 22425.69 | 0.04 M ops/s |
| `stepped_book_sweep_5pos_10lvl` | 64 | 548.17 | 561.20 | 627.61 | 732.42 | 550.30 | 1.82 M ops/s |
| `stepped_book_sweep_5pos_10lvl_full` | 16 | 1846.31 | 1893.25 | 1919.25 | 2658.88 | 1851.90 | 0.54 M ops/s |
| `adl_rank_and_allocate_1000_counterparties` | 8 | 31505.25 | 42197.88 | 55843.75 | 58265.62 | 32805.81 | 0.03 M ops/s |
| `plan_adl_1000_all_needed` | 4 | 51948.00 | 52541.75 | 54146.00 | 60916.75 | 51910.16 | 0.02 M ops/s |
| `flat_sweep_16pos_10lvl` | 4 | 1375.00 | 1396.00 | 1468.75 | 1948.00 | 1379.84 | 0.72 M ops/s |
| `flat_sweep_64pos_10lvl` | 4 | 5833.25 | 5937.50 | 6083.50 | 8260.50 | 5853.11 | 0.17 M ops/s |
| `flat_sweep_128pos_10lvl` | 4 | 12000.00 | 12239.75 | 12541.50 | 15677.25 | 12044.30 | 0.08 M ops/s |
| `flat_sweep_64pos_partial` | 4 | 5916.75 | 5989.75 | 6145.75 | 8208.25 | 5936.69 | 0.17 M ops/s |
| `waterfall_long_interval_nonmonotone` | 1024 | 497.88 | 506.06 | 510.99 | 539.43 | 498.67 | 2.01 M ops/s |
| `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` | 16 | 1903.62 | 1947.88 | 1992.19 | 2539.06 | 1910.06 | 0.52 M ops/s |
| `stepped_book_sweep_affine_band_2m_fractional` | 64 | 554.69 | 570.97 | 583.98 | 701.17 | 556.60 | 1.80 M ops/s |
| `stepped_book_sweep_affine_band_pos_slope_jitter_scan` | 8 | 28994.88 | 29578.12 | 30505.25 | 31083.25 | 29078.52 | 0.03 M ops/s |
| `insurance_fund_set_earmark_4096` | 4096 | 5.26 | 5.60 | 5.79 | 12.20 | 5.35 | 186.71 M ops/s |
| `insurance_fund_apply_draw_rolling_4096` | 4096 | 38.30 | 39.39 | 40.99 | 45.74 | 38.37 | 26.06 M ops/s |
| `insurance_fund_set_earmark_6144_load_075` | 4096 | 5.90 | 6.26 | 12.11 | 26.95 | 6.07 | 164.58 M ops/s |
| `insurance_fund_apply_draw_rolling_6144_load_075` | 4096 | 68.68 | 72.08 | 74.16 | 77.78 | 68.85 | 14.52 M ops/s |
| `insurance_fund_set_earmark_49152_load_075` | 1024 | 15.14 | 18.31 | 19.04 | 20.39 | 15.55 | 64.19 M ops/s |
| `insurance_fund_apply_draw_rolling_49152_load_075` | 1024 | 77.07 | 79.79 | 81.54 | 91.39 | 77.12 | 12.96 M ops/s |
| `insurance_fund_set_earmark_786432_load_075` | 256 | 29.13 | 31.25 | 32.39 | 81.87 | 29.19 | 34.15 M ops/s |
| `insurance_fund_apply_draw_rolling_786432_load_075` | 256 | 125.65 | 134.60 | 139.16 | 184.73 | 125.81 | 7.94 M ops/s |
| `waterfall_credited_collateral_10lvl` | 256 | 294.43 | 300.29 | 315.11 | 391.44 | 295.58 | 3.38 M ops/s |
| `waterfall_credited_collateral_10lvl_distinct_prices` | 256 | 297.20 | 303.71 | 316.08 | 346.03 | 298.33 | 3.35 M ops/s |
| `cascade_simulator_500_accounts` | 1 | 11042.00 | 11417.00 | 11833.00 | 13042.00 | 11064.84 | 0.09 M ops/s |
| `cascade_simulator_multi_round_1000_accounts` | 1 | 25000.00 | 25417.00 | 26750.00 | 36125.00 | 25098.55 | 0.04 M ops/s |
| `cascade_full_replenish_deep_then_shallow_1000` | 1 | 7625.00 | 10333.00 | 10709.00 | 10791.00 | 7976.05 | 0.13 M ops/s |
| `cascade_full_replenish_deep_then_shallow_10000` | 1 | 34000.00 | 63334.00 | 64000.00 | 64167.00 | 38216.70 | 0.03 M ops/s |

### Criterion Microbenchmarks (`core_bench`, `v0.4.0`, `1770d78` + `#80`, `Apple M5 Max`, `--all-features`)

| Benchmark | Point Estimate | 95% Confidence Interval |
|---|---:|---|
| `assess_health_healthy` | **1.0126 ns** | `[1.0062 ns, 1.0227 ns]` |
| `assess_health_reduce_only` | **1.0370 ns** | `[1.0310 ns, 1.0476 ns]` |
| `assess_health_bankrupt_hysteresis` | **776.49 ps** | `[772.25 ps, 782.32 ps]` |
| `assess_health_sweep_4096_accounts` | **3.1240 µs** | `[3.1131 µs, 3.1390 µs]` |
| `compute_insurance_draw_partial` | **779.92 ps** | `[777.79 ps, 782.22 ps]` |
| `linear_liquidation_price` | **17.125 ns** | `[17.085 ns, 17.177 ns]` |
| `inverse_liquidation_price` | **15.622 ns** | `[15.551 ns, 15.725 ns]` |
| `option_liquidation_price` | **143.96 ns** | `[143.42 ns, 144.53 ns]` |
| `plan_batch_64_accounts` | **171.47 ns** | `[171.04 ns, 171.99 ns]` |
| `plan_batch_4096_accounts` | **22.307 µs** | `[22.286 µs, 22.335 µs]` |
| `stepped_book_sweep_5pos_10lvl` | **542.19 ns** | `[541.41 ns, 542.97 ns]` |
| `stepped_book_sweep_5pos_10lvl_full` | **1.8201 µs** | `[1.8171 µs, 1.8235 µs]` |
| `flat_sweep_16pos_10lvl` | **1.3776 µs** | `[1.3755 µs, 1.3801 µs]` |
| `flat_sweep_64pos_10lvl` | **5.8019 µs** | `[5.7911 µs, 5.8131 µs]` |
| `flat_sweep_128pos_10lvl` | **11.924 µs** | `[11.899 µs, 11.959 µs]` |
| `flat_sweep_64pos_partial` | **5.8918 µs** | `[5.8823 µs, 5.9027 µs]` |
| `adl_rank_and_allocate_1000_counterparties` | **31.462 µs** | `[31.412 µs, 31.516 µs]` |
| `plan_adl_1000_all_needed` | **51.570 µs** | `[51.466 µs, 51.691 µs]` |
| `cascade_simulator_500_accounts` | **10.905 µs** | `[10.890 µs, 10.922 µs]` |
| `cascade_simulator_multi_round_1000_accounts` | **25.104 µs** | `[25.063 µs, 25.159 µs]` |
| `cascade_full_replenish_deep_then_shallow_1000` | **7.8344 µs** | `[7.8055 µs, 7.8676 µs]` |
| `cascade_full_replenish_deep_then_shallow_10000` | **35.791 µs** | `[35.538 µs, 36.034 µs]` |
| `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` | **1.8874 µs** | `[1.8857 µs, 1.8897 µs]` |
| `stepped_book_sweep_affine_band_2m_fractional` | **546.77 ns** | `[546.19 ns, 547.41 ns]` |
| `stepped_book_sweep_affine_band_pos_slope_jitter_scan` | **29.104 µs** | `[29.054 µs, 29.183 µs]` |
| `insurance_fund_set_earmark_4096` | **6.1449 ns** | `[6.1020 ns, 6.1913 ns]` |
| `insurance_fund_apply_draw_rolling_4096` | **37.809 ns** | `[37.737 ns, 37.896 ns]` |
| `insurance_fund_set_earmark_6144_load_075` | **6.5564 ns** | `[6.5328 ns, 6.5837 ns]` |
| `insurance_fund_apply_draw_rolling_6144_load_075` | **66.921 ns** | `[66.809 ns, 67.038 ns]` |
| `insurance_fund_set_earmark_49152_load_075` | **15.274 ns** | `[15.052 ns, 15.545 ns]` |
| `insurance_fund_apply_draw_rolling_49152_load_075` | **75.439 ns** | `[75.244 ns, 75.692 ns]` |
| `insurance_fund_set_earmark_786432_load_075` | **30.184 ns** | `[29.646 ns, 30.868 ns]` |
| `insurance_fund_apply_draw_rolling_786432_load_075` | **117.82 ns** | `[117.02 ns, 118.81 ns]` |
| `waterfall_long_interval_nonmonotone` | **498.27 ns** | `[497.80 ns, 498.80 ns]` |
| `waterfall_credited_collateral_10lvl` | **295.60 ns** | `[295.37 ns, 295.90 ns]` |
| `waterfall_credited_collateral_10lvl_distinct_prices` | **298.39 ns** | `[298.07 ns, 298.78 ns]` |

### `ProRataPortfolio` Depth Snapshot Scaling (`#85`, `Apple M5 Max`, `--all-features`)

`ProRataPortfolio` snapshots `opposite_levels` once per unique `(instrument_id, side)` into `LiquidationScratch::pro_rata_levels_buf`, caches per-row slippage prefixes via `BookDepthCursor::last_limit`, and indexes cursors directly from `CachedProRataLeg::cursor_idx`. For `R` duplicate long rows on one instrument and `L` visible book levels (`size_of::<LiquidityLevel>() = 32` bytes), snapshot work and scratch occupancy stay `O(L)` instead of `O(R * L)`.

Reproduction:
```sh
cargo bench --all-features --bench throughput_bench -- pro_rata
cargo bench --all-features --bench core_bench -- pro_rata
```

| Benchmark | `R` | `L` | `throughput_bench` Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Mean (ns) | Throughput | Criterion Point Estimate | Criterion 95% CI | `pro_rata_levels_len()` | `pro_rata_levels_capacity()` | Snapshot Bytes (`len * 32`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|---:|
| `pro_rata_portfolio_flat_r1_l64` | 1 | 64 | 64 | 108.08 | 110.67 | 119.14 | 108.54 | 9.18 M ops/s | **114.34 ns** | `[112.97 ns, 115.70 ns]` | 64 | 64 | 2,048 |
| `pro_rata_portfolio_flat_r16_l64` | 16 | 64 | 16 | 656.25 | 671.88 | 705.69 | 658.85 | 1.51 M ops/s | **688.70 ns** | `[679.89 ns, 698.29 ns]` | 64 | 64 | 2,048 |
| `pro_rata_portfolio_flat_r128_l64` | 128 | 64 | 4 | 4802.25 | 4989.50 | 5031.25 | 4824.33 | 0.21 M ops/s | **4.9148 µs** | `[4.8847 µs, 4.9584 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l16` | 128 | 16 | 4 | 3781.25 | 3812.50 | 3948.00 | 3792.80 | 0.26 M ops/s | **3.8716 µs** | `[3.8403 µs, 3.9079 µs]` | 16 | 512 | 512 |
| `pro_rata_portfolio_flat_r128_l256` | 128 | 256 | 4 | 5010.50 | 5198.00 | 5302.00 | 5031.92 | 0.20 M ops/s | **5.7297 µs** | `[5.6187 µs, 5.8661 µs]` | 256 | 512 | 8,192 |
| `pro_rata_portfolio_maint_r128_l64` | 128 | 64 | 4 | 21333.25 | 21854.25 | 23541.50 | 21443.69 | 0.05 M ops/s | **24.508 µs** | `[24.013 µs, 25.051 µs]` | 64 | 512 | 2,048 |

## Baseline Comparison vs Design Targets

| Path & Target (`v0.2+` / `v0.4` design budget) | Measured (`1770d78` + `#80`, `Apple M5 Max`) | Status |
|---|---|---|
| `assess_health` (`< 1.0 ns` p50, `> 1,000 M ops/s`) | `0.65–0.74 ns` batch p50 (`776 ps–1.04 ns` Criterion), `1,331–1,491 M ops/s` | Meets throughput & batch p50; Criterion single-call `assess_health_healthy` / `_reduce_only` sit at `1.01–1.04 ns` |
| `assess_health` sweep 4,096 (`< 4.0 µs` p50, `< 8.0 µs` p99, `> 1,000 M accts/s`) | `3.10 µs` batch p50 (`3.12 µs` Criterion), `3.29 µs` batch p99, `1,315 M ops/s` | Meets all targets |
| `compute_insurance_draw` (`< 1.5 ns` p50, `< 3.0 ns` p99, `> 600 M ops/s`) | `1.17 ns` batch p50 (`780 ps` Criterion), `1.31 ns` batch p99, `852 M ops/s` | Meets all targets |
| `InsuranceFund` earmark / rolling draw (`0.50` vs `0.75` load, 0 allocs) | Load `0.50` (`4,096 / 8,192`): `set_earmark` `5.26 ns` batch p50 (`6.14 ns` Criterion), rolling `38.30 ns` (`37.81 ns` Criterion). Load `0.75` (`6,144 / 8,192`): `5.90 ns` / `6.56 ns` (`set_earmark`), `68.68 ns` / `66.92 ns` (rolling). Load `0.75` (`49,152 / 65,536`): `15.14 ns` / `15.27 ns`, `77.07 ns` / `75.44 ns`. Load `0.75` (`786,432 / 1,048,576`, 32 MB): `29.13 ns` / `30.18 ns` (`set_earmark`), `125.65 ns` / `117.82 ns` (rolling) | Meets `O(1)` & zero-rehash / zero-allocation target across both load `0.50` and full declared load `0.75` up to 1M primary slots |
| Analytical `liquidation_price` (`< 15 ns` p50, `< 30 ns` p99, `> 50 M ops/s`) | Inverse `15.46 ns` batch p50 (`15.62 ns` Criterion), `64.20 M ops/s`; Linear `16.88 ns` batch p50 (`17.13 ns` Criterion), `58.76 M ops/s` | Meets p99 (`< 30 ns`) & throughput (`> 50 M ops/s`); **misses `< 15 ns` p50** due to wide 256-bit multiplication & tick rounding (`U256` `ceil_to_tick` / `floor_to_tick`) |
| Option `liquidation_price` bisection (`< 1.5 µs` p50, `< 3.0 µs` p99, `> 500 k ops/s`) | `148.60 ns` batch p50 (`143.96 ns` Criterion), `164.39 ns` batch p99, `6.75 M ops/s` | Meets all targets (with cheap `is_underwater_at_index` predicate) |
| `SteppedBookSweep` 5 pos × 10 lvls (`< 3.0 µs` p50, `< 6.0 µs` p99, `> 250 k plans/s`) | Early-cure `548 ns` (`542 ns` Criterion); true never-curing `5×10` (`_full`, 50 intents): **`1.85 µs` batch p50 / `1.92 µs` batch p99 (`1.82 µs` Criterion), `540 k plans/s`**; gapped non-increasing book (`_gapped_not_guaranteed`, 50 intents, `0` evals): **`1.90 µs` batch p50 (`1.89 µs` Criterion), `520 k plans/s`** | **Meets all targets** |
| `SteppedBookSweep` positive-slope `AffineBand` fractional contracts (`R5-P3` / `R5-P4`) | `R5-P3` 2M-lot dual-slope window intersection (`_affine_band_2m_fractional`, contract `3/200`, 1,022 lots cured): **`554.69 ns` batch p50 (`546.77 ns` Criterion), `1.80 M plans/s`**; `R5-P4` dual-positive-slope 1,367-step jitter scan (`_affine_band_pos_slope_jitter_scan`, contract `1/1,000`, 3 levels): **`28.99 µs` batch p50 (`29.10 µs` Criterion), `34 k plans/s`** | Eliminates `FullFlatten` / premature bisection on fractional-contract `AffineBand` levels with exact minimal cures |
| Stage-2 `plan_collateral_waterfall` (positive `credited_collateral_per_lot`) | 10M-lot non-monotone curing level: **`497.88 ns` batch p50 (`498.27 ns` Criterion), `2.01 M ops/s`**; 10 same-price near-break-even thin levels (`_credited_collateral_10lvl`, 0 intents): **`294.43 ns` batch p50 (`295.60 ns` Criterion), `3.38 M ops/s`**; 10 distinct-price 1-tick-apart thin levels (`_credited_collateral_10lvl_distinct_prices`, 0 intents): **`297.20 ns` batch p50 (`298.39 ns` Criterion), `3.35 M ops/s`** | Meets `O(log D)` & monotone price-bound cache efficiency |
| `AdlEngine` 1,000 counterparties (`< 15 µs` p50, `< 28 µs` p99, `> 50 k passes/s`) | **200 needed: `31.51 µs` batch p50 (`31.46 µs` Criterion), `30 k passes/s`; 1,000 needed: `51.95 µs` batch p50 (`51.57 µs` Criterion), `20 k passes/s`** | **Still misses `< 15 µs` p50 / `< 28 µs` p99 / `> 50 k passes/s` target by ~2–3.5×** (validation, ranking-key construction, and selection across 1,000 candidates) |
| `CascadeSimulator` (`< 500 µs` p50 provisional, `> 1.5 k sims/s`) | 500 accounts (3 rounds): `11.04 µs` batch p50 (`10.91 µs` Criterion), `90 k sims/s`; 1,000 accounts multi-round (501 rounds + 500 dust longs): `25.00 µs` batch p50 (`25.10 µs` Criterion), `40 k sims/s`; deep round-0 + 200 shallow rounds at `replenishment_rate = 1.0`: `7.63 µs` / `7.83 µs` (`1,000` levels) and `34.00 µs` / `35.79 µs` (`10,000` levels) | Meets provisional target across shallow, 501-round, and full-replenish deep-to-shallow cascades |

## Architecture & Verification Notes

1. **Zero-allocation scratch & table reuse (`alloc-tests`, `make alloc-test`)**:
   - `plan_batch_with_scratch` (64 shuffled accounts: **175.8 ns** batch p50 / **171.5 ns** Criterion; 4,096 shuffled accounts: **22.34 µs** batch p50 / **22.31 µs** Criterion), `plan_closeout_with_scratch` (`SteppedBookSweep` 5×10 curable, never-curing, and gapped non-increasing, `Flat`, `FullFlatten`, `ProRataPortfolio`, Stage-2 collateral waterfall), `plan_adl_with_scratch` (`Adr0014` and `GenericProRata`), `plan_socialized_loss`, `evaluate_ccp_waterfall`, `option_liquidation_price`, and `InsuranceFund::with_capacity` / `with_config_and_capacity` all execute with **0 heap allocations**.
   - `InsuranceFund` zero-allocation coverage now verifies:
     - `E = 256` 10-wave drain-and-refill and `E = 64` 10,000-step rolling windows (`0.50` load).
     - Filling from `0` all the way to declared load-`0.75` capacity, updating, releasing/refilling, and running `4 * E` rolling `apply_draw` + `set_earmark` steps at both `E = 6,144` (`8,192` primary slots) and `E = 49,152` (`65,536` primary slots) with **0 heap allocations**.
     - Warm AVL `OverflowTree` free-list reuse at load `0.75` (`6,144` / `8,192` slots, including `256` hash-colliding keys exceeding `MAX_PROBE_LEN = 64`) across insert, update, `apply_draw`, and `release_earmark` churn with **0 heap allocations**.
   - `make pre-push` runs `fmt`, `clippy` (both default and `--all-features`), `test` (both default and `--all-features`), `alloc-test`, `doc`, and `bench --no-run` (both default and `--all-features`).
2. **Pre-timing correctness invariants in benchmarks**:
   - Every planner, waterfall, insurance, and cascade benchmark asserts its expected outcome and counts once before timing:
     - `stepped_book_sweep_5pos_10lvl_full` asserts `PartialCloseout` and `50` intents; `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` asserts `PartialCloseout`, `50` intents, and `evals_used == 0`; `flat_sweep_*` asserts `64`, `256`, `512`, and `262` intents.
     - `stepped_book_sweep_affine_band_2m_fractional` asserts a `SingleLegStepCertificate::AffineBand` with `margin_slope_num > 0 && cash_slope_num < 0`, `TargetMet`, `1` intent (`1_022` lots at `9_953`), `projected_cash == 89`, and `projected_collateral == 2_998_467`; `stepped_book_sweep_affine_band_pos_slope_jitter_scan` asserts `margin_slope_num > 0 && cash_slope_num > 0`, `TargetMet`, and `1` intent (`1_367` lots at `329`).
     - `insurance_fund_set_earmark_*` and `insurance_fund_apply_draw_rolling_*` assert active earmarks, free balance, and `drawn == 1` across `E = 4,096` (`0.50` load), `E = 6,144` (`0.75` load), `E = 49,152` (`0.75` load), and `E = 786,432` (`0.75` load, `1,048,576` slots).
     - `waterfall_long_interval_nonmonotone` asserts `intents_emitted == 1` and `net_collateral_gain == 3`; `waterfall_credited_collateral_10lvl` and `waterfall_credited_collateral_10lvl_distinct_prices` assert `level_proceeds` crossing (`0` at `4,998` lots, `1` at `4,999` lots), `intents_emitted == 0`, and `net_collateral_gain == 0`.
     - `cascade_simulator_500_accounts` asserts `accounts_liquidated == 275` and `rounds_to_converge == 3`; `cascade_simulator_multi_round_1000_accounts` asserts `accounts_liquidated == 500` and `rounds_to_converge == 501`; `cascade_full_replenish_deep_then_shallow_*` assert `accounts_liquidated == 201` and `rounds_to_converge == 202`.
3. **Key performance optimizations present at `1770d78`**:
   - **Linear-time `SteppedBookSweep` & dual-slope `AffineBand` certificates**: `PerPositionLinearModel` provides additive running margin tracking, position-indexed `SingleLegCloseAtIndex` hooks (including blanket `&M` / `Box<M>` delegation), position-wide `SingleLegStepCertificate` across `[worst_px, best_px]`, dual-slope `AffineBand` window intersection and bisect-free upward scan (`#76`, `#77`, `#43`), `BoundedStep` skipping provably non-increasing gapped levels with `0` search evals (**1.89–1.90 µs**), word-wise `position_digest`, and $O(1)$ open-position tracking (`flat_sweep_128pos_10lvl`: **11.92–12.00 µs**; `stepped_book_sweep_5pos_10lvl_full`: **1.82–1.85 µs**).
   - **Keyed `InsuranceFund` Robin Hood + AVL overflow table (`#78`)**: Deterministic open-addressing table with keyed 2-round `SplitMix64` mixer (`hash_seed`), power-of-two capacity, backward-shift deletion, and an arena-backed AVL overflow tree for probe distances `> 64` (zero seed rotation, zero full-table rehashes): `5.26–6.14 ns` `set_earmark` / `37.81–38.30 ns` rolling at `E = 4,096` (load `0.50`); `5.90–6.56 ns` / `66.92–68.68 ns` at `E = 6,144` (load `0.75`); `15.14–15.27 ns` / `75.44–77.07 ns` at `E = 49,152` (load `0.75`); `29.13–30.18 ns` / `117.82–125.65 ns` at `E = 786,432` (`1,048,576` slots, load `0.75`).
   - **Exact `O(log D)` Stage-2 waterfall & monotone price-bound cache**: `plan_collateral_waterfall` uses an `O(log D)` Euclidean first-crossing solver (`497.88–498.27 ns` on a 10M-lot non-monotone interval) and caches per-asset `(best_no_pos_col_price_ticks, no_pos_col_max_k)` bounds across both identical-price (**294.43–295.60 ns**) and distinct descending-price (**297.20–298.39 ns**) thin levels (`rustc 1.100.1`, `Apple M5 Max`).
   - **Geometric chunk ADL selection & compact ranking keys**: `plan_adl_with_scratch` precomputes compact `(tier, num, den, account_id)` keys and expands selection with geometric chunk doubling (`plan_adl_1000_all_needed`: **51.57–51.95 µs**).
   - **Wide division & cascade cursors with dust pruning (`#79`)**: `U256::div_rem_u256` uses normalized Knuth Algorithm D for 2–4 limb divisors, and `simulate_cascade` uses sorted trigger cursors, cumulative book-depth indexing with leading zero-level cursor skipping (`#79`), extreme-mark dust pruning, and sorted tight-threshold band queues (**10.91–11.04 µs** for 500 accounts / 3 rounds; **25.00–25.10 µs** for 1,000 accounts / 501 rounds; **7.63–7.83 µs** and **34.00–35.79 µs** for deep-then-shallow `replenishment_rate = 1.0`).
