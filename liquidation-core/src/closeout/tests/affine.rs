use super::super::affine::*;
use super::super::*;
use crate::math::mul_div_i128;
use crate::scratch::{EuclidBlockState, EuclidQueryEntry, LiquidationScratch};
use crate::types::PositionSnapshot;

#[test]
fn min_k_with_mod_in_range_matches_brute_force_exhaustively() {
    let mut frames = Vec::with_capacity(192);
    for modulus in 1_u128..=29 {
        for step in [0_u128, 1, 2, 3, 5, 7, 11, 13, modulus, modulus + 4] {
            for k_lo in [1_u64, 2, 7, 19] {
                for span in [0_u64, 1, 5, 17, 40] {
                    let k_hi = k_lo + span;
                    for lo_r in 0..modulus {
                        for hi_r in lo_r..modulus {
                            let got = min_k_with_mod_in_range(
                                k_lo,
                                k_hi,
                                step,
                                modulus,
                                lo_r,
                                hi_r,
                                &mut frames,
                            );
                            let expected = (k_lo..=k_hi).find(|&k| {
                                let r = (u128::from(k) * step) % modulus;
                                lo_r <= r && r <= hi_r
                            });
                            assert_eq!(
                                got, expected,
                                "m={modulus} s={step} [{k_lo}..={k_hi}] [{lo_r}..={hi_r}]"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn min_k_with_mod_in_range_large_u128_modulus_no_overflow() {
    // Large modulus > 2^64, ensures no u128 multiplication overflow in t1*S or unwinding.
    let modulus = 1_000_000_000_000_000_000_007_u128; // > 2^66
    let step = 314_159_265_358_979_323_846_u128;
    let k_lo = 1_u64;
    let k_hi = 10_000_000_u64;
    // Target around a known k = 123_456
    let k_target = 123_456_u64;
    let rem = U256::mul_u128(u128::from(k_target), step)
        .div_rem_u128(modulus)
        .unwrap()
        .1;
    let mut frames = Vec::with_capacity(192);
    let got = min_k_with_mod_in_range(
        k_lo,
        k_hi,
        step,
        modulus,
        rem.saturating_sub(5),
        (rem + 5).min(modulus - 1),
        &mut frames,
    );
    assert!(got.is_some());
    let k_found = got.unwrap();
    assert!(k_found <= k_target);
    let r_found = U256::mul_u128(u128::from(k_found), step)
        .div_rem_u128(modulus)
        .unwrap()
        .1;
    assert!(r_found >= rem.saturating_sub(5) && r_found <= (rem + 5).min(modulus - 1));
}

#[test]
fn exact_next_cure_in_pnl_block_matches_brute_force_across_cases() {
    for is_sell in [true, false] {
        for (r_n, r_d, f_n, f_d) in [
            (27_u128, 10_000_u128, 27_i128, 10_000_i128),
            (1, 100, 1, 100),
            (1, 7, 1, 7),
            (1, 10, 2, 10),
            (1, 8, 3, 16),
        ] {
            for e_q in [1_u128, 3, 10, 100] {
                for (a, c_d) in [(1_u128, 100_u128), (7, 100), (1, 1_000)] {
                    let q = 350_u64;
                    let mark = e_q * c_d;
                    let dp = a; // lot_size = 1, contract_num = 1, contract_den = c_d
                    if !is_sell && dp >= mark {
                        continue;
                    }
                    let price_ticks = if is_sell { mark + dp } else { mark - dp };
                    let pos = PositionSnapshot {
                        instrument_id: 1,
                        quantity_lots: if is_sell { q as i64 } else { -(q as i64) },
                        mark_price_ticks: mark,
                        index_price_ticks: mark,
                        tick_size: 1,
                        contract_num: 1,
                        contract_den: c_d as i128,
                        lot_size: 1,
                        initial_margin: 0,
                        maintenance_margin: 0,
                        estimated_cash_release_per_lot: 0,
                        delta_notional: 0,
                        estimated_slippage_bps: 0,
                    };
                    let req_fn = |kp: u64| -> i128 {
                        let rem = i128::from(q - kp);
                        let notional =
                            mul_div_i128(rem, mark as i128, c_d as i128, RoundingMode::Up).unwrap();
                        mul_div_i128(notional, r_n as i128, r_d as i128, RoundingMode::Up).unwrap()
                    };
                    let fee_fn = |kp: u64| -> i128 {
                        let eg = mul_div_i128(
                            i128::from(kp),
                            price_ticks as i128,
                            c_d as i128,
                            RoundingMode::TowardZero,
                        )
                        .unwrap();
                        mul_div_i128(eg, f_n, f_d, RoundingMode::Up).unwrap()
                    };
                    let pnl_fn = |kp: u64| -> i128 {
                        mul_div_i128(i128::from(kp), dp as i128, c_d as i128, RoundingMode::Floor)
                            .unwrap()
                    };

                    let k = 1_u64;
                    let c_pnl = pnl_fn(k);
                    let k_pnl = ((k + 1)..=q).find(|&kp| pnl_fn(kp) > c_pnl);
                    let block_end = k_pnl.map_or(q, |kp| kp - 1);
                    if block_end <= k {
                        continue;
                    }
                    let req0 = req_fn(0);
                    for gap in [0_i128, 1, 2, 3, 4] {
                        let proj_col = req0 - gap;
                        let got = exact_next_cure_in_pnl_block(
                            &pos,
                            k,
                            block_end,
                            k_pnl,
                            U256::from_u128(e_q * c_d),
                            a,
                            c_d,
                            r_n,
                            r_d,
                            f_n,
                            f_d,
                            proj_col,
                            0,
                        );
                        if let Some(got_opt) = got {
                            let expected_in_block = ((k + 1)..=block_end)
                                .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= req_fn(kp));
                            assert_eq!(
                                got_opt,
                                expected_in_block.or(k_pnl),
                                "sell={is_sell} r={r_n}/{r_d} f={f_n}/{f_d} eq={e_q} a={a}/{c_d} gap={gap}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn exact_next_cure_in_pnl_block_fractional_mark_differential_fuzz() {
    let mut rng_state = 0x9E09_1337_CAFE_0001_u64;
    let mut next_u64 = || -> u64 {
        let mut x = rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        rng_state = x;
        x
    };

    let mut exact_checked = 0_u64;
    let mut lower_bound_checked = 0_u64;
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);
    for _ in 0..40_000 {
        let is_sell = next_u64() % 2 == 0;
        let rates = [
            (27_u128, 10_000_u128),
            (1, 100),
            (1, 7),
            (3, 16),
            (5, 10_000),
            (1, 3),
            (13, 1_000),
        ];
        let (f_n, f_d) = rates[(next_u64() % rates.len() as u64) as usize];
        let (r_n, r_d) = if next_u64() % 4 != 0 {
            let mult = [1_u128, 2, 3, 5][(next_u64() % 4) as usize];
            (f_n * mult, f_d * mult)
        } else {
            let mult = [2_u128, 10, 50][(next_u64() % 3) as usize];
            let rn = (f_n * mult).saturating_sub(1 + (next_u64() % 3) as u128);
            if rn == 0 {
                continue;
            }
            (rn, f_d * mult)
        };

        let c_d = [3_u128, 7, 10, 97, 100, 1_000, 10_007][(next_u64() % 7) as usize];
        let lot_size = [1_u64, 3, 7][(next_u64() % 3) as usize];
        let c_n = [1_u128, 2, 3][(next_u64() % 3) as usize];
        let max_dp = (c_d / (u128::from(lot_size) * c_n)).max(1);
        let dp = 1 + (next_u64() as u128 % max_dp);
        let a = u128::from(lot_size) * c_n * dp;
        if a >= c_d {
            continue;
        }
        let e_rem = 1 + (next_u64() as u128 % (c_d - 1));
        let mark_base = [0_u128, 1, 5, 100, 1_000][(next_u64() % 5) as usize] * c_d;
        let mark = mark_base + e_rem;
        if !is_sell && dp >= mark {
            continue;
        }
        let price_ticks = if is_sell { mark + dp } else { mark - dp };
        let e_u256 = U256::mul_u128(u128::from(lot_size) * c_n, mark);
        if e_u256.div_rem_u128(c_d).unwrap().1 == 0 {
            continue;
        }

        let q = 3 + (next_u64() % 2_000);
        let k = 1 + (next_u64() % (q - 1));
        let pnl_fn = |kp: u64| -> i128 {
            mul_div_i128(
                i128::from(kp) * i128::from(lot_size) * c_n as i128,
                dp as i128,
                c_d as i128,
                RoundingMode::Floor,
            )
            .unwrap()
        };
        let c_pnl = pnl_fn(k);
        let k_pnl = ((k + 1)..=q).find(|&kp| pnl_fn(kp) > c_pnl);
        let block_end = k_pnl.map_or(q, |kp| kp - 1);
        if block_end <= k {
            continue;
        }

        let req_fn = |kp: u64| -> i128 {
            let rem = i128::from(q - kp);
            let notional = mul_div_i128(
                rem * i128::from(lot_size) * c_n as i128,
                mark as i128,
                c_d as i128,
                RoundingMode::Up,
            )
            .unwrap();
            mul_div_i128(notional, r_n as i128, r_d as i128, RoundingMode::Up).unwrap()
        };
        let fee_fn = |kp: u64| -> i128 {
            let eg = mul_div_i128(
                i128::from(kp) * i128::from(lot_size) * c_n as i128,
                price_ticks as i128,
                c_d as i128,
                RoundingMode::TowardZero,
            )
            .unwrap();
            mul_div_i128(eg, f_n as i128, f_d as i128, RoundingMode::Up).unwrap()
        };
        let tot_fn = |kp: u64| -> i128 { req_fn(kp) + fee_fn(kp) - pnl_fn(kp) };
        let probe_kp = k + 1 + (next_u64() % (block_end - k));
        let base_other_req = (next_u64() % 50) as i128;
        let proj_col = tot_fn(probe_kp) + (next_u64() % 7) as i128 - 3 + base_other_req;
        if proj_col + pnl_fn(k) - fee_fn(k) >= base_other_req + req_fn(k) {
            continue;
        }

        let pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: if is_sell { q as i64 } else { -(q as i64) },
            mark_price_ticks: mark,
            index_price_ticks: mark,
            tick_size: 1,
            contract_num: c_n as i128,
            contract_den: c_d as i128,
            lot_size,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };

        let expected_in_block = ((k + 1)..=block_end)
            .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= base_other_req + req_fn(kp));
        let expected = expected_in_block.or(k_pnl);

        let mut evals_used = 0_u32;
        match exact_next_cure_in_pnl_block_inner(
            &pos,
            k,
            block_end,
            k_pnl,
            e_u256,
            PnlDirection::Favorable,
            U256::from_u128(a),
            c_d,
            r_n,
            r_d,
            f_n as i128,
            f_d as i128,
            proj_col,
            base_other_req,
            &mut evals_used,
            u32::MAX,
            &mut frames,
            &mut queries,
        ) {
            EuclidBlockStep::Exact(got_opt) => {
                assert_eq!(
                    got_opt, expected,
                    "sell={is_sell} r={r_n}/{r_d} f={f_n}/{f_d} mark={mark} a={a}/{c_d} q={q} k={k}"
                );
                exact_checked += 1;
            }
            EuclidBlockStep::LowerBound(next_k) | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                assert!(next_k > k && next_k <= block_end);
                if let Some(exp_k) = expected {
                    assert!(next_k <= exp_k, "LowerBound {next_k} skipped cure {exp_k}");
                }
                lower_bound_checked += 1;
            }
            EuclidBlockStep::Unsupported => {}
        }
    }
    assert!(exact_checked >= 5_000, "exact_checked={exact_checked}");
    let _ = lower_bound_checked;
}

#[test]
fn exact_next_cure_in_pnl_block_favorable_atmark_adverse_differential_fuzz() {
    let mut rng_state = 0x9E10_4242_BEEF_0007_u64;
    let mut next_u64 = || -> u64 {
        let mut x = rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        rng_state = x;
        x
    };

    let mut checked_by_dir = [0_u64; 3];
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);
    for _ in 0..75_000 {
        let dir_idx = (next_u64() % 3) as usize;
        let dir = match dir_idx {
            0 => PnlDirection::Favorable,
            1 => PnlDirection::AtMark,
            _ => PnlDirection::Adverse,
        };
        let is_sell = next_u64() % 2 == 0;
        let rates = [
            (27_u128, 10_000_u128),
            (1, 100),
            (1, 7),
            (3, 16),
            (5, 10_000),
            (1, 3),
            (7, 300),
        ];
        let (f_n, f_d) = rates[(next_u64() % rates.len() as u64) as usize];
        let (r_n, r_d) = if next_u64() % 4 != 0 {
            let mult = [1_u128, 2, 3][(next_u64() % 3) as usize];
            (f_n * mult, f_d * mult)
        } else {
            let mult = [2_u128, 10][(next_u64() % 2) as usize];
            let rn = (f_n * mult).saturating_sub(1 + (next_u64() % 2) as u128);
            if rn == 0 {
                continue;
            }
            (rn, f_d * mult)
        };

        let c_d = [3_u128, 7, 10, 97, 100, 1_000, 10_007][(next_u64() % 7) as usize];
        let lot_size = [1_u64, 3, 7][(next_u64() % 3) as usize];
        let c_n = [1_u128, 2, 3][(next_u64() % 3) as usize];
        let dp = if dir == PnlDirection::AtMark {
            0_u128
        } else {
            let max_dp = (c_d / (u128::from(lot_size) * c_n)).max(1);
            1 + (next_u64() as u128 % max_dp)
        };
        let a = u128::from(lot_size) * c_n * dp;
        if dir != PnlDirection::AtMark && a >= c_d {
            continue;
        }
        let e_rem = if next_u64() % 5 == 0 {
            0
        } else {
            1 + (next_u64() as u128 % (c_d - 1))
        };
        let mark_base = [1_u128, 5, 100, 1_000][(next_u64() % 4) as usize] * c_d;
        let mark = mark_base + e_rem;
        let price_ticks = match dir {
            PnlDirection::AtMark => mark,
            PnlDirection::Favorable => {
                if is_sell {
                    mark + dp
                } else {
                    if dp >= mark {
                        continue;
                    }
                    mark - dp
                }
            }
            PnlDirection::Adverse => {
                if is_sell {
                    if dp >= mark {
                        continue;
                    }
                    mark - dp
                } else {
                    mark + dp
                }
            }
        };
        let e_u256 = U256::mul_u128(u128::from(lot_size) * c_n, mark);

        let q = 3 + (next_u64() % 1_000);
        let k = 1 + (next_u64() % (q - 1));
        let signed_diff = if dir == PnlDirection::Adverse {
            -(dp as i128)
        } else {
            dp as i128
        };
        let pnl_fn = |kp: u64| -> i128 {
            mul_div_i128(
                i128::from(kp) * i128::from(lot_size) * c_n as i128,
                signed_diff,
                c_d as i128,
                RoundingMode::Floor,
            )
            .unwrap()
        };
        let (block_end, k_pnl) = match dir {
            PnlDirection::AtMark => (q, None),
            PnlDirection::Favorable => {
                let c_p = pnl_fn(k);
                let kp_next = ((k + 1)..=q).find(|&kp| pnl_fn(kp) > c_p);
                (kp_next.map_or(q, |kp| kp - 1), kp_next)
            }
            PnlDirection::Adverse => {
                let c_p = pnl_fn(k + 1);
                let kp_next = ((k + 1)..=q).find(|&kp| pnl_fn(kp) < c_p);
                (kp_next.map_or(q, |kp| kp - 1), kp_next)
            }
        };
        if block_end <= k {
            continue;
        }

        let req_fn = |kp: u64| -> i128 {
            let rem = i128::from(q - kp);
            let notional = mul_div_i128(
                rem * i128::from(lot_size) * c_n as i128,
                mark as i128,
                c_d as i128,
                RoundingMode::Up,
            )
            .unwrap();
            mul_div_i128(notional, r_n as i128, r_d as i128, RoundingMode::Up).unwrap()
        };
        let fee_fn = |kp: u64| -> i128 {
            let eg = mul_div_i128(
                i128::from(kp) * i128::from(lot_size) * c_n as i128,
                price_ticks as i128,
                c_d as i128,
                RoundingMode::TowardZero,
            )
            .unwrap();
            mul_div_i128(eg, f_n as i128, f_d as i128, RoundingMode::Up).unwrap()
        };
        let tot_fn = |kp: u64| -> i128 { req_fn(kp) + fee_fn(kp) - pnl_fn(kp) };
        let probe_kp = k + 1 + (next_u64() % (block_end - k));
        let base_other_req = (next_u64() % 50) as i128;
        let proj_col = tot_fn(probe_kp) + (next_u64() % 7) as i128 - 3 + base_other_req;
        if proj_col + pnl_fn(k) - fee_fn(k) >= base_other_req + req_fn(k) {
            continue;
        }

        let pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: if is_sell { q as i64 } else { -(q as i64) },
            mark_price_ticks: mark,
            index_price_ticks: mark,
            tick_size: 1,
            contract_num: c_n as i128,
            contract_den: c_d as i128,
            lot_size,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };

        let expected_in_block = ((k + 1)..=block_end)
            .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= base_other_req + req_fn(kp));
        let expected_level = ((k + 1)..=q)
            .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= base_other_req + req_fn(kp));

        let mut evals_used = 0_u32;
        match exact_next_cure_in_pnl_block_inner(
            &pos,
            k,
            block_end,
            k_pnl,
            e_u256,
            dir,
            U256::from_u128(a),
            c_d,
            r_n,
            r_d,
            f_n as i128,
            f_d as i128,
            proj_col,
            base_other_req,
            &mut evals_used,
            u32::MAX,
            &mut frames,
            &mut queries,
        ) {
            EuclidBlockStep::Exact(got_opt) => {
                match got_opt {
                    None => {
                        assert_eq!(
                            expected_level, None,
                            "dir={dir_idx} sell={is_sell} Exact(None) skipped level cure {expected_level:?}"
                        );
                    }
                    Some(got_k) => {
                        if let Some(exp_b) = expected_in_block {
                            assert_eq!(
                                got_k, exp_b,
                                "dir={dir_idx} sell={is_sell} mismatch in block"
                            );
                        } else {
                            let valid_endpoint_jump = dir == PnlDirection::Adverse
                                && !is_sell
                                && e_u256.div_rem_u128(c_d).unwrap().1 == 0
                                && got_k == block_end;
                            assert!(
                                (got_k > block_end || valid_endpoint_jump)
                                    && got_k <= expected_level.unwrap_or(q),
                                "dir={dir_idx} sell={is_sell} jumped past cure: got={got_k} block_end={block_end} exp={expected_level:?}"
                            );
                        }
                    }
                }
                checked_by_dir[dir_idx] += 1;
            }
            EuclidBlockStep::LowerBound(next_k) | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                assert!(next_k > k && next_k <= block_end);
                if let Some(exp_k) = expected_level {
                    assert!(next_k <= exp_k, "LowerBound {next_k} skipped cure {exp_k}");
                }
            }
            EuclidBlockStep::Unsupported => {}
        }
    }
    assert!(
        checked_by_dir[0] >= 3_000 && checked_by_dir[1] >= 3_000 && checked_by_dir[2] >= 3_000,
        "checked_by_dir={checked_by_dir:?}"
    );
}

#[test]
fn mod_inv_u128_exhaustive_and_large_modulus() {
    assert_eq!(mod_inv_u128(1, 0), None);
    assert_eq!(mod_inv_u128(5, 1), Some(0));
    assert_eq!(mod_inv_u128(6, 9), None);
    for m in 2_u128..=40 {
        for a in 0..=m * 2 {
            let g = gcd_u128(a, m);
            let inv = mod_inv_u128(a, m);
            if g == 1 {
                let x = inv.expect("coprime must have inverse");
                assert!(x < m);
                assert_eq!((a * x) % m, 1, "a={a} m={m} x={x}");
            } else {
                assert_eq!(inv, None, "non-coprime a={a} m={m}");
            }
        }
    }
    // Large u128 modulus (> 2^66) without overflow.
    let m_big = 1_000_000_000_000_000_000_007_u128;
    let a_big = 27_000_000_000_000_000_001_u128;
    let inv = mod_inv_u128(a_big, m_big).unwrap();
    let (_, check) = U256::mul_u128(a_big, inv).div_rem_u128(m_big).unwrap();
    assert_eq!(check, 1);
}

#[test]
fn issue_112_default_scratch_and_small_frame_buffer_capacity() {
    let default_scratch = LiquidationScratch::default();
    assert!(default_scratch.euclid_frames_buf.capacity() >= 192);
    assert!(default_scratch.euclid_queries_buf.capacity() >= 256);

    let with_cap_scratch = LiquidationScratch::with_capacity(4, 16, 4);
    assert!(with_cap_scratch.euclid_frames_buf.capacity() >= 192);
    assert!(with_cap_scratch.euclid_queries_buf.capacity() >= 256);

    let mut small_frames = Vec::with_capacity(4);
    assert_eq!(small_frames.capacity(), 4);
    let hit = min_k_with_mod_in_range(1, 500_000, 7, 1_000_003, 1, 2, &mut small_frames);
    assert_eq!(hit, Some(428_573));
    assert!(
        small_frames.capacity() >= 192,
        "cap={}",
        small_frames.capacity()
    );
}

#[test]
fn issue_115_borrow_span_doubling_and_tight_adverse_rem_neg() {
    use crate::traits::{LinearInstrumentRates, PerPositionLinearModel};

    // 1. Favorable short buy c_d = 1e9 (s5 2/33): resolves exact 230_532 in <= 8 evals
    //    and grows a small euclid_queries buffer to capacity >= 256.
    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 4,
            mm_rate_num: 2,
            rate_den: 33,
        },
    )
    .unwrap();
    let mut pos = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: -37_211_951_833,
        mark_price_ticks: 1_263_673_316_503,
        index_price_ticks: 1_263_673_316_503,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (im, mm) = model.position_margin(&pos).unwrap();
    pos.initial_margin = im;
    pos.maintenance_margin = mm;
    let mut evals_used = 0_u32;
    let mut frames = Vec::with_capacity(192);
    let mut small_queries = Vec::with_capacity(4);
    let step = exact_next_cure_in_pnl_block_inner(
        &pos,
        1,
        999_999_999,
        Some(1_000_000_000),
        U256::from_u128(1_263_673_316_503),
        PnlDirection::Favorable,
        U256::from_u128(1),
        1_000_000_000,
        2,
        33,
        2,
        33,
        mm - 1,
        0,
        &mut evals_used,
        64,
        &mut frames,
        &mut small_queries,
    );
    assert!(matches!(step, EuclidBlockStep::Exact(Some(230_532))));
    assert!(evals_used <= 8, "evals_used={evals_used}");
    assert!(small_queries.capacity() >= 256);

    // 2. Adverse short buy with tight rem_neg_eff (c_adv * c_d - eff_lo * a) across c_d = 1e6.
    let m_1_3 = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 2,
            mm_rate_num: 1,
            rate_den: 3,
        },
    )
    .unwrap();
    let mut pos_adv = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: -1_000_000,
        mark_price_ticks: 1_000_003,
        index_price_ticks: 1_000_003,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (im_a, mm_a) = m_1_3.position_margin(&pos_adv).unwrap();
    pos_adv.initial_margin = im_a;
    pos_adv.maintenance_margin = mm_a;
    let mut adv_evals = 0_u32;
    let adv_step = exact_next_cure_in_pnl_block_inner(
        &pos_adv,
        500_000,
        999_999,
        Some(1_000_000),
        U256::from_u128(1_000_003),
        PnlDirection::Adverse,
        U256::from_u128(1),
        1_000_000,
        1,
        3,
        1,
        3,
        mm_a - 1,
        0,
        &mut adv_evals,
        64,
        &mut frames,
        &mut small_queries,
    );
    assert!(matches!(adv_step, EuclidBlockStep::Exact(_)));
    assert!(adv_evals <= 8, "adv_evals={adv_evals}");
}

#[test]
fn issue_114_adverse_high_rate_n_specs_zero_advances_to_k_pnl() {
    let pos = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 2_121,
        mark_price_ticks: 1_159,
        index_price_ticks: 1_159,
        tick_size: 1,
        contract_num: 1,
        contract_den: 997,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let mut evals_used = 0_u32;
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);
    let step = exact_next_cure_in_pnl_block_inner(
        &pos,
        1_342,
        1_343,
        Some(1_344),
        U256::from_u128(1_159),
        PnlDirection::Adverse,
        U256::from_u128(888),
        997,
        9,
        10,
        9,
        10,
        2_369,
        30,
        &mut evals_used,
        u32::MAX,
        &mut frames,
        &mut queries,
    );
    assert!(matches!(step, EuclidBlockStep::Exact(Some(1_344))));
}

