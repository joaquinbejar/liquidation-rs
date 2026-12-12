# Benchmarks (`liquidation-rs`)

This document tracks latency and throughput baselines for `liquidation-rs` at `v0.4.0` (including `#44`, `#76`, `#79`, `#85`, `#88`, `#93`, `#94`, `#95`, `#96`, `#100`, `#101`, `#103`, `#105`, `#106`, `#107`, `#108`, `#110`, `#114`, `#115`, and `#116`), documents benchmark methodology, and records honest status against design targets.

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

## Results (`v0.4.0`, `R14` closeout + `ProRata`, `Apple M5 Max`, `--all-features`)

### Per-Batch Mean Latency & Sustained Throughput (`throughput_bench`)

> **Methodology note**: Each sample in `throughput_bench` times a batch of `Batch` iterations (`t0.elapsed() / Batch`), so the percentile columns (`Batch p50`, `Batch p95`, `Batch p99`, `Batch p99.9`) report **per-batch means**, not single-call tail percentiles. Fast nanosecond paths use `Batch = 4,096`, `assess_health_*` passes `black_box`-wrapped `previous` states so hysteresis cannot constant-fold, and every planner, waterfall, insurance, and cascade benchmark asserts its expected outcome and counts before timing.

| Benchmark | Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Batch p99.9 (ns) | Mean (ns) | Throughput |
|---|---:|---:|---:|---:|---:|---:|---:|
| `assess_health_healthy` | 4096 | 0.75 | 0.76 | 0.78 | 0.89 | 0.76 | 1313.90 M ops/s |
| `assess_health_reduce_only` | 4096 | 0.71 | 0.74 | 0.77 | 1.17 | 0.72 | 1380.21 M ops/s |
| `assess_health_bankrupt_hysteresis` | 4096 | 0.65 | 0.68 | 0.69 | 0.76 | 0.66 | 1511.20 M ops/s |
| `assess_health_sweep_4096_accounts` | 8 | 3093.75 | 3114.62 | 3187.50 | 3406.25 | 3094.84 | 1322.19 M ops/s |
| `compute_insurance_draw_partial` | 4096 | 1.07 | 1.08 | 1.10 | 1.61 | 1.07 | 932.36 M ops/s |
| `linear_liquidation_price` | 4096 | 17.46 | 17.74 | 18.36 | 24.38 | 17.53 | 57.02 M ops/s |
| `inverse_liquidation_price` | 4096 | 15.58 | 16.24 | 16.52 | 18.54 | 15.68 | 63.76 M ops/s |
| `option_liquidation_price` | 256 | 149.25 | 152.99 | 176.43 | 279.62 | 150.24 | 6.65 M ops/s |
| `plan_batch_64_accounts` | 256 | 172.85 | 176.11 | 178.71 | 214.68 | 172.70 | 5.79 M ops/s |
| `plan_batch_4096_accounts` | 8 | 22369.75 | 22588.50 | 23177.12 | 26349.00 | 22407.89 | 0.04 M ops/s |
| `stepped_book_sweep_5pos_10lvl` | 64 | 554.69 | 563.80 | 576.81 | 1019.53 | 556.11 | 1.80 M ops/s |
| `stepped_book_sweep_5pos_10lvl_full` | 16 | 1867.19 | 1882.81 | 1911.50 | 2502.62 | 1867.79 | 0.53 M ops/s |
| `adl_rank_and_allocate_1000_counterparties` | 8 | 31323.00 | 31708.38 | 32541.62 | 35281.25 | 31393.49 | 0.03 M ops/s |
| `plan_adl_1000_all_needed` | 4 | 51500.00 | 52156.25 | 54010.50 | 57489.75 | 51570.13 | 0.02 M ops/s |
| `flat_sweep_16pos_10lvl` | 4 | 1500.00 | 1521.00 | 1541.75 | 4406.25 | 1504.71 | 0.66 M ops/s |
| `flat_sweep_64pos_10lvl` | 4 | 6416.50 | 6448.00 | 6614.50 | 8406.25 | 6421.28 | 0.16 M ops/s |
| `flat_sweep_128pos_10lvl` | 4 | 13302.00 | 13447.75 | 13698.00 | 16020.75 | 13324.15 | 0.08 M ops/s |
| `flat_sweep_64pos_partial` | 4 | 6520.75 | 6562.50 | 6729.25 | 8989.50 | 6529.97 | 0.15 M ops/s |
| `waterfall_long_interval_nonmonotone` | 1024 | 498.13 | 504.88 | 510.58 | 517.42 | 498.80 | 2.00 M ops/s |
| `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` | 16 | 1908.88 | 1937.50 | 1997.38 | 2572.94 | 1914.08 | 0.52 M ops/s |
| `stepped_book_sweep_affine_band_2m_fractional` | 64 | 496.73 | 542.31 | 608.06 | 830.73 | 505.67 | 1.98 M ops/s |
| `stepped_book_sweep_affine_band_pos_slope_jitter_scan` | 64 | 531.91 | 583.98 | 644.53 | 862.62 | 541.99 | 1.84 M ops/s |
| `stepped_book_sweep_affine_band_pos_slope_jitter_scan_budget32` | 64 | 531.25 | 578.12 | 654.94 | 923.83 | 539.55 | 1.85 M ops/s |
| `stepped_book_sweep_affine_band_c4_1m_budget32` | 64 | 2046.22 | 2262.36 | 2401.70 | 2492.19 | 2096.23 | 0.48 M ops/s |
| `stepped_book_sweep_affine_band_c4_1m_budget1024` | 64 | 5522.14 | 5774.75 | 6011.72 | 6278.64 | 5536.98 | 0.18 M ops/s |
| `stepped_book_sweep_affine_band_c7_1m_never_curing_budget32` | 64 | 343.09 | 376.30 | 427.73 | 570.31 | 341.57 | 2.92 M ops/s |
| `stepped_book_sweep_affine_band_c8_favorable_1m_budget1e6` | 64 | 479.17 | 522.14 | 597.66 | 809.91 | 488.25 | 2.05 M ops/s |
| `stepped_book_sweep_affine_band_c11_favorable_1e9_1m_budget1e6` | 64 | 483.72 | 529.95 | 602.20 | 854.83 | 493.04 | 2.03 M ops/s |
| `stepped_book_sweep_affine_band_n8_1_fractional_mark_scan` | 64 | 678.38 | 739.58 | 828.77 | 1088.55 | 687.40 | 1.45 M ops/s |
| `stepped_book_sweep_affine_band_r9_1_fractional_1e9_7_budget1e6` | 64 | 776.69 | 787.11 | 1018.88 | 1401.69 | 767.35 | 1.30 M ops/s |
| `stepped_book_sweep_affine_band_n8_1_hoisted_adverse_scan` | 1 | 23417.00 | 25417.00 | 34250.00 | 45667.00 | 23913.00 | 0.04 M ops/s |
| `stepped_book_sweep_affine_band_r10_1_p1_gap1_budget1k` | 64 | 578.12 | 589.19 | 618.50 | 799.48 | 578.60 | 1.73 M ops/s |
| `stepped_book_sweep_affine_band_r11_1_p1_short_gap1_budget1k` | 64 | 1061.84 | 1180.34 | 1330.73 | 1457.03 | 1084.31 | 0.92 M ops/s |
| `stepped_book_sweep_affine_band_r11_1_q1_short_1e9_budget1k` | 64 | 1072.27 | 1197.92 | 1350.27 | 1485.67 | 1092.14 | 0.92 M ops/s |
| `stepped_book_sweep_affine_band_r12_2_p8_short_j10000_budget1k` | 64 | 2694.67 | 2972.66 | 3155.59 | 3453.78 | 2751.57 | 0.36 M ops/s |
| `stepped_book_sweep_affine_band_r12_3_s5_2_33_1e9_budget1k` | 64 | 5880.86 | 5962.89 | 6059.89 | 6229.81 | 5875.08 | 0.17 M ops/s |
| `stepped_book_sweep_affine_band_r13_1_a8431_budget32` | 64 | 970.70 | 1014.97 | 1153.00 | 1214.19 | 976.94 | 1.02 M ops/s |
| `stepped_book_sweep_affine_band_r13_2_p8_77_1e4_gap2_budget1k` | 64 | 12289.06 | 12675.78 | 14239.58 | 17368.50 | 12350.01 | 0.08 M ops/s |
| `stepped_book_sweep_affine_band_r13_3_las_6_7_1e9_budget1k` | 64 | 4682.95 | 5009.12 | 5156.91 | 5298.17 | 4753.15 | 0.21 M ops/s |
| `stepped_book_sweep_affine_band_q7_2599_budget1e6` | 64 | 5033.20 | 5314.45 | 5582.69 | 6149.73 | 5053.46 | 0.20 M ops/s |
| `stepped_book_sweep_affine_band_q9_183_budget1e6` | 64 | 709.64 | 788.42 | 899.73 | 1111.33 | 723.79 | 1.38 M ops/s |
| `insurance_fund_set_earmark_4096` | 4096 | 5.85 | 5.88 | 6.08 | 15.02 | 5.88 | 170.04 M ops/s |
| `insurance_fund_apply_draw_rolling_4096` | 4096 | 42.54 | 43.00 | 43.54 | 46.33 | 42.58 | 23.48 M ops/s |
| `insurance_fund_set_earmark_6144_load_075` | 4096 | 6.69 | 6.90 | 8.17 | 17.75 | 6.67 | 149.86 M ops/s |
| `insurance_fund_apply_draw_rolling_6144_load_075` | 4096 | 45.59 | 46.35 | 48.56 | 49.61 | 45.64 | 21.91 M ops/s |
| `insurance_fund_set_earmark_49152_load_075` | 1024 | 15.71 | 20.96 | 21.81 | 22.26 | 15.65 | 63.80 M ops/s |
| `insurance_fund_apply_draw_rolling_49152_load_075` | 1024 | 49.97 | 51.07 | 52.21 | 69.50 | 50.11 | 19.95 M ops/s |
| `insurance_fund_set_earmark_786432_load_075` | 256 | 38.74 | 42.80 | 43.95 | 51.59 | 37.94 | 26.30 M ops/s |
| `insurance_fund_apply_draw_rolling_786432_load_075` | 256 | 94.40 | 97.66 | 100.42 | 174.32 | 94.59 | 10.56 M ops/s |
| `insurance_fund_consecutive_home_40k_set_release` | 1024 | 11.23 | 11.35 | 11.92 | 21.97 | 11.25 | 88.71 M ops/s |
| `insurance_fund_absent_honest_bucket_10k_overflow` | 4096 | 6.18 | 7.53 | 7.81 | 13.18 | 6.36 | 157.01 M ops/s |
| `insurance_fund_present_overflow_10k` | 256 | 45.41 | 59.89 | 65.92 | 75.36 | 46.51 | 21.46 M ops/s |
| `waterfall_credited_collateral_10lvl` | 256 | 295.41 | 300.95 | 304.85 | 332.19 | 296.27 | 3.37 M ops/s |
| `waterfall_credited_collateral_10lvl_distinct_prices` | 256 | 300.29 | 302.41 | 318.85 | 472.49 | 300.59 | 3.33 M ops/s |
| `cascade_simulator_500_accounts` | 1 | 10834.00 | 11000.00 | 11209.00 | 19959.00 | 10870.59 | 0.09 M ops/s |
| `cascade_simulator_multi_round_1000_accounts` | 1 | 24792.00 | 25000.00 | 25417.00 | 26708.00 | 24825.03 | 0.04 M ops/s |
| `cascade_full_replenish_deep_then_shallow_1000` | 1 | 7542.00 | 7750.00 | 8333.00 | 16916.00 | 7630.82 | 0.13 M ops/s |
| `cascade_full_replenish_deep_then_shallow_10000` | 1 | 40042.00 | 40375.00 | 41375.00 | 46708.00 | 40105.02 | 0.02 M ops/s |
| `cascade_interior_zero_levels_0` | 1 | 4916.00 | 5042.00 | 5250.00 | 5333.00 | 4921.66 | 0.20 M ops/s |
| `cascade_interior_zero_levels_10000` | 1 | 7333.00 | 7584.00 | 11292.00 | 14917.00 | 7416.05 | 0.13 M ops/s |
| `flat_full_flatten_64pos_nontrivial_margin` | 8 | 2432.25 | 2838.50 | 3125.00 | 4036.50 | 2480.17 | 0.40 M ops/s |
| `flat_stepped_sweep_64pos_nontrivial_margin` | 8 | 2630.25 | 3046.88 | 3296.88 | 3750.00 | 2676.15 | 0.37 M ops/s |
| `flat_pro_rata_64pos_nontrivial_margin` | 8 | 2630.12 | 2755.12 | 3312.50 | 4197.88 | 2651.63 | 0.38 M ops/s |
| `maint_stepped_sweep_64pos_nontrivial_margin` | 8 | 42479.12 | 44192.75 | 46932.25 | 63343.75 | 42720.69 | 0.02 M ops/s |
| `maint_pro_rata_64pos_nontrivial_margin` | 8 | 8859.38 | 13593.75 | 20505.12 | 147781.25 | 9780.96 | 0.10 M ops/s |

