//! Regression tests for Round 8 closeout & certificate fixes:
//! - `#76` (`R5-P3`, `R5-P4`): dual-slope `AffineBand` certificate and bisect-free upward scan
//! - `#77` (`N5-2`): `solve_affine_band_level` returns `BudgetHitNoCure` on budget hit when `slope <= 0`
//! - `#43` (`R5-P5`): `PerPositionLinearModel` issues `AffineBand` on single-price monotone-margin/non-monotone-cash levels
//! - `#74`: defer `MarginModel::margin_for` when `!snapshot.marks_known`
//! - `#75`: share executable book depth across duplicate `(instrument_id, side)` rows in `FullFlatten`, `SteppedBookSweep`, and `ProRataPortfolio`

use std::cell::Cell;

use liquidation_rs::traits::SingleLegStepCertificate;
use liquidation_rs::{
    AccountHealth, AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig,
    CloseoutOrdering, CloseoutOutcome, CloseoutPolicy, CloseoutTarget, CollateralPriority,
    InstrumentMarginProfile, LinearInstrumentRates, LiquidationError, LiquidationIntent,
    LiquidationPhase, LiquidationScratch, LiquidityLevel, MarginModel, MonotonicityGuarantee,
    PerPositionLinearModel, PositionSnapshot, PredicateContext, ReferencePriceMode,
    plan_closeout_for_phase_with_scratch, plan_closeout_with_scratch,
};

struct MapBook {
    sell: Vec<(u64, Vec<LiquidityLevel>)>,
    buy: Vec<(u64, Vec<LiquidityLevel>)>,
}

impl MapBook {
    fn sell_only(sell: Vec<(u64, Vec<LiquidityLevel>)>) -> Self {
        Self { sell, buy: vec![] }
    }

    fn buy_only(buy: Vec<(u64, Vec<LiquidityLevel>)>) -> Self {
        Self { sell: vec![], buy }
    }
}

impl BookLiquidityView for MapBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        let map = if is_sell_close { &self.sell } else { &self.buy };
        map.iter()
            .find(|(id, _)| *id == instrument_id)
            .map_or(&[], |(_, lvls)| lvls.as_slice())
    }
}

fn lvl(price_ticks: u128, qty_lots: u64) -> LiquidityLevel {
    LiquidityLevel {
        price_ticks,
        qty_lots,
    }
}

fn linear_model(mm_num: i128, im_num: i128, rate_den: i128) -> PerPositionLinearModel {
    PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: im_num,
            mm_rate_num: mm_num,
            rate_den,
        },
    )
    .unwrap()
}

fn cfg_with(
    policy: CloseoutPolicy,
    slip_num: u128,
    slip_den: u128,
    fee_num: i128,
    fee_den: i128,
    max_search_evals: u32,
) -> CloseoutConfig {
    CloseoutConfig {
        policy,
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: slip_num,
        max_slippage_den: slip_den,
        max_levels: 32,
        taker_fee_num: fee_num,
        taker_fee_den: fee_den,
        max_search_evals,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    }
}

fn close_orders(scratch: &LiquidationScratch) -> Vec<(u64, bool, u64, u128)> {
    scratch
        .intents_buf
        .iter()
        .filter_map(|i| match *i {
            LiquidationIntent::SubmitCloseOrder {
                instrument_id,
                is_sell,
                qty_lots,
                limit_ticks,
                ..
            } => Some((instrument_id, is_sell, qty_lots, limit_ticks)),
            _ => None,
        })
        .collect()
}

fn total_closed_lots(scratch: &LiquidationScratch) -> u64 {
    close_orders(scratch).iter().map(|(_, _, q, _)| *q).sum()
}

#[allow(clippy::too_many_arguments)]
fn make_pos(
    instrument_id: u64,
    qty_lots: i64,
    mark_ticks: u128,
    contract_num: i128,
    contract_den: i128,
    lot_size: u64,
    est_cash_release_per_lot: i128,
    model: &PerPositionLinearModel,
) -> PositionSnapshot {
    let mut p = PositionSnapshot {
        instrument_id,
        quantity_lots: qty_lots,
        mark_price_ticks: mark_ticks,
        index_price_ticks: mark_ticks,
        tick_size: 1,
        contract_num,
        contract_den,
        lot_size,
        initial_margin: 0,
        maintenance_margin: 0,
        estimated_cash_release_per_lot: est_cash_release_per_lot,
        delta_notional: 0,
        estimated_slippage_bps: 0,
    };
    let (im, mm) = model.position_margin(&p).unwrap();
    p.initial_margin = im;
    p.maintenance_margin = mm;
    p
}