#[test]
fn exact_next_cure_in_pnl_block_adverse_high_equal_rates_differential_fuzz() {
    let mut rng_state = 0x1140_C0DE_5EED_CAFE_u64;
    let mut next_u64 = || -> u64 {
        let mut x = rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        rng_state = x;
        x
    };

    let rates = [
        (2_u128, 3_u128),
        (5, 7),
        (3, 5),
        (4, 7),
        (6, 7),
        (7, 9),
        (5, 8),
        (9, 10),
    ];
    let mut exact_checked = 0_u64;
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);

    for _ in 0..80_000 {
        let is_sell = next_u64() % 2 == 0;
        let (r_n, r_d) = rates[(next_u64() % rates.len() as u64) as usize];
        let (f_n, f_d) = (r_n, r_d);
        let c_d = [3_u128, 7, 10, 13, 97, 100, 997, 1_000][(next_u64() % 8) as usize];
        let lot_size = [1_u64, 2, 3, 7][(next_u64() % 4) as usize];
        let c_n = [1_u128, 2, 3][(next_u64() % 3) as usize];
        let max_dp = (c_d / (u128::from(lot_size) * c_n)).max(1);
        let dp = 1 + (next_u64() as u128 % max_dp);
        let a = u128::from(lot_size) * c_n * dp;
        if a >= c_d {
            continue;
        }
        let e_rem = if next_u64() % 5 == 0 {
            0
        } else {
            1 + (next_u64() as u128 % (c_d - 1))
        };
        let mark_base = [1_u128, 2, 5, 50, 200][(next_u64() % 5) as usize] * c_d;
        let mark = mark_base + e_rem;
        if is_sell && dp >= mark {
            continue;
        }
        let price_ticks = if is_sell { mark - dp } else { mark + dp };
        let e_u256 = U256::mul_u128(u128::from(lot_size) * c_n, mark);

        let q = 3 + (next_u64() % 2_500);
        let k = 1 + (next_u64() % (q - 1));
        let pnl_fn = |kp: u64| -> i128 {
            mul_div_i128(
                i128::from(kp) * i128::from(lot_size) * c_n as i128,
                -(dp as i128),
                c_d as i128,
                RoundingMode::Floor,
            )
            .unwrap()
        };
        let c_p = pnl_fn(k + 1);
        let k_pnl = ((k + 1)..=q).find(|&kp| pnl_fn(kp) < c_p);
        let block_end = k_pnl.map_or(q, |kp| kp - 1);
        if block_end <= k {
            continue;
        }

        let req_fn = |kp: u64| -> i128 {
            let rem = i128::from(q - kp);
            let notional = mul_div_i128(
                rem * i128::from(lot_size) * c_n as i128,
                mark as i128,
                c_d as i128,
                RoundingMode::Up,
            )
            .unwrap();
            mul_div_i128(notional, r_n as i128, r_d as i128, RoundingMode::Up).unwrap()
        };
        let fee_fn = |kp: u64| -> i128 {
            let eg = mul_div_i128(
                i128::from(kp) * i128::from(lot_size) * c_n as i128,
                price_ticks as i128,
                c_d as i128,
                RoundingMode::TowardZero,
            )
            .unwrap();
            mul_div_i128(eg, f_n as i128, f_d as i128, RoundingMode::Up).unwrap()
        };
        let tot_fn = |kp: u64| -> i128 { req_fn(kp) + fee_fn(kp) - pnl_fn(kp) };
        let probe_kp = if next_u64() % 3 == 0 {
            k + 1 + (next_u64() % (q - k))
        } else {
            k + 1 + (next_u64() % (block_end - k))
        };
        let base_other_req = (next_u64() % 50) as i128;
        let proj_col = tot_fn(probe_kp) + (next_u64() % 7) as i128 - 3 + base_other_req;
        if proj_col + pnl_fn(k) - fee_fn(k) >= base_other_req + req_fn(k) {
            continue;
        }

        let pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: if is_sell { q as i64 } else { -(q as i64) },
            mark_price_ticks: mark,
            index_price_ticks: mark,
            tick_size: 1,
            contract_num: c_n as i128,
            contract_den: c_d as i128,
            lot_size,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: 0,
            estimated_slippage_bps: 0,
        };

        let expected_in_block = ((k + 1)..=block_end)
            .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= base_other_req + req_fn(kp));
        let expected_level = ((k + 1)..=q)
            .find(|&kp| proj_col + pnl_fn(kp) - fee_fn(kp) >= base_other_req + req_fn(kp));

        let mut evals_used = 0_u32;
        match exact_next_cure_in_pnl_block_inner(
            &pos,
            k,
            block_end,
            k_pnl,
            e_u256,
            PnlDirection::Adverse,
            U256::from_u128(a),
            c_d,
            r_n,
            r_d,
            f_n as i128,
            f_d as i128,
            proj_col,
            base_other_req,
            &mut evals_used,
            u32::MAX,
            &mut frames,
            &mut queries,
        ) {
            EuclidBlockStep::Exact(got_opt) => {
                match got_opt {
                    None => {
                        assert_eq!(
                            expected_level, None,
                            "sell={is_sell} r={r_n}/{r_d} mark={mark} a={a}/{c_d} q={q} k={k} Exact(None) skipped level cure {expected_level:?}"
                        );
                    }
                    Some(got_k) => {
                        if let Some(exp_b) = expected_in_block {
                            assert_eq!(
                                got_k, exp_b,
                                "sell={is_sell} r={r_n}/{r_d} mismatch in block"
                            );
                        } else {
                            let valid_endpoint_jump = !is_sell
                                && e_u256.div_rem_u128(c_d).unwrap().1 == 0
                                && got_k == block_end;
                            assert!(
                                (got_k > block_end || valid_endpoint_jump)
                                    && got_k <= expected_level.unwrap_or(q),
                                "sell={is_sell} r={r_n}/{r_d} jumped past cure: got={got_k} block_end={block_end} exp={expected_level:?}"
                            );
                        }
                    }
                }
                exact_checked += 1;
            }
            EuclidBlockStep::LowerBound(next_k) | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                assert!(next_k > k && next_k <= block_end);
                if let Some(exp_k) = expected_level {
                    assert!(next_k <= exp_k, "LowerBound {next_k} skipped cure {exp_k}");
                }
            }
            EuclidBlockStep::Unsupported => {}
        }
    }
    assert!(exact_checked >= 5_000, "exact_checked={exact_checked}");
}

