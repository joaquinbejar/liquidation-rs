//! Regression tests for Issue #76 (`R6-1` / `R6-P2`) and `#43` residual:
//! exact one-sided rounding cure bounds (`MarginModel::exact_single_leg_cure_bounds`),
//! exact margin-drop jumping (`MarginModel::next_margin_drop_k`), and proactive
//! analytic/certified probing with bisection tightening in `solve_affine_band_level`.

use liquidation_rs::traits::SingleLegStepCertificate;
use liquidation_rs::{
    AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOrdering,
    CloseoutOutcome, CloseoutPolicy, CloseoutTarget, InstrumentMarginProfile,
    LinearInstrumentRates, LiquidationError, LiquidationIntent, LiquidationPhase,
    LiquidationScratch, LiquidityLevel, MarginModel, MonotonicityGuarantee, MonotonicityQuery,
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

#[allow(clippy::too_many_arguments)]
fn eval_single_k(
    pos: &PositionSnapshot,
    snap: &AccountSnapshot,
    exec_ticks: u128,
    k: u64,
    fee_num: i128,
    fee_den: i128,
    base_other_req: i128,
    model: &PerPositionLinearModel,
    target: CloseoutTarget,
) -> (bool, i128, i128, i128) {
    let is_sell = pos.quantity_lots > 0;
    let mark_i = i128::try_from(pos.mark_price_ticks).unwrap();
    let exec_i = i128::try_from(exec_ticks).unwrap();
    let price_diff = if is_sell {
        exec_i - mark_i
    } else {
        mark_i - exec_i
    };
    let units = i128::from(k) * i128::from(pos.lot_size);
    let exec_gross = (units * pos.contract_num * exec_i) / pos.contract_den;
    let fee = (exec_gross.abs() * fee_num + fee_den - 1) / fee_den;
    let pnl = (units * pos.contract_num * price_diff).div_euclid(pos.contract_den);
    let col_delta = pnl - fee;
    let cash_delta = i128::from(k) * pos.estimated_cash_release_per_lot + col_delta;

    let mut next_pos = *pos;
    next_pos.quantity_lots = if is_sell {
        pos.quantity_lots - k as i64
    } else {
        pos.quantity_lots + k as i64
    };
    let (im, mm) = model.position_margin(&next_pos).unwrap();
    let req = base_other_req
        + match target {
            CloseoutTarget::Maintenance => mm,
            CloseoutTarget::Initial => im,
            CloseoutTarget::Flat => 0,
        };
    let cand_cash = snap.cash + cash_delta;
    let cand_col = snap.collateral + col_delta;
    let cures = cand_cash >= 0 && cand_col >= req;
    (cures, cand_cash, cand_col, req)
}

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
        let cur_snap = AccountSnapshot::new(cur_cash, cur_col, cur_col, 0, 0);

        let mut cured = None;
        for k in 1..=close_cap {
            let (cures, cand_cash, cand_col, _) = eval_single_k(
                &cur_pos,
                &cur_snap,
                lvl.price_ticks,
                k,
                cfg.taker_fee_num,
                cfg.taker_fee_den,
                0,
                model,
                target,
            );
            if cures {
                cured = Some((k, cand_cash, cand_col));
                break;
            }
        }
        if let Some((k, cand_cash, cand_col)) = cured {
            orders.push((cur_pos.instrument_id, k, lvl.price_ticks));
            return (CloseoutOutcome::TargetMet, orders, cand_cash, cand_col);
        }
        let (_, cand_cash, cand_col, _) = eval_single_k(
            &cur_pos,
            &cur_snap,
            lvl.price_ticks,
            close_cap,
            cfg.taker_fee_num,
            cfg.taker_fee_den,
            0,
            model,
            target,
        );
        cur_cash = cand_cash;
        cur_col = cand_col;
        cur_pos.quantity_lots = if is_sell {
            cur_pos.quantity_lots - close_cap as i64
        } else {
            cur_pos.quantity_lots + close_cap as i64
        };
        orders.push((cur_pos.instrument_id, close_cap, lvl.price_ticks));
    }

    let (im, mm) = model.position_margin(&cur_pos).unwrap();
    let req = match target {
        CloseoutTarget::Maintenance => mm,
        CloseoutTarget::Initial => im,
        CloseoutTarget::Flat => 0,
    };
    let outcome = if cur_cash >= 0 && cur_col >= req {
        CloseoutOutcome::TargetMet
    } else {
        CloseoutOutcome::PartialCloseout
    };
    (outcome, orders, cur_cash, cur_col)
}