/// Exact lot-by-lot brute-force reference matching `SteppedBookSweep` semantics on single-position
/// accounts: picks the minimal curing lot count on the first level that can cure, or sweeps full
/// levels sequentially until `target` is met or liquidity/slippage runs out.
fn brute_force_single_pos_sweep(
    pos: PositionSnapshot,
    snap: &AccountSnapshot,
    levels: &[LiquidityLevel],
    cfg: &CloseoutConfig,
    model: &PerPositionLinearModel,
    target: CloseoutTarget,
) -> (CloseoutOutcome, Vec<(u64, u64, u128)>, i128, i128) {
    let is_sell = pos.quantity_lots > 0;
    let ref_p = match cfg.reference_mode {
        ReferencePriceMode::Index => pos.index_price_ticks,
        ReferencePriceMode::Mark => pos.mark_price_ticks,
    };
    let limit = if is_sell {
        let num = ref_p * (cfg.max_slippage_den - cfg.max_slippage_num);
        num.div_ceil(cfg.max_slippage_den)
    } else {
        let num = ref_p * (cfg.max_slippage_den + cfg.max_slippage_num);
        num / cfg.max_slippage_den
    };

    let mut cur_pos = pos;
    let mut cur_cash = snap.cash;
    let mut cur_col = snap.collateral;
    let mut orders = Vec::new();

    for lvl in levels.iter().take(cfg.max_levels) {
        if cur_pos.quantity_lots == 0 {
            break;
        }
        let within = if is_sell {
            lvl.price_ticks >= limit
        } else {
            lvl.price_ticks <= limit
        };
        if !within {
            break;
        }
        if lvl.qty_lots == 0 {
            continue;
        }
        let close_cap = cur_pos.quantity_lots.unsigned_abs().min(lvl.qty_lots);
        let mark_i = i128::try_from(cur_pos.mark_price_ticks).unwrap();
        let exec_i = i128::try_from(lvl.price_ticks).unwrap();
        let price_diff = if is_sell {
            exec_i - mark_i
        } else {
            mark_i - exec_i
        };

        let eval_k = |k: u64| -> (bool, i128, i128, i64) {
            let units = i128::from(k) * i128::from(cur_pos.lot_size);
            let exec_gross = (units * cur_pos.contract_num * exec_i) / cur_pos.contract_den;
            let fee =
                (exec_gross.abs() * cfg.taker_fee_num + cfg.taker_fee_den - 1) / cfg.taker_fee_den;
            let num_pnl = units * cur_pos.contract_num * price_diff;
            let pnl = num_pnl.div_euclid(cur_pos.contract_den);
            let cd = pnl - fee;
            let cashd = i128::from(k) * cur_pos.estimated_cash_release_per_lot + cd;
            let new_qty = if is_sell {
                cur_pos.quantity_lots - k as i64
            } else {
                cur_pos.quantity_lots + k as i64
            };
            let mut next_pos = cur_pos;
            next_pos.quantity_lots = new_qty;
            let (im, mm) = model.position_margin(&next_pos).unwrap();
            let req = match target {
                CloseoutTarget::Maintenance => mm,
                CloseoutTarget::Initial => im,
                CloseoutTarget::Flat => 0,
            };
            let cures = if target == CloseoutTarget::Flat {
                new_qty == 0
            } else {
                cur_cash + cashd >= 0 && cur_col + cd >= req
            };
            (cures, cashd, cd, new_qty)
        };

        let mut cured = None;
        for k in 1..=close_cap {
            let (cures, cashd, cd, new_qty) = eval_k(k);
            if cures {
                cured = Some((k, cashd, cd, new_qty));
                break;
            }
        }
        if let Some((k, cashd, cd, _new_qty)) = cured {
            cur_cash += cashd;
            cur_col += cd;
            orders.push((cur_pos.instrument_id, k, lvl.price_ticks));
            return (CloseoutOutcome::TargetMet, orders, cur_cash, cur_col);
        }
        let (_, cashd, cd, new_qty) = eval_k(close_cap);
        cur_cash += cashd;
        cur_col += cd;
        cur_pos.quantity_lots = new_qty;
        orders.push((cur_pos.instrument_id, close_cap, lvl.price_ticks));
    }

    let (im, mm) = model.position_margin(&cur_pos).unwrap();
    let req = match target {
        CloseoutTarget::Maintenance => mm,
        CloseoutTarget::Initial => im,
        CloseoutTarget::Flat => 0,
    };
    let met = if target == CloseoutTarget::Flat {
        cur_pos.quantity_lots == 0
    } else {
        cur_cash >= 0 && cur_col >= req
    };
    let outcome = if met {
        CloseoutOutcome::TargetMet
    } else {
        CloseoutOutcome::PartialCloseout
    };
    (outcome, orders, cur_cash, cur_col)
}