#[test]
fn issue_120_adverse_sell_borrow_span_doubling_and_chunked_ylift_bounds() {
    use crate::traits::{LinearInstrumentRates, PerPositionLinearModel};

    // 1. R13-3 LAS 6/7 c_d = 1e9: must solve exact 364_848_772 in <= 16 evals.
    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 12,
            mm_rate_num: 6,
            rate_den: 7,
        },
    )
    .unwrap();
    let mut pos = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 1_269_423_061,
        mark_price_ticks: 963_550_374_867,
        index_price_ticks: 963_550_374_867,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (im, mm) = model.position_margin(&pos).unwrap();
    pos.initial_margin = im;
    pos.maintenance_margin = mm;
    let mut evals_used = 0_u32;
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);
    let step = exact_next_cure_in_pnl_block_inner(
        &pos,
        0,
        999_999_999,
        Some(1_000_000_000),
        U256::from_u128(963_550_374_867),
        PnlDirection::Adverse,
        U256::from_u128(1),
        1_000_000_000,
        6,
        7,
        6,
        7,
        mm - 1,
        0,
        &mut evals_used,
        64,
        &mut frames,
        &mut queries,
    );
    assert!(
        matches!(step, EuclidBlockStep::Exact(Some(364_848_772))),
        "unexpected step"
    );
    assert!(evals_used <= 16, "evals_used={evals_used}");

    // 2. Chunked exact y-lift (> 256 x-entries) soundness across tight eval_limits.
    let m_77 = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 154,
            mm_rate_num: 77,
            rate_den: 10_000,
        },
    )
    .unwrap();
    let mut pos_77 = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: -18_570_000,
        mark_price_ticks: 1_000_000_007,
        index_price_ticks: 1_000_000_007,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (im77, mm77) = m_77.position_margin(&pos_77).unwrap();
    pos_77.initial_margin = im77;
    pos_77.maintenance_margin = mm77;
    for limit in [1_u32, 2, 4, 8, 16, 32, 64, 128] {
        let mut ev = 0_u32;
        let mut state = EuclidBlockState::empty();
        let got = exact_next_cure_in_pnl_block_with_state(
            &pos_77,
            1_000_000,
            1_999_999,
            Some(2_000_000),
            U256::from_u128(1_000_000_007),
            PnlDirection::Favorable,
            U256::from_u128(1),
            1_000_000,
            77,
            10_000,
            77,
            10_000,
            mm77 - 2,
            0,
            &mut ev,
            limit,
            &mut frames,
            &mut queries,
            &mut state,
        );
        assert!(ev <= limit, "limit={limit} ev={ev}");
        match got {
            EuclidBlockStep::Exact(res) => assert_eq!(res, Some(1_998_577)),
            EuclidBlockStep::LowerBound(lb) | EuclidBlockStep::LowerBoundHasCure(lb) => {
                assert!(lb > 1_000_000 && lb <= 1_998_577, "lb={lb}");
            }
            EuclidBlockStep::Unsupported => panic!("unexpected Unsupported"),
        }
    }
}

#[test]
fn issue_122_123_short_span_linear_scan_and_stateful_pause_resumption() {
    use crate::traits::{LinearInstrumentRates, PerPositionLinearModel};

    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);

    // 1. #123 lo trace 1: 55-lot block 1779..=1833 (favorable sell, 27/1e4, c_d=1000, lot=3, cn=3, dp=2, mark=532, q=2136, fc=1827).
    let pos_lo = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 2_136,
        mark_price_ticks: 532,
        index_price_ticks: 532,
        tick_size: 1,
        contract_num: 3,
        contract_den: 1_000,
        lot_size: 3,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let e_lo = U256::from_u128(3 * 3 * 532);
    let a_lo = U256::from_u128(3 * 3 * 2);
    let mut ev_unlim = 0_u32;
    let mut state_unlim = EuclidBlockState::empty();
    let step_unlim = exact_next_cure_in_pnl_block_with_state(
        &pos_lo,
        1_778,
        1_833,
        Some(1_834),
        e_lo,
        PnlDirection::Favorable,
        a_lo,
        1_000,
        27,
        10_000,
        27,
        10_000,
        96,
        100,
        &mut ev_unlim,
        10_000,
        &mut frames,
        &mut queries,
        &mut state_unlim,
    );
    assert!(matches!(step_unlim, EuclidBlockStep::Exact(Some(1_827))));
    assert!(ev_unlim <= 7, "lo trace 1 unlimited evals={ev_unlim}");
    assert!(!state_unlim.valid);

    // Paused-room stateful sequence on lo trace 1 (room=1 per call, including k=1822): <= 7 evals total.
    let mut cur_k = 1_778_u64;
    let mut total_stateful_lo = 0_u32;
    let mut state_lo = EuclidBlockState::empty();
    loop {
        let mut ev = 0_u32;
        match exact_next_cure_in_pnl_block_with_state(
            &pos_lo,
            cur_k,
            1_833,
            Some(1_834),
            e_lo,
            PnlDirection::Favorable,
            a_lo,
            1_000,
            27,
            10_000,
            27,
            10_000,
            96,
            100,
            &mut ev,
            1,
            &mut frames,
            &mut queries,
            &mut state_lo,
        ) {
            EuclidBlockStep::Exact(ans) => {
                total_stateful_lo += ev;
                assert_eq!(ans, Some(1_827));
                assert!(!state_lo.valid);
                break;
            }
            EuclidBlockStep::LowerBound(next_k) | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                assert!(next_k > cur_k && next_k <= 1_827, "next_k={next_k}");
                total_stateful_lo += ev;
                cur_k = next_k;
            }
            EuclidBlockStep::Unsupported => panic!("unexpected Unsupported"),
        }
    }
    assert!(
        total_stateful_lo <= 7,
        "lo trace 1 stateful paused evals={total_stateful_lo}"
    );

    // 2. #123 bigd trace: Favorable buy, 27/1e4, c_d=100_003, dp=2.
    //    Verify stateful paused-room schedule (41-eval room) <= fresh-state total evals,
    //    never spins 1 lot per call, and burns 0 room if escalated with insufficient room.
    let m_27 = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 54,
            mm_rate_num: 27,
            rate_den: 10_000,
        },
    )
    .unwrap();
    let mut pos_bigd = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: -10_000_000,
        mark_price_ticks: 100_010,
        index_price_ticks: 100_010,
        tick_size: 1,
        contract_num: 1,
        contract_den: 100_003,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (im_b, mm_b) = m_27.position_margin(&pos_bigd).unwrap();
    pos_bigd.initial_margin = im_b;
    pos_bigd.maintenance_margin = mm_b;
    let mut run_bigd_schedule = |stateful: bool| -> (u64, u32) {
        let mut k_cur = 0_u64;
        let mut total_ev = 0_u32;
        let mut st = EuclidBlockState::empty();
        for step_idx in 0..64_u32 {
            if !stateful {
                st.valid = false;
            }
            let mut ev = 0_u32;
            let room = 41_u32;
            match exact_next_cure_in_pnl_block_with_state(
                &pos_bigd,
                k_cur,
                50_001,
                Some(50_002),
                U256::from_u128(100_010),
                PnlDirection::Favorable,
                U256::from_u128(2),
                100_003,
                27,
                10_000,
                27,
                10_000,
                mm_b - 2,
                0,
                &mut ev,
                room,
                &mut frames,
                &mut queries,
                &mut st,
            ) {
                EuclidBlockStep::Exact(Some(ans)) => {
                    total_ev += ev;
                    return (ans, total_ev);
                }
                EuclidBlockStep::Exact(None) => panic!("unexpected Exact(None)"),
                EuclidBlockStep::LowerBound(next_k)
                | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                    assert!(
                        next_k > k_cur + 1 || step_idx == 0,
                        "step {step_idx} advanced only 1 lot: {k_cur} -> {next_k}"
                    );
                    total_ev += ev;
                    k_cur = next_k;
                }
                EuclidBlockStep::Unsupported => panic!("unexpected Unsupported"),
            }
        }
        panic!("bigd schedule did not finish in 64 steps");
    };
    let (ans_fresh, ev_fresh) = run_bigd_schedule(false);
    let (ans_stateful, ev_stateful) = run_bigd_schedule(true);
    assert_eq!(ans_stateful, ans_fresh);
    assert!(
        ev_stateful <= ev_fresh,
        "stateful={ev_stateful} > fresh={ev_fresh}"
    );

    // 3. Explicit multi-chunk escalated state resumed with rem_room < rem_y_evals:
    //    must either de-escalate cleanly or return LowerBound with 0 evals burned.
    let mut sim_state = EuclidBlockState {
        valid: true,
        dir: 0,
        c_pnl: 0,
        target_u: (mm_b - 2) as u128,
        block_end: 50_001,
        escalated: true,
        has_superset: false,
        z_rejects: 0,
        chunk_idx: 1,
        total_chunks: 4,
        chunk_search_lo: 50,
        chunk_search_hi: 50_001,
        chunk_best_cure: None,
        cur_lo: 50,
        borrow_lo: 50,
        m_mod: 100_003 * 10_000,
        step_w: 100_010,
        step_z: 0,
    };
    queries.clear();
    let mut ev_resumed = 0_u32;
    let step_resumed = exact_next_cure_in_pnl_block_with_state(
        &pos_bigd,
        49,
        50_001,
        Some(50_002),
        U256::from_u128(100_010),
        PnlDirection::Favorable,
        U256::from_u128(2),
        100_003,
        27,
        10_000,
        27,
        10_000,
        mm_b - 2,
        0,
        &mut ev_resumed,
        5,
        &mut frames,
        &mut queries,
        &mut sim_state,
    );
    // Should de-escalate to z-lift and either solve or advance well past 50 within 5 evals!
    assert!(ev_resumed <= 5);
    match step_resumed {
        EuclidBlockStep::Exact(Some(ans)) => assert_eq!(ans, ans_fresh),
        EuclidBlockStep::LowerBound(lb) | EuclidBlockStep::LowerBoundHasCure(lb) => {
            assert!(lb > 50, "did not advance past chunk_search_lo: {lb}");
            assert!(!sim_state.escalated, "should have de-escalated to z-lift");
        }
        _ => panic!("unexpected step"),
    }
}

#[test]
fn issue_128_r15_2_resume_past_best_cure_and_r15_3_deesc_persist() {
    // R15-2 exact scenario from #128 (Adverse, short):
    // is_sell=true, r=198/20_000 (99/1e4), fee=99/1e4, mark=2_358_064, dp=2,
    // lot=1, c_n=1, c_d=1e9, q=381_634, col=12, other=2.
    let pos = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 381_634,
        mark_price_ticks: 2_358_064,
        index_price_ticks: 2_358_064,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let e = U256::from_u128(2_358_064);
    let a = U256::from_u128(2);
    let c_d = 1_000_000_000_u128;
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);

    let mut ev1 = 0_u32;
    let mut state = EuclidBlockState::empty();
    let step1 = exact_next_cure_in_pnl_block_with_state(
        &pos,
        192_964,
        381_634,
        None,
        e,
        PnlDirection::Adverse,
        a,
        c_d,
        198,
        20_000,
        99,
        10_000,
        12,
        2,
        &mut ev1,
        133,
        &mut frames,
        &mut queries,
        &mut state,
    );
    // #131 (R16-5): with range_cannot_cure re-applied after finding chunk_best_cure = 210_308,
    // room=133 now finishes Exact(Some(210_308)) in <= 24 evals instead of scanning later chunks.
    assert!(
        matches!(step1, EuclidBlockStep::Exact(Some(210_308))),
        "expected Exact(Some(210_308)) via #131 prune"
    );
    assert!(ev1 <= 24, "ev1={ev1} > 24");

    // R15-2 resume past best cure: pause before range_cannot_cure prunes (or when chunk_best_cure is held).
    let mut ev_p0 = 0_u32;
    let mut st_p0 = EuclidBlockState::empty();
    queries.clear();
    for probe_room in [12_u32, 15, 18, 20, 22] {
        ev_p0 = 0;
        st_p0 = EuclidBlockState::empty();
        queries.clear();
        let s = exact_next_cure_in_pnl_block_with_state(
            &pos,
            192_964,
            381_634,
            None,
            e,
            PnlDirection::Adverse,
            a,
            c_d,
            198,
            20_000,
            99,
            10_000,
            12,
            2,
            &mut ev_p0,
            probe_room,
            &mut frames,
            &mut queries,
            &mut st_p0,
        );
        if matches!(s, EuclidBlockStep::LowerBoundHasCure(_)) {
            break;
        }
    }
    if !st_p0.valid || st_p0.chunk_best_cure.is_none() {
        // If room=12..22 paused before chunk 0 found a cure and ev=24 pruned immediately upon
        // finding 210_308, build a valid multi-chunk paused state holding chunk_best_cure = 210_308
        // (with chunk_idx = 1 so it represents chunk 0 having found 210_308 before a pause).
        ev_p0 = 8;
        queries.clear();
        st_p0 = EuclidBlockState {
            valid: true,
            dir: 2,
            c_pnl: 1,
            target_u: 9,
            block_end: 381_634,
            escalated: true,
            has_superset: false,
            z_rejects: 0,
            chunk_idx: 1,
            total_chunks: 8,
            chunk_search_lo: 193_795,
            chunk_search_hi: 210_307,
            chunk_best_cure: Some(210_308),
            cur_lo: 193_795,
            borrow_lo: 193_795,
            m_mod: c_d * 10_000,
            step_w: 2_358_064,
            step_z: 0,
        };
    }
    assert!(st_p0.valid);
    assert!(st_p0.total_chunks > 1);
    let bc = st_p0.chunk_best_cure.expect("held chunk_best_cure");

    // Call 2 at k=bc, k=bc+1, and k=bc+4_275 must NOT return Exact(None) and must match fresh.
    for k_probe in [bc, bc + 1, bc + 4_275] {
        let mut st_fresh = EuclidBlockState::empty();
        let mut qs_fresh = Vec::with_capacity(256);
        let mut ev_f = 0_u32;
        let step_f = exact_next_cure_in_pnl_block_with_state(
            &pos,
            k_probe,
            381_634,
            None,
            e,
            PnlDirection::Adverse,
            a,
            c_d,
            198,
            20_000,
            99,
            10_000,
            12,
            2,
            &mut ev_f,
            1_000_000,
            &mut frames,
            &mut qs_fresh,
            &mut st_fresh,
        );
        let expected_cure = match step_f {
            EuclidBlockStep::Exact(Some(ans)) => ans,
            _ => panic!("expected fresh Exact(Some(_)) at k={k_probe}"),
        };

        let mut st_resume = st_p0;
        let mut qs_resume = queries.clone();
        let mut ev_r = ev_p0 + 1;
        let lim_r = ev_r + 1_000_000;
        let step_r = exact_next_cure_in_pnl_block_with_state(
            &pos,
            k_probe,
            381_634,
            None,
            e,
            PnlDirection::Adverse,
            a,
            c_d,
            198,
            20_000,
            99,
            10_000,
            12,
            2,
            &mut ev_r,
            lim_r,
            &mut frames,
            &mut qs_resume,
            &mut st_resume,
        );
        assert!(
            matches!(step_r, EuclidBlockStep::Exact(Some(ans)) if ans == expected_cure),
            "k={k_probe}: expected Exact(Some({expected_cure})), got {:?}",
            match step_r {
                EuclidBlockStep::Exact(x) => format!("Exact({x:?})"),
                EuclidBlockStep::LowerBound(n) => format!("LowerBound({n})"),
                EuclidBlockStep::LowerBoundHasCure(n) => format!("LowerBoundHasCure({n})"),
                EuclidBlockStep::Unsupported => "Unsupported".to_string(),
            }
        );
    }

    // Also test k=bc-1 on the persisted state: cache_matches accepts and matches fresh.
    let mut st_prev = st_p0;
    let mut qs_prev = queries.clone();
    let mut ev_p = ev_p0 + 1;
    let lim_p = ev_p + 1_000_000;
    let step_p = exact_next_cure_in_pnl_block_with_state(
        &pos,
        bc - 1,
        381_634,
        None,
        e,
        PnlDirection::Adverse,
        a,
        c_d,
        198,
        20_000,
        99,
        10_000,
        12,
        2,
        &mut ev_p,
        lim_p,
        &mut frames,
        &mut qs_prev,
        &mut st_prev,
    );
    let mut st_prev_f = EuclidBlockState::empty();
    let mut qs_prev_f = Vec::with_capacity(256);
    let mut ev_prev_f = 0_u32;
    let step_prev_f = exact_next_cure_in_pnl_block_with_state(
        &pos,
        bc - 1,
        381_634,
        None,
        e,
        PnlDirection::Adverse,
        a,
        c_d,
        198,
        20_000,
        99,
        10_000,
        12,
        2,
        &mut ev_prev_f,
        1_000_000,
        &mut frames,
        &mut qs_prev_f,
        &mut st_prev_f,
    );
    assert!(matches!(
        (step_p, step_prev_f),
        (EuclidBlockStep::Exact(Some(a1)), EuclidBlockStep::Exact(Some(a2))) if a1 == a2
    ));

    // R15-3: run_linear_with_state pausing with !lv.escalated and chunk_best_cure = Some(...)
    // must persist escalated = false (never escalated = true with step_w = 0).
    let specs = [RegimeCaseSpec {
        ivs: [(0, 1); 4],
        n_ivs: 1,
        r_lo: 0,
        r_hi: 1,
        k_lo: 193_795,
        k_hi: 381_634,
        is_borrow: false,
    }];
    let ctx = EuclidProblemCtx {
        specs: &specs,
        q: 381_634,
        k_pnl: None,
        block_end: 381_634,
        dir: PnlDirection::Adverse,
        dir_code: 2,
        is_sell: true,
        e_u256: e,
        a: 2,
        c_d,
        c_pnl: 1,
        rn_red: 99,
        d_raw: 10_000,
        r_n: 198,
        r_d: 20_000,
        f_n: 99,
        f_d: 10_000,
        target_u: 8,
        expanded_x_total: 2,
        total_exact_entries: 2,
        total_chunks_all: 1,
    };
    let mut lv = LocalEuclidVars {
        escalated: false,
        has_superset: true,
        z_rejects: 0,
        chunk_idx: 0,
        total_chunks: 1,
        chunk_search_lo: 214_583,
        chunk_search_hi: 214_620,
        chunk_best_cure: Some(253_139),
        cur_lo: 214_583,
        borrow_lo: 214_583,
        m_mod: c_d * 10_000,
        step_w: 0,
        step_z: 1,
    };
    let mut st_lin = EuclidBlockState::empty();
    let mut ev_lin = 0_u32;
    let step_lin = run_linear_with_state(
        214_583,
        214_620,
        &ctx,
        &mut lv,
        &mut ev_lin,
        1,
        &mut queries,
        &mut st_lin,
    );
    assert!(matches!(step_lin, EuclidBlockStep::LowerBoundHasCure(_)));
    assert_eq!(st_lin.chunk_best_cure, Some(253_139));
    assert!(st_lin.valid);
    assert!(!st_lin.escalated);
    assert_eq!(st_lin.step_w, 0);
}