### Criterion Microbenchmarks (`core_bench`, `v0.4.0`, `R20` (`#122`/`#123`/`#124`) closeout rows refreshed, `Apple M5 Max`, `--all-features`)

| Benchmark | Point Estimate | 95% Confidence Interval |
|---|---:|---|
| `assess_health_healthy` | **1.0059 ns** | `[1.0046 ns, 1.0076 ns]` |
| `assess_health_reduce_only` | **1.0295 ns** | `[1.0290 ns, 1.0300 ns]` |
| `assess_health_bankrupt_hysteresis` | **763.33 ps** | `[761.88 ps, 765.05 ps]` |
| `assess_health_sweep_4096_accounts` | **3.1350 µs** | `[3.1226 µs, 3.1523 µs]` |
| `compute_insurance_draw_partial` | **780.06 ps** | `[777.95 ps, 782.30 ps]` |
| `linear_liquidation_price` | **17.360 ns** | `[17.316 ns, 17.405 ns]` |
| `inverse_liquidation_price` | **15.758 ns** | `[15.695 ns, 15.845 ns]` |
| `option_liquidation_price` | **149.71 ns** | `[149.45 ns, 149.93 ns]` |
| `plan_batch_64_accounts` | **193.32 ns** | `[184.25 ns, 204.65 ns]` |
| `plan_batch_4096_accounts` | **23.068 µs** | `[22.881 µs, 23.311 µs]` |
| `stepped_book_sweep_5pos_10lvl` | **584.99 ns** | `[575.29 ns, 596.24 ns]` |
| `stepped_book_sweep_5pos_10lvl_full` | **1.9383 µs** | `[1.8965 µs, 2.0002 µs]` |
| `flat_sweep_16pos_10lvl` | **1.4374 µs** | `[1.4349 µs, 1.4405 µs]` |
| `flat_sweep_64pos_10lvl` | **6.0743 µs** | `[6.0625 µs, 6.0865 µs]` |
| `flat_sweep_128pos_10lvl` | **12.543 µs** | `[12.534 µs, 12.553 µs]` |
| `flat_sweep_64pos_partial` | **6.1765 µs** | `[6.1717 µs, 6.1821 µs]` |
| `adl_rank_and_allocate_1000_counterparties` | **31.665 µs** | `[31.638 µs, 31.693 µs]` |
| `plan_adl_1000_all_needed` | **53.263 µs** | `[52.668 µs, 54.039 µs]` |
| `cascade_simulator_500_accounts` | **10.966 µs** | `[10.844 µs, 11.137 µs]` |
| `cascade_simulator_multi_round_1000_accounts` | **24.962 µs** | `[24.904 µs, 25.066 µs]` |
| `cascade_full_replenish_deep_then_shallow_1000` | **7.5999 µs** | `[7.5614 µs, 7.6548 µs]` |
| `cascade_full_replenish_deep_then_shallow_10000` | **31.608 µs** | `[31.540 µs, 31.695 µs]` |
| `cascade_interior_zero_levels_0` | **4.8428 µs** | `[4.8340 µs, 4.8543 µs]` |
| `cascade_interior_zero_levels_10000` | **7.5758 µs** | `[7.2820 µs, 8.0069 µs]` |
| `stepped_book_sweep_5pos_10lvl_gapped_not_guaranteed` | **1.8989 µs** | `[1.8970 µs, 1.9014 µs]` |
| `stepped_book_sweep_affine_band_2m_fractional` | **513.95 ns** | `[510.32 ns, 518.82 ns]` |
| `stepped_book_sweep_affine_band_pos_slope_jitter_scan` | **555.52 ns** | `[552.13 ns, 559.26 ns]` |
| `stepped_book_sweep_affine_band_pos_slope_jitter_scan_budget32` | **548.07 ns** | `[545.30 ns, 551.09 ns]` |
| `stepped_book_sweep_affine_band_c4_1m_budget32` | **2.0713 µs** | `[2.0646 µs, 2.0790 µs]` |
| `stepped_book_sweep_affine_band_c4_1m_budget1024` | **5.2408 µs** | `[5.2254 µs, 5.2589 µs]` |
| `stepped_book_sweep_affine_band_c7_1m_never_curing_budget32` | **327.84 ns** | `[326.71 ns, 329.20 ns]` |
| `stepped_book_sweep_affine_band_c8_favorable_1m_budget1e6` | **493.02 ns** | `[490.69 ns, 495.74 ns]` |
| `stepped_book_sweep_affine_band_c11_favorable_1e9_1m_budget1e6` | **490.36 ns** | `[488.91 ns, 492.25 ns]` |
| `stepped_book_sweep_affine_band_n8_1_fractional_mark_scan` | **689.49 ns** | `[687.11 ns, 692.33 ns]` |
| `stepped_book_sweep_affine_band_r9_1_fractional_1e9_7_budget1e6` | **732.06 ns** | `[729.80 ns, 734.80 ns]` |
| `stepped_book_sweep_affine_band_n8_1_hoisted_adverse_scan` | **22.716 µs** | `[22.619 µs, 22.812 µs]` |
| `stepped_book_sweep_affine_band_r10_1_p1_gap1_budget1k` | **548.08 ns** | `[546.09 ns, 550.28 ns]` |
| `stepped_book_sweep_affine_band_r11_1_p1_short_gap1_budget1k` | **1.1367 µs** | `[1.1315 µs, 1.1410 µs]` |
| `stepped_book_sweep_affine_band_r11_1_q1_short_1e9_budget1k` | **1.0971 µs** | `[1.0922 µs, 1.1029 µs]` |
| `stepped_book_sweep_affine_band_r12_2_p8_short_j10000_budget1k` | **2.8006 µs** | `[2.7792 µs, 2.8248 µs]` |
| `stepped_book_sweep_affine_band_r12_3_s5_2_33_1e9_budget1k` | **5.6152 µs** | `[5.5971 µs, 5.6344 µs]` |
| `stepped_book_sweep_affine_band_r13_1_a8431_budget32` | **928.01 ns** | `[924.35 ns, 932.32 ns]` |
| `stepped_book_sweep_affine_band_r13_2_p8_77_1e4_gap2_budget1k` | **11.776 µs** | `[11.720 µs, 11.833 µs]` |
| `stepped_book_sweep_affine_band_r13_3_las_6_7_1e9_budget1k` | **4.7390 µs** | `[4.7205 µs, 4.7614 µs]` |
| `stepped_book_sweep_affine_band_q7_2599_budget1e6` | **5.0561 µs** | `[5.0413 µs, 5.0726 µs]` |
| `stepped_book_sweep_affine_band_q9_183_budget1e6` | **732.61 ns** | `[729.62 ns, 736.14 ns]` |
| `insurance_fund_set_earmark_4096` | **7.6646 ns** | `[7.2016 ns, 8.2584 ns]` |
| `insurance_fund_apply_draw_rolling_4096` | **40.126 ns** | `[39.893 ns, 40.376 ns]` |
| `insurance_fund_set_earmark_6144_load_075` | **6.7118 ns** | `[6.6693 ns, 6.7656 ns]` |
| `insurance_fund_apply_draw_rolling_6144_load_075` | **42.908 ns** | `[42.636 ns, 43.247 ns]` |
| `insurance_fund_set_earmark_49152_load_075` | **13.478 ns** | `[13.178 ns, 13.803 ns]` |
| `insurance_fund_apply_draw_rolling_49152_load_075` | **46.703 ns** | `[46.509 ns, 46.928 ns]` |
| `insurance_fund_set_earmark_786432_load_075` | **29.331 ns** | `[28.990 ns, 29.765 ns]` |
| `insurance_fund_apply_draw_rolling_786432_load_075` | **69.620 ns** | `[68.572 ns, 70.927 ns]` |
| `insurance_fund_consecutive_home_40k_set_release` | **11.409 ns** | `[11.382 ns, 11.440 ns]` |
| `insurance_fund_absent_honest_bucket_10k_overflow` | **8.5577 ns** | `[8.4416 ns, 8.6724 ns]` |
| `insurance_fund_present_overflow_10k` | **45.207 ns** | `[44.151 ns, 46.331 ns]` |
| `waterfall_long_interval_nonmonotone` | **490.98 ns** | `[488.32 ns, 493.72 ns]` |
| `waterfall_credited_collateral_10lvl` | **289.18 ns** | `[287.59 ns, 290.79 ns]` |
| `waterfall_credited_collateral_10lvl_distinct_prices` | **292.38 ns** | `[290.79 ns, 294.02 ns]` |
| `flat_full_flatten_64pos_nontrivial_margin` | **2.5107 µs** | `[2.4928 µs, 2.5306 µs]` |
| `flat_stepped_sweep_64pos_nontrivial_margin` | **2.7174 µs** | `[2.7010 µs, 2.7375 µs]` |
| `flat_pro_rata_64pos_nontrivial_margin` | **3.0333 µs** | `[2.9897 µs, 3.0818 µs]` |
| `maint_stepped_sweep_64pos_nontrivial_margin` | **55.125 µs** | `[52.775 µs, 58.297 µs]` |
| `maint_pro_rata_64pos_nontrivial_margin` | **10.284 µs** | `[10.006 µs, 10.629 µs]` |