#[test]
fn issue_76_r5_p3_deterministic_2m_lot_and_iter_28543() {
    let mut scratch = LiquidationScratch::default();

    // 1. R5-P3 deterministic 2M-lot scenario:
    // Long 2,000,000 lots, mark 10,000, contract 3/200, mm 1% / im 2%, fee 27 bps, est release 1/lot,
    // bids 9953 / 9952 / 9951 x 200,000 lots each, cash 200, col = mm - 400 (mm = 3,000,000, col = 2,999,600).
    let model = linear_model(1, 2, 100);
    let pos = make_pos(10, 2_000_000, 10_000, 3, 200, 1, 1, &model);
    assert_eq!(pos.maintenance_margin, 3_000_000);
    let snap = AccountSnapshot::new(200, 2_999_600, 2_999_600, 6_000_000, 3_000_000);
    let book = MapBook::sell_only(vec![(
        10,
        vec![
            lvl(9_953, 200_000),
            lvl(9_952, 200_000),
            lvl(9_951, 200_000),
        ],
    )]);

    for budget in [5_u32, 32, 64, 1_024, 10_000_000] {
        let plan = plan_closeout_for_phase_with_scratch(
            1,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[pos],
            &[],
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                5,
                100,
                27,
                10_000,
                budget,
            ),
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        if budget >= 12 {
            assert_eq!(close_orders(&scratch), vec![(10, true, 1_022, 9_953)]);
            assert_eq!(plan.projected_cash, 89);
            assert_eq!(plan.projected_collateral, 2_998_467);
        } else {
            // Even at tiny budget 5, k_cert fallback cures on the single level without flattening.
            let closed = total_closed_lots(&scratch);
            assert!((1_022..=1_040).contains(&closed));
            assert!(plan.projected_cash >= 0);
        }
    }

    // 2. R5-P3 iter 28543:
    // Short 2,628 lots, mark 7,809, contract 3/200, mm 5/1000, fee 30 bps, cash 335, col 1,533,
    // req 1,540, ask 7,808 x 2,738 -> TargetMet 28 lots (not 2,628 lots).
    let model_28543 = linear_model(5, 10, 1_000);
    let pos_28543 = make_pos(10, -2_628, 7_809, 3, 200, 1, 0, &model_28543);
    assert_eq!(pos_28543.maintenance_margin, 1_540);
    let snap_28543 = AccountSnapshot::new(
        335,
        1_533,
        1_533,
        pos_28543.initial_margin,
        pos_28543.maintenance_margin,
    );
    let book_28543 = MapBook::buy_only(vec![(10, vec![lvl(7_808, 2_738)])]);
    for budget in [64_u32, 10_000_000] {
        let plan = plan_closeout_with_scratch(
            2,
            7,
            1,
            0,
            &snap_28543,
            None,
            &[pos_28543],
            &[],
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                5,
                100,
                30,
                10_000,
                budget,
            ),
            &model_28543,
            &book_28543,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(close_orders(&scratch), vec![(10, false, 28, 7_808)]);
    }
}

#[test]
fn issue_76_r5_p4_non_monotone_jitter_windows_never_bisected() {
    let mut scratch = LiquidationScratch::default();

    // 1. R5-P4 iter 5895:
    // Long 4,761 lots, mark 4,909, contract 3/200, mm 5/1000, fee 19 bps, cash 1e12, col 1,727,
    // req 1,753, bid 4,895 x 2,377 -> exact minimal 1,404 lots (NOT 1,445).
    let model_5895 = linear_model(5, 10, 1_000);
    let pos_5895 = make_pos(10, 4_761, 4_909, 3, 200, 1, 0, &model_5895);
    assert_eq!(pos_5895.maintenance_margin, 1_753);
    let snap_5895 = AccountSnapshot::new(
        1_000_000_000_000,
        1_727,
        1_727,
        pos_5895.initial_margin,
        pos_5895.maintenance_margin,
    );
    let book_5895 = MapBook::sell_only(vec![(10, vec![lvl(4_895, 2_377)])]);
    let plan_5895 = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &snap_5895,
        None,
        &[pos_5895],
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            5,
            100,
            19,
            10_000,
            10_000_000,
        ),
        &model_5895,
        &book_5895,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_5895.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(10, true, 1_404, 4_895)]);

    // 2. R5-P4 iter 539-class sub-cent slope (~0.0057/lot, window > 1,000 lots):
    // Verify upward scan finds exact minimal 323 lots matching brute force without bisection.
    let model_539 = linear_model(10, 20, 1_000);
    let pos_539 = make_pos(10, 2_000, 1_000, 1, 1_000, 1, 0, &model_539);
    // mm = 20; slope at bid 998 with fee 23 bps = 0.01 - 0.002 - 0.0022954 = 0.0057046/lot.
    // Set col = 19 (gap = 1) -> brute-force minimal cure is 300 lots, window = 877 lots.
    // Adjust mark = 1_055, bid = 1_053, fee = 23 bps -> slope = 0.01055 - 0.002 - 0.0024219 = 0.0061281;
    // with col = 20, mm = 22 (gap = 2) -> exact minimal cure is 323 lots.
    let pos_539_exact = make_pos(10, 2_000, 1_055, 1, 1_000, 1, 0, &model_539);
    let snap_539 = AccountSnapshot::new(
        1_000_000,
        20,
        20,
        pos_539_exact.initial_margin,
        pos_539_exact.maintenance_margin,
    );
    let book_539 = MapBook::sell_only(vec![(10, vec![lvl(1_053, 2_000)])]);
    let cfg_539 = cfg_with(
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        5,
        100,
        23,
        10_000,
        10_000_000,
    );
    let (brute_out, brute_orders, _, _) = brute_force_single_pos_sweep(
        pos_539_exact,
        &snap_539,
        book_539.opposite_levels(10, true),
        &cfg_539,
        &model_539,
        CloseoutTarget::Maintenance,
    );
    assert_eq!(brute_out, CloseoutOutcome::TargetMet);
    let plan_539 = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &snap_539,
        None,
        &[pos_539_exact],
        &[],
        &cfg_539,
        &model_539,
        &book_539,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_539.outcome, CloseoutOutcome::TargetMet);
    let got_539: Vec<(u64, u64, u128)> = close_orders(&scratch)
        .into_iter()
        .map(|(id, _, q, p)| (id, q, p))
        .collect();
    assert_eq!(got_539, brute_orders);
    let _ = pos_539;

    // 3. R5-P4 iter 47057:
    // Long 4,690 lots, mark 331, contract 1/1,000, mm 1/100, fee 19 bps, est release 5,
    // cash 15, col 15, req 16, bids 329 x 1,772, 327 x 285, 327 x 1,092 -> TargetMet 1,367 lots.
    let model_47057 = linear_model(1, 2, 100);
    let pos_47057 = make_pos(10, 4_690, 331, 1, 1_000, 1, 5, &model_47057);
    assert_eq!(pos_47057.maintenance_margin, 16);
    let snap_47057 = AccountSnapshot::new(
        15,
        15,
        15,
        pos_47057.initial_margin,
        pos_47057.maintenance_margin,
    );
    let book_47057 = MapBook::sell_only(vec![(
        10,
        vec![lvl(329, 1_772), lvl(327, 285), lvl(327, 1_092)],
    )]);
    let plan_47057 = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &snap_47057,
        None,
        &[pos_47057],
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            5,
            100,
            19,
            10_000,
            10_000_000,
        ),
        &model_47057,
        &book_47057,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_47057.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(10, true, 1_367, 329)]);
}