#[test]
fn issue_76_c7_never_curing_levels_take_zero_evals_across_all_budgets() {
    let mut scratch = LiquidationScratch::default();
    let model = linear_model(1, 2, 100);

    for l_lots in [10_000_u64, 100_000, 1_000_000] {
        let pos = make_pos(10, l_lots as i64, 1_000_000, 1, 1_000_000, 1, 0, &model);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            pos.maintenance_margin - 4,
            pos.maintenance_margin - 4,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = MapBook::sell_only(vec![(10, vec![lvl(992_681, l_lots)])]);
        for budget in [32_u32, 64, 1_024, u32::MAX] {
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
                    27,
                    10_000,
                    budget,
                ),
                &model,
                &book,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(plan.outcome, CloseoutOutcome::PartialCloseout);
            assert_eq!(plan.evals_used, 0);
            assert_eq!(total_closed_lots(&scratch), l_lots);
        }
    }

    // At L = 10_000_000, a cure DOES exist at 5_265_200 lots: check all budgets cure without stalls!
    let l_10m = 10_000_000_u64;
    let pos_10m = make_pos(10, l_10m as i64, 1_000_000, 1, 1_000_000, 1, 0, &model);
    let snap_10m = AccountSnapshot::new(
        1_000_000_000_000,
        pos_10m.maintenance_margin - 4,
        pos_10m.maintenance_margin - 4,
        pos_10m.initial_margin,
        pos_10m.maintenance_margin,
    );
    let book_10m = MapBook::sell_only(vec![(10, vec![lvl(992_681, l_10m)])]);
    for budget in [32_u32, 64, 256, 1_024, u32::MAX] {
        let plan = plan_closeout_with_scratch(
            2,
            7,
            1,
            0,
            &snap_10m,
            None,
            &[pos_10m],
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
            &book_10m,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        let closed = total_closed_lots(&scratch);
        if budget >= 256 {
            assert_eq!(closed, 5_265_200);
            assert!(plan.evals_used <= 256, "evals={}", plan.evals_used);
        } else {
            // Budget-monotone reserved shrink bisection guarantees a near-minimal verified cure
            // within <= 1.15x of the exact 5_265_200 reference even at small budgets.
            assert!(
                (5_265_200..=((5_265_200 * 115) / 100)).contains(&closed) && closed < l_10m,
                "budget={budget} closed={closed}"
            );
        }
    }
}