#[test]
fn issue_131_r16_5_multichunk_best_cure_reapplies_range_cannot_cure() {
    let pos = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 381_634,
        mark_price_ticks: 2_358_064,
        index_price_ticks: 2_358_064,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let e = U256::from_u128(2_358_064);
    let a = U256::from_u128(2);
    let c_d = 1_000_000_000_u128;
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);

    // 1. Fresh multi-chunk call (total_exact_entries = 2_000 > 256): finds 210_308 and prunes
    //    [193_795, 210_307] in O(1) instead of scanning later chunks (<= 24 evals).
    let mut ev_fresh = 0_u32;
    let mut st_fresh = EuclidBlockState::empty();
    let step_fresh = exact_next_cure_in_pnl_block_with_state(
        &pos,
        192_964,
        381_634,
        None,
        e,
        PnlDirection::Adverse,
        a,
        c_d,
        198,
        20_000,
        99,
        10_000,
        12,
        2,
        &mut ev_fresh,
        1_000_000,
        &mut frames,
        &mut queries,
        &mut st_fresh,
    );
    assert!(matches!(step_fresh, EuclidBlockStep::Exact(Some(210_308))));
    assert!(
        ev_fresh <= 24,
        "expected early O(1) prune, got ev_fresh={ev_fresh}"
    );
    assert!(!st_fresh.valid);

    // 2. Paused-then-resumed multi-chunk state holding chunk_best_cure = Some(210_308):
    //    resume_euclid_state re-applies range_cannot_cure(active_lo, chunk_search_hi)
    //    and returns Exact(Some(210_308)) with 0 evals burned.
    let mut st_res = EuclidBlockState {
        valid: true,
        dir: 2,
        c_pnl: 1,
        target_u: 9,
        block_end: 381_634,
        escalated: true,
        has_superset: false,
        z_rejects: 0,
        chunk_idx: 1,
        total_chunks: 8,
        chunk_search_lo: 193_795,
        chunk_search_hi: 210_307,
        chunk_best_cure: Some(210_308),
        cur_lo: 193_795,
        borrow_lo: 193_795,
        m_mod: c_d * 10_000,
        step_w: 2_358_064,
        step_z: 0,
    };
    queries.clear();
    let mut ev_res = 0_u32;
    let step_res = exact_next_cure_in_pnl_block_with_state(
        &pos,
        193_794,
        381_634,
        None,
        e,
        PnlDirection::Adverse,
        a,
        c_d,
        198,
        20_000,
        99,
        10_000,
        12,
        2,
        &mut ev_res,
        5,
        &mut frames,
        &mut queries,
        &mut st_res,
    );
    assert!(matches!(step_res, EuclidBlockStep::Exact(Some(210_308))));
    assert_eq!(ev_res, 0);
    assert!(!st_res.valid);

    // 3. Paused state without best cure where external block_end narrows below state.block_end:
    //    resume_euclid_state checks range_cannot_cure on the narrowed [active_lo, block_end].
    let mut st_nar = EuclidBlockState {
        valid: true,
        dir: 2,
        c_pnl: 1,
        target_u: 9,
        block_end: 381_634,
        escalated: true,
        has_superset: false,
        z_rejects: 0,
        chunk_idx: 1,
        total_chunks: 8,
        chunk_search_lo: 193_795,
        chunk_search_hi: 381_634,
        chunk_best_cure: None,
        cur_lo: 193_795,
        borrow_lo: 193_795,
        m_mod: c_d * 10_000,
        step_w: 2_358_064,
        step_z: 0,
    };
    queries.clear();
    let mut ev_nar = 0_u32;
    let step_nar = exact_next_cure_in_pnl_block_with_state(
        &pos,
        193_794,
        210_307,
        Some(210_308),
        e,
        PnlDirection::Adverse,
        a,
        c_d,
        198,
        20_000,
        99,
        10_000,
        12,
        2,
        &mut ev_nar,
        5,
        &mut frames,
        &mut queries,
        &mut st_nar,
    );
    assert!(matches!(step_nar, EuclidBlockStep::Exact(Some(210_308))));
    assert_eq!(ev_nar, 0);
    assert!(!st_nar.valid);
}

#[test]
fn issue_134_r17_1_and_r17_4_multichunk_first_chunk_cap_and_room16_no_thrash() {
    // Reconstruct #134 C t=110302:
    // Favorable, sell, r = 81/30_000, f = 27/10_000, mark = 95_132, c_d = 1e9, dp = 2
    // (exec = 95_134), q = 187_799, k0 = 11_295, target_u = 1 (total_exact_entries = 19_057,
    // 75 chunks), exact cure = 187_799.
    let pos = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 187_799,
        mark_price_ticks: 95_132,
        index_price_ticks: 95_132,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let e = U256::from_u128(95_132);
    let a = U256::from_u128(2);
    let c_d = 1_000_000_000_u128;
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);

    // 1. R17-1: Fresh call (room = 1_000_000) must return Exact(Some(187_799)) in <= 128 evals
    //    instead of waiting for z_rejects >= 19_057 (~2,398 evals).
    let mut fresh_evals = 0_u32;
    let mut fresh_state = EuclidBlockState::empty();
    let fresh_step = exact_next_cure_in_pnl_block_with_state(
        &pos,
        11_295,
        187_799,
        None,
        e,
        PnlDirection::Favorable,
        a,
        c_d,
        81,
        30_000,
        27,
        10_000,
        1,
        0,
        &mut fresh_evals,
        1_000_000,
        &mut frames,
        &mut queries,
        &mut fresh_state,
    );
    assert!(matches!(fresh_step, EuclidBlockStep::Exact(Some(187_799))));
    assert!(
        fresh_evals <= 128,
        "R17-1 regression: fresh_evals={fresh_evals} > 128"
    );
    assert!(!fresh_state.valid);

    // 2. R17-4: Driving the same block with room = 64 and room = 16 via repeated stateful
    //    resumes (planner-style drive) must match Exact(Some(187_799)) with no thrashing.
    let mut drive_with_room = |room: u32| -> u32 {
        let mut cur_k = 11_295_u64;
        let mut total_ev = 0_u32;
        let mut st = EuclidBlockState::empty();
        queries.clear();
        for _ in 0..256_u32 {
            let mut ev = 0_u32;
            match exact_next_cure_in_pnl_block_with_state(
                &pos,
                cur_k,
                187_799,
                None,
                e,
                PnlDirection::Favorable,
                a,
                c_d,
                81,
                30_000,
                27,
                10_000,
                1,
                0,
                &mut ev,
                room,
                &mut frames,
                &mut queries,
                &mut st,
            ) {
                EuclidBlockStep::Exact(ans) => {
                    total_ev += ev;
                    assert_eq!(ans, Some(187_799));
                    assert!(!st.valid);
                    return total_ev;
                }
                EuclidBlockStep::LowerBound(next_k)
                | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                    assert!(
                        next_k > cur_k && next_k <= 187_799,
                        "room={room}: invalid next_k={next_k} from cur_k={cur_k}"
                    );
                    total_ev += ev;
                    // Planner tests `next_k` before resuming the remaining suffix.
                    total_ev += 1;
                    if plateau_k_cures_eval(
                        next_k,
                        187_799,
                        PnlDirection::Favorable,
                        true,
                        e,
                        a.lo,
                        c_d,
                        81,
                        30_000,
                        27,
                        10_000,
                        1,
                    ) == Some(true)
                    {
                        assert_eq!(next_k, 187_799);
                        return total_ev;
                    }
                    cur_k = next_k;
                }
                EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
            }
        }
        panic!("room={room} did not finish within 256 calls (total_ev={total_ev})");
    };

    let evals_room64 = drive_with_room(64);
    let evals_room16 = drive_with_room(16);
    let evals_room8 = drive_with_room(8);
    assert!(
        evals_room64 <= 2 * fresh_evals,
        "room=64 thrash: evals_room64={evals_room64} > 2 * fresh_evals={fresh_evals}"
    );
    assert!(
        evals_room16 <= 2 * fresh_evals,
        "R17-4 room=16 thrash: evals_room16={evals_room16} > 2 * fresh_evals={fresh_evals}"
    );
    assert!(
        evals_room8 <= 2 * fresh_evals,
        "R18-2 room=8 thrash: evals_room8={evals_room8} > 2 * fresh_evals={fresh_evals}"
    );
}

#[test]
fn issue_144_r18_1_d43401_and_r18_2_c23004_multichunk_no_thrash() {
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);

    // 1. R18-1: D t=43401 (Adverse, buy, r = 198/20_000, f = 99/10_000,
    //    mark = 606_000_000_001, c_d = 1e9, dp = 2, q = 377_634, k0 = 339_612,
    //    exact cure = 340_000).
    //    Chunk 0 of early y-lift only finds block_end (377_634); de-escalating back to z-lift
    //    instead of walking chunks 1..21 keeps fresh evals <= 80 (and room-8 <= 2 * fresh).
    let pos_d = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: -377_634,
        mark_price_ticks: 606_000_000_001,
        index_price_ticks: 606_000_000_001,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let e_d = U256::from_u128(606_000_000_001);
    let a_d = U256::from_u128(2);
    let c_d = 1_000_000_000_u128;

    let mut d_fresh_evals = 0_u32;
    let mut d_fresh_state = EuclidBlockState::empty();
    let d_fresh_step = exact_next_cure_in_pnl_block_with_state(
        &pos_d,
        339_612,
        377_634,
        None,
        e_d,
        PnlDirection::Adverse,
        a_d,
        c_d,
        198,
        20_000,
        99,
        10_000,
        2_265_579,
        0,
        &mut d_fresh_evals,
        1_000_000,
        &mut frames,
        &mut queries,
        &mut d_fresh_state,
    );
    assert!(matches!(
        d_fresh_step,
        EuclidBlockStep::Exact(Some(340_000))
    ));
    assert!(
        d_fresh_evals <= 80,
        "R18-1 regression: d_fresh_evals={d_fresh_evals} > 80"
    );
    assert!(!d_fresh_state.valid);

    let mut drive_d = |room: u32| -> (u32, u32) {
        let mut cur_k = 339_612_u64;
        let mut solver_ev = 0_u32;
        let mut total_ev = 0_u32;
        let mut st = EuclidBlockState::empty();
        queries.clear();
        for _ in 0..512_u32 {
            let mut ev = 0_u32;
            match exact_next_cure_in_pnl_block_with_state(
                &pos_d,
                cur_k,
                377_634,
                None,
                e_d,
                PnlDirection::Adverse,
                a_d,
                c_d,
                198,
                20_000,
                99,
                10_000,
                2_265_579,
                0,
                &mut ev,
                room,
                &mut frames,
                &mut queries,
                &mut st,
            ) {
                EuclidBlockStep::Exact(ans) => {
                    solver_ev += ev;
                    total_ev += ev;
                    assert_eq!(ans, Some(340_000));
                    assert!(!st.valid);
                    return (solver_ev, total_ev);
                }
                EuclidBlockStep::LowerBound(next_k)
                | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                    assert!(
                        next_k > cur_k && next_k <= 377_634,
                        "D room={room}: invalid next_k={next_k} from cur_k={cur_k}"
                    );
                    solver_ev += ev;
                    total_ev += ev + 1;
                    if plateau_k_cures_eval(
                        next_k,
                        377_634,
                        PnlDirection::Adverse,
                        false,
                        e_d,
                        a_d.lo,
                        c_d,
                        198,
                        20_000,
                        99,
                        10_000,
                        2_265_578,
                    ) == Some(true)
                    {
                        assert_eq!(next_k, 340_000);
                        return (solver_ev, total_ev);
                    }
                    cur_k = next_k;
                }
                EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
            }
        }
        panic!("D room={room} did not finish within 512 calls (total_ev={total_ev})");
    };
    let (d_solver_room8, d_evals_room8) = drive_d(8);
    assert!(
        d_solver_room8 <= d_fresh_evals && d_evals_room8 <= 2 * d_fresh_evals,
        "R18-1/R18-2 D room=8 thrash: solver={d_solver_room8}/{d_fresh_evals}, total={d_evals_room8}/{d_fresh_evals}"
    );

    // 2. R18-2: C t=23004 (sell, r = 297/30_000, f = 99/10_000, mark = 707_069_378_540,
    //    c_d = 1e9, dp = 0, q = 93_542, k0 = 49_769, exact cure = 75_297).
    //    Driving at room = 15, 8, and 1 must match room = 1_000_000 without chunk-boundary
    //    de-escalation thrash.
    let pos_c = PositionSnapshot {
        instrument_id: 2,
        quantity_lots: 93_542,
        mark_price_ticks: 707_069_378_540,
        index_price_ticks: 707_069_378_540,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let e_c = U256::from_u128(707_069_378_540);
    let mut drive_c = |room: u32| -> (u32, u32) {
        let mut cur_k = 49_769_u64;
        let mut solver_ev = 0_u32;
        let mut total_ev = 0_u32;
        let mut st = EuclidBlockState::empty();
        queries.clear();
        for _ in 0..1024_u32 {
            let mut ev = 0_u32;
            match exact_next_cure_in_pnl_block_with_state(
                &pos_c,
                cur_k,
                93_542,
                None,
                e_c,
                PnlDirection::AtMark,
                U256::ZERO,
                c_d,
                297,
                30_000,
                99,
                10_000,
                654_793,
                0,
                &mut ev,
                room,
                &mut frames,
                &mut queries,
                &mut st,
            ) {
                EuclidBlockStep::Exact(ans) => {
                    solver_ev += ev;
                    total_ev += ev;
                    assert_eq!(ans, Some(75_297));
                    assert!(!st.valid);
                    return (solver_ev, total_ev);
                }
                EuclidBlockStep::LowerBound(next_k)
                | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                    assert!(
                        next_k > cur_k && next_k <= 93_542,
                        "C room={room}: invalid next_k={next_k} from cur_k={cur_k}"
                    );
                    solver_ev += ev;
                    total_ev += ev + 1;
                    if plateau_k_cures_eval(
                        next_k,
                        93_542,
                        PnlDirection::AtMark,
                        true,
                        e_c,
                        0,
                        c_d,
                        297,
                        30_000,
                        99,
                        10_000,
                        654_793,
                    ) == Some(true)
                    {
                        assert_eq!(next_k, 75_297);
                        return (solver_ev, total_ev);
                    }
                    cur_k = next_k;
                }
                EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
            }
        }
        panic!("C room={room} did not finish within 1024 calls (total_ev={total_ev})");
    };

    let (c_solver_1e6, c_evals_1e6) = drive_c(1_000_000);
    let (_, c_evals_16) = drive_c(16);
    let (c_solver_15, c_evals_15) = drive_c(15);
    let (c_solver_8, c_evals_8) = drive_c(8);
    let (c_solver_1, _) = drive_c(1);
    assert!(
        c_evals_16 <= 2 * c_evals_1e6,
        "C room=16 thrash: {c_evals_16} > 2 * {c_evals_1e6}"
    );
    assert!(
        c_solver_15 <= c_solver_1e6 && c_evals_15 <= 2 * c_evals_1e6,
        "R18-2 C room=15 thrash: solver={c_solver_15}/{c_solver_1e6}, total={c_evals_15}/{c_evals_1e6}"
    );
    assert!(
        c_solver_8 <= c_solver_1e6 && c_evals_8 <= 2 * c_evals_1e6,
        "R18-2 C room=8 thrash: solver={c_solver_8}/{c_solver_1e6}, total={c_evals_8}/{c_evals_1e6}"
    );
    assert!(
        c_solver_1 <= c_solver_1e6,
        "R18-2 C room=1 thrash: solver={c_solver_1} > {c_solver_1e6}"
    );
}