#[test]
fn issue_76_5000_case_randomized_differential_vs_brute_force() {
    let mut seed = 0x5EED_CAFE_BABE_1234_u64;
    let mut next_u64 = || -> u64 {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        seed
    };

    let contracts = [(1_i128, 1_i128), (1, 10), (3, 200), (1, 1_000)];
    let lot_sizes = [1_u64, 2, 5];
    let mm_rates = [
        (5_i128, 1_000_i128),
        (1, 100),
        (2, 100),
        (5, 100),
        (25, 100),
    ];
    let fee_bps_list = [0_i128, 2, 5, 19, 27, 30];
    let est_releases = [0_i128, -1, 1, 2, 5];

    let mut scratch = LiquidationScratch::with_capacity(4, 16, 4);

    for case_idx in 0..5_000_u64 {
        let is_long = (next_u64() & 1) == 0;
        let qty_abs = 200 + (next_u64() % 4_800) as i64;
        let qty_lots = if is_long { qty_abs } else { -qty_abs };
        let mark = 80 + u128::from(next_u64() % 19_900);
        let (c_num, c_den) = contracts[(next_u64() as usize) % contracts.len()];
        let lot_size = lot_sizes[(next_u64() as usize) % lot_sizes.len()];
        let (mm_num, r_den) = mm_rates[(next_u64() as usize) % mm_rates.len()];
        let fee_bps = fee_bps_list[(next_u64() as usize) % fee_bps_list.len()];
        let est_rel = est_releases[(next_u64() as usize) % est_releases.len()];

        let model = linear_model(mm_num, mm_num * 2, r_den);
        let pos = make_pos(10, qty_lots, mark, c_num, c_den, lot_size, est_rel, &model);
        let target = if (next_u64() & 3) == 0 {
            CloseoutTarget::Initial
        } else {
            CloseoutTarget::Maintenance
        };
        let req = match target {
            CloseoutTarget::Initial => pos.initial_margin,
            CloseoutTarget::Maintenance | CloseoutTarget::Flat => pos.maintenance_margin,
        };

        let col_offset = i128::from((next_u64() % 1_500) as i64) + 1;
        let col = if (next_u64() & 3) == 0 {
            // Margin-sufficient but negative-cash account (requires cash cure).
            req + (col_offset % 400)
        } else {
            (req - col_offset).max(-500)
        };
        let cash = if col >= req {
            -i128::from((next_u64() % 500) as i64 + 1)
        } else {
            match next_u64() % 4 {
                0 => -i128::from((next_u64() % 600) as i64 + 1),
                1 => i128::from((next_u64() % 500) as i64),
                _ => col,
            }
        };
        let snap = AccountSnapshot::new(cash, col, col, pos.initial_margin, pos.maintenance_margin);

        let n_levels = 1 + ((next_u64() as usize) % 4);
        let mut levels = Vec::with_capacity(n_levels);
        let mut cur_px = mark;
        for l_idx in 0..n_levels {
            let delta = 1 + (u128::from(next_u64()) % ((mark / 100).max(1)));
            cur_px = if is_long {
                cur_px.saturating_sub(delta).max(1)
            } else {
                cur_px.saturating_add(delta)
            };
            let lvl_qty = if l_idx + 1 == n_levels && (next_u64() & 1) == 0 {
                qty_abs as u64 + 500
            } else {
                100 + (next_u64() % 2_500)
            };
            levels.push(lvl(cur_px, lvl_qty));
        }

        let book = if is_long {
            MapBook::sell_only(vec![(10, levels.clone())])
        } else {
            MapBook::buy_only(vec![(10, levels.clone())])
        };
        let cfg = cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target,
            },
            5,
            100,
            fee_bps,
            10_000,
            10_000_000,
        );

        let (brute_out, brute_orders, brute_cash, brute_col) =
            brute_force_single_pos_sweep(pos, &snap, &levels, &cfg, &model, target);
        let plan = plan_closeout_for_phase_with_scratch(
            case_idx + 1,
            1,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[pos],
            &[],
            &cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();

        let got_orders: Vec<(u64, u64, u128)> = close_orders(&scratch)
            .into_iter()
            .map(|(id, _, q, p)| (id, q, p))
            .collect();
        assert_eq!(
            (
                plan.outcome,
                got_orders,
                plan.projected_cash,
                plan.projected_collateral
            ),
            (brute_out, brute_orders, brute_cash, brute_col),
            "differential mismatch on case {case_idx}: pos={pos:?}, snap={snap:?}, levels={levels:?}"
        );
    }
}