#[test]
fn issue_76_round6_reproducers_at_small_and_unlimited_budgets() {
    let mut scratch = LiquidationScratch::default();

    // 1. N1a: short 1856, mark 309, 3/200, mm 1%, fee 2 bps, cash=col=86, rel -1, asks 311x1367, 313x250, 315x1744 -> 66 lots
    let m_n1a = linear_model(1, 2, 100);
    let p_n1a = make_pos(10, -1_856, 309, 3, 200, 1, -1, &m_n1a);
    let s_n1a = AccountSnapshot::new(86, 86, 86, p_n1a.initial_margin, p_n1a.maintenance_margin);
    let b_n1a = MapBook::buy_only(vec![(
        10,
        vec![lvl(311, 1_367), lvl(313, 250), lvl(315, 1_744)],
    )]);
    for budget in [32_u32, 64, 1_024, u32::MAX] {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &s_n1a,
            None,
            &[p_n1a],
            &[],
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                5,
                100,
                2,
                10_000,
                budget,
            ),
            &m_n1a,
            &b_n1a,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "N1a b={budget}");
        assert_eq!(
            close_orders(&scratch),
            vec![(10, false, 66, 311)],
            "N1a b={budget}"
        );
        assert!(plan.evals_used <= 10, "N1a evals={}", plan.evals_used);
    }

    // 2. N1b: long 2913, mark 358, 3/200, mm 0.5%, fee 19 bps, cash -32, col 78, rel +1, bids 357x364.. -> 195 lots
    let m_n1b = linear_model(5, 10, 1_000);
    let p_n1b = make_pos(10, 2_913, 358, 3, 200, 1, 1, &m_n1b);
    let s_n1b = AccountSnapshot::new(-32, 78, 78, p_n1b.initial_margin, p_n1b.maintenance_margin);
    let b_n1b = MapBook::sell_only(vec![(
        10,
        vec![lvl(357, 364), lvl(356, 499), lvl(354, 590), lvl(352, 483)],
    )]);
    for budget in [32_u32, 64, 1_024, u32::MAX] {
        let plan = plan_closeout_with_scratch(
            2,
            7,
            1,
            0,
            &s_n1b,
            None,
            &[p_n1b],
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
            &m_n1b,
            &b_n1b,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "N1b b={budget}");
        assert_eq!(
            close_orders(&scratch),
            vec![(10, true, 195, 357)],
            "N1b b={budget}"
        );
        assert!(plan.evals_used <= 16, "N1b evals={}", plan.evals_used);
    }

    // 3. N1c: short 1161 lots of 2 units, mark 520, 1/10, mm 0.5%, fee 30 bps, cash 554, col 596, ask 521x2634 -> 1065 lots
    let m_n1c = linear_model(5, 10, 1_000);
    let p_n1c = make_pos(10, -1_161, 520, 1, 10, 2, 0, &m_n1c);
    let s_n1c = AccountSnapshot::new(
        554,
        596,
        596,
        p_n1c.initial_margin,
        p_n1c.maintenance_margin,
    );
    let b_n1c = MapBook::buy_only(vec![(10, vec![lvl(521, 2_634)])]);
    for budget in [32_u32, 64, 1_024, u32::MAX] {
        let plan = plan_closeout_with_scratch(
            3,
            7,
            1,
            0,
            &s_n1c,
            None,
            &[p_n1c],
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
            &m_n1c,
            &b_n1c,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "N1c b={budget}");
        assert_eq!(
            close_orders(&scratch),
            vec![(10, false, 1_065, 521)],
            "N1c b={budget}"
        );
        assert!(plan.evals_used <= 32, "N1c evals={}", plan.evals_used);
    }

    // 4. N1d: long 1106, mark 300, 3/200, mm 0.5%, fee 10 bps, cash 1024, col 24, rel 5, bid 299x2424 -> 395 lots
    let m_n1d = linear_model(5, 10, 1_000);
    let p_n1d = make_pos(10, 1_106, 300, 3, 200, 1, 5, &m_n1d);
    let s_n1d = AccountSnapshot::new(
        1_024,
        24,
        24,
        p_n1d.initial_margin,
        p_n1d.maintenance_margin,
    );
    let b_n1d = MapBook::sell_only(vec![(10, vec![lvl(299, 2_424)])]);
    for budget in [32_u32, 64, 1_024, u32::MAX] {
        let plan = plan_closeout_with_scratch(
            4,
            7,
            1,
            0,
            &s_n1d,
            None,
            &[p_n1d],
            &[],
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                5,
                100,
                10,
                10_000,
                budget,
            ),
            &m_n1d,
            &b_n1d,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "N1d b={budget}");
        assert_eq!(
            close_orders(&scratch),
            vec![(10, true, 395, 299)],
            "N1d b={budget}"
        );
        assert!(plan.evals_used <= 16, "N1d evals={}", plan.evals_used);
    }

    // 5. R5-P4a (iter 5895): long 4761, mark 4909, 3/200, mm 0.5%, fee 19 bps, cash 1e12, col 1727, bid 4895x2377 -> 1404
    let m_p4a = linear_model(5, 10, 1_000);
    let p_p4a = make_pos(10, 4_761, 4_909, 3, 200, 1, 0, &m_p4a);
    let s_p4a = AccountSnapshot::new(
        1_000_000_000_000,
        1_727,
        1_727,
        p_p4a.initial_margin,
        p_p4a.maintenance_margin,
    );
    let b_p4a = MapBook::sell_only(vec![(10, vec![lvl(4_895, 2_377)])]);
    for budget in [32_u32, 64, 1_024, u32::MAX] {
        let plan = plan_closeout_with_scratch(
            5,
            7,
            1,
            0,
            &s_p4a,
            None,
            &[p_p4a],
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
            &m_p4a,
            &b_p4a,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "P4a b={budget}");
        assert_eq!(
            close_orders(&scratch),
            vec![(10, true, 1_404, 4_895)],
            "P4a b={budget}"
        );
        assert!(plan.evals_used <= 16, "P4a evals={}", plan.evals_used);
    }

    // 6. R5-P4c (iter 47057): long 4690, mark 331, 1/1000, mm 1%, fee 19 bps, rel 5, cash=col=15, bids 329x1772... -> 1367
    let m_p4c = linear_model(1, 2, 100);
    let p_p4c = make_pos(10, 4_690, 331, 1, 1_000, 1, 5, &m_p4c);
    let s_p4c = AccountSnapshot::new(15, 15, 15, p_p4c.initial_margin, p_p4c.maintenance_margin);
    let b_p4c = MapBook::sell_only(vec![(
        10,
        vec![lvl(329, 1_772), lvl(327, 285), lvl(327, 1_092)],
    )]);
    for budget in [32_u32, 64, 1_024, u32::MAX] {
        let plan = plan_closeout_with_scratch(
            6,
            7,
            1,
            0,
            &s_p4c,
            None,
            &[p_p4c],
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
            &m_p4c,
            &b_p4c,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "P4c b={budget}");
        assert_eq!(
            close_orders(&scratch),
            vec![(10, true, 1_367, 329)],
            "P4c b={budget}"
        );
        assert!(plan.evals_used <= 16, "P4c evals={}", plan.evals_used);
    }

    // 7. seed A iter 298: long 2651, mark 301, 1/1000, mm 1%, col 7, req 8, cash 242, bids 300x181, 300x327 -> PartialCloseout 508
    let m_298 = linear_model(1, 2, 100);
    let p_298 = make_pos(10, 2_651, 301, 1, 1_000, 1, 0, &m_298);
    assert_eq!(p_298.maintenance_margin, 8);
    let s_298 = AccountSnapshot::new(242, 7, 7, p_298.initial_margin, 8);
    let b_298 = MapBook::sell_only(vec![(10, vec![lvl(300, 181), lvl(300, 327)])]);
    for budget in [32_u32, 64, 1_024, u32::MAX] {
        let plan = plan_closeout_with_scratch(
            7,
            7,
            1,
            0,
            &s_298,
            None,
            &[p_298],
            &[],
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                5,
                100,
                0,
                10_000,
                budget,
            ),
            &m_298,
            &b_298,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::PartialCloseout,
            "seed A iter 298 b={budget}"
        );
        assert_eq!(total_closed_lots(&scratch), 508);
        assert!(plan.evals_used <= 4, "iter 298 evals={}", plan.evals_used);
    }

    // 8. C4.e: long 517, mark 597, 1/100, mm 1.5%, fee 1 bp, rel 5, cash 1041, col 41, mm 47, bid 589x3134 -> PartialCloseout 517
    let m_c4e = linear_model(15, 30, 1_000);
    let p_c4e = make_pos(10, 517, 597, 1, 100, 1, 5, &m_c4e);
    assert_eq!(p_c4e.maintenance_margin, 47);
    let s_c4e = AccountSnapshot::new(1_041, 41, 41, p_c4e.initial_margin, 47);
    let b_c4e = MapBook::sell_only(vec![(10, vec![lvl(589, 3_134)])]);
    for budget in [32_u32, 64, 256, 1_024] {
        let plan = plan_closeout_with_scratch(
            8,
            7,
            1,
            0,
            &s_c4e,
            None,
            &[p_c4e],
            &[],
            &cfg_with(
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                5,
                100,
                1,
                10_000,
                budget,
            ),
            &m_c4e,
            &b_c4e,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::PartialCloseout,
            "C4.e b={budget}"
        );
        assert_eq!(total_closed_lots(&scratch), 517);
        assert!(plan.evals_used <= 16, "C4.e evals={}", plan.evals_used);
    }
}