#[test]
fn issue_150_151_r19_block_end_prune_and_chunk_pause() {
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);
    let c_d = 1_000_000_000_u128;

    // 1. #150 (R19-2) solver pin: D t=135126 fresh (Adverse a=2, sell) -> Exact(Some(27_709)),
    //    evals_used == 0, !state.valid.
    let pos_d135 = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 27_709,
        mark_price_ticks: 78_741,
        index_price_ticks: 78_741,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let mut ev_d135 = 0_u32;
    let mut st_d135 = EuclidBlockState::empty();
    queries.clear();
    let step_d135 = exact_next_cure_in_pnl_block_with_state(
        &pos_d135,
        15_101,
        27_709,
        None,
        U256::from_u128(78_741),
        PnlDirection::Adverse,
        U256::from_u128(2),
        c_d,
        254,
        20_000,
        127,
        10_000,
        30,
        28,
        &mut ev_d135,
        1_000_000,
        &mut frames,
        &mut queries,
        &mut st_d135,
    );
    assert!(matches!(step_d135, EuclidBlockStep::Exact(Some(27_709))));
    assert_eq!(ev_d135, 0);
    assert!(!st_d135.valid);

    // 2. #150 (R19-2) solver pin: D t=124961 fresh -> Exact(Some(57_332)), evals_used == 0, !state.valid.
    let pos_d124 = PositionSnapshot {
        instrument_id: 2,
        quantity_lots: 57_332,
        mark_price_ticks: 649_480,
        index_price_ticks: 649_480,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let mut ev_d124 = 0_u32;
    let mut st_d124 = EuclidBlockState::empty();
    queries.clear();
    let step_d124 = exact_next_cure_in_pnl_block_with_state(
        &pos_d124,
        11_098,
        57_332,
        None,
        U256::from_u128(649_480),
        PnlDirection::AtMark,
        U256::ZERO,
        c_d,
        198,
        20_000,
        99,
        10_000,
        27,
        26,
        &mut ev_d124,
        1_000_000,
        &mut frames,
        &mut queries,
        &mut st_d124,
    );
    assert!(matches!(step_d124, EuclidBlockStep::Exact(Some(57_332))));
    assert_eq!(ev_d124, 0);
    assert!(!st_d124.valid);

    // 3. #150 range_box_bound parity check against range_cannot_cure across edge cases.
    #[allow(clippy::too_many_arguments)]
    fn check_box_parity(
        label: &str,
        lo: u64,
        hi: u64,
        q: u64,
        dir: PnlDirection,
        is_sell: bool,
        e: u128,
        a: u128,
        c_d: u128,
        r_n: u128,
        r_d: u128,
        f_n: u128,
        f_d: u128,
        target_u: u128,
        expected: RangeBoxBound,
    ) {
        let e_u256 = U256::from_u128(e);
        let got = range_box_bound(
            lo, hi, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
        );
        let cannot_all = range_cannot_cure(
            lo, hi, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
        );
        let cannot_prev = hi > lo
            && range_cannot_cure(
                lo,
                hi - 1,
                q,
                dir,
                is_sell,
                e_u256,
                a,
                c_d,
                r_n,
                r_d,
                f_n,
                f_d,
                target_u,
            );
        let ref_bound = if cannot_all {
            RangeBoxBound::CannotCureAll
        } else if cannot_prev {
            RangeBoxBound::OnlyHiCanCure
        } else {
            RangeBoxBound::MayCureInterior
        };
        assert_eq!(got, ref_bound, "{label}: parity mismatch");
        assert_eq!(got, expected, "{label}: unexpected bound");
    }

    // (a) hi == lo: MayCureInterior and CannotCureAll
    check_box_parity(
        "hi_eq_lo_may",
        27_709,
        27_709,
        27_709,
        PnlDirection::AtMark,
        true,
        78_741,
        0,
        c_d,
        254,
        20_000,
        127,
        10_000,
        1_000,
        RangeBoxBound::MayCureInterior,
    );
    check_box_parity(
        "hi_eq_lo_cannot",
        27_709,
        27_709,
        27_709,
        PnlDirection::AtMark,
        true,
        78_741,
        0,
        c_d,
        254,
        20_000,
        127,
        10_000,
        0,
        RangeBoxBound::CannotCureAll,
    );
    // (b) hi == q: OnlyHiCanCure (D t=135126, D t=124961) and MayCureInterior
    check_box_parity(
        "hi_eq_q_d135_only_hi",
        15_102,
        27_709,
        27_709,
        PnlDirection::AtMark,
        true,
        78_741,
        0,
        c_d,
        254,
        20_000,
        127,
        10_000,
        1,
        RangeBoxBound::OnlyHiCanCure,
    );
    check_box_parity(
        "hi_eq_q_d124_only_hi",
        11_099,
        57_332,
        57_332,
        PnlDirection::AtMark,
        true,
        649_480,
        0,
        c_d,
        198,
        20_000,
        99,
        10_000,
        1,
        RangeBoxBound::OnlyHiCanCure,
    );
    // (c) slack == 0: sum_hi == target_u (hi=90 < q=100, e=1_000, c_d=100, r=1/10, f=1/100):
    //     at hi=90: rem_q=10, notional_min=100, req_min=10; lo=50: eg_min=500, fee_min=5 -> sum_hi=15.
    //     At hi-1=89: rem_q=11, notional_min=110, req_prev=11 -> 11 + 5 = 16 > 15 -> OnlyHiCanCure.
    check_box_parity(
        "slack_zero_only_hi",
        50,
        90,
        100,
        PnlDirection::AtMark,
        true,
        1_000,
        0,
        100,
        1,
        10,
        1,
        100,
        15,
        RangeBoxBound::OnlyHiCanCure,
    );
    //     slack == 0 with small e=1, c_d=100, r=1/10, f=0, hi=90, q=100:
    //     at hi=90: rem_q=10, req_min_n=10, notional_min=1, req_min=1.
    //     at hi-1=89: rem_q=11, req_prev_n=11, notional_prev=1, req_prev=1 -> sum=1 <= 1 -> MayCureInterior.
    check_box_parity(
        "slack_zero_may",
        50,
        90,
        100,
        PnlDirection::AtMark,
        true,
        1,
        0,
        100,
        1,
        10,
        0,
        100,
        1,
        RangeBoxBound::MayCureInterior,
    );
    // (d) slack > 0 with lhs <= rhs (division-free fast path):
    //     e=1_000, c_d=100, r=1/10, sum_hi=15, target_u=20 -> slack=5.
    //     lhs = (1000+99)*1 = 1099 <= rhs = 5*10*100 = 5000.
    check_box_parity(
        "slack_pos_lhs_le_rhs",
        50,
        90,
        100,
        PnlDirection::AtMark,
        true,
        1_000,
        0,
        100,
        1,
        10,
        1,
        100,
        20,
        RangeBoxBound::MayCureInterior,
    );
    // (e) slack > 0 with lhs > rhs:
    //     e=2_500, c_d=100, r=1/10, f=1/100, hi=90, q=100, lo=50:
    //     req_min=25, fee_min=1250/100=13, sum_hi=38.
    //     With target_u=39 (slack=1): lhs=(2500+99)*1=2599 > rhs=1*10*100=1000.
    //     req_prev: rem_q=11 -> notional=275 -> req_prev=28 -> 28+13=41 > 39 -> OnlyHiCanCure.
    check_box_parity(
        "slack_pos_lhs_gt_rhs_only_hi",
        50,
        90,
        100,
        PnlDirection::AtMark,
        true,
        2_500,
        0,
        100,
        1,
        10,
        1,
        100,
        39,
        RangeBoxBound::OnlyHiCanCure,
    );
    //     Same params with target_u=41 (slack=3): lhs=2599 <= rhs=3000 (skip),
    //     so use target_u=40 (slack=2): lhs=2599 > rhs=2000, req_prev=28, 28+13=41 > 40 -> OnlyHiCanCure;
    //     and with e=1_500, c_d=100, r=1/10, f=1/100, hi=90, q=100, lo=50:
    //     req_min=15, fee_min=8, sum_hi=23, req_prev (rem_q=11 -> notional=165 -> req=17), 17+8=25.
    //     At target_u=25 (slack=2): lhs=(1500+99)*1=1599, rhs=2*10*100=2000;
    //     wait with e=1_500, c_d=100, r=1/100, hi=90, lo=50, f=0:
    //     rem_q=10 -> req_min_n=15000 -> notional=150 -> req_min=2;
    //     rem_q=11 -> req_prev_n=16500 -> notional=165 -> req_prev=2 -> delta=0!
    //     At target_u=3 (slack=1): lhs=1599*1=1599 <= rhs=1*100*100;
    //     to get lhs > rhs while MayCureInterior: e=100, c_d=100, r=1/200, rem_q=1 (req_min_n=100, notional=1, req_min=1),
    //     hi-1: req_prev_n=200, notional=2, req_prev=1!
    //     With target_u=2 (slack=1): lhs=(100+99)*1=199, rhs=1*200*100=20000;
    //     scale c_d=100, r_n=1, r_d=2, e=201, rem_q=1: req_min_n=201, notional=3, req_min=2;
    //     hi-1: req_prev_n=402, notional=5, req_prev=3 -> +1.
    //     With c_d=2, e=200, r_n=3, r_d=200, rem_q=1, fee_min=0:
    //     notional_min=100, req_min=ceil(300/200)=2; notional_prev=200, req_prev=ceil(600/200)=3.
    //     If target_u=3 (slack=1): lhs=(200+1)*3=603 > rhs=1*200*2=400, and req_prev=3 <= target_u=3 -> MayCureInterior!
    check_box_parity(
        "slack_pos_lhs_gt_rhs_may",
        50,
        99,
        100,
        PnlDirection::AtMark,
        true,
        200,
        0,
        2,
        3,
        200,
        0,
        100,
        3,
        RangeBoxBound::MayCureInterior,
    );

    // 4. #151 (R19-3) pin: C t=23004 call count & eval count at room = 16, 15, 8.
    let pos_c = PositionSnapshot {
        instrument_id: 3,
        quantity_lots: 93_542,
        mark_price_ticks: 707_069_378_540,
        index_price_ticks: 707_069_378_540,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let e_c = U256::from_u128(707_069_378_540);
    let mut drive_c_calls = |room: u32| -> (u32, u32) {
        let mut cur_k = 49_769_u64;
        let mut solver_ev = 0_u32;
        let mut calls = 0_u32;
        let mut st = EuclidBlockState::empty();
        queries.clear();
        for _ in 0..1024_u32 {
            calls += 1;
            let mut ev = 0_u32;
            match exact_next_cure_in_pnl_block_with_state(
                &pos_c,
                cur_k,
                93_542,
                None,
                e_c,
                PnlDirection::AtMark,
                U256::ZERO,
                c_d,
                297,
                30_000,
                99,
                10_000,
                654_793,
                0,
                &mut ev,
                room,
                &mut frames,
                &mut queries,
                &mut st,
            ) {
                EuclidBlockStep::Exact(ans) => {
                    solver_ev += ev;
                    assert_eq!(ans, Some(75_297));
                    assert!(!st.valid);
                    return (calls, solver_ev);
                }
                EuclidBlockStep::LowerBound(next_k)
                | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                    assert!(next_k > cur_k && next_k <= 93_542);
                    solver_ev += ev;
                    if plateau_k_cures_eval(
                        next_k,
                        93_542,
                        PnlDirection::AtMark,
                        true,
                        e_c,
                        0,
                        c_d,
                        297,
                        30_000,
                        99,
                        10_000,
                        654_793,
                    ) == Some(true)
                    {
                        assert_eq!(next_k, 75_297);
                        return (calls, solver_ev);
                    }
                    cur_k = next_k;
                }
                EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
            }
        }
        panic!("C t=23004 did not finish at room={room}");
    };
    let (calls_16, solver_ev_16) = drive_c_calls(16);
    let (calls_15, solver_ev_15) = drive_c_calls(15);
    let (_calls_8, solver_ev_8) = drive_c_calls(8);
    assert!(
        calls_15 <= calls_16 + 1,
        "R19-3 C room=15 calls={calls_15} > calls_16+1={}",
        calls_16 + 1
    );
    assert!(
        solver_ev_15 <= solver_ev_16,
        "R19-3 C room=15 solver_ev={solver_ev_15} > solver_ev_16={solver_ev_16}"
    );
    assert!(
        solver_ev_8 <= solver_ev_16,
        "R19-3 C room=8 solver_ev={solver_ev_8} > solver_ev_16={solver_ev_16}"
    );

    // 5. #151 (R19-4) pin: multi-chunk initial_ylift_fallback builds chunk 0 when room > 0
    //    (instead of stateless LowerBound bailout when rem_room < first_chunk_evals).
    let specs_r4 = [RegimeCaseSpec {
        ivs: [(0, 599), (0, 0), (0, 0), (0, 0)],
        n_ivs: 1,
        r_lo: 0,
        r_hi: 1,
        k_lo: 192_965,
        k_hi: 202_964,
        is_borrow: false,
    }];
    let ctx_r4 = EuclidProblemCtx {
        specs: &specs_r4,
        q: 381_634,
        k_pnl: None,
        block_end: 202_964,
        dir: PnlDirection::Adverse,
        dir_code: 2,
        is_sell: true,
        e_u256: U256::from_u128(2_358_064),
        a: 2,
        c_d,
        c_pnl: 1,
        rn_red: 99,
        d_raw: 10_000,
        r_n: 198,
        r_d: 20_000,
        f_n: 99,
        f_d: 10_000,
        target_u: 8,
        expanded_x_total: 600,
        total_exact_entries: 600,
        total_chunks_all: 3,
    };
    let mut lv_r4 = LocalEuclidVars {
        escalated: false,
        has_superset: true,
        z_rejects: 0,
        chunk_idx: 0,
        total_chunks: 3,
        chunk_search_lo: 192_965,
        chunk_search_hi: 202_964,
        chunk_best_cure: None,
        cur_lo: 192_965,
        borrow_lo: 192_965,
        m_mod: c_d * 10_000,
        step_w: 0,
        step_z: 1,
    };
    let mut st_r4 = EuclidBlockState::empty();
    queries.clear();
    let mut ev_r4 = 0_u32;
    let step_r4 = initial_ylift_fallback(
        192_964,
        &ctx_r4,
        &mut lv_r4,
        &mut ev_r4,
        4,
        &mut queries,
        &mut st_r4,
    );
    assert!(
        step_r4.is_none(),
        "R19-4: must build chunk 0 when rem_room > 0 even if rem_room < first_chunk_evals"
    );
    assert!(lv_r4.escalated, "R19-4 lv.escalated must be true");
    assert_eq!(lv_r4.total_chunks, 3);
    assert_eq!(queries.len(), MAX_EXACT_Y_QUERIES);
    assert_eq!(ev_r4, 0);
}