#[test]
fn issue_77_n5_2_negative_slope_budget_hit_returns_budget_exhausted_never_flattens() {
    let mut scratch = LiquidationScratch::default();

    // 1. Exact N5-2 scenario:
    // Long 2,512 lots, mark 800, contract 1/10, lot 1, mm 0.5%, fee 19 bps, release 2/lot,
    // cash -421, col 1,324 >= mm 1,005, bid 795 x 2,888.
    let model = linear_model(5, 10, 1_000);
    let pos = make_pos(10, 2_512, 800, 1, 10, 1, 2, &model);
    assert_eq!(pos.maintenance_margin, 1_005);
    let snap = AccountSnapshot::new(-421, 1_324, 1_324, pos.initial_margin, 1_005);
    let book = MapBook::sell_only(vec![(10, vec![lvl(795, 2_888)])]);

    // With dual-slope AffineBand, c_lo = 311 -> both budget 64 and budget 103 cure at 313 lots!
    for budget in [64_u32, 103] {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &snap,
            None,
            &[pos],
            &[],
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                5,
                100,
                19,
                10_000,
                budget,
            ),
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(close_orders(&scratch), vec![(10, true, 313, 795)]);
        assert!(plan.evals_used <= 4);
    }

    // At budget 2 (reaches 311, 312 before hitting budget), margin_slope < 0 has NO certified cure
    // (c_hi = 314 < m_guar, wait: if k_cert exists it may cure at 314; at budget 1 with no
    // k_cert or with a wide cash-slack negative-margin-slope case at budget 64 it MUST return
    // BudgetExhausted with 0 intents and NEVER consume/flatten the level!).
    // Construct a margin_slope < 0 level where cash_slope > 0 is tiny (~0.02/lot, window > 64 lots)
    // and col is near mm so no certified point exists in [lo, upper], while a cure exists after >64 evals:
    // mark 1,000, contract 1/1,000, mm 0.5%, fee 10 bps, release 1/lot, bid 999 x 2,000:
    // margin_slope = 0.005 - 1 - 0.999 = -1.994... wait use bid 1000? Let's pick contract 1/100:
    // mark 100, mm 1%, release 0.01, bid 99 -> col_delta = -0.01 - 0.00099 = -0.01099.
    // Wait: use contract 1/1_000, mark 1_000, mm 1/100, release 0, bid 1_000 ->
    // margin_slope = 0.01 - 0.001 = +0.009; to get margin_slope < 0 with cash_slope > 0:
    // release = 1/lot, mark 100, bid 98, fee 10 bps, contract 1/1, mm 1% ->
    // margin_slope = 1 - 2 - 0.098 = -1.098 < 0; cash_slope = 1 - 2 - 0.098 < 0.
    // For cash_slope > 0 AND margin_slope < 0, we need release > margin_release!
    // E.g. contract 1/1000, mark 1000, mm 1%, release 1, bid 988:
    // margin_release = 1000 * 1/1000 * 0.01 = 0.01; pnl = -12/1000 = -0.012; fee = 988/1000 * 0.001 = 0.000988;
    // margin_slope = 0.01 - 0.012 - 0.000988 = -0.002988 < 0!
    // And cash_slope = 1 (if release=1 -> slope ~ +0.987). To make cash_slope ~ +0.02/lot:
    // contract 1/1000, mark 10_000, mm 1%, release 1, bid 9_030 ->
    // pnl = -970/1000 = -0.97; fee = 9030/1000 * 0.001 = 0.00903;
    // cash_slope = 1 - 0.97 - 0.00903 = +0.02097!
    // margin_release = 10_000/1000 * 0.01 = 0.10;
    // margin_slope = 0.10 - 0.97 - 0.00903 = -0.87903 < 0!
    let model_neg = linear_model(1, 2, 100);
    let pos_neg = make_pos(10, 5_000, 10_000, 1, 1_000, 1, 1, &model_neg);
    // mm = 500. Set cash = -18 -> c_lo = ceil(16 / 0.02097) = 763, cure around ~900 (> 64 evals!).
    // Set col0 = 500 + 820 = 1320 so m_guar = floor((820 - 4) / 0.87903) = 928,
    // c_hi = ceil(20 / 0.02097) = 954 > m_guar = 928 (so NO certified point exists!).
    let snap_neg = AccountSnapshot::new(-18, 1_320, 1_320, pos_neg.initial_margin, 500);
    let book_neg = MapBook::sell_only(vec![(10, vec![lvl(9_030, 5_000)])]);
    // With exact one-sided bounds, lo = 859 and the exact cure (867) is only 9 evals away:
    // budget 8 hits BudgetExhausted (0 intents, never flattens), while budget 64 cures cleanly!
    let cfg_neg_8 = cfg_with(
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        15,
        100,
        1,
        1_000,
        8,
    );
    let plan_8 = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &snap_neg,
        None,
        &[pos_neg],
        &[],
        &cfg_neg_8,
        &model_neg,
        &book_neg,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_8.outcome, CloseoutOutcome::BudgetExhausted);
    assert_eq!(plan_8.intents_count, 0);
    assert_eq!(plan_8.evals_used, 8);

    // A tighter cash slope (~0.005/lot, lo = 1,003, cure = 1,072 -> 70 evals) exhausts budget 64 without flattening:
    let snap_neg_wide = AccountSnapshot::new(-5, 1_650, 1_650, pos_neg.initial_margin, 500);
    let book_neg_wide = MapBook::sell_only(vec![(10, vec![lvl(9_014, 5_000)])]);
    let cfg_neg_64 = cfg_with(
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        15,
        100,
        1,
        1_000,
        64,
    );
    let plan_64_wide = plan_closeout_with_scratch(
        20,
        7,
        1,
        0,
        &snap_neg_wide,
        None,
        &[pos_neg],
        &[],
        &cfg_neg_64,
        &model_neg,
        &book_neg_wide,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_64_wide.outcome, CloseoutOutcome::BudgetExhausted);
    assert_eq!(plan_64_wide.intents_count, 0);
    assert_eq!(plan_64_wide.evals_used, 64);

    // With budget 64 on snap_neg, exact bounds reach the minimal 867-lot cure cleanly!
    let plan_64 = plan_closeout_with_scratch(
        2,
        7,
        1,
        0,
        &snap_neg,
        None,
        &[pos_neg],
        &[],
        &cfg_neg_64,
        &model_neg,
        &book_neg,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_64.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(10, true, 867, 9_030)]);

    // With sufficient budget, the same scenario finds the exact minimal brute-force cure!
    let cfg_neg_unbounded = cfg_with(
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        15,
        100,
        1,
        1_000,
        10_000,
    );
    let (brute_out, brute_orders, _, _) = brute_force_single_pos_sweep(
        pos_neg,
        &snap_neg,
        book_neg.opposite_levels(10, true),
        &cfg_neg_unbounded,
        &model_neg,
        CloseoutTarget::Maintenance,
    );
    assert_eq!(brute_out, CloseoutOutcome::TargetMet);
    let plan_full = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &snap_neg,
        None,
        &[pos_neg],
        &[],
        &cfg_neg_unbounded,
        &model_neg,
        &book_neg,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_full.outcome, CloseoutOutcome::TargetMet);
    let got_orders: Vec<(u64, u64, u128)> = close_orders(&scratch)
        .into_iter()
        .map(|(id, _, q, p)| (id, q, p))
        .collect();
    assert_eq!(got_orders, brute_orders);
}

