# Benchmarks (`liquidation-rs`)

This document tracks latency and throughput baselines for `liquidation-rs` at `v0.4.0` (post-Wave-1 `main` `9b32acb` including `#44`, `#76`, `#79`, `#88`, with `#87` bench & alloc coverage), documents benchmark methodology, and records honest status against design targets.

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

## Results (`v0.4.0`, `9b32acb` + `#87`, `Apple M5 Max`, `--all-features`)

### Per-Batch Mean Latency & Sustained Throughput (`throughput_bench`)

> **Methodology note**: Each sample in `throughput_bench` times a batch of `Batch` iterations (`t0.elapsed() / Batch`), so the percentile columns (`Batch p50`, `Batch p95`, `Batch p99`, `Batch p99.9`) report **per-batch means**, not single-call tail percentiles. Fast nanosecond paths use `Batch = 4,096`, `assess_health_*` passes `black_box`-wrapped `previous` states so hysteresis cannot constant-fold, and every planner, waterfall, insurance, and cascade benchmark asserts its expected outcome and counts before timing.

| Benchmark | Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Batch p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|---:|
| `assess_health_healthy` | 4096 | 0.73 | 0.77 | 0.92 | 1.75 | 0.74 | 1349.94 M ops/s |
| `assess_health_reduce_only` | 4096 | 0.72 | 0.76 | 0.92 | 1.63 | 0.73 | 1366.50 M ops/s |
| `assess_health_bankrupt_hysteresis` | 4096 | 0.65 | 0.78 | 0.83 | 1.03 | 0.66 | 1496.32 M ops/s |
| `assess_health_sweep_4096_accounts` | 8 | 3093.75 | 3296.88 | 3593.75 | 5182.25 | 3118.58 | 1312.09 M ops/s |
| `compute_insurance_draw_partial` | 4096 | 1.00 | 1.23 | 1.34 | 1.71 | 1.03 | 966.24 M ops/s |
| `linear_liquidation_price` | 4096 | 17.13 | 18.18 | 19.56 | 33.74 | 17.09 | 58.49 M ops/s |
| `inverse_liquidation_price` | 4096 | 15.64 | 17.11 | 24.37 | 34.96 | 15.90 | 62.88 M ops/s |
| `option_liquidation_price` | 256 | 145.34 | 155.76 | 194.17 | 812.01 | 149.52 | 6.68 M ops/s |
| `plan_batch_64_accounts` | 256 | 174.16 | 257.16 | 364.58 | 2033.69 | 198.03 | 5.05 M ops/s |
| `plan_batch_4096_accounts` | 8 | 22687.50 | 28354.12 | 36812.50 | 95421.88 | 23890.26 | 0.04 M ops/s |
| `stepped_book_sweep_5pos_10lvl` | 64 | 550.78 | 742.84 | 1033.84 | 1765.62 | 575.40 | 1.74 M ops/s |
| `stepped_book_sweep_5pos_10lvl_full` | 16 | 1849.00 | 2369.75 | 2963.56 | 7825.56 | 1914.93 | 0.52 M ops/s |
| `adl_rank_and_allocate_1000_counterparties` | 8 | 31791.62 | 42166.62 | 55994.75 | 58239.62 | 33207.89 | 0.03 M ops/s |
| `plan_adl_1000_all_needed` | 4 | 51729.25 | 56416.75 | 83239.75 | 94875.00 | 52410.71 | 0.02 M ops/s |
| `flat_sweep_16pos_10lvl` | 4 | 1385.50 | 1447.75 | 1708.25 | 1781.25 | 1394.22 | 0.71 M ops/s |
| `flat_sweep_64pos_10lvl` | 4 | 5916.75 | 6291.50 | 6885.25 | 13812.50 | 5952.86 | 0.17 M ops/s |
| `flat_sweep_128pos_10lvl` | 4 | 12437.50 | 12760.50 | 17916.50 | 29875.00 | 12572.12 | 0.08 M ops/s |
| `flat_sweep_64pos_partial` | 4 | 6083.25 | 6271.00 | 6385.50 | 9281.25 | 6114.76 | 0.16 M ops/s |
| `waterfall_long_interval_nonmonotone` | 1024 | 500.57 | 535.24 | 646.24 | 696.94 | 505.30 | 1.98 M ops/s |
| `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` | 16 | 1888.06 | 1960.94 | 2117.19 | 3151.06 | 1898.19 | 0.53 M ops/s |
| `stepped_book_sweep_affine_band_2m_fractional` | 64 | 514.97 | 826.17 | 1016.94 | 1721.36 | 582.62 | 1.72 M ops/s |
| `stepped_book_sweep_affine_band_pos_slope_jitter_scan` | 64 | 522.80 | 809.89 | 960.28 | 1697.91 | 569.14 | 1.76 M ops/s |
| `stepped_book_sweep_affine_band_pos_slope_jitter_scan_budget32` | 64 | 521.48 | 563.14 | 849.61 | 2347.00 | 537.77 | 1.86 M ops/s |
| `stepped_book_sweep_affine_band_c4_1m_budget32` | 64 | 1845.70 | 2153.00 | 2596.36 | 3432.94 | 1883.60 | 0.53 M ops/s |
| `stepped_book_sweep_affine_band_c4_1m_budget1024` | 64 | 4499.36 | 5796.22 | 6797.52 | 11537.11 | 4804.07 | 0.21 M ops/s |
| `stepped_book_sweep_affine_band_c7_1m_never_curing_budget32` | 64 | 485.67 | 659.52 | 1127.61 | 1829.44 | 466.79 | 2.14 M ops/s |
| `stepped_book_sweep_affine_band_c8_favorable_1m_budget1e6` | 4 | 132416.75 | 161073.00 | 177270.75 | 245385.50 | 137627.94 | 0.01 M ops/s |
| `insurance_fund_set_earmark_4096` | 4096 | 5.96 | 6.30 | 7.07 | 15.35 | 6.01 | 166.12 M ops/s |
| `insurance_fund_apply_draw_rolling_4096` | 4096 | 42.57 | 44.64 | 48.13 | 68.91 | 42.53 | 23.51 M ops/s |
| `insurance_fund_set_earmark_6144_load_075` | 4096 | 6.74 | 7.48 | 13.88 | 19.07 | 6.91 | 144.64 M ops/s |
| `insurance_fund_apply_draw_rolling_6144_load_075` | 4096 | 43.91 | 48.02 | 50.34 | 53.43 | 44.36 | 22.54 M ops/s |
| `insurance_fund_set_earmark_49152_load_075` | 1024 | 16.11 | 21.24 | 24.58 | 32.59 | 16.07 | 62.15 M ops/s |
| `insurance_fund_apply_draw_rolling_49152_load_075` | 1024 | 46.63 | 54.65 | 60.42 | 70.96 | 48.02 | 20.81 M ops/s |
| `insurance_fund_set_earmark_786432_load_075` | 256 | 31.90 | 35.64 | 38.74 | 52.25 | 32.14 | 31.03 M ops/s |
| `insurance_fund_apply_draw_rolling_786432_load_075` | 256 | 67.55 | 76.66 | 86.26 | 135.90 | 68.43 | 14.60 M ops/s |
| `insurance_fund_consecutive_home_40k_set_release` | 1024 | 11.11 | 11.68 | 13.79 | 22.54 | 11.11 | 89.82 M ops/s |
| `insurance_fund_absent_honest_bucket_10k_overflow` | 4096 | 7.40 | 8.40 | 10.06 | 14.96 | 7.42 | 134.74 M ops/s |
| `insurance_fund_present_overflow_10k` | 256 | 55.34 | 66.73 | 75.52 | 167.32 | 55.80 | 17.89 M ops/s |
| `waterfall_credited_collateral_10lvl` | 256 | 291.18 | 311.85 | 342.45 | 369.14 | 289.84 | 3.45 M ops/s |
| `waterfall_credited_collateral_10lvl_distinct_prices` | 256 | 299.64 | 391.28 | 474.61 | 730.14 | 307.95 | 3.25 M ops/s |
| `cascade_simulator_500_accounts` | 1 | 10916.00 | 11833.00 | 13541.00 | 13750.00 | 11039.23 | 0.09 M ops/s |
| `cascade_simulator_multi_round_1000_accounts` | 1 | 24375.00 | 26833.00 | 30000.00 | 40625.00 | 24240.80 | 0.04 M ops/s |
| `cascade_full_replenish_deep_then_shallow_1000` | 1 | 7500.00 | 8417.00 | 9500.00 | 9584.00 | 7607.73 | 0.13 M ops/s |
| `cascade_full_replenish_deep_then_shallow_10000` | 1 | 33917.00 | 38375.00 | 42458.00 | 48125.00 | 34000.42 | 0.03 M ops/s |
| `cascade_interior_zero_levels_0` | 1 | 4917.00 | 5208.00 | 5666.00 | 7542.00 | 4965.19 | 0.20 M ops/s |
| `cascade_interior_zero_levels_10000` | 1 | 7167.00 | 7667.00 | 8500.00 | 9000.00 | 7105.60 | 0.14 M ops/s |