### `ProRataPortfolio` Depth Snapshot & Prefix Scaling (`#85`, `#93`, `Apple M5 Max`, `--all-features`)

`ProRataPortfolio` snapshots `opposite_levels` once per unique `(instrument_id, side)` into `LiquidationScratch::pro_rata_levels_buf`, detects ordered depth (`is_price_ordered`), checks a 4-entry per-cursor `limit_cache` in `O(1)` (covering both `all_equal` and `alternating` row limits), and falls back to `partition_point` (`O(log L)`) on ordered misses (`distinct`) or `take_while` for unsorted books. For `R` rows on one instrument and `L` visible book levels (`size_of::<LiquidityLevel>() = 32` bytes), snapshot work and scratch occupancy stay `O(L)` instead of `O(R * L)`.

Reproduction:
```sh
cargo bench --all-features --bench throughput_bench -- pro_rata
cargo bench --all-features --bench core_bench -- pro_rata
```

| Benchmark | `R` | `L` | `throughput_bench` Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Mean (ns) | Throughput | Criterion Point Estimate | Criterion 95% CI | `pro_rata_levels_len()` | `pro_rata_levels_capacity()` | Snapshot Bytes (`len * 32`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|---:|
| `pro_rata_portfolio_flat_r1_l64` | 1 | 64 | 64 | 105.47 | 108.08 | 116.55 | 105.98 | 9.40 M ops/s | **91.289 ns** | `[91.004 ns, 91.590 ns]` | 64 | 64 | 2,048 |
| `pro_rata_portfolio_flat_r16_l64` | 16 | 64 | 16 | 653.62 | 658.88 | 666.62 | 654.18 | 1.53 M ops/s | **654.73 ns** | `[651.17 ns, 659.49 ns]` | 64 | 64 | 2,048 |
| `pro_rata_portfolio_flat_r128_l64` | 128 | 64 | 4 | 4958.25 | 5000.00 | 5156.25 | 4961.92 | 0.20 M ops/s | **4.9061 µs** | `[4.8975 µs, 4.9165 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l16` | 128 | 16 | 4 | 3843.75 | 3875.00 | 4041.50 | 3844.62 | 0.26 M ops/s | **3.9252 µs** | `[3.8514 µs, 4.0158 µs]` | 16 | 512 | 512 |
| `pro_rata_portfolio_flat_r128_l256` | 128 | 256 | 4 | 5104.25 | 5135.50 | 5291.75 | 5115.26 | 0.20 M ops/s | **5.0726 µs** | `[5.0669 µs, 5.0797 µs]` | 256 | 512 | 8,192 |
| `pro_rata_portfolio_maint_r128_l64` | 128 | 64 | 4 | 21250.00 | 21468.75 | 21666.75 | 21273.92 | 0.05 M ops/s | **21.240 µs** | `[21.216 µs, 21.267 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l64_all_equal` | 128 | 64 | 4 | 4937.50 | 4968.75 | 5114.50 | 4939.03 | 0.20 M ops/s | **4.9206 µs** | `[4.9177 µs, 4.9236 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l64_alternating` | 128 | 64 | 4 | 5031.25 | 5052.00 | 5093.75 | 5029.17 | 0.20 M ops/s | **5.0160 µs** | `[5.0119 µs, 5.0204 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l64_distinct` | 128 | 64 | 4 | 6448.00 | 6500.00 | 6635.50 | 6453.98 | 0.15 M ops/s | **6.3249 µs** | `[6.3093 µs, 6.3408 µs]` | 64 | 512 | 2,048 |
| `pro_rata_portfolio_flat_r128_l256_all_equal` | 128 | 256 | 4 | 5135.50 | 5270.75 | 5354.25 | 5158.52 | 0.19 M ops/s | **5.0814 µs** | `[5.0749 µs, 5.0893 µs]` | 256 | 512 | 8,192 |
| `pro_rata_portfolio_flat_r128_l256_alternating` | 128 | 256 | 4 | 5229.25 | 5385.50 | 5479.25 | 5249.43 | 0.19 M ops/s | **5.1735 µs** | `[5.1688 µs, 5.1782 µs]` | 256 | 512 | 8,192 |
| `pro_rata_portfolio_flat_r128_l256_distinct` | 128 | 256 | 4 | 6937.50 | 6979.25 | 7177.25 | 6942.24 | 0.14 M ops/s | **6.8094 µs** | `[6.7892 µs, 6.8309 µs]` | 256 | 512 | 8,192 |

### `CloseoutTarget::Flat` Zero-Margin-Valuation Comparison (`#139`, 64 Positions, `O(N^2)` Portfolio Margin Callback)

`FullFlatten`, `SteppedBookSweep { target: Flat }`, and `ProRataPortfolio { target: Flat }` skip both the initial `MarginModel::margin_for(positions)` valuation and `MarginModel::is_additive_per_position()`, making **0** margin-model calls across 64 positions under a quadratic `O(N^2)` `QuadraticPortfolioMarginModel`, vs `Maintenance` baselines that evaluate the portfolio margin model (`>= 1` `margin_for` call):

Reproduction:
```sh
cargo bench --all-features --bench throughput_bench -- 64pos_nontrivial_margin
cargo bench --all-features --bench core_bench -- 64pos_nontrivial_margin
```

| Benchmark | `margin_for` Calls | `throughput_bench` Batch | Batch p50 (ns) | Batch p95 (ns) | Batch p99 (ns) | Mean (ns) | Throughput | Criterion Point Estimate | Criterion 95% CI |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| `flat_full_flatten_64pos_nontrivial_margin` | 0 | 8 | 2432.25 | 2838.50 | 3125.00 | 2480.17 | 0.40 M ops/s | **2.5107 µs** | `[2.4928 µs, 2.5306 µs]` |
| `flat_stepped_sweep_64pos_nontrivial_margin` | 0 | 8 | 2630.25 | 3046.88 | 3296.88 | 2676.15 | 0.37 M ops/s | **2.7174 µs** | `[2.7010 µs, 2.7375 µs]` |
| `flat_pro_rata_64pos_nontrivial_margin` | 0 | 8 | 2630.12 | 2755.12 | 3312.50 | 2651.63 | 0.38 M ops/s | **3.0333 µs** | `[2.9897 µs, 3.0818 µs]` |
| `maint_stepped_sweep_64pos_nontrivial_margin` | >= 1 | 8 | 42479.12 | 44192.75 | 46932.25 | 42720.69 | 0.02 M ops/s | **55.125 µs** | `[52.775 µs, 58.297 µs]` |
| `maint_pro_rata_64pos_nontrivial_margin` | >= 1 | 8 | 8859.38 | 13593.75 | 20505.12 | 9780.96 | 0.10 M ops/s | **10.284 µs** | `[10.006 µs, 10.629 µs]` |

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
| `SteppedBookSweep` `AffineBand` fractional contracts (`R5-P3` / `R5-P4c` / `c4` / `c7` / `C8` / `C11` / `N8-1` / `R10-1 P1` / `R11-1 P1 short` / `Q1 short` / `R12-2 P8 short` / `R12-3 S5` / `R13-1 A-8431` / `R13-2 P8 77/1e4` / `R13-3 LAS 6/7` / `R14-1 Q7-2599` / `Q9 it=183`) | `R5-P3` 2M-lot dual-slope (`_affine_band_2m_fractional`, 1,022 lots, `3` evals): **`496.73 ns` (`513.95 ns` Criterion), `1.98 M plans/s`**; `R5-P4c` jitter scan (`_pos_slope_jitter_scan`, 1,367 lots): **`531.91 ns` (`555.52 ns` Criterion) at `budget=2,048` and `531.25 ns` (`548.07 ns` Criterion) at `budget=32`**; `c4` 10M-lot `1/1M` wide window: **`2.05 µs` (`2.07 µs` Criterion) at `budget=32` (`2,916,900` lots, `<= 1.15x` ref, never whole-level) and `5.52 µs` (`5.24 µs` Criterion) at `budget=1,024` (`2,632,600` exact)**; `c7` 1M-lot never-curing (`0` evals): **`343.09 ns` (`327.84 ns` Criterion), `2.92 M plans/s`**; `C8` favourable 20M-lot `1/1M` (`budget = 1e6`, `4,000,000` lots): **`3` evals, `479.17 ns` batch p50 (`493.02 ns` Criterion)**; `C11` favourable `1e9` `1/1M` (`budget = 1e6`, `4,000,000` lots): **`3` evals, `483.72 ns` batch p50 (`490.36 ns` Criterion)**; `R10-1` P1 gap-1 (`q = 111,142,857`, `1_000_000_007`, `budget = 1,000`, `1,000,000` exact lots): **`3` evals, `578.12 ns` batch p50 (`548.08 ns` Criterion)**; `R11-1` P1 short gap-1 (`q = -111,142,857`, `1_000_000_007`, `budget = 1,000`, exact `142,860` lots): **`5` evals, `1.06 µs` batch p50 (`1.14 µs` Criterion) vs `11.4 ms` over-close / `100 ms` exact prior**; `R11-1` Q1 short `1e9` (`q = -269,857,142,857`, `1_000_000_000_007`, `budget = 1,000`, exact `142,857,150` lots): **`4` evals, `1.07 µs` batch p50 (`1.10 µs` Criterion) vs `4.40 s` (`1M` evals) prior**; `R12-2` P8 short `j = 10,000` (`q = -264,570,000`, `1_000_000_007`, `budget = 1,000`, exact `141,430` lots): **`8` evals, `2.69 µs` batch p50 (`2.80 µs` Criterion)**; `R12-3` S5 `2/33` `1e9` (`q = -37,211,951,833`, `1_263_673_316_503`, `budget = 1,000`, exact `230,532` lots): **`7` evals, `5.88 µs` batch p50 (`5.62 µs` Criterion) vs `1.5–1.8 ms` (`1,777` evals) prior**; `R13-1` A-8431 (`q = 17,293`, `21_420_001`, `7/300`, `budget = 32`, exact `1,432` lots): **`5` evals, `970.70 ns` batch p50 (`928.01 ns` Criterion)**; `R13-2` P8 `77/1e4` `gap=2` (`q = -18,570,000`, `1_000_000_007`, `budget = 1,000`, `> 256` chunked exact `y`-lift, exact `1,998,577` lots): **`28` evals, `12.29 µs` batch p50 (`11.78 µs` Criterion) vs `3,201` evals / `1.58 ms` prior**; `R13-3` LAS `6/7` `1e9` (`q = 1,269,423,061`, `963_550_374_867`, `budget = 1,000`, exact `364,848,772` lots): **`5` evals, `4.68 µs` batch p50 (`4.74 µs` Criterion) vs `5,553` evals / `3.6 ms` prior**; `R14-1` `Q7-2599` (`q = -4,183`, `1_565`, `budget = 1e6`, short span, exact `1,815` lots): **`22` evals, `5.03 µs` batch p50 (`5.06 µs` Criterion)**; `R14-1` `Q9 it=183` (`q = -28,610`, `547`, `gap = 14`, `budget = 1e6`, exact `16,679` lots): **`5` evals, `709.64 ns` batch p50 (`732.61 ns` Criterion)** | **Meets all targets** across adverse/at-mark/favorable long and short levels with batched Euclid/inline-scan accounting (`16` Euclid ops/eval, `8` linear-scan lots/eval, `256`-entry scratch `euclid_queries_buf`, span/cost/room-aware `z`-lift escalation & resume re-evaluation, inline linear plateau scan, lazy `EuclidBlockState` in `LiquidationScratch`, lazy borrow span-doubling windows on both `(Favorable, false)` and `(Adverse, true)`, and `Favorable` wrap-skip) |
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
     - `stepped_book_sweep_affine_band_2m_fractional` asserts a `SingleLegStepCertificate::AffineBand` with `margin_slope_num > 0 && cash_slope_num < 0`, `TargetMet`, `1` intent (`1_022` lots at `9_953`), `projected_cash == 89`, `projected_collateral == 2_998_467`, and `evals_used <= 16` (`3` evals).
     - `stepped_book_sweep_affine_band_pos_slope_jitter_scan` (`max_search_evals = 2_048`) and `_budget32` (`max_search_evals = 32`) both assert `margin_slope_num > 0 && cash_slope_num > 0`, `TargetMet`, and `1` intent (`1_367` lots at `329`).
     - `stepped_book_sweep_affine_band_c4_1m_budget32` and `_budget1024` assert `TargetMet` (`(2_632_600..=3_027_490)` lots at `budget = 32` — `2_916_900` lots, `1.108x <= 1.15x` ref, never whole-level — and exact `2_632_600` lots at `budget = 1_024` on `992_681`); `stepped_book_sweep_affine_band_c7_1m_never_curing_budget32` asserts `PartialCloseout`, `1_000_000` lots on `992_681`, and `evals_used == 0`; `stepped_book_sweep_affine_band_c8_favorable_1m_budget1e6` and `_c11_favorable_1e9_1m_budget1e6` assert `TargetMet`, exact `4_000_000` lots, and `evals_used <= 16` (`3` evals each); `stepped_book_sweep_affine_band_n8_1_fractional_mark_scan` asserts `TargetMet`, exact `20_001` lots, and `evals_used <= 32` (`4` evals); `stepped_book_sweep_affine_band_r9_1_fractional_1e9_7_budget1e6` (`mark = 1_000_000_007, 1/1e6, qty = 20_000_000`) asserts `TargetMet`, exact `3_000_001` lots, and `evals_used <= 16` (`4` evals); `stepped_book_sweep_affine_band_n8_1_hoisted_adverse_scan` asserts `TargetMet`, exact `4_004` lots, and `evals_used <= 2_000` (`174` evals); `stepped_book_sweep_affine_band_r10_1_p1_gap1_budget1k` (`q = 111_142_857`, `mark = 1_000_000_007, 1/1e6`, `col = mm - 1`, `budget = 1_000`) asserts `TargetMet`, exact `1_000_000` lots, and `evals_used <= 64` (`3` evals); `stepped_book_sweep_affine_band_r11_1_p1_short_gap1_budget1k` (`q = -111_142_857`, `mark = 1_000_000_007, 1/1e6`, `ask = mark - 1`, `budget = 1_000`) asserts `TargetMet`, exact `142_860` lots, and `evals_used <= 64` (`7` evals); `stepped_book_sweep_affine_band_r11_1_q1_short_1e9_budget1k` (`q = -269_857_142_857`, `mark = 1_000_000_000_007, 1/1e9`, `ask = mark - 1`, `budget = 1_000`) asserts `TargetMet`, exact `142_857_150` lots, and `evals_used <= 64` (`7` evals); `stepped_book_sweep_affine_band_r12_2_p8_short_j10000_budget1k` (`q = -264_570_000`, `mark = 1_000_000_007, 1/1e6`, `ask = mark - 1`, `budget = 1,000`) asserts `TargetMet`, exact `141_430` lots, and `evals_used <= 64` (`8` evals); `stepped_book_sweep_affine_band_r12_3_s5_2_33_1e9_budget1k` (`q = -37_211_951_833`, `mark = 1_263_673_316_503, 1/1e9, 2/33`, `ask = mark - 1`, `budget = 1,000`) asserts `TargetMet`, exact `230_532` lots, and `evals_used <= 64` (`7` evals); `stepped_book_sweep_affine_band_r13_1_a8431_budget32` (`q = 17_293`, `mark = 21_420_001, 7/300`, `lot = 7, c_d = 30_000`, `budget = 32`) asserts `TargetMet`, exact `1_432` lots, and `evals_used <= 16` (`5` evals); `stepped_book_sweep_affine_band_r13_2_p8_77_1e4_gap2_budget1k` (`q = -18_570_000`, `mark = 1_000_000_007, 77/10_000`, `gap = 2`, `budget = 1,000`) asserts `TargetMet`, exact `1_998_577` lots, and `evals_used <= 64` (`28` evals); `stepped_book_sweep_affine_band_r13_3_las_6_7_1e9_budget1k` (`q = 1_269_423_061`, `mark = 963_550_374_867, 6/7`, `c_d = 1e9`, `budget = 1,000`) asserts `TargetMet`, exact `364_848_772` lots, and `evals_used <= 32` (`5` evals); `stepped_book_sweep_affine_band_q7_2599_budget1e6` (`q = -4_183`, `mark = 1_565, 27/10_000, c_d = 10_007`, `budget = 1e6`) asserts `TargetMet`, exact `1_815` lots, and `evals_used <= 32` (`22` evals); `stepped_book_sweep_affine_band_q9_183_budget1e6` (`q = -28_610`, `mark = 547, 77/1_000_000, c_d = 10_007`, `budget = 1e6`) asserts `TargetMet`, exact `16_679` lots, and `evals_used <= 32` (`5` evals).
     - `insurance_fund_set_earmark_*` and `insurance_fund_apply_draw_rolling_*` assert active earmarks, free balance, and `drawn == 1` across `E = 4,096` (`0.50` load), `E = 6,144` (`0.75` load), `E = 49,152` (`0.75` load), and `E = 786,432` (`0.75` load, `1,048,576` slots); `insurance_fund_consecutive_home_40k_set_release` asserts `hash_seed() == 0`, live consecutive-run earmark preservation, and `set_earmark`/`release_earmark` round-trip; `insurance_fund_absent_honest_bucket_10k_overflow` / `insurance_fund_present_overflow_10k` assert `0` on `4,096` non-colliding absent IDs and `42` on spilled `OverflowTree` keys.
     - `waterfall_long_interval_nonmonotone` asserts `intents_emitted == 1` and `net_collateral_gain == 3`; `waterfall_credited_collateral_10lvl` and `waterfall_credited_collateral_10lvl_distinct_prices` assert `level_proceeds` crossing (`0` at `4,998` lots, `1` at `4,999` lots), `intents_emitted == 0`, and `net_collateral_gain == 0`.
     - `cascade_simulator_500_accounts` asserts `accounts_liquidated == 275` and `rounds_to_converge == 3`; `cascade_simulator_multi_round_1000_accounts` asserts `accounts_liquidated == 500` and `rounds_to_converge == 501`; `cascade_full_replenish_deep_then_shallow_*` assert `accounts_liquidated == 201` and `rounds_to_converge == 202`; `cascade_interior_zero_levels_{0,10000}` assert `accounts_liquidated == 200` and `rounds_to_converge == 201`.
3. **Key algorithmic complexity & Wave-1 optimizations present at `9b32acb`**:
   - **Generalized Euclidean plateau solver (`e_mod_cd != 0`), budget-monotone shrink bisection, reserved upper-window sampling, & hoisted `AffineBreakContext` (`#76`, `#43`, `#94`, `#95`, `#96`, `#100`, `#101`, `#103`)**: `PerPositionLinearModel` provides additive running margin tracking, position-indexed `SingleLegCloseAtIndex` hooks (including blanket `&M` / `Box<M>` delegation), `exact_single_leg_cure_bounds` (returning `None` immediately for provably never-curing levels such as `c7` in `0` evals), `supports_next_margin_drop() -> true`, `next_margin_drop_k`, and `single_leg_linear_margin_rate`. `solve_affine_band_level` probes `k0` / `k_cert` up front, runs budget-monotone Phase 1 walk + Phase 2 reserved shrink-only bisection (`shrink_reserve` bounded by `rem / 2` and `O(log span)`, skipping `mid <= k_reached` in `0` evals) when a verified cure exists (`c4` budget-32 drops to `2_916_900` = `1.108x` ref), reserves up to `8` upper-window dyadic samples when `best_verified_k.is_none()` and `upper == close_cap` (`#76` `R9-3`, curing `C1w iter 4716` across all budgets without false `TargetMet` on never-curing levels), hoists per-level PnL/margin constants into `AffineBreakContext` (`#101`, skipping `next_margin_drop_k` when `margin_drop_per_lot >= 1` for **`~28.7 ns/eval`** (`35.4 µs / 1,233` evals) on non-Euclid adverse `n8_1_hoisted_adverse_scan`), and generalizes the `O(log D)` Euclidean modular-range solver (`min_k_with_mod_in_range` modulo `c_d * d_raw`) to fractional marks (`e_mod_cd != 0`, cutting both `N8-1` and `R9-1` `1_000_000_007` to **`4` evals / `608–623 ns`**, a **`>370x`–`25,000x`** speedup over lot-by-lot walking). Models where `supports_next_margin_drop()` is `false` step `k + 1` on margin without unsound pruning. `BoundedStep` continues to skip provably non-increasing gapped levels with `0` search evals (**1.89–1.91 µs**).
   - **R14–R20 closeout hardening (`#76`, `#103`, `#105`, `#106`, `#107`, `#108`, `#110`, `#111`, `#112`, `#114`, `#115`, `#116`, `#119`, `#120`, `#122`, `#123`, `#124`)**: `LiquidationScratch::default()` and `LiquidationScratch::with_capacity` pre-allocate both the 192-frame `euclid_frames_buf` and the 256-entry `euclid_queries_buf` (`0` heap allocations even on cold `Default` Euclid calls, `#112`, `#116`) and host the single lazy `EuclidBlockState` slot (`#124`, resetting only `euclid_state.valid = false` per level and keeping short-call scalars in registers instead of copying a 160 B struct inside `AffineBreakContext`); `min_k_with_mod_in_range` enforces `reserve_exact(192)` after `clear()`; `exact_next_cure_in_pnl_block_with_state` uses eager exact `y`-lift only when `total_exact_entries <= 32`, adds an `O(1)` `req_min(block_end) + fee_min(k + 1) > target_u` block-skip prune (`total_exact_entries > 32`) and an inline linear plateau scan (`LINEAR_SCAN_PER_EVAL = 8` via `plateau_k_cures_eval`) for short spans (`<= 64` lots or `remaining_span <= rem_entries`), enforces span/cost/room-aware `z`-lift -> exact `y`-lift escalation (`z_rejects >= (total_exact_entries / 32).max(4)`, `remaining_span > total_exact_entries * 2`, and `rem_room >= all_y_evals` — `#122`), re-evaluates remaining span and eval room on resumed `EuclidBlockState` and chunk boundaries (switching to inline linear scan when cheap, de-escalating back to `z`-lift when `rem_room < rem_y_evals`, or pausing without burning room — `#123`), applies lazy geometric span-doubling windows and wrap-skip to both `(Favorable, false)` and `(Adverse, true)` (`R13-3` LAS `6/7` `c_d = 1e9`: `5` evals / `4.7 µs`), returns `Exact(k_pnl)` on empty `n_specs == 0` / `n_queries == 0` block filters (`#114`), and batches work accounting (`EUCLID_OPS_PER_EVAL = 16`, `LINEAR_SCAN_PER_EVAL = 8`, bounded by `eval_limit` — `#110`, `#115`); `advance_or_prune_affine_k` adds a batched `U256` inline scan (`8` lots/eval) when `mm_drop_per_lot_ge_one` (`#105`); `solve_affine_band_level` guards the lower bound of `next_margin_drop_k` in both bisections (`#111`) and uses non-decreasing `(rem / 4).min(8)` sampling + walk resumption (`#76`, `#105`); and `MarginOnlyMonotone` probes `estimate_linear_tiers_min_k` (or `1`) before bisection (`#108`).
   - **2-choice 8-slot bucket `InsuranceFund` with per-bucket `overflow_count` gating (`#44`, `#88`)**: Replaces Robin Hood probing and backward-shift deletion with 2-choice fixed-size 8-slot buckets (`O(1)` worst-case primary lookup and in-bucket swap-remove, zero inter-bucket displacement chains, zero full-table rehashes) plus an arena-backed AVL `OverflowTree` (`O(log K)` per-bucket overflow descent gated strictly on `b1.overflow_count > 0`). Consecutive-home 40,000-ID head churn stays `O(1)` at **11.11–11.82 ns**, absent lookups on non-colliding buckets skip the `10,000`-node `OverflowTree` completely in **7.40–10.29 ns** (`O(1)`) vs **50.23–55.34 ns** (`O(log K)`) for present overflow keys, and load-`0.75` rolling `apply_draw` + `set_earmark` improves to **43.91–67.55 ns** batch p50 (`44.99–73.56 ns` Criterion) up to `1,048,576` primary slots.
   - **Exact `O(log D)` Stage-2 waterfall & monotone price-bound cache**: `plan_collateral_waterfall` uses an `O(log D)` Euclidean first-crossing solver (**498–501 ns** on a 10M-lot non-monotone interval) and caches per-asset `(best_no_pos_col_price_ticks, no_pos_col_max_k)` bounds across both identical-price (**291–296 ns**) and distinct descending-price (**299–300 ns**) thin levels.
   - **Geometric chunk ADL selection & compact ranking keys**: `plan_adl_with_scratch` precomputes compact `(tier, num, den, account_id)` keys and expands selection with geometric chunk doubling (`plan_adl_1000_all_needed`: **51.73–53.81 µs**).
   - **Cascade up-front zero-level drop & cursor pruning (`#79`, `#90`)**: `U256::div_rem_u256` uses normalized Knuth Algorithm D for 2–4 limb divisors, and `simulate_cascade` drops all `qty_lots == 0` levels once up front while preserving unfiltered `last()` fallback prices, keeping per-round `consume_depth` **`O(1)`** across any leading or interior zero-quantity levels (`4.92 µs` at `Z = 0` vs `7.17 µs` at `Z = 10,000` over 200 rounds) alongside sorted trigger cursors, extreme-mark dust pruning, and sorted tight-threshold band queues (**10.90–10.92 µs** for 500 accounts / 3 rounds; **24.38–25.30 µs** for 1,000 accounts / 501 rounds; **7.50–7.65 µs** and **31.78–33.92 µs** for deep-then-shallow `replenishment_rate = 1.0`).