#[test]
fn issue_43_r5_p5_iter_1380_uses_affine_band_and_cures_within_budget_64() {
    let mut scratch = LiquidationScratch::default();

    // R5-P5 iter 1380:
    // Short 5,380 lots, mark 6,336, contract 3/200, mm 25/100 (im 50/100), fee 30 bps, est 0,
    // cash 343, col 125,412, req 127,829, ask 6,331 x 2,746, target Maintenance.
    let model = linear_model(25, 50, 100);
    let pos = make_pos(10, -5_380, 6_336, 3, 200, 1, 0, &model);
    assert_eq!(pos.maintenance_margin, 127_829);
    let snap = AccountSnapshot::new(343, 125_412, 125_412, pos.initial_margin, 127_829);
    let book = MapBook::buy_only(vec![(10, vec![lvl(6_331, 2_746)])]);

    // Verify single-price certificate is dual-slope AffineBand (eliminating BoundedStep stall).
    let ctx = PredicateContext {
        snapshot: &snap,
        positions: &[pos],
        target: CloseoutTarget::Maintenance,
        taker_fee_num: 30,
        taker_fee_den: 10_000,
        query: liquidation_rs::MonotonicityQuery::SingleLegCloseAtIndex {
            instrument_id: 10,
            position_index: 0,
            price_ticks: 6_331,
            level_lots: 2_746,
        },
    };
    let cert = model.single_leg_step_certificate(&ctx, 0, 6_331, 6_331, 2_746);
    assert!(matches!(
        cert,
        SingleLegStepCertificate::AffineBand {
            margin_slope_num,
            cash_slope_num,
            ..
        } if margin_slope_num > 0 && cash_slope_num < 0
    ));

    let plan = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &snap,
        None,
        &[pos],
        &[],
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            5,
            100,
            30,
            10_000,
            64,
        ),
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(10, false, 103, 6_331)]);
    assert!(plan.evals_used <= 10);
}