#[test]
fn issue_151_153_r20_resume_chunk_cost_and_zero_room_onlyhi() {
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);
    let c_d = 1_000_000_000_u128;

    // 1. #153 (R20-1): Zero-room (`*evals_used == eval_limit`) fresh calls on D t=135126
    //    (Adverse, a=2, sell) and D t=124961 (AtMark, sell) return Exact(Some(block_end))
    //    with 0 extra evals both when `!state.valid` and when `state.valid` with mismatched state.
    let pos_d135 = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 27_709,
        mark_price_ticks: 78_741,
        index_price_ticks: 78_741,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    for mismatched in [false, true] {
        let mut ev = 4_u32;
        let mut st = EuclidBlockState::empty();
        if mismatched {
            st.valid = true;
            st.dir = 0;
            st.c_pnl = 999;
            st.target_u = 999;
            st.block_end = 99_999;
        }
        queries.clear();
        let step = exact_next_cure_in_pnl_block_with_state(
            &pos_d135,
            15_101,
            27_709,
            None,
            U256::from_u128(78_741),
            PnlDirection::Adverse,
            U256::from_u128(2),
            c_d,
            254,
            20_000,
            127,
            10_000,
            30,
            28,
            &mut ev,
            4,
            &mut frames,
            &mut queries,
            &mut st,
        );
        assert!(
            matches!(step, EuclidBlockStep::Exact(Some(27_709))),
            "D t=135126 zero-room (mismatched={mismatched}) did not return Exact(Some(27_709))"
        );
        assert_eq!(ev, 4, "D t=135126 zero-room charged evals");
        assert!(!st.valid);
    }

    let pos_d124 = PositionSnapshot {
        instrument_id: 2,
        quantity_lots: 57_332,
        mark_price_ticks: 649_480,
        index_price_ticks: 649_480,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    for mismatched in [false, true] {
        let mut ev = 4_u32;
        let mut st = EuclidBlockState::empty();
        if mismatched {
            st.valid = true;
            st.dir = 2;
            st.c_pnl = 999;
            st.target_u = 999;
            st.block_end = 99_999;
        }
        queries.clear();
        let step = exact_next_cure_in_pnl_block_with_state(
            &pos_d124,
            11_098,
            57_332,
            None,
            U256::from_u128(649_480),
            PnlDirection::AtMark,
            U256::ZERO,
            c_d,
            198,
            20_000,
            99,
            10_000,
            27,
            26,
            &mut ev,
            4,
            &mut frames,
            &mut queries,
            &mut st,
        );
        assert!(
            matches!(step, EuclidBlockStep::Exact(Some(57_332))),
            "D t=124961 zero-room (mismatched={mismatched}) did not return Exact(Some(57_332))"
        );
        assert_eq!(ev, 4, "D t=124961 zero-room charged evals");
        assert!(!st.valid);
    }

    // 2. #151 (reopened R19-4): resume_euclid_state with escalated multi-chunk state and
    //    remaining_span = 64 keeps built chunk walk when cur_uncached == 0 or chunk_evals < linear_evals,
    //    while euclid_queries.is_empty() still switches via Err(LowerBound/Exact).
    let specs_res = [RegimeCaseSpec {
        ivs: [(0, 299), (0, 0), (0, 0), (0, 0)],
        n_ivs: 1,
        r_lo: 0,
        r_hi: 1,
        k_lo: 101,
        k_hi: 200,
        is_borrow: false,
    }];
    let ctx_res = EuclidProblemCtx {
        specs: &specs_res,
        q: 500,
        k_pnl: None,
        block_end: 200,
        dir: PnlDirection::AtMark,
        dir_code: 1,
        is_sell: true,
        e_u256: U256::from_u128(78_741),
        a: 0,
        c_d,
        c_pnl: 0,
        rn_red: 99,
        d_raw: 10_000,
        r_n: 198,
        r_d: 20_000,
        f_n: 99,
        f_d: 10_000,
        target_u: 10_000_000,
        expanded_x_total: 300,
        total_exact_entries: 300,
        total_chunks_all: 2,
    };
    let base_state = EuclidBlockState {
        valid: true,
        dir: 1,
        c_pnl: 0,
        target_u: 10_000_000,
        block_end: 200,
        escalated: true,
        has_superset: false,
        z_rejects: 0,
        chunk_idx: 0,
        total_chunks: 2,
        chunk_search_lo: 101,
        chunk_search_hi: 164, // remaining_span = 164 - 101 + 1 = 64
        chunk_best_cure: None,
        cur_lo: 101,
        borrow_lo: 101,
        m_mod: c_d * 10_000,
        step_w: 78_741,
        step_z: 0,
    };
    let make_entry = |solved_from: u64| EuclidQueryEntry {
        lo_mod: 0,
        hi_mod: 1,
        y_offset: 0,
        base_r_lo: 0,
        base_r_hi: 1,
        k_lo: 101,
        k_hi: 200,
        win_k_hi: 0,
        cached_hit: 0,
        solved_from,
        mod_kind: 1,
        is_borrow: false,
    };

    // 2a. cur_uncached == 0 -> Ok(lv)
    queries.clear();
    for _ in 0..16 {
        queries.push(make_entry(101));
    }
    let mut st_0 = base_state;
    let mut ev_0 = 4_u32;
    let res_0 = resume_euclid_state(100, &ctx_res, &mut ev_0, 4, &mut queries, &mut st_0);
    assert!(
        matches!(res_0, Ok(ref lv) if lv.escalated && lv.total_chunks == 2),
        "expected Ok(lv) for cur_uncached == 0"
    );

    // 2b. cur_uncached == 16 (chunk_evals = 1 < linear_evals = 8) -> Ok(lv)
    queries.clear();
    for _ in 0..16 {
        queries.push(make_entry(0));
    }
    let mut st_16 = base_state;
    let mut ev_16 = 0_u32;
    let res_16 = resume_euclid_state(100, &ctx_res, &mut ev_16, 4, &mut queries, &mut st_16);
    assert!(
        matches!(res_16, Ok(ref lv) if lv.escalated && lv.total_chunks == 2),
        "expected Ok(lv) for cur_uncached == 16"
    );

    // 2c. euclid_queries.is_empty() with rem_entries >= remaining_span (300 >= 64) -> Err(LowerBound/Exact)
    queries.clear();
    let mut st_empty_lb = base_state;
    let mut ev_empty_lb = 4_u32;
    let res_empty_lb = resume_euclid_state(
        100,
        &ctx_res,
        &mut ev_empty_lb,
        4,
        &mut queries,
        &mut st_empty_lb,
    );
    assert!(
        matches!(res_empty_lb, Err(EuclidBlockStep::LowerBound(101))),
        "expected Err(LowerBound(101)) when euclid_queries.is_empty() and rem_entries >= span"
    );
    queries.clear();
    let mut st_empty_ex = base_state;
    let mut ev_empty_ex = 0_u32;
    let res_empty_ex = resume_euclid_state(
        100,
        &ctx_res,
        &mut ev_empty_ex,
        4,
        &mut queries,
        &mut st_empty_ex,
    );
    assert!(
        matches!(res_empty_ex, Err(EuclidBlockStep::Exact(Some(101)))),
        "expected Err(Exact(Some(101))) when euclid_queries.is_empty() with room and rem_entries >= span"
    );

    // 2d. #155 (R20-1): euclid_queries.is_empty() with rem_entries < remaining_span (2 < 64)
    //     keeps y-lift and builds the chunk instead of scanning 64 lots linearly.
    let specs_sparse = [RegimeCaseSpec {
        ivs: [(0, 1), (0, 0), (0, 0), (0, 0)],
        n_ivs: 1,
        r_lo: 0,
        r_hi: 1,
        k_lo: 101,
        k_hi: 200,
        is_borrow: false,
    }];
    let ctx_sparse = EuclidProblemCtx {
        specs: &specs_sparse,
        target_u: 0,
        ..ctx_res
    };
    queries.clear();
    let mut st_sparse = EuclidBlockState {
        target_u: 0,
        ..base_state
    };
    let mut ev_sparse = 0_u32;
    let res_sparse = resume_euclid_state(
        100,
        &ctx_sparse,
        &mut ev_sparse,
        4,
        &mut queries,
        &mut st_sparse,
    );
    assert!(
        matches!(res_sparse, Ok(ref lv) if lv.escalated && lv.total_chunks == 2)
            && queries.len() == 2,
        "expected Ok(lv) with built 2-entry chunk when rem_entries < remaining_span"
    );

    // 3. Multi-chunk drive test reproducing R19-4 narrowed remaining_span <= 64 after
    //    chunk pause at room = 16: room = 16 evals <= room_1e6_evals + 1.
    let pos_mc = PositionSnapshot {
        instrument_id: 3,
        quantity_lots: 41_411,
        mark_price_ticks: 6_716_001_400_000,
        index_price_ticks: 6_716_001_400_000,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let mut drive_mc = |room: u32, narrow_after_chunk1_pause: bool| -> u32 {
        let mut cur_k = 0_u64;
        let block_end = 41_411_u64;
        let mut total_ev = 0_u32;
        let mut saw_chunk1_pause = false;
        let mut st = EuclidBlockState::empty();
        queries.clear();
        for _ in 0..64_u32 {
            let mut ev = 0_u32;
            let step = exact_next_cure_in_pnl_block_with_state(
                &pos_mc,
                cur_k,
                block_end,
                None,
                U256::from_u128(6_716_001_400_000),
                PnlDirection::AtMark,
                U256::ZERO,
                c_d,
                521,
                10_000,
                521,
                10_000,
                14_489_861,
                0,
                &mut ev,
                room,
                &mut frames,
                &mut queries,
                &mut st,
            );
            total_ev += ev;
            match step {
                EuclidBlockStep::Exact(ans) => {
                    assert_eq!(ans, Some(1_422));
                    if narrow_after_chunk1_pause && room == 16 {
                        assert!(saw_chunk1_pause, "expected chunk 1 pause at room=16");
                    }
                    return total_ev;
                }
                EuclidBlockStep::LowerBound(next_k)
                | EuclidBlockStep::LowerBoundHasCure(next_k) => {
                    cur_k = next_k;
                    if narrow_after_chunk1_pause
                        && st.valid
                        && st.escalated
                        && st.total_chunks > 1
                        && st.chunk_idx == 1
                    {
                        saw_chunk1_pause = true;
                        assert!(!queries.is_empty());
                        // Narrow active span to 64 on resume with chunk 1 already built.
                        cur_k = st.chunk_search_hi.saturating_sub(64);
                    }
                }
                EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
            }
        }
        panic!("multi-chunk mc drive did not finish at room={room}");
    };
    let ev_mc_16 = drive_mc(16, true);
    let ev_mc_1e6 = drive_mc(1_000_000, false);
    assert!(
        ev_mc_16 <= ev_mc_1e6 + 1,
        "R19-4 multi-chunk room=16 evals={ev_mc_16} > room_1e6_evals+1={}",
        ev_mc_1e6 + 1
    );
}

#[test]
fn issue_155_r20_advance_chunk_and_non_escalated_resume_and_box_bound() {
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);
    let c_d = 1_000_000_000_u128;

    // 1. #155 (R20-1): advance_euclid_chunk with remaining_span == 64 and rem_entries < 64
    //    builds the next chunk instead of switching to an 8-eval linear scan.
    let specs_adv = [RegimeCaseSpec {
        ivs: [(0, 271), (0, 0), (0, 0), (0, 0)],
        n_ivs: 1,
        r_lo: 0,
        r_hi: 1,
        k_lo: 37,
        k_hi: 100,
        is_borrow: false,
    }];
    let ctx_adv = EuclidProblemCtx {
        specs: &specs_adv,
        q: 500,
        k_pnl: None,
        block_end: 136_075,
        dir: PnlDirection::AtMark,
        dir_code: 1,
        is_sell: true,
        e_u256: U256::from_u128(78_741),
        a: 0,
        c_d,
        c_pnl: 0,
        rn_red: 99,
        d_raw: 10_000,
        r_n: 198,
        r_d: 20_000,
        f_n: 99,
        f_d: 10_000,
        target_u: 0,
        expanded_x_total: 272,
        total_exact_entries: 272,
        total_chunks_all: 2,
    };
    let mut lv_adv = LocalEuclidVars {
        escalated: true,
        has_superset: false,
        z_rejects: 8,
        chunk_idx: 0,
        total_chunks: 2,
        chunk_search_lo: 37,
        chunk_search_hi: 100, // remaining_span = 64 <= SHORT_SPAN_LINEAR_LIMIT, rem_entries = 16
        chunk_best_cure: Some(101),
        cur_lo: 37,
        borrow_lo: 37,
        m_mod: c_d * 10_000,
        step_w: 78_741,
        step_z: 0,
    };
    queries.clear();
    let mut ev_adv = 0_u32;
    let mut st_adv = EuclidBlockState::empty();
    let adv_step = advance_euclid_chunk(
        &ctx_adv,
        &mut lv_adv,
        &mut ev_adv,
        16,
        &mut queries,
        &mut st_adv,
    );
    assert!(
        adv_step.is_none() && lv_adv.chunk_idx == 1 && !queries.is_empty() && ev_adv == 0,
        "expected chunk 1 to build for span=64, rem_entries=16 instead of linear scan"
    );

    // With remaining_span == 8 (<= 8), advance_euclid_chunk still takes linear scan.
    lv_adv.chunk_idx = 0;
    lv_adv.chunk_search_lo = 93;
    lv_adv.chunk_search_hi = 100;
    let mut st_adv_8 = EuclidBlockState::empty();
    let adv_step_8 = advance_euclid_chunk(
        &ctx_adv,
        &mut lv_adv,
        &mut ev_adv,
        16,
        &mut queries,
        &mut st_adv_8,
    );
    assert!(
        adv_step_8.is_some(),
        "expected span=8 chunk advance to finish linearly"
    );

    // 2. #155 (R20-1): non-escalated z-lift resume with total_exact_entries > 32 and
    //    9 <= remaining_span <= 64 keeps z-lift instead of switching to linear scan.
    let mut st_zlift = EuclidBlockState {
        valid: true,
        dir: 1,
        c_pnl: 0,
        target_u: 10_000_000,
        block_end: 200,
        escalated: false,
        has_superset: false,
        z_rejects: 2,
        chunk_idx: 0,
        total_chunks: 1,
        chunk_search_lo: 104,
        chunk_search_hi: 158, // remaining_span = 55 <= SHORT_SPAN_LINEAR_LIMIT
        chunk_best_cure: None,
        cur_lo: 104,
        borrow_lo: 104,
        m_mod: c_d * 10_000,
        step_w: 78_741,
        step_z: 78_741,
    };
    let mut ev_zlift = 0_u32;
    queries.clear();
    let res_zlift = resume_euclid_state(
        103,
        &ctx_res_for_test(&specs_adv, c_d),
        &mut ev_zlift,
        4,
        &mut queries,
        &mut st_zlift,
    );
    assert!(
        matches!(res_zlift, Ok(ref lv) if !lv.escalated && lv.chunk_search_hi == 158),
        "expected non-escalated z-lift resume at span=55 to remain in z-lift"
    );

    // End-to-end small-room vs unlimited-room parity on multi-chunk pos_mc (first cure at 1_422)
    // starting close to the cure so chunk-0 pause + narrowed chunk-1 stays <= unlimited + 1.
    let pos_mc = PositionSnapshot {
        instrument_id: 3,
        quantity_lots: 41_411,
        mark_price_ticks: 6_716_001_400_000,
        index_price_ticks: 6_716_001_400_000,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let mut drive_span = |start_k: u64, room: u32| -> u32 {
        let mut cur_k = start_k;
        let mut total_ev = 0_u32;
        let mut st = EuclidBlockState::empty();
        queries.clear();
        for _ in 0..128_u32 {
            let mut ev = 0_u32;
            let step = exact_next_cure_in_pnl_block_with_state(
                &pos_mc,
                cur_k,
                41_411,
                None,
                U256::from_u128(6_716_001_400_000),
                PnlDirection::AtMark,
                U256::ZERO,
                c_d,
                521,
                10_000,
                521,
                10_000,
                14_489_861,
                0,
                &mut ev,
                room,
                &mut frames,
                &mut queries,
                &mut st,
            );
            total_ev += ev;
            match step {
                EuclidBlockStep::Exact(ans) => {
                    assert_eq!(ans, Some(1_422));
                    return total_ev;
                }
                EuclidBlockStep::LowerBound(nk) | EuclidBlockStep::LowerBoundHasCure(nk) => {
                    cur_k = nk;
                }
                EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
            }
        }
        panic!("drive_span exceeded step limit at start_k={start_k}, room={room}");
    };
    for start_k in [0_u64, 1_340] {
        let base_ev = drive_span(start_k, 1_000_000);
        for room in [64_u32, 16, 15, 8, 4, 1] {
            let ev = drive_span(start_k, room);
            assert!(
                ev <= base_ev + 2,
                "start_k={start_k} room={room} evals={ev} > base+2={}",
                base_ev + 2
            );
        }
    }

    // 3. #155 (R20-2): range_box_bound_with_e_ceil matches brute-force prev check across
    //    u128 fast path, e_ceil = None, u128 overflow -> U256 slow fallback, n8_1, r9_1,
    //    and OnlyHiCanCure boundary cases.
    #[allow(clippy::too_many_arguments)]
    let brute_prev_verdict = |lo: u64,
                              hi: u64,
                              q: u64,
                              dir: PnlDirection,
                              is_sell: bool,
                              e_u256: U256,
                              a: u128,
                              cd: u128,
                              rn: u128,
                              rd: u128,
                              fn_: u128,
                              fd: u128,
                              tu: u128|
     -> RangeBoxBound {
        let rem_q = q - hi;
        let (_, req_min) = req_min_at_rem_q(rem_q, e_u256, cd, rn, rd).unwrap();
        let fee_min = fee_min_at_lo(lo, dir, is_sell, e_u256, a, cd, fn_, fd).unwrap();
        if req_min.saturating_add(fee_min) > tu {
            return RangeBoxBound::CannotCureAll;
        }
        if hi <= lo {
            return RangeBoxBound::MayCureInterior;
        }
        let (_, req_prev) = req_min_at_rem_q(rem_q + 1, e_u256, cd, rn, rd).unwrap();
        if req_prev.saturating_add(fee_min) > tu {
            RangeBoxBound::OnlyHiCanCure
        } else {
            RangeBoxBound::MayCureInterior
        }
    };

    type BoxCase = (
        u64,
        u64,
        u64,
        PnlDirection,
        bool,
        U256,
        u128,
        u128,
        u128,
        u128,
        u128,
        u128,
        u128,
    );
    let box_cases: &[BoxCase] = &[
        // n8_1-like slack fast path
        (
            1,
            20_001,
            50_000,
            PnlDirection::AtMark,
            true,
            U256::from_u128(10_000_001),
            0,
            1_000_000,
            1,
            10,
            1,
            100,
            10_000_000,
        ),
        // r9_1-like slack fast path
        (
            1,
            3_000_001,
            20_000_000,
            PnlDirection::AtMark,
            true,
            U256::from_u128(1_000_000_007),
            0,
            1_000_000,
            1,
            10,
            1,
            100,
            10_000_000,
        ),
        // D t=135126 OnlyHiCanCure
        (
            1,
            27_709,
            27_709,
            PnlDirection::Adverse,
            true,
            U256::from_u128(78_741),
            2,
            1_000_000_000,
            254,
            20_000,
            127,
            10_000,
            30,
        ),
        // D t=124961 OnlyHiCanCure
        (
            1,
            57_332,
            57_332,
            PnlDirection::AtMark,
            true,
            U256::from_u128(649_480),
            0,
            1_000_000_000,
            254,
            20_000,
            127,
            10_000,
            12,
        ),
        // u128 product overflow inside ec * rn_red -> falls back cleanly to U256 slow path
        (
            1,
            10,
            10,
            PnlDirection::AtMark,
            true,
            U256::from_u128(1_u128 << 100),
            0,
            1_000_000_000,
            1_u128 << 60,
            (1_u128 << 60) + 7,
            1,
            10_000,
            1_u128 << 105,
        ),
        // Full U256 e_u256 where e_ceil == None -> slow fallback
        (
            1,
            5,
            5,
            PnlDirection::AtMark,
            true,
            U256 { hi: 1, lo: 7 },
            0,
            1_000_000,
            1,
            10,
            1,
            100,
            10,
        ),
    ];
    for &(lo, hi, q, dir, is_sell, e_u256, a, cd, rn, rd, fn_, fd, tu) in box_cases {
        let g = gcd_u128(rn, rd);
        let rn_red = rn / g;
        let d_raw = rd / g;
        let e_ceil = e_u256.div_round_u128(cd, RoundingMode::Up).ok();
        let got_fast = range_box_bound_with_e_ceil(
            lo, hi, q, dir, is_sell, e_u256, e_ceil, a, cd, rn, rd, rn_red, d_raw, fn_, fd, tu,
        );
        let got_none = range_box_bound_with_e_ceil(
            lo, hi, q, dir, is_sell, e_u256, None, a, cd, rn, rd, rn_red, d_raw, fn_, fd, tu,
        );
        let want = brute_prev_verdict(lo, hi, q, dir, is_sell, e_u256, a, cd, rn, rd, fn_, fd, tu);
        assert_eq!(got_fast, want, "e_ceil=Some mismatch on lo={lo} hi={hi}");
        assert_eq!(got_none, want, "e_ceil=None mismatch on lo={lo} hi={hi}");
    }
}

#[test]
fn issue_157_r21_1_zero_room_free_work_and_r19q_c_266411() {
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);

    // 1. Both zero-room fresh branches (`!state.valid` and mismatched `state.valid`):
    //    (a) span < 8 (Q7C it=716 second solver entry: k=467, be=473) finishes via
    //        linear_plateau_scan for 0 evals instead of returning LowerBound(468).
    let pos_716 = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: -1_845,
        mark_price_ticks: 608_828_548,
        index_price_ticks: 608_828_548,
        tick_size: 1,
        contract_num: 3,
        contract_den: 100,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    for mismatched in [false, true] {
        let mut ev = 3_u32;
        let mut st = EuclidBlockState::empty();
        if mismatched {
            st.valid = true;
            st.dir = 0;
            st.c_pnl = 999;
            st.target_u = 999;
            st.block_end = 99_999;
        }
        queries.clear();
        let step = exact_next_cure_in_pnl_block_with_state(
            &pos_716,
            467,
            473,
            Some(474),
            U256::mul_u128(3, 608_828_548),
            PnlDirection::Favorable,
            U256::from_u128(9),
            100,
            99,
            10_000,
            99,
            10_000,
            333_616_693,
            0,
            &mut ev,
            3,
            &mut frames,
            &mut queries,
            &mut st,
        );
        assert!(
            matches!(step, EuclidBlockStep::Exact(Some(474))),
            "Q7C it=716 zero-room (mismatched={mismatched}) got unexpected step"
        );
        assert_eq!(ev, 3);
        assert!(!st.valid);
    }

    //    (b) span >= 8 with eager y-lift (total_exact_entries <= EAGER_EXACT_Y_QUERIES)
    //        completing in < EUCLID_OPS_PER_EVAL ops finishes free at zero room, and
    //        one that needs >= EUCLID_OPS_PER_EVAL ops rolls back evals & state cleanly.
    let pos_eager = PositionSnapshot {
        instrument_id: 2,
        quantity_lots: 1_000,
        mark_price_ticks: 1_003,
        index_price_ticks: 1_003,
        tick_size: 1,
        contract_num: 1,
        contract_den: 100,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    for mismatched in [false, true] {
        let mut ev = 3_u32;
        let mut st = EuclidBlockState::empty();
        if mismatched {
            st.valid = true;
            st.dir = 2;
            st.c_pnl = 999;
            st.target_u = 999;
            st.block_end = 99_999;
        }
        queries.clear();
        let step = exact_next_cure_in_pnl_block_with_state(
            &pos_eager,
            1,
            500,
            Some(501),
            U256::from_u128(1_003),
            PnlDirection::AtMark,
            U256::ZERO,
            100,
            1,
            11,
            1,
            11,
            911,
            0,
            &mut ev,
            3,
            &mut frames,
            &mut queries,
            &mut st,
        );
        assert!(
            matches!(step, EuclidBlockStep::Exact(Some(501))),
            "eager zero-room free solve (mismatched={mismatched}) failed"
        );
        assert_eq!(ev, 3);
        assert!(!st.valid);
    }

    //    (c) Eager y-lift that requires >= 16 Euclid ops at zero room restores evals_used,
    //        clears state.valid, and returns LowerBound(k + 1).
    let pos_eager_roll = PositionSnapshot {
        instrument_id: 3,
        quantity_lots: 15_000,
        mark_price_ticks: 32_026,
        index_price_ticks: 32_026,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    for mismatched in [false, true] {
        let mut ev = 3_u32;
        let mut st = EuclidBlockState::empty();
        if mismatched {
            st.valid = true;
            st.dir = 2;
            st.c_pnl = 999;
            st.target_u = 999;
            st.block_end = 99_999;
        }
        queries.clear();
        let step = exact_next_cure_in_pnl_block_with_state(
            &pos_eager_roll,
            0,
            9,
            Some(10),
            U256::from_u128(32_026),
            PnlDirection::AtMark,
            U256::ZERO,
            1_000,
            1,
            31,
            1,
            31,
            15_497,
            0,
            &mut ev,
            3,
            &mut frames,
            &mut queries,
            &mut st,
        );
        assert!(
            matches!(step, EuclidBlockStep::LowerBound(1)),
            "eager zero-room rollback (mismatched={mismatched}) expected LowerBound(1)"
        );
        assert_eq!(ev, 3);
        assert!(!st.valid);
    }

    //    (d) z-lift (`total_exact_entries > EAGER_EXACT_Y_QUERIES`, Q7C it=1180 k=276..=299)
    //        completing in < 16 ops finishes free at zero room.
    let pos_1180 = PositionSnapshot {
        instrument_id: 4,
        quantity_lots: -2_436,
        mark_price_ticks: 262_663_170,
        index_price_ticks: 262_663_170,
        tick_size: 1,
        contract_num: 1,
        contract_den: 100,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    for mismatched in [false, true] {
        let mut ev = 3_u32;
        let mut st = EuclidBlockState::empty();
        if mismatched {
            st.valid = true;
            st.dir = 0;
            st.c_pnl = 999;
            st.target_u = 999;
            st.block_end = 99_999;
        }
        queries.clear();
        let step = exact_next_cure_in_pnl_block_with_state(
            &pos_1180,
            276,
            299,
            Some(300),
            U256::from_u128(262_663_170),
            PnlDirection::Favorable,
            U256::from_u128(4),
            100,
            27,
            10_000,
            27,
            10_000,
            17_275_871,
            0,
            &mut ev,
            3,
            &mut frames,
            &mut queries,
            &mut st,
        );
        assert!(
            matches!(step, EuclidBlockStep::Exact(Some(300))),
            "Q7C it=1180 zero-room z-lift (mismatched={mismatched}) failed"
        );
        assert_eq!(ev, 3);
        assert!(!st.valid);
    }

    // 2. #157 N21-1: Real R19-4 row C t=266411 (`r19q` seed 0x5EED_0015_E000_0003,
    //    Adverse buy, q=136_075, mark=154_000_000_001, dp=2, r=f=27/10_000, c_d=1e9,
    //    col=56_590, other=9, k0=27): answer 101, 18 evals at rooms 1_000_000, 16, 4.
    let pos_c266411 = PositionSnapshot {
        instrument_id: 5,
        quantity_lots: -136_075,
        mark_price_ticks: 154_000_000_001,
        index_price_ticks: 154_000_000_001,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let c_d = 1_000_000_000_u128;
    let e_c266 = U256::from_u128(154_000_000_001);
    for room in [1_000_000_u32, 16, 4] {
        let mut cur_k = 27_u64;
        let mut total_ev = 0_u32;
        let mut st = EuclidBlockState::empty();
        queries.clear();
        let mut ans = None;
        for _ in 0..64_u32 {
            let mut ev = 0_u32;
            match exact_next_cure_in_pnl_block_with_state(
                &pos_c266411,
                cur_k,
                136_075,
                None,
                e_c266,
                PnlDirection::Adverse,
                U256::from_u128(2),
                c_d,
                27,
                10_000,
                27,
                10_000,
                56_590,
                9,
                &mut ev,
                room,
                &mut frames,
                &mut queries,
                &mut st,
            ) {
                EuclidBlockStep::Exact(a) => {
                    total_ev += ev;
                    ans = a;
                    break;
                }
                EuclidBlockStep::LowerBound(nk) | EuclidBlockStep::LowerBoundHasCure(nk) => {
                    total_ev += ev;
                    if plateau_k_cures_eval(
                        nk,
                        136_075,
                        PnlDirection::Adverse,
                        false,
                        e_c266,
                        2,
                        c_d,
                        27,
                        10_000,
                        27,
                        10_000,
                        56_580,
                    ) == Some(true)
                    {
                        ans = Some(nk);
                        break;
                    }
                    cur_k = nk;
                }
                EuclidBlockStep::Unsupported => panic!("unexpected Unsupported at room={room}"),
            }
        }
        assert_eq!(ans, Some(101), "C t=266411 room={room} answer");
        assert_eq!(total_ev, 18, "C t=266411 room={room} evals");
    }
}

#[test]
fn issue_160_short_chunk_prefix_probe_and_dt17249683() {
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);
    let c_d = 1_000_000_000_u128;

    // 1. Issue #160: D t=17249683 (Adverse buy, q=396_944, r=3/600, f=1/200,
    //    mark=142_714_285_715, c_n=7, c_d=1e9, dp=2, col=1_982_757, other=20, k0=87_988).
    //    Expected cure is 88_000, and chunk-1's short [87998, 88031] window finds it in the
    //    leading 7-lot free prefix probe with 17 evals at room 1_000_000 (room-monotonic,
    //    down from 19 on d776cb0).
    let pos_d17249683 = PositionSnapshot {
        instrument_id: 6,
        quantity_lots: -396_944,
        mark_price_ticks: 142_714_285_715,
        index_price_ticks: 142_714_285_715,
        tick_size: 1,
        contract_num: 7,
        contract_den: 1_000_000_000,
        lot_size: 1,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let e_d17249683 = U256::mul_u128(142_714_285_715, 7);
    let target_u_d = 1_982_736_u128; // col (1_982_757) - other (20) - pnl_vs_mark (1)
    let mut room16_ev = None;
    for room in [1_000_000_u32, 64, 16, 15, 8, 4, 1] {
        let mut cur_k = 87_988_u64;
        let mut total_ev = 0_u32;
        let mut st = EuclidBlockState::empty();
        queries.clear();
        let mut ans = None;
        for _ in 0..64_u32 {
            let mut ev = 0_u32;
            match exact_next_cure_in_pnl_block_with_state(
                &pos_d17249683,
                cur_k,
                396_944,
                None,
                e_d17249683,
                PnlDirection::Adverse,
                U256::from_u128(2),
                c_d,
                3,
                600,
                1,
                200,
                1_982_757,
                20,
                &mut ev,
                room,
                &mut frames,
                &mut queries,
                &mut st,
            ) {
                EuclidBlockStep::Exact(a) => {
                    total_ev += ev;
                    ans = a;
                    break;
                }
                EuclidBlockStep::LowerBound(nk) | EuclidBlockStep::LowerBoundHasCure(nk) => {
                    total_ev += ev;
                    if plateau_k_cures_eval(
                        nk,
                        396_944,
                        PnlDirection::Adverse,
                        false,
                        e_d17249683,
                        2,
                        c_d,
                        3,
                        600,
                        1,
                        200,
                        target_u_d,
                    ) == Some(true)
                    {
                        ans = Some(nk);
                        break;
                    }
                    cur_k = nk;
                }
                EuclidBlockStep::Unsupported => {
                    panic!("unexpected Unsupported at room={room}")
                }
            }
        }
        assert_eq!(ans, Some(88_000), "D t=17249683 room={room} answer");
        assert!(
            total_ev <= 17,
            "D t=17249683 room={room} expected <= 17 evals, got {total_ev}"
        );
        if room == 16 {
            room16_ev = Some(total_ev);
        }
        if room == 1_000_000 {
            assert_eq!(total_ev, 17, "D t=17249683 room=1_000_000 evals");
        }
    }
    assert_eq!(room16_ev, Some(17));

    // 2. Paused-then-resumed short window (9 <= remaining_span <= 64, empty euclid_queries):
    //    (a) Cure inside first 7 lots hits in probe_short_chunk_prefix with 0 extra evals.
    let rn_red = 3_u128 / 3;
    let d_raw = 600_u128 / 3; // 200
    let specs_hit = [RegimeCaseSpec {
        ivs: [(0, 100), (0, 0), (0, 0), (0, 0)],
        n_ivs: 1,
        r_lo: 0,
        r_hi: 10,
        k_lo: 88_005,
        k_hi: 88_031,
        is_borrow: false,
    }];
    let ctx_hit = EuclidProblemCtx {
        specs: &specs_hit,
        q: 396_944,
        k_pnl: None,
        block_end: 88_031,
        dir: PnlDirection::Adverse,
        dir_code: 2,
        is_sell: false,
        e_u256: e_d17249683,
        a: 2,
        c_d,
        c_pnl: 1,
        rn_red,
        d_raw,
        r_n: 3,
        r_d: 600,
        f_n: 1,
        f_d: 200,
        target_u: target_u_d,
        expanded_x_total: 400,
        total_exact_entries: 400,
        total_chunks_all: 2,
    };
    let mut st_hit = EuclidBlockState {
        valid: true,
        dir: 2,
        c_pnl: 1,
        target_u: target_u_d,
        block_end: 88_031,
        escalated: true,
        has_superset: false,
        z_rejects: 0,
        chunk_idx: 1,
        total_chunks: 2,
        chunk_search_lo: 87_998,
        chunk_search_hi: 88_031, // remaining_span = 34 <= SHORT_SPAN_LINEAR_LIMIT
        chunk_best_cure: Some(88_032),
        cur_lo: 87_998,
        borrow_lo: 87_998,
        m_mod: c_d * d_raw,
        step_w: 1,
        step_z: 0,
    };
    let mut ev_hit = 0_u32;
    queries.clear();
    let res_hit = resume_euclid_state(87_997, &ctx_hit, &mut ev_hit, 4, &mut queries, &mut st_hit);
    assert!(matches!(res_hit, Err(EuclidBlockStep::Exact(Some(88_000)))));
    assert_eq!(ev_hit, 0, "short prefix hit must charge 0 evals");
    assert!(!st_hit.valid);

    //    (b) 7-lot prefix misses and narrows chunk_search_lo past chunk 0's live specs, causing
    //        build_exact_y_chunk to return empty so resume advances cleanly to chunk 1.
    let mut specs_empty = [RegimeCaseSpec {
        ivs: [(0, 0), (0, 0), (0, 0), (0, 0)],
        n_ivs: 1,
        r_lo: 0,
        r_hi: 0,
        k_lo: 1,
        k_hi: 10, // already dead for search_lo = 87_990
        is_borrow: false,
    }; MAX_EXACT_Y_QUERIES + 1];
    // A few specs in chunk 0 start alive at 87_990 but die once prefix probe narrows to 87_997,
    // keeping rem_entries (7) < remaining_span (31) so resume takes the chunk-build path.
    for s in &mut specs_empty[..6] {
        s.k_lo = 87_990;
        s.k_hi = 87_995;
    }
    specs_empty[MAX_EXACT_Y_QUERIES] = RegimeCaseSpec {
        ivs: [(0, 0), (0, 0), (0, 0), (0, 0)],
        n_ivs: 1,
        r_lo: 0,
        r_hi: 0,
        k_lo: 88_005,
        k_hi: 88_020,
        is_borrow: false,
    };
    let ctx_empty = EuclidProblemCtx {
        specs: &specs_empty,
        q: 396_944,
        k_pnl: None,
        block_end: 88_020,
        dir: PnlDirection::Adverse,
        dir_code: 2,
        is_sell: false,
        e_u256: e_d17249683,
        a: 2,
        c_d,
        c_pnl: 1,
        rn_red,
        d_raw,
        r_n: 3,
        r_d: 600,
        f_n: 1,
        f_d: 200,
        target_u: target_u_d,
        expanded_x_total: (MAX_EXACT_Y_QUERIES + 1) as u128,
        total_exact_entries: (MAX_EXACT_Y_QUERIES + 1) as u128,
        total_chunks_all: 2,
    };
    let mut st_empty = EuclidBlockState {
        valid: true,
        dir: 2,
        c_pnl: 1,
        target_u: target_u_d,
        block_end: 88_020,
        escalated: true,
        has_superset: false,
        z_rejects: 0,
        chunk_idx: 0,
        total_chunks: 2,
        chunk_search_lo: 87_990,
        chunk_search_hi: 88_020, // remaining_span = 31 <= SHORT_SPAN_LINEAR_LIMIT; 88_000 is at +10
        chunk_best_cure: Some(88_032),
        cur_lo: 87_990,
        borrow_lo: 87_990,
        m_mod: c_d * d_raw,
        step_w: 1,
        step_z: 0,
    };
    let mut ev_empty = 0_u32;
    queries.clear();
    let res_empty = resume_euclid_state(
        87_989,
        &ctx_empty,
        &mut ev_empty,
        4,
        &mut queries,
        &mut st_empty,
    );
    match res_empty {
        Ok(lv) => {
            assert_eq!(
                lv.chunk_idx, 1,
                "must advance to chunk 1 when chunk 0 empties"
            );
            assert_eq!(lv.chunk_search_lo, 87_997);
            assert!(!queries.is_empty());
        }
        Err(_) => panic!("expected Ok(lv) at chunk 1"),
    }

    // 3. #160 N1: Resumed non-empty `euclid_queries` keep-chunk branch (`cur_uncached > 0`,
    //    `*evals_used < eval_limit`, `9 <= remaining_span <= 64`) also probes leading 7 lots
    //    starting at `active_lo`:
    //    (c) Hit at 88_000 (3rd lot from active_lo = 87_998) finishes for 0 evals.
    let mk_nonempty_queries = |q: &mut Vec<EuclidQueryEntry>| {
        q.clear();
        q.push(EuclidQueryEntry {
            lo_mod: 0,
            hi_mod: 10,
            y_offset: 0,
            base_r_lo: 0,
            base_r_hi: 10,
            k_lo: 87_998,
            k_hi: 88_031,
            win_k_hi: 0,
            cached_hit: 0,
            solved_from: 0,
            mod_kind: 0,
            is_borrow: false,
        });
    };
    let mut st_keep_hit = EuclidBlockState {
        valid: true,
        dir: 2,
        c_pnl: 1,
        target_u: target_u_d,
        block_end: 88_031,
        escalated: true,
        has_superset: false,
        z_rejects: 0,
        chunk_idx: 1,
        total_chunks: 2,
        chunk_search_lo: 87_990,
        chunk_search_hi: 88_031,
        chunk_best_cure: Some(88_031),
        cur_lo: 87_998,
        borrow_lo: 87_998,
        m_mod: c_d * d_raw,
        step_w: 1,
        step_z: 0,
    };
    let mut ev_keep_hit = 1_u32;
    mk_nonempty_queries(&mut queries);
    let res_keep_hit = resume_euclid_state(
        87_997,
        &ctx_hit,
        &mut ev_keep_hit,
        4,
        &mut queries,
        &mut st_keep_hit,
    );
    assert!(matches!(
        res_keep_hit,
        Err(EuclidBlockStep::Exact(Some(88_000)))
    ));
    assert_eq!(ev_keep_hit, 1, "keep-chunk prefix hit must charge 0 evals");
    assert!(!st_keep_hit.valid);

    //    (d) Miss in first 7 lots starting from `active_lo = 87_990` (cure at 88_000 is +10)
    //        narrows cur_lo / borrow_lo / chunk_search_lo to 87_997 for 0 evals and keeps Ok(lv).
    let mut st_keep_miss = EuclidBlockState {
        valid: true,
        chunk_search_lo: 87_990,
        cur_lo: 87_990,
        borrow_lo: 87_990,
        ..st_keep_hit
    };
    let mut ev_keep_miss = 1_u32;
    mk_nonempty_queries(&mut queries);
    let res_keep_miss = resume_euclid_state(
        87_989,
        &ctx_hit,
        &mut ev_keep_miss,
        4,
        &mut queries,
        &mut st_keep_miss,
    );
    match res_keep_miss {
        Ok(lv) => {
            assert_eq!(lv.chunk_search_lo, 87_997);
            assert_eq!(lv.cur_lo, 87_997);
            assert_eq!(lv.borrow_lo, 87_997);
            assert_eq!(
                ev_keep_miss, 1,
                "keep-chunk prefix miss must charge 0 evals"
            );
        }
        Err(_) => panic!("expected Ok(lv) after keep-chunk prefix miss"),
    }
}

fn ctx_res_for_test<'a>(specs: &'a [RegimeCaseSpec], c_d: u128) -> EuclidProblemCtx<'a> {
    EuclidProblemCtx {
        specs,
        q: 500,
        k_pnl: None,
        block_end: 200,
        dir: PnlDirection::AtMark,
        dir_code: 1,
        is_sell: true,
        e_u256: U256::from_u128(78_741),
        a: 0,
        c_d,
        c_pnl: 0,
        rn_red: 99,
        d_raw: 10_000,
        r_n: 198,
        r_d: 20_000,
        f_n: 99,
        f_d: 10_000,
        target_u: 10_000_000,
        expanded_x_total: 300,
        total_exact_entries: 300,
        total_chunks_all: 1,
    }
}

#[test]
fn issue_163_zero_room_span_8_matches_room_1_free_cure() {
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);

    // Exact R22-1 row: AtMark buy, r=26/2000, f=13/1000, mark=660463, lot=2,
    // c_n=7, c_d=10007, q=143, col=1754, other=36, k=135, block_end=143 (span=8).
    let pos = PositionSnapshot {
        instrument_id: 1,
        quantity_lots: -143,
        mark_price_ticks: 660_463,
        index_price_ticks: 660_463,
        tick_size: 1,
        contract_num: 7,
        contract_den: 10_007,
        lot_size: 2,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: 0,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let e_u256 = U256::mul_u128(660_463, 7 * 2);

    for room in [0_u32, 1] {
        let mut ev = 3_u32;
        let mut st = EuclidBlockState::empty();
        queries.clear();
        let step = exact_next_cure_in_pnl_block_with_state(
            &pos,
            135,
            143,
            None,
            e_u256,
            PnlDirection::AtMark,
            U256::ZERO,
            10_007,
            26,
            2_000,
            13,
            1_000,
            1_754,
            36,
            &mut ev,
            3 + room,
            &mut frames,
            &mut queries,
            &mut st,
        );
        assert!(
            matches!(step, EuclidBlockStep::Exact(Some(143))),
            "room={room} expected Exact(Some(143))"
        );
        assert_eq!(ev, 3, "room={room} must charge 0 evals");
        assert!(!st.valid);
    }

    // Companion span-8 non-curing row (same R22-1 col=1_754, shifted to k=134..=142 so
    // 135..=142 all reject and cure 143 is outside the window):
    // room 0 must prove 135..=141 failed and return LowerBound(142) for 0 evals,
    // whereas room 1 scans all 8 lots, charges 1 eval, and returns Exact(None).
    let mut ev0 = 3_u32;
    let mut st0 = EuclidBlockState::empty();
    queries.clear();
    let step0 = exact_next_cure_in_pnl_block_with_state(
        &pos,
        134,
        142,
        None,
        e_u256,
        PnlDirection::AtMark,
        U256::ZERO,
        10_007,
        26,
        2_000,
        13,
        1_000,
        1_754,
        36,
        &mut ev0,
        3,
        &mut frames,
        &mut queries,
        &mut st0,
    );
    let step_tag = |s: &EuclidBlockStep| -> (&'static str, Option<u64>) {
        match *s {
            EuclidBlockStep::Exact(v) => ("Exact", v),
            EuclidBlockStep::LowerBound(v) => ("LowerBound", Some(v)),
            EuclidBlockStep::LowerBoundHasCure(v) => ("LowerBoundHasCure", Some(v)),
            EuclidBlockStep::Unsupported => ("Unsupported", None),
        }
    };
    assert!(
        matches!(step0, EuclidBlockStep::LowerBound(142)),
        "non-curing span-8 room=0 expected LowerBound(142), got {:?}",
        step_tag(&step0)
    );
    assert_eq!(ev0, 3, "non-curing span-8 room=0 must charge 0 evals");
    assert!(!st0.valid);

    let mut ev1 = 3_u32;
    let mut st1 = EuclidBlockState::empty();
    queries.clear();
    let step1 = exact_next_cure_in_pnl_block_with_state(
        &pos,
        134,
        142,
        None,
        e_u256,
        PnlDirection::AtMark,
        U256::ZERO,
        10_007,
        26,
        2_000,
        13,
        1_000,
        1_754,
        36,
        &mut ev1,
        4,
        &mut frames,
        &mut queries,
        &mut st1,
    );
    assert!(
        matches!(step1, EuclidBlockStep::Exact(None)),
        "non-curing span-8 room=1 expected Exact(None)"
    );
    assert_eq!(ev1, 4, "non-curing span-8 room=1 must charge 1 eval");
    assert!(!st1.valid);
}