### Criterion Microbenchmarks (`core_bench`, `v0.4.0`, `9b32acb` + `#87`, `Apple M5 Max`, `--all-features`)

| Benchmark | Point Estimate | 95% Confidence Interval |
|---|---:|---|
| `assess_health_healthy` | **1.0288 ns** | `[1.0229 ns, 1.0356 ns]` |
| `assess_health_reduce_only` | **1.0330 ns** | `[1.0286 ns, 1.0389 ns]` |
| `assess_health_bankrupt_hysteresis` | **795.78 ps** | `[793.10 ps, 798.57 ps]` |
| `assess_health_sweep_4096_accounts` | **3.1257 µs** | `[3.0958 µs, 3.1562 µs]` |
| `compute_insurance_draw_partial` | **793.80 ps** | `[787.07 ps, 802.10 ps]` |
| `linear_liquidation_price` | **17.710 ns** | `[17.483 ns, 17.945 ns]` |
| `inverse_liquidation_price` | **16.114 ns** | `[15.902 ns, 16.397 ns]` |
| `option_liquidation_price` | **152.93 ns** | `[150.72 ns, 155.88 ns]` |
| `plan_batch_64_accounts` | **187.83 ns** | `[184.01 ns, 192.12 ns]` |
| `plan_batch_4096_accounts` | **22.838 µs** | `[22.647 µs, 23.064 µs]` |
| `stepped_book_sweep_5pos_10lvl` | **554.81 ns** | `[548.38 ns, 563.38 ns]` |
| `stepped_book_sweep_5pos_10lvl_full` | **2.1233 µs** | `[1.9634 µs, 2.3226 µs]` |
| `flat_sweep_16pos_10lvl` | **1.4150 µs** | `[1.4125 µs, 1.4182 µs]` |
| `flat_sweep_64pos_10lvl` | **6.0317 µs** | `[6.0209 µs, 6.0430 µs]` |
| `flat_sweep_128pos_10lvl` | **14.138 µs** | `[13.321 µs, 15.148 µs]` |
| `flat_sweep_64pos_partial` | **6.1442 µs** | `[6.1334 µs, 6.1570 µs]` |
| `adl_rank_and_allocate_1000_counterparties` | **32.364 µs** | `[32.158 µs, 32.584 µs]` |
| `plan_adl_1000_all_needed` | **53.810 µs** | `[52.026 µs, 57.345 µs]` |
| `cascade_simulator_500_accounts` | **10.903 µs** | `[10.862 µs, 10.955 µs]` |
| `cascade_simulator_multi_round_1000_accounts` | **25.303 µs** | `[25.200 µs, 25.445 µs]` |
| `cascade_full_replenish_deep_then_shallow_1000` | **7.6539 µs** | `[7.5925 µs, 7.7319 µs]` |
| `cascade_full_replenish_deep_then_shallow_10000` | **31.778 µs** | `[31.643 µs, 31.931 µs]` |
| `cascade_interior_zero_levels_0` | **4.8909 µs** | `[4.8823 µs, 4.9009 µs]` |
| `cascade_interior_zero_levels_10000` | **7.4689 µs** | `[7.4166 µs, 7.5368 µs]` |
| `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` | **1.8936 µs** | `[1.8906 µs, 1.8974 µs]` |
| `stepped_book_sweep_affine_band_2m_fractional` | **522.24 ns** | `[517.43 ns, 528.14 ns]` |
| `stepped_book_sweep_affine_band_pos_slope_jitter_scan` | **549.80 ns** | `[538.11 ns, 562.44 ns]` |
| `stepped_book_sweep_affine_band_pos_slope_jitter_scan_budget32` | **524.81 ns** | `[523.20 ns, 526.53 ns]` |
| `stepped_book_sweep_affine_band_c4_1m_budget32` | **1.8303 µs** | `[1.8257 µs, 1.8356 µs]` |
| `stepped_book_sweep_affine_band_c4_1m_budget1024` | **4.5142 µs** | `[4.4787 µs, 4.5530 µs]` |
| `stepped_book_sweep_affine_band_c7_1m_never_curing_budget32` | **346.11 ns** | `[344.69 ns, 347.93 ns]` |
| `stepped_book_sweep_affine_band_c8_favorable_1m_budget1e6` | **129.53 µs** | `[129.39 µs, 129.68 µs]` |
| `insurance_fund_set_earmark_4096` | **6.4648 ns** | `[6.4434 ns, 6.4874 ns]` |
| `insurance_fund_apply_draw_rolling_4096` | **41.950 ns** | `[41.865 ns, 42.031 ns]` |
| `insurance_fund_set_earmark_6144_load_075` | **6.8027 ns** | `[6.7719 ns, 6.8374 ns]` |
| `insurance_fund_apply_draw_rolling_6144_load_075` | **44.989 ns** | `[44.941 ns, 45.035 ns]` |
| `insurance_fund_set_earmark_49152_load_075` | **15.289 ns** | `[14.990 ns, 15.605 ns]` |
| `insurance_fund_apply_draw_rolling_49152_load_075` | **49.008 ns** | `[48.953 ns, 49.069 ns]` |
| `insurance_fund_set_earmark_786432_load_075` | **30.796 ns** | `[30.478 ns, 31.157 ns]` |
| `insurance_fund_apply_draw_rolling_786432_load_075` | **73.555 ns** | `[72.714 ns, 74.561 ns]` |
| `insurance_fund_consecutive_home_40k_set_release` | **11.816 ns** | `[11.742 ns, 11.895 ns]` |
| `insurance_fund_absent_honest_bucket_10k_overflow` | **10.291 ns** | `[10.169 ns, 10.408 ns]` |
| `insurance_fund_present_overflow_10k` | **50.230 ns** | `[49.589 ns, 50.853 ns]` |
| `waterfall_long_interval_nonmonotone` | **498.23 ns** | `[497.68 ns, 498.85 ns]` |
| `waterfall_credited_collateral_10lvl` | **295.57 ns** | `[295.17 ns, 296.05 ns]` |
| `waterfall_credited_collateral_10lvl_distinct_prices` | **299.23 ns** | `[298.73 ns, 299.81 ns]` |