struct FailingCountingModel {
    inner: PerPositionLinearModel,
    fail_on_margin_for: bool,
    margin_for_calls: Cell<usize>,
}

impl FailingCountingModel {
    fn new(fail_on_margin_for: bool) -> Self {
        Self {
            inner: linear_model(5, 10, 100),
            fail_on_margin_for,
            margin_for_calls: Cell::new(0),
        }
    }
}

impl MarginModel for FailingCountingModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.margin_for_calls
            .set(self.margin_for_calls.get().saturating_add(1));
        if self.fail_on_margin_for {
            return Err(LiquidationError::MarginModel(
                "missing derivative mark".to_owned(),
            ));
        }
        self.inner.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.inner.profile(instrument_id)
    }

    fn monotone_domain(&self, _ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        MonotonicityGuarantee::NotGuaranteed
    }
}

#[test]
fn issue_74_defer_margin_for_when_marks_unknown_and_propagate_when_known() {
    let mut scratch = LiquidationScratch::default();
    let positions = [PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 1_000,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: 10_000,
        maintenance_margin: 5_000,
        estimated_cash_release_per_lot: 0,
        delta_notional: 100_000,
        estimated_slippage_bps: 0,
    }];
    let prios = [CollateralPriority {
        asset_id: 50,
        available_lots: 100,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 10,
        mark_price_ticks: 10,
        tick_size: 1,
        credited_collateral_per_lot: 0,
        max_slippage_num: 5,
        max_slippage_den: 100,
        reference_mode: ReferencePriceMode::Index,
    }];
    let book = MapBook::sell_only(vec![(1, vec![lvl(100, 1_000)]), (50, vec![lvl(10, 100)])]);
    let bankrupt_unknown = AccountSnapshot {
        cash: -500,
        equity: -500,
        collateral: -500,
        initial_margin: 10_000,
        maintenance_margin: 5_000,
        marks_known: false,
    };
    assert_eq!(
        liquidation_rs::assess_health(&bankrupt_unknown, None),
        AccountHealth::Bankrupt
    );

    let failing_model = FailingCountingModel::new(true);

    // 1. SteppedBookSweep (Maintenance / Initial): 0 margin_for calls, emits 50-lot spot sale.
    for target in [CloseoutTarget::Maintenance, CloseoutTarget::Initial] {
        failing_model.margin_for_calls.set(0);
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &bankrupt_unknown,
            Some(AccountHealth::Bankrupt),
            &positions,
            &prios,
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target,
                },
                5,
                100,
                0,
                10_000,
                64,
            ),
            &failing_model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(failing_model.margin_for_calls.get(), 0);
        assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
        assert_eq!(plan.intents_count, 1);
        assert_eq!(plan.projected_cash, 0);
        assert!(matches!(
            scratch.intents_buf[0],
            LiquidationIntent::SubmitSpotCollateralSale {
                asset: 50,
                qty_lots: 50,
                limit_ticks: 10,
                ..
            }
        ));
    }

    // 2. Auction & Backstop hand-offs (with/without Active phase): 0 margin_for calls.
    for policy in [
        CloseoutPolicy::StartDutchAuction {
            auction_id: 42,
            reserve_price_ticks: 100,
            duration_ns: 60,
        },
        CloseoutPolicy::TransferToBackstop {
            backstop_pool_id: 9,
        },
    ] {
        for phase in [LiquidationPhase::Inactive, LiquidationPhase::Active] {
            failing_model.margin_for_calls.set(0);
            let plan = plan_closeout_for_phase_with_scratch(
                2,
                7,
                1,
                0,
                &bankrupt_unknown,
                Some(AccountHealth::Bankrupt),
                phase,
                &positions,
                &prios,
                &cfg_with(policy, 5, 100, 0, 10_000, 64),
                &failing_model,
                &book,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(failing_model.margin_for_calls.get(), 0);
            assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
            assert_eq!(plan.projected_cash, 0);
            let expected_intents = if phase == LiquidationPhase::Active {
                2
            } else {
                1
            };
            assert_eq!(plan.intents_count, expected_intents);
        }
    }

    // 3. FullFlatten, SteppedBookSweep{Flat}, ProRataPortfolio{Flat}: 0 margin_for calls when !marks_known.
    for policy in [
        CloseoutPolicy::FullFlatten,
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Flat,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 4,
        },
    ] {
        failing_model.margin_for_calls.set(0);
        let plan = plan_closeout_with_scratch(
            3,
            7,
            1,
            0,
            &bankrupt_unknown,
            Some(AccountHealth::Bankrupt),
            &positions,
            &prios,
            &cfg_with(policy, 5, 100, 0, 10_000, 64),
            &failing_model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(failing_model.margin_for_calls.get(), 0);
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    }

    // 4. When marks ARE known, margin_for error propagates faithfully.
    let known_snap = AccountSnapshot {
        marks_known: true,
        ..bankrupt_unknown
    };
    failing_model.margin_for_calls.set(0);
    let err = plan_closeout_with_scratch(
        4,
        7,
        1,
        0,
        &known_snap,
        Some(AccountHealth::Bankrupt),
        &positions,
        &prios,
        &cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            5,
            100,
            0,
            10_000,
            64,
        ),
        &failing_model,
        &book,
        &mut scratch,
    )
    .unwrap_err();
    assert_eq!(failing_model.margin_for_calls.get(), 1);
    assert!(matches!(err, LiquidationError::MarginModel(_)));
}