#[test]
fn issue_76_c4_small_slope_large_window_jumps_and_cures_within_budget() {
    let mut scratch = LiquidationScratch::default();
    let model = linear_model(1, 2, 100);

    // c4 primary: L = 10_000_000, contract 1/1_000_000, gap = 2, bid 992_681 -> exact 2_632_600
    let pos_1m = make_pos(10, 10_000_000, 1_000_000, 1, 1_000_000, 1, 0, &model);
    let snap_1m = AccountSnapshot::new(
        1_000_000_000_000,
        pos_1m.maintenance_margin - 2,
        pos_1m.maintenance_margin - 2,
        pos_1m.initial_margin,
        pos_1m.maintenance_margin,
    );
    let book_1m = MapBook::sell_only(vec![(10, vec![lvl(992_681, 10_000_000)])]);

    for budget in [256_u32, 1_024, u32::MAX] {
        let plan = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &snap_1m,
            None,
            &[pos_1m],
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
            &book_1m,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(close_orders(&scratch), vec![(10, true, 2_632_600, 992_681)]);
        assert!(
            plan.evals_used <= 256,
            "c4 1/1M evals={} exceeded 256",
            plan.evals_used
        );
    }

    for budget in [32_u32, 64] {
        let plan_b = plan_closeout_with_scratch(
            2,
            7,
            1,
            0,
            &snap_1m,
            None,
            &[pos_1m],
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
            &book_1m,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan_b.outcome, CloseoutOutcome::TargetMet);
        let closed_b = total_closed_lots(&scratch);
        assert!(
            (2_632_600..=((2_632_600 * 115) / 100)).contains(&closed_b),
            "c4 b{budget} closed={closed_b}"
        );
    }

    // c4 variant: 1/100_000, gap = 6 -> exact 789_780
    let pos_100k = make_pos(10, 1_500_000, 1_000_000, 1, 100_000, 1, 0, &model);
    let snap_100k = AccountSnapshot::new(
        1_000_000_000_000,
        pos_100k.maintenance_margin - 6,
        pos_100k.maintenance_margin - 6,
        pos_100k.initial_margin,
        pos_100k.maintenance_margin,
    );
    let book_100k = MapBook::sell_only(vec![(10, vec![lvl(992_681, 1_500_000)])]);
    let plan_100k = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &snap_100k,
        None,
        &[pos_100k],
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
            u32::MAX,
        ),
        &model,
        &book_100k,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_100k.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(10, true, 789_780, 992_681)]);
    assert!(
        plan_100k.evals_used <= 256,
        "c4 1/100k evals={}",
        plan_100k.evals_used
    );

    // c4 variant: 1/1_000, gap = 400 -> exact 525_442
    let pos_1k = make_pos(10, 1_000_000, 1_000_000, 1, 1_000, 1, 0, &model);
    let snap_1k = AccountSnapshot::new(
        1_000_000_000_000,
        pos_1k.maintenance_margin - 400,
        pos_1k.maintenance_margin - 400,
        pos_1k.initial_margin,
        pos_1k.maintenance_margin,
    );
    let book_1k = MapBook::sell_only(vec![(10, vec![lvl(992_681, 1_000_000)])]);
    let plan_1k = plan_closeout_with_scratch(
        4,
        7,
        1,
        0,
        &snap_1k,
        None,
        &[pos_1k],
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
            64,
        ),
        &model,
        &book_1k,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_1k.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(10, true, 525_442, 992_681)]);
    assert!(
        plan_1k.evals_used <= 32,
        "c4 1/1k evals={}",
        plan_1k.evals_used
    );
}