### `ProRataPortfolio` Depth Snapshot & Prefix Scaling (`#85`, `#93`, `Apple M5 Max`, `--all-features`)

`ProRataPortfolio` snapshots `opposite_levels` once per unique `(instrument_id, side)` into `LiquidationScratch::pro_rata_levels_buf`, detects ordered depth (`is_price_ordered`), checks a 4-entry per-cursor `limit_cache` in `O(1)` (covering both `all_equal` and `alternating` row limits), and falls back to `partition_point` (`O(log L)`) on ordered misses (`distinct`) or `take_while` for unsorted books. For `R` rows on one instrument and `L` visible book levels (`size_of::<LiquidityLevel>() = 32` bytes), snapshot work and scratch occupancy stay `O(L)` instead of `O(R * L)`.

Reproduction:
```sh
cargo bench --all-features --bench throughput_bench -- pro_rata
cargo bench --all-features --bench core_bench -- pro_rata
```

| Benchmark | `R` | `L` | `throughput_bench` Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Mean (ns) | Throughput | Criterion Point Estimate | Criterion 95% CI | `pro_rata_levels_len()` | `pro_rata_levels_capacity()` | Snapshot Bytes (`len * 32`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|---:|
| `pro_rata_portfolio_flat_r1_l64` | 1 | 64 | 64 | 95.05 | 98.31 | 188.14 | 99.32 | 10.03 M ops/s | **95.43 ns** | `[94.87 ns, 96.01 ns]` | 64 | 64 | 2,048 |
| `pro_rata_portfolio_flat_r16_l64` | 16 | 64 | 16 | 664.06 | 684.88 | 1549.44 | 686.14 | 1.45 M ops/s | **653.77 ns** | `[651.45 ns, 656.53 ns]` | 64 | 64 | 2,048 |
| `pro_rata_portfolio_flat_r128_l64` | 128 | 64 | 4 | 7010.50 | 7406.25 | 10406.25 | 6476.91 | 0.15 M ops/s | **4.8922 µs** | `[4.8804 µs, 4.9054 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l16` | 128 | 16 | 4 | 5739.75 | 5843.75 | 11437.50 | 5847.68 | 0.17 M ops/s | **3.9232 µs** | `[3.9062 µs, 3.9394 µs]` | 16 | 512 | 512 |
| `pro_rata_portfolio_flat_r128_l256` | 128 | 256 | 4 | 7343.75 | 8833.50 | 13104.00 | 6938.41 | 0.14 M ops/s | **5.1205 µs** | `[5.0954 µs, 5.1510 µs]` | 256 | 512 | 8,192 |
| `pro_rata_portfolio_maint_r128_l64` | 128 | 64 | 4 | 21573.00 | 29572.75 | 36656.25 | 24563.60 | 0.04 M ops/s | **21.864 µs** | `[21.638 µs, 22.161 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l64_all_equal` | 128 | 64 | 4 | 4989.50 | 7031.25 | 8448.00 | 5492.96 | 0.18 M ops/s | **4.9436 µs** | `[4.9392 µs, 4.9483 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l64_alternating` | 128 | 64 | 4 | 5072.75 | 7958.50 | 17625.00 | 6452.32 | 0.15 M ops/s | **5.2985 µs** | `[5.1615 µs, 5.4535 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l64_distinct` | 128 | 64 | 4 | 9052.00 | 14823.00 | 35135.50 | 9841.09 | 0.10 M ops/s | **6.4086 µs** | `[6.3809 µs, 6.4368 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l256_all_equal` | 128 | 256 | 4 | 7385.25 | 8114.50 | 20385.50 | 7440.36 | 0.13 M ops/s | **5.2973 µs** | `[5.1885 µs, 5.4601 µs]` | 256 | 512 | 8,192 |
| `pro_rata_portfolio_flat_r128_l256_alternating` | 128 | 256 | 4 | 7479.00 | 10312.50 | 23354.25 | 7675.48 | 0.13 M ops/s | **5.2743 µs** | `[5.1737 µs, 5.4376 µs]` | 256 | 512 | 8,192 |
| `pro_rata_portfolio_flat_r128_l256_distinct` | 128 | 256 | 4 | 9666.75 | 10854.25 | 17854.25 | 9146.53 | 0.11 M ops/s | **7.4128 µs** | `[7.1344 µs, 7.6849 µs]` | 256 | 512 | 8,192 |

## Baseline Comparison vs Design Targets

| Path & Target (`v0.2+` / `v0.4` design budget) | Measured (`9b32acb` + `#87`, `Apple M5 Max`) | Status |
|---|---|---|
| `assess_health` (`< 1.0 ns` p50, `> 1,000 M ops/s`) | `0.65–0.73 ns` batch p50 (`796 ps–1.03 ns` Criterion), `1,350–1,496 M ops/s` | Meets throughput & batch p50; Criterion single-call `assess_health_healthy` / `_reduce_only` sit at `1.03 ns` |
| `assess_health` sweep 4,096 (`< 4.0 µs` p50, `< 8.0 µs` p99, `> 1,000 M accts/s`) | `3.09 µs` batch p50 (`3.13 µs` Criterion), `3.59 µs` batch p99, `1,312 M ops/s` | Meets all targets |
| `compute_insurance_draw` (`< 1.5 ns` p50, `< 3.0 ns` p99, `> 600 M ops/s`) | `1.00 ns` batch p50 (`794 ps` Criterion), `1.34 ns` batch p99, `966 M ops/s` | Meets all targets |
| `InsuranceFund` 2-choice 8-slot buckets + per-bucket `overflow_count` (`0.50` vs `0.75` load, 40k consecutive-home, 10k overflow, 0 allocs) | Load `0.50` (`4,096 / 8,192`): `set_earmark` `5.96 ns` batch p50 (`6.46 ns` Criterion), rolling `42.57 ns` (`41.95 ns` Criterion). Load `0.75`: `6.74 ns` / `6.80 ns` & `43.91 ns` / `44.99 ns` (`6,144`); `16.11 ns` / `15.29 ns` & `46.63 ns` / `49.01 ns` (`49,152`); `31.90 ns` / `30.80 ns` & `67.55 ns` / `73.56 ns` (`786,432`, 1M slots). Consecutive-home 40k head `set+release` (`seed=0`): **`11.11 ns` (`11.82 ns` Criterion), `89.82 M ops/s`**. Absent lookup on honest bucket with 10k same-home overflow keys: **`7.40 ns` (`10.29 ns` Criterion), `134.74 M ops/s`** vs present overflow AVL lookup: **`55.34 ns` (`50.23 ns` Criterion)** | Meets `O(1)` worst-case primary lookup/swap-remove + `O(log K)` per-bucket overflow (`b1.overflow_count > 0`) & zero-allocation targets |
| Analytical `liquidation_price` (`< 15 ns` p50, `< 30 ns` p99, `> 50 M ops/s`) | Inverse `15.64 ns` batch p50 (`16.11 ns` Criterion), `62.88 M ops/s`; Linear `17.13 ns` batch p50 (`17.71 ns` Criterion), `58.49 M ops/s` | Meets p99 (`< 30 ns`) & throughput (`> 50 M ops/s`); **misses `< 15 ns` p50** due to wide 256-bit multiplication & tick rounding (`U256` `ceil_to_tick` / `floor_to_tick`) |
| Option `liquidation_price` bisection (`< 1.5 µs` p50, `< 3.0 µs` p99, `> 500 k ops/s`) | `145.34 ns` batch p50 (`152.93 ns` Criterion), `194.17 ns` batch p99, `6.68 M ops/s` | Meets all targets (with cheap `is_underwater_at_index` predicate) |
| `SteppedBookSweep` 5 pos × 10 lvls (`< 3.0 µs` p50, `< 6.0 µs` p99, `> 250 k plans/s`) | Early-cure `551 ns` (`555 ns` Criterion); true never-curing `5×10` (`_full`, 50 intents): **`1.85 µs` batch p50 / `2.96 µs` batch p99 (`2.12 µs` Criterion), `520 k plans/s`**; gapped non-increasing book (`_gapped_not_guaranteed`, 50 intents, `0` evals): **`1.89 µs` batch p50 (`1.89 µs` Criterion), `530 k plans/s`** | **Meets all targets** |
| `SteppedBookSweep` `AffineBand` fractional contracts (`R5-P3` / `R5-P4c` / `c4` / `c7` / `C8`) | `R5-P3` 2M-lot dual-slope (`_affine_band_2m_fractional`, 1,022 lots): **`514.97 ns` (`522.24 ns` Criterion), `1.72 M plans/s`**; `R5-P4c` jitter scan (`_pos_slope_jitter_scan`, 1,367 lots): **`522.80 ns` (`549.80 ns` Criterion) at `budget=2,048` and `521.48 ns` (`524.81 ns` Criterion) at `budget=32`**; `c4` 10M-lot `1/1M` wide window: **`1.85 µs` (`1.83 µs` Criterion) at `budget=32` and `4.50 µs` (`4.51 µs` Criterion) at `budget=1,024`**; `c7` 1M-lot never-curing (`0` evals): **`485.67 ns` (`346.11 ns` Criterion), `2.14 M plans/s`**; `C8` favourable 20M-lot `1/1M` (`budget = 1e6`, `4,000,000` lots): **`2,687` evals, `132.42 µs` batch p50 (`129.53 µs` Criterion) vs prior `994,586` evals / `19.8 ms` (`370×` fewer evals, `150×` faster)** | **Meets all targets** across adverse/flat and favourable levels without non-monotone bisection |
| Stage-2 `plan_collateral_waterfall` (positive `credited_collateral_per_lot`) | 10M-lot non-monotone curing level: **`500.57 ns` batch p50 (`498.23 ns` Criterion), `1.98 M ops/s`**; 10 same-price near-break-even thin levels (`_credited_collateral_10lvl`, 0 intents): **`291.18 ns` batch p50 (`295.57 ns` Criterion), `3.45 M ops/s`**; 10 distinct-price 1-tick-apart thin levels (`_credited_collateral_10lvl_distinct_prices`, 0 intents): **`299.64 ns` batch p50 (`299.23 ns` Criterion), `3.25 M ops/s`** | Meets `O(log D)` & monotone price-bound cache efficiency |
| `AdlEngine` 1,000 counterparties (`< 15 µs` p50, `< 28 µs` p99, `> 50 k passes/s`) | **200 needed: `31.79 µs` batch p50 (`32.36 µs` Criterion), `30 k passes/s`; 1,000 needed: `51.73 µs` batch p50 (`53.81 µs` Criterion), `20 k passes/s`** | **Still misses `< 15 µs` p50 / `< 28 µs` p99 / `> 50 k passes/s` target by ~2–3.5×** (validation, ranking-key construction, and selection across 1,000 candidates) |
| `CascadeSimulator` (`< 500 µs` p50 provisional, `> 1.5 k sims/s`) | 500 accounts (3 rounds): `10.92 µs` batch p50 (`10.90 µs` Criterion); 1,000 accounts multi-round (501 rounds + 500 dust longs): `24.38 µs` (`25.30 µs` Criterion); deep round-0 + 200 shallow rounds at `replenishment_rate = 1.0`: `7.50 µs` / `7.65 µs` (`1,000` levels) and `33.92 µs` / `31.78 µs` (`10,000` levels); `k2_cascade_interior_zero_levels` (200 rounds): **`4.92 µs` / `4.89 µs` (`Z=0`) vs `7.17 µs` / `7.47 µs` (`Z=10,000`)** | Meets provisional target; per-round `consume_depth` is **`O(1)`** wrt zero-quantity levels |

## Architecture & Verification Notes

1. **Zero-allocation scratch & table reuse (`alloc-tests`, `make alloc-test`)**:
   - `plan_batch_with_scratch` (64 shuffled accounts: **174.2 ns** batch p50 / **187.8 ns** Criterion; 4,096 shuffled accounts: **22.69 µs** batch p50 / **22.84 µs** Criterion), `plan_closeout_with_scratch` (`SteppedBookSweep` 5×10 curable, never-curing, gapped non-increasing, and `AffineBand` wide-window/jitter, `Flat`, `FullFlatten`, `ProRataPortfolio`, Stage-2 collateral waterfall), `plan_adl_with_scratch` (`Adr0014` and `GenericProRata`), `plan_socialized_loss`, `evaluate_ccp_waterfall`, `option_liquidation_price`, and `InsuranceFund::with_capacity` / `with_config_and_capacity` all execute with **0 heap allocations**.
   - `InsuranceFund` zero-allocation coverage verifies:
     - `E = 256` 10-wave drain-and-refill and `E = 64` 10,000-step rolling windows (`0.50` load).
     - Filling from `0` all the way to declared load-`0.75` capacity, updating, releasing/refilling, and running `4 * E` rolling `apply_draw` + `set_earmark` steps at both `E = 6,144` (`8,192` primary slots) and `E = 49,152` (`65,536` primary slots) with **0 heap allocations**.
     - Consecutive-home 40,000-ID fill (`load ~0.61`) + head `set_earmark`/`release_earmark` churn + load-`0.75` (`49,152 / 65,536` slots) churn under `hash_seed = 0` with **0 heap allocations**.
     - Warm AVL `OverflowTree` free-list reuse at load `0.75` (`6,144` / `8,192` slots, including `256` hash-colliding keys exceeding bucket capacity) across insert, update, `apply_draw`, and `release_earmark` churn with **0 heap allocations**.
   - `make pre-push` runs `fmt`, `clippy` (both default and `--all-features`), `test` (both default and `--all-features`), `alloc-test`, `doc`, and `bench --no-run` (both default and `--all-features`).
2. **Pre-timing correctness invariants in benchmarks**:
   - Every planner, waterfall, insurance, and cascade benchmark asserts its expected outcome and counts once before timing:
     - `stepped_book_sweep_5pos_10lvl_full` asserts `PartialCloseout` and `50` intents; `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` asserts `PartialCloseout`, `50` intents, and `evals_used == 0`; `flat_sweep_*` asserts `64`, `256`, `512`, and `262` intents.
     - `stepped_book_sweep_affine_band_2m_fractional` asserts a `SingleLegStepCertificate::AffineBand` with `margin_slope_num > 0 && cash_slope_num < 0`, `TargetMet`, `1` intent (`1_022` lots at `9_953`), `projected_cash == 89`, and `projected_collateral == 2_998_467`.
     - `stepped_book_sweep_affine_band_pos_slope_jitter_scan` (`max_search_evals = 2_048`) and `_budget32` (`max_search_evals = 32`) both assert `margin_slope_num > 0 && cash_slope_num > 0`, `TargetMet`, and `1` intent (`1_367` lots at `329`).
     - `stepped_book_sweep_affine_band_c4_1m_budget32` and `_budget1024` assert `TargetMet` (`>= 2_632_600` lots at `budget = 32`, exact `2_632_600` lots at `budget = 1_024` on `992_681`); `stepped_book_sweep_affine_band_c7_1m_never_curing_budget32` asserts `PartialCloseout`, `1_000_000` lots on `992_681`, and `evals_used == 0`; `stepped_book_sweep_affine_band_c8_favorable_1m_budget1e6` asserts `TargetMet`, exact `4_000_000` lots at `1_000_001`, and `evals_used <= 3_000` (`2,687` evals).
     - `insurance_fund_set_earmark_*` and `insurance_fund_apply_draw_rolling_*` assert active earmarks, free balance, and `drawn == 1` across `E = 4,096` (`0.50` load), `E = 6,144` (`0.75` load), `E = 49,152` (`0.75` load), and `E = 786,432` (`0.75` load, `1,048,576` slots); `insurance_fund_consecutive_home_40k_set_release` asserts `hash_seed() == 0`, live consecutive-run earmark preservation, and `set_earmark`/`release_earmark` round-trip; `insurance_fund_absent_honest_bucket_10k_overflow` / `insurance_fund_present_overflow_10k` assert `0` on `4,096` non-colliding absent IDs and `42` on spilled `OverflowTree` keys.
     - `waterfall_long_interval_nonmonotone` asserts `intents_emitted == 1` and `net_collateral_gain == 3`; `waterfall_credited_collateral_10lvl` and `waterfall_credited_collateral_10lvl_distinct_prices` assert `level_proceeds` crossing (`0` at `4,998` lots, `1` at `4,999` lots), `intents_emitted == 0`, and `net_collateral_gain == 0`.
     - `cascade_simulator_500_accounts` asserts `accounts_liquidated == 275` and `rounds_to_converge == 3`; `cascade_simulator_multi_round_1000_accounts` asserts `accounts_liquidated == 500` and `rounds_to_converge == 501`; `cascade_full_replenish_deep_then_shallow_*` assert `accounts_liquidated == 201` and `rounds_to_converge == 202`; `cascade_interior_zero_levels_{0,10000}` assert `accounts_liquidated == 200` and `rounds_to_converge == 201`.
3. **Key algorithmic complexity & Wave-1 optimizations present at `9b32acb`**:
   - **Exact one-sided `AffineBand` bounds, sound breakpoint jumping, & capability-gated fallback (`#76`, `#43`, `#94`, `#95`, `#96`)**: `PerPositionLinearModel` provides additive running margin tracking, position-indexed `SingleLegCloseAtIndex` hooks (including blanket `&M` / `Box<M>` delegation), `exact_single_leg_cure_bounds` (returning `None` immediately for provably never-curing levels such as `c7` in `0` evals), explicit `supports_next_margin_drop() -> true`, and `next_margin_drop_k` + `next_pnl_increase_k` + cash-deficit breakpoint jumps across both adverse/flat and favourable levels (eliminating non-monotone bisection, cutting `C8` `1/1M` from `994,586` evals / `19.8 ms` to `2,687` evals / **129.5–132.4 µs**, and curing `c4` at `budget = 1,024` in **4.50–4.51 µs**). Models where `supports_next_margin_drop()` is `false` step `k + 1` on margin without unsound pruning. `BoundedStep` continues to skip provably non-increasing gapped levels with `0` search evals (**1.92–2.08 µs**).
   - **2-choice 8-slot bucket `InsuranceFund` with per-bucket `overflow_count` gating (`#44`, `#88`)**: Replaces Robin Hood probing and backward-shift deletion with 2-choice fixed-size 8-slot buckets (`O(1)` worst-case primary lookup and in-bucket swap-remove, zero inter-bucket displacement chains, zero full-table rehashes) plus an arena-backed AVL `OverflowTree` (`O(log K)` per-bucket overflow descent gated strictly on `b1.overflow_count > 0`). Consecutive-home 40,000-ID head churn stays `O(1)` at **11.11–11.82 ns**, absent lookups on non-colliding buckets skip the `10,000`-node `OverflowTree` completely in **7.40–10.29 ns** (`O(1)`) vs **50.23–55.34 ns** (`O(log K)`) for present overflow keys, and load-`0.75` rolling `apply_draw` + `set_earmark` improves to **43.91–67.55 ns** batch p50 (`44.99–73.56 ns` Criterion) up to `1,048,576` primary slots.
   - **Exact `O(log D)` Stage-2 waterfall & monotone price-bound cache**: `plan_collateral_waterfall` uses an `O(log D)` Euclidean first-crossing solver (**498–501 ns** on a 10M-lot non-monotone interval) and caches per-asset `(best_no_pos_col_price_ticks, no_pos_col_max_k)` bounds across both identical-price (**291–296 ns**) and distinct descending-price (**299–300 ns**) thin levels.
   - **Geometric chunk ADL selection & compact ranking keys**: `plan_adl_with_scratch` precomputes compact `(tier, num, den, account_id)` keys and expands selection with geometric chunk doubling (`plan_adl_1000_all_needed`: **51.73–53.81 µs**).
   - **Cascade up-front zero-level drop & cursor pruning (`#79`, `#90`)**: `U256::div_rem_u256` uses normalized Knuth Algorithm D for 2–4 limb divisors, and `simulate_cascade` drops all `qty_lots == 0` levels once up front while preserving unfiltered `last()` fallback prices, keeping per-round `consume_depth` **`O(1)`** across any leading or interior zero-quantity levels (`4.92 µs` at `Z = 0` vs `7.17 µs` at `Z = 10,000` over 200 rounds) alongside sorted trigger cursors, extreme-mark dust pruning, and sorted tight-threshold band queues (**10.90–10.92 µs** for 500 accounts / 3 rounds; **24.38–25.30 µs** for 1,000 accounts / 501 rounds; **7.50–7.65 µs** and **31.78–33.92 µs** for deep-then-shallow `replenishment_rate = 1.0`).