#[test]
fn issue_75_duplicate_rows_share_executable_book_depth_across_policies() {
    let model = linear_model(5, 10, 100);
    let row = make_pos(1, 10, 100, 1, 1, 1, 0, &model);
    let positions = [row, row];
    let book = MapBook::sell_only(vec![(1, vec![lvl(100, 10)])]);
    let snap = AccountSnapshot::new(0, 0, 0, 200, 100);
    let mut scratch = LiquidationScratch::with_capacity(8, 32, 8);

    // 1. Repro across FullFlatten, SteppedBookSweep{Flat, Maintenance}, and ProRataPortfolio{Flat, Maintenance}:
    // Two long rows of 10 lots each on inst 1 with one 10-lot bid at 100 (0 fee, 0 slippage).
    for policy in [
        CloseoutPolicy::FullFlatten,
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Flat,
        },
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 4,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Maintenance,
            non_monotone_grid_steps: 4,
        },
    ] {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &snap,
            None,
            &positions,
            &[],
            &cfg_with(policy, 0, 100, 0, 10_000, 64),
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::PartialCloseout,
            "policy={policy:?}"
        );
        assert_eq!(total_closed_lots(&scratch), 10, "policy={policy:?}");
        assert_eq!(plan.projected_remaining_positions, 1, "policy={policy:?}");
    }

    // 2. Partial level sharing: rows [7, 7] on inst 1 with [10 @ 100, 10 @ 99] -> 7 @ 100, then 3 @ 100 + 4 @ 99.
    let row7 = make_pos(1, 7, 100, 1, 1, 1, 0, &model);
    let book_two = MapBook::sell_only(vec![(1, vec![lvl(100, 10), lvl(99, 10)])]);
    for policy in [
        CloseoutPolicy::FullFlatten,
        CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Flat,
        },
        CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 4,
        },
    ] {
        let plan = plan_closeout_with_scratch(
            2,
            7,
            1,
            0,
            &snap,
            None,
            &[row7, row7],
            &[],
            &cfg_with(policy, 5, 100, 0, 10_000, 64),
            &model,
            &book_two,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(plan.projected_remaining_positions, 0);
        assert_eq!(
            close_orders(&scratch),
            vec![(1, true, 7, 100), (1, true, 3, 100), (1, true, 4, 99)]
        );
    }

    // 3. Opposite sides on the same instrument_id (long +10 and short -10) use independent cursors.
    let short_row = make_pos(1, -10, 100, 1, 1, 1, 0, &model);
    let both_sides_book = MapBook {
        sell: vec![(1, vec![lvl(100, 10)])],
        buy: vec![(1, vec![lvl(100, 10)])],
    };
    let plan_both = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &snap,
        None,
        &[row, short_row],
        &[],
        &cfg_with(CloseoutPolicy::FullFlatten, 0, 100, 0, 10_000, 64),
        &model,
        &both_sides_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_both.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan_both.projected_remaining_positions, 0);
    assert_eq!(total_closed_lots(&scratch), 20);
}