#[test]
fn unit_next_margin_drop_k_and_exact_cure_bounds_invariants() {
    let rates = [
        (5_i128, 10_i128, 1_000_i128),
        (1, 2, 100),
        (3, 6, 10),
        (25, 50, 100),
        (20, 40, 1), // rate_num > rate_den!
    ];
    let contracts = [(1_i128, 1_i128), (3, 7), (3, 200), (7, 13), (1, 1_000)];

    for &(mm_n, im_n, r_d) in &rates {
        let model = linear_model(mm_n, im_n, r_d);
        for &(c_n, c_d) in &contracts {
            for &lot_size in &[1_u64, 3] {
                for &is_long in &[true, false] {
                    let qty = if is_long { 120_i64 } else { -120_i64 };
                    let pos = make_pos(10, qty, 337, c_n, c_d, lot_size, 0, &model);
                    let q = pos.quantity_lots.unsigned_abs();
                    for target in [CloseoutTarget::Maintenance, CloseoutTarget::Initial] {
                        let margin_at = |k: u64| -> i128 {
                            let mut p = pos;
                            p.quantity_lots = if is_long {
                                (q - k) as i64
                            } else {
                                -((q - k) as i64)
                            };
                            let (im, mm) = model.position_margin(&p).unwrap();
                            if target == CloseoutTarget::Initial {
                                im
                            } else {
                                mm
                            }
                        };

                        let mut k = 0_u64;
                        while k < q {
                            let m = margin_at(k);
                            let next = model.next_margin_drop_k(&pos, target, k, q);
                            if m <= 0 {
                                assert_eq!(next, None);
                                break;
                            }
                            let k_next = next.expect("drop must exist up to Q when m > 0");
                            assert!(k_next > k && k_next <= q);
                            assert_eq!(
                                margin_at(k_next - 1),
                                m,
                                "k_next - 1 must still equal m (rates={mm_n}/{r_d}, c={c_n}/{c_d})"
                            );
                            assert!(
                                margin_at(k_next) < m,
                                "k_next must strictly drop margin (rates={mm_n}/{r_d}, c={c_n}/{c_d})"
                            );
                            k = k_next;
                        }
                    }
                }
            }
        }
    }

    // Verify exact_single_leg_cure_bounds never prunes any true curing k across positive & negative PnL,
    // positive & negative slopes, f_n == 0 and f_n > 0, and base_other_req > 0.
    let model = linear_model(3, 20, 10);
    for &is_long in &[true, false] {
        let pos = make_pos(10, if is_long { 60 } else { -60 }, 200, 3, 7, 2, -1, &model);
        let base_other_req = 41;
        for &exec_ticks in &[190_u128, 200, 210] {
            for &(fee_num, fee_den) in &[(0_i128, 10_000_i128), (19, 10_000)] {
                for &cash in &[-15_i128, 0, 25, 200] {
                    for &col in &[
                        base_other_req + pos.maintenance_margin - 20,
                        base_other_req + pos.maintenance_margin - 2,
                        base_other_req + pos.maintenance_margin + 15,
                    ] {
                        let snap = AccountSnapshot::new(
                            cash,
                            col,
                            col,
                            base_other_req + pos.initial_margin,
                            base_other_req + pos.maintenance_margin,
                        );
                        let close_cap = 50_u64;
                        let ctx = PredicateContext {
                            snapshot: &snap,
                            positions: &[pos],
                            target: CloseoutTarget::Maintenance,
                            taker_fee_num: fee_num,
                            taker_fee_den: fee_den,
                            query: MonotonicityQuery::SingleLegCloseAtIndex {
                                instrument_id: 10,
                                position_index: 0,
                                price_ticks: exec_ticks,
                                level_lots: close_cap,
                            },
                        };
                        let bounds = model
                            .exact_single_leg_cure_bounds(
                                &ctx,
                                0,
                                exec_ticks,
                                close_cap,
                                base_other_req,
                            )
                            .expect("exact bounds must be supported");
                        let true_cures: Vec<u64> = (1..=close_cap)
                            .filter(|&k| {
                                eval_single_k(
                                    &pos,
                                    &snap,
                                    exec_ticks,
                                    k,
                                    fee_num,
                                    fee_den,
                                    base_other_req,
                                    &model,
                                    CloseoutTarget::Maintenance,
                                )
                                .0
                            })
                            .collect();
                        match bounds {
                            None => assert!(
                                true_cures.is_empty(),
                                "empty exact bounds pruned cures: {true_cures:?}"
                            ),
                            Some((lo, upper, k_cert)) => {
                                for &tk in &true_cures {
                                    assert!(
                                        (lo..=upper).contains(&tk),
                                        "tk={tk} outside [{lo}, {upper}]"
                                    );
                                }
                                if let Some(kc) = k_cert {
                                    assert!((lo..=upper).contains(&kc));
                                    assert!(
                                        eval_single_k(
                                            &pos,
                                            &snap,
                                            exec_ticks,
                                            kc,
                                            fee_num,
                                            fee_den,
                                            base_other_req,
                                            &model,
                                            CloseoutTarget::Maintenance,
                                        )
                                        .0,
                                        "k_cert={kc} did not cure"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Custom wrapper forwarding only legacy `MarginModel` hooks (NOT `exact_single_leg_cure_bounds` or
/// `next_margin_drop_k`) to verify default `None` fallback preserves full exactness.
struct LegacyAffineWrapper(PerPositionLinearModel);

impl MarginModel for LegacyAffineWrapper {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.0.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.0.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.0.monotone_domain(ctx)
    }

    fn single_leg_step_certificate(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        worst_price_ticks: u128,
        best_price_ticks: u128,
        level_lots: u64,
    ) -> SingleLegStepCertificate {
        self.0.single_leg_step_certificate(
            ctx,
            position_index,
            worst_price_ticks,
            best_price_ticks,
            level_lots,
        )
    }

    fn is_additive_per_position(&self) -> bool {
        true
    }

    fn position_margin(&self, pos: &PositionSnapshot) -> Result<(i128, i128), LiquidationError> {
        self.0.position_margin(pos)
    }

    fn position_maintenance_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<i128, LiquidationError> {
        self.0.position_maintenance_margin(pos)
    }
}

#[test]
fn legacy_margin_model_without_new_hooks_still_solves_n1a_exactly() {
    let mut scratch = LiquidationScratch::default();
    let wrapper = LegacyAffineWrapper(linear_model(1, 2, 100));
    let pos = make_pos(10, -1_856, 309, 3, 200, 1, -1, &wrapper.0);
    let snap = AccountSnapshot::new(86, 86, 86, pos.initial_margin, pos.maintenance_margin);
    let book = MapBook::buy_only(vec![(10, vec![lvl(311, 1_367)])]);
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
            2,
            10_000,
            u32::MAX,
        ),
        &wrapper,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(10, false, 66, 311)]);
}

#[test]
fn issue_76_randomized_differential_unlimited_and_budget_64_stall_bound() {
    let mut seed = 0xA11C_E57E_D064_9876_u64;
    let mut next_u64 = || -> u64 {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        seed
    };

    let contracts = [(1_i128, 1_i128), (1, 10), (3, 200), (1, 1_000), (1, 10_000)];
    let lot_sizes = [1_u64, 2, 5];
    let mm_rates = [(5_i128, 1_000_i128), (1, 100), (2, 100), (5, 100)];
    let fee_bps_list = [0_i128, 2, 10, 19, 27, 30];
    let est_releases = [-1_i128, 0, 1, 2, 5];

    let mut scratch = LiquidationScratch::with_capacity(4, 16, 4);
    let mut zero_intent_stalls_b64 = 0_u64;
    let mut overclosed_b64 = 0_u64;
    let total_cases = 5_000_u64;

    for case_idx in 0..total_cases {
        let is_long = (next_u64() & 1) == 0;
        let qty_abs = 200 + (next_u64() % 4_800) as i64;
        let qty_lots = if is_long { qty_abs } else { -qty_abs };
        let mark = 100 + u128::from(next_u64() % 19_900);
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

        let col_offset = i128::from((next_u64() % 1_200) as i64) + 1;
        let col = if (next_u64() & 3) == 0 {
            req + (col_offset % 300)
        } else {
            (req - col_offset).max(-400)
        };
        let cash = if col >= req {
            -i128::from((next_u64() % 400) as i64 + 1)
        } else {
            match next_u64() % 4 {
                0 => -i128::from((next_u64() % 500) as i64 + 1),
                1 => i128::from((next_u64() % 400) as i64),
                _ => col,
            }
        };
        let snap = AccountSnapshot::new(cash, col, col, pos.initial_margin, pos.maintenance_margin);

        let n_levels = 1 + ((next_u64() as usize) % 3);
        let mut levels = Vec::with_capacity(n_levels);
        let mut cur_px = mark;
        for l_idx in 0..n_levels {
            let delta = if (next_u64() & 7) == 0 {
                // Occasional favorable-slip level
                0
            } else {
                1 + (u128::from(next_u64()) % ((mark / 120).max(1)))
            };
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

        let cfg_unbounded = cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target,
            },
            5,
            100,
            fee_bps,
            10_000,
            u32::MAX,
        );
        let (brute_out, brute_orders, brute_cash, brute_col) =
            brute_force_single_pos_sweep(pos, &snap, &levels, &cfg_unbounded, &model, target);
        let plan_unbounded = plan_closeout_for_phase_with_scratch(
            case_idx + 1,
            1,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[pos],
            &[],
            &cfg_unbounded,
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
                plan_unbounded.outcome,
                got_orders,
                plan_unbounded.projected_cash,
                plan_unbounded.projected_collateral
            ),
            (brute_out, brute_orders.clone(), brute_cash, brute_col),
            "unlimited differential mismatch on case {case_idx}"
        );

        let cfg_64 = cfg_with(
            CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target,
            },
            5,
            100,
            fee_bps,
            10_000,
            64,
        );
        let plan_64 = plan_closeout_for_phase_with_scratch(
            case_idx + 1,
            1,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[pos],
            &[],
            &cfg_64,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        if plan_64.outcome == CloseoutOutcome::BudgetExhausted && plan_64.intents_count == 0 {
            zero_intent_stalls_b64 += 1;
        }
        if plan_64.outcome == CloseoutOutcome::TargetMet && brute_out == CloseoutOutcome::TargetMet
        {
            let brute_lots: u64 = brute_orders.iter().map(|(_, q, _)| *q).sum();
            let got_lots = total_closed_lots(&scratch);
            assert!(got_lots >= brute_lots);
            if got_lots > brute_lots {
                overclosed_b64 += 1;
            }
        }
    }

    assert!(
        zero_intent_stalls_b64 <= 15,
        "budget-64 zero-intent stalls regressed: {zero_intent_stalls_b64} / {total_cases}"
    );
    assert!(
        overclosed_b64 <= 50,
        "budget-64 overclosed TargetMet regressed: {overclosed_b64} / {total_cases}"
    );
}
