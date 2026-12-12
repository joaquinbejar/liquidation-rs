//! Regression tests for Round 11 closeout fixes:
//! - `#95` (`R7-2`): explicit `MarginModel::supports_next_margin_drop` capability + wrapper docs
//! - `#94` (`R7-1`): eliminate silent bisection on non-monotone `AffineBand` predicates
//! - `#76` (`R7-3`): exact sound breakpoint walker for both adverse/flat and favorable slip
//! - `#93`: `ProRataPortfolio` ordered prefix `partition_point` + 4-entry limit memoization

use std::cell::Cell;
use std::collections::BTreeMap;

use liquidation_rs::traits::SingleLegStepCertificate;
use liquidation_rs::{
    AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOrdering,
    CloseoutOutcome, CloseoutPolicy, CloseoutTarget, InstrumentMarginProfile,
    LinearInstrumentRates, LiquidationError, LiquidationIntent, LiquidationPhase,
    LiquidationScratch, LiquidityLevel, MarginModel, MonotonicityGuarantee, PerPositionLinearModel,
    PositionSnapshot, PredicateContext, ReferencePriceMode, plan_closeout_for_phase_with_scratch,
    plan_closeout_with_scratch,
};

type Order = (u64, bool, u64, u128);

#[derive(Clone)]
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

struct CountingBook {
    inner: MapBook,
    lookups: Cell<usize>,
}

impl CountingBook {
    fn new(inner: MapBook) -> Self {
        Self {
            inner,
            lookups: Cell::new(0),
        }
    }
}

impl BookLiquidityView for CountingBook {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        self.lookups.set(self.lookups.get() + 1);
        self.inner.opposite_levels(instrument_id, is_sell_close)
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

fn sweep(target: CloseoutTarget) -> CloseoutPolicy {
    CloseoutPolicy::SteppedBookSweep {
        ordering: CloseoutOrdering::LargestMaintenance,
        target,
    }
}

fn close_orders(scratch: &LiquidationScratch) -> Vec<Order> {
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

fn fdiv(a: i128, b: i128) -> i128 {
    a.div_euclid(b)
}

fn cdiv(a: i128, b: i128) -> i128 {
    -((-a).div_euclid(b))
}

fn deltas(p: &PositionSnapshot, k: i128, exec: i128, fee_num: i128, fee_den: i128) -> (i128, i128) {
    let units = k * i128::from(p.lot_size);
    let gross = (units * p.contract_num * exec) / p.contract_den;
    let fee = cdiv(gross * fee_num, fee_den);
    let mark = p.mark_price_ticks as i128;
    let diff = if p.quantity_lots > 0 {
        exec - mark
    } else {
        mark - exec
    };
    let pnl = fdiv(units * p.contract_num * diff, p.contract_den);
    let col = pnl - fee;
    (k * p.estimated_cash_release_per_lot + col, col)
}

fn limit_of(p: &PositionSnapshot, c: &CloseoutConfig) -> i128 {
    let refp = p.index_price_ticks as i128;
    let (sn, sd) = (c.max_slippage_num as i128, c.max_slippage_den as i128);
    if p.quantity_lots > 0 {
        cdiv(refp * (sd - sn), sd)
    } else {
        fdiv(refp * (sd + sn), sd)
    }
}

fn brute_sweep(
    positions: &[PositionSnapshot],
    cash0: i128,
    col0: i128,
    target: CloseoutTarget,
    book: &MapBook,
    c: &CloseoutConfig,
    m: &PerPositionLinearModel,
) -> (CloseoutOutcome, Vec<Order>, i128, i128) {
    let mut ps = positions.to_vec();
    let (mut cash, mut col) = (cash0, col0);
    let mut out = Vec::new();
    let mut order: Vec<usize> = (0..ps.len())
        .filter(|&i| ps[i].quantity_lots != 0)
        .collect();
    order.sort_by(|&a, &b| {
        ps[b]
            .maintenance_margin
            .cmp(&ps[a].maintenance_margin)
            .then(ps[a].instrument_id.cmp(&ps[b].instrument_id))
            .then(a.cmp(&b))
    });
    let tm = |ps: &[PositionSnapshot]| -> i128 {
        let (im, mm) = m.margin_for(ps).unwrap();
        if target == CloseoutTarget::Initial {
            im
        } else {
            mm
        }
    };
    let mut cursors: BTreeMap<(u64, bool), (usize, u64)> = BTreeMap::new();
    for idx in order {
        let p0 = ps[idx];
        let is_sell = p0.quantity_lots > 0;
        let limit = limit_of(&p0, c);
        let levels = book.opposite_levels(p0.instrument_id, is_sell);
        let cap_levels = levels.len().min(c.max_levels);
        let mut rem = p0.quantity_lots.unsigned_abs();
        while rem > 0 {
            let cur_c = cursors.entry((p0.instrument_id, is_sell)).or_insert((0, 0));
            if cur_c.0 >= cap_levels {
                break;
            }
            let l = levels[cur_c.0];
            let px = l.price_ticks as i128;
            let within = if is_sell { px >= limit } else { px <= limit };
            if !within {
                break;
            }
            if l.qty_lots <= cur_c.1 {
                *cur_c = (cur_c.0 + 1, 0);
                continue;
            }
            let cap = rem.min(l.qty_lots - cur_c.1);
            let cur = ps[idx];
            if target != CloseoutTarget::Flat {
                for k in 1..=cap {
                    let (cd, cold) =
                        deltas(&cur, i128::from(k), px, c.taker_fee_num, c.taker_fee_den);
                    let saved = ps[idx].quantity_lots;
                    ps[idx].quantity_lots = if is_sell {
                        saved - k as i64
                    } else {
                        saved + k as i64
                    };
                    let ok = cash + cd >= 0 && col + cold >= tm(&ps);
                    if ok {
                        out.push((p0.instrument_id, is_sell, k, l.price_ticks));
                        return (CloseoutOutcome::TargetMet, out, cash + cd, col + cold);
                    }
                    ps[idx].quantity_lots = saved;
                }
            }
            let (cd, cold) = deltas(&cur, i128::from(cap), px, c.taker_fee_num, c.taker_fee_den);
            cash += cd;
            col += cold;
            ps[idx].quantity_lots = if is_sell {
                cur.quantity_lots - cap as i64
            } else {
                cur.quantity_lots + cap as i64
            };
            rem -= cap;
            if cur_c.1 + cap >= l.qty_lots {
                *cur_c = (cur_c.0 + 1, 0);
            } else {
                cur_c.1 += cap;
            }
            out.push((p0.instrument_id, is_sell, cap, l.price_ticks));
        }
    }
    let flat = ps.iter().all(|p| p.quantity_lots == 0);
    let outcome = if target == CloseoutTarget::Flat {
        if flat {
            CloseoutOutcome::TargetMet
        } else {
            CloseoutOutcome::PartialCloseout
        }
    } else if cash >= 0 && col >= tm(&ps) {
        CloseoutOutcome::TargetMet
    } else {
        CloseoutOutcome::PartialCloseout
    };
    (outcome, out, cash, col)
}

/// Wrapper forwarding ONLY the pre-PR#91 hooks (NOT `exact_single_leg_cure_bounds`,
/// `supports_next_margin_drop`, or `next_margin_drop_k`).
struct DocWrapper(PerPositionLinearModel);

impl MarginModel for DocWrapper {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.0.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.0.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.0.monotone_domain(ctx)
    }

    fn single_leg_monotone_for_position(
        &self,
        ctx: &PredicateContext<'_>,
        i: usize,
        px: u128,
        l: u64,
    ) -> MonotonicityGuarantee {
        self.0.single_leg_monotone_for_position(ctx, i, px, l)
    }

    fn single_leg_margin_only_monotone(
        &self,
        ctx: &PredicateContext<'_>,
        i: usize,
        px: u128,
        l: u64,
    ) -> bool {
        self.0.single_leg_margin_only_monotone(ctx, i, px, l)
    }

    fn single_leg_step_certificate(
        &self,
        ctx: &PredicateContext<'_>,
        i: usize,
        w: u128,
        b: u128,
        l: u64,
    ) -> SingleLegStepCertificate {
        self.0.single_leg_step_certificate(ctx, i, w, b, l)
    }

    fn is_additive_per_position(&self) -> bool {
        self.0.is_additive_per_position()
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

/// Wrapper forwarding ALL documented optional hooks including `exact_single_leg_cure_bounds`,
/// `supports_next_margin_drop`, and `next_margin_drop_k`.
struct FullDocWrapper(PerPositionLinearModel);

impl MarginModel for FullDocWrapper {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        self.0.margin_for(positions)
    }

    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        self.0.profile(instrument_id)
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        self.0.monotone_domain(ctx)
    }

    fn single_leg_monotone_for_position(
        &self,
        ctx: &PredicateContext<'_>,
        i: usize,
        px: u128,
        l: u64,
    ) -> MonotonicityGuarantee {
        self.0.single_leg_monotone_for_position(ctx, i, px, l)
    }

    fn single_leg_margin_only_monotone(
        &self,
        ctx: &PredicateContext<'_>,
        i: usize,
        px: u128,
        l: u64,
    ) -> bool {
        self.0.single_leg_margin_only_monotone(ctx, i, px, l)
    }

    fn single_leg_step_certificate(
        &self,
        ctx: &PredicateContext<'_>,
        i: usize,
        w: u128,
        b: u128,
        l: u64,
    ) -> SingleLegStepCertificate {
        self.0.single_leg_step_certificate(ctx, i, w, b, l)
    }

    fn is_additive_per_position(&self) -> bool {
        self.0.is_additive_per_position()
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

    fn exact_single_leg_cure_bounds(
        &self,
        ctx: &PredicateContext<'_>,
        pos_index: usize,
        price_ticks: u128,
        close_cap: u64,
        base_other_req: i128,
    ) -> Option<Option<(u64, u64, Option<u64>)>> {
        self.0
            .exact_single_leg_cure_bounds(ctx, pos_index, price_ticks, close_cap, base_other_req)
    }

    fn supports_next_margin_drop(&self) -> bool {
        self.0.supports_next_margin_drop()
    }

    fn next_margin_drop_k(
        &self,
        pos: &PositionSnapshot,
        target: CloseoutTarget,
        k: u64,
        close_cap: u64,
    ) -> Option<u64> {
        self.0.next_margin_drop_k(pos, target, k, close_cap)
    }

    fn single_leg_linear_margin_rate(
        &self,
        instrument_id: u64,
        target: CloseoutTarget,
    ) -> Option<(u128, u128)> {
        self.0.single_leg_linear_margin_rate(instrument_id, target)
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }

    fn irange(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % ((hi - lo + 1) as u64)) as i64
    }
}

#[test]
fn issue_95_r7_f1_doc_wrapper_closes_exact_65_and_capability_forwarded() {
    let m = linear_model(15, 30, 1_000);
    let pos = make_pos(10, 338, 4_139, 1, 1_000, 1, 0, &m);
    assert_eq!(pos.maintenance_margin, 21);
    let snap = AccountSnapshot::new(48, 18, 18, pos.initial_margin, pos.maintenance_margin);
    let book = MapBook::sell_only(vec![(10, vec![lvl(4_139, 538)])]);
    let c = cfg_with(
        sweep(CloseoutTarget::Maintenance),
        5,
        100,
        10,
        10_000,
        10_000_000,
    );
    let mut scratch = LiquidationScratch::default();

    let (bo, borders, bcash, bcol) =
        brute_sweep(&[pos], 48, 18, CloseoutTarget::Maintenance, &book, &c, &m);
    assert_eq!(bo, CloseoutOutcome::TargetMet);
    assert_eq!(borders, vec![(10, true, 65, 4_139)]);

    let doc_w = DocWrapper(linear_model(15, 30, 1_000));
    let full_w = FullDocWrapper(linear_model(15, 30, 1_000));
    let m_ref: &PerPositionLinearModel = &m;
    let m_box: Box<PerPositionLinearModel> = Box::new(linear_model(15, 30, 1_000));

    assert!(!doc_w.supports_next_margin_drop());
    assert!(m.supports_next_margin_drop());
    assert!(m_ref.supports_next_margin_drop());
    assert!(m_box.supports_next_margin_drop());
    assert!(full_w.supports_next_margin_drop());

    for (label, mdl) in [
        ("direct", &m as &dyn MarginModel),
        ("ref", &m_ref as &dyn MarginModel),
        ("box", &m_box as &dyn MarginModel),
        ("doc_wrapper", &doc_w as &dyn MarginModel),
        ("full_wrapper", &full_w as &dyn MarginModel),
    ] {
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
            &c,
            mdl,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "{label}");
        assert_eq!(close_orders(&scratch), borders, "{label}");
        assert_eq!(plan.projected_cash, bcash, "{label}");
        assert_eq!(plan.projected_collateral, bcol, "{label}");
    }
}

#[test]
fn issue_95_w1_doc_wrapper_vs_direct_vs_brute_differential() {
    let mut rng = Rng(0x7777_0001_0000_0001);
    let mut scratch = LiquidationScratch::with_capacity(4, 16, 4);
    let mut checked = 0_u64;

    for iter in 0..8_000_u64 {
        let (mm_num, rden) = [
            (1_i128, 100_i128),
            (2, 100),
            (5, 1_000),
            (15, 1_000),
            (1, 1_000),
            (3, 100),
        ][(rng.next() % 6) as usize];
        let m = linear_model(mm_num, mm_num * 2, rden);
        let w = DocWrapper(linear_model(mm_num, mm_num * 2, rden));
        let fee = [0_i128, 1, 2, 5, 10, 19, 30][(rng.next() % 7) as usize];
        let long = (rng.next() & 1) == 0;
        let q = rng.range(5, 3_000) as i64;
        let mark = if (rng.next() & 1) == 0 {
            rng.range(50, 900)
        } else {
            rng.range(2_000, 20_000)
        } as u128;
        let lot_size = [1_u64, 1, 2, 5][(rng.next() % 4) as usize];
        let (cn, cd) = [
            (1_i128, 1_i128),
            (3, 200),
            (1, 10),
            (7, 3),
            (1, 100),
            (1, 1_000),
        ][(rng.next() % 6) as usize];
        let rel = [0_i128, 0, 1, 2, 5, -1][(rng.next() % 6) as usize];
        let p = make_pos(
            10,
            if long { q } else { -q },
            mark,
            cn,
            cd,
            lot_size,
            rel,
            &m,
        );
        let off = match rng.next() % 3 {
            0 => 0,
            1 => rng.range(1, 3) as i64,
            _ => rng.range(1, (mark as u64 / 25).max(1)) as i64,
        };
        let px = if long {
            mark as i64 - off
        } else {
            mark as i64 + off
        }
        .max(1) as u128;
        let depth = q as u64 + rng.range(0, 200);
        let book = if long {
            MapBook::sell_only(vec![(10, vec![lvl(px, depth)])])
        } else {
            MapBook::buy_only(vec![(10, vec![lvl(px, depth)])])
        };
        let target = if (rng.next() & 3) == 0 {
            CloseoutTarget::Initial
        } else {
            CloseoutTarget::Maintenance
        };
        let req = if target == CloseoutTarget::Initial {
            p.initial_margin
        } else {
            p.maintenance_margin
        };
        let col0 = match rng.next() % 3 {
            0 => req - rng.range(1, 6) as i128,
            1 => req - rng.range(1, 60) as i128,
            _ => req - rng.range(1, (req.max(2) as u64 / 2).max(2)) as i128,
        };
        let cash0 = match rng.next() % 4 {
            0 => col0,
            1 => -(rng.range(1, 300) as i128),
            2 => rng.irange(-50, 50) as i128,
            _ => col0 + 1_000,
        };
        let snap = AccountSnapshot::new(cash0, col0, col0, p.initial_margin, p.maintenance_margin);
        let c = cfg_with(sweep(target), 5, 100, fee, 10_000, 10_000_000);

        let pd = plan_closeout_for_phase_with_scratch(
            iter + 1,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[p],
            &[],
            &c,
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        if pd.outcome == CloseoutOutcome::Recovered {
            continue;
        }
        checked += 1;
        let od = close_orders(&scratch);

        let pw = plan_closeout_for_phase_with_scratch(
            iter + 1,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[p],
            &[],
            &c,
            &w,
            &book,
            &mut scratch,
        )
        .unwrap();
        let ow = close_orders(&scratch);

        let (bo, borders, bcash, bcol) = brute_sweep(&[p], cash0, col0, target, &book, &c, &m);
        assert_eq!(
            (pd.outcome, &od, pd.projected_cash, pd.projected_collateral),
            (bo, &borders, bcash, bcol),
            "direct mismatch at iter {iter}"
        );
        assert_eq!(
            (pw.outcome, &ow, pw.projected_cash, pw.projected_collateral),
            (bo, &borders, bcash, bcol),
            "DocWrapper mismatch at iter {iter}"
        );
    }
    assert!(checked > 5_000);
}

#[test]
fn issue_94_r7_1_case_37172_80648_39635_exact_and_no_budget_left_overclose() {
    let mut scratch = LiquidationScratch::default();

    let mk = |id: u64, q: i64, mark: u128, lot: u64, rel: i128, m: &PerPositionLinearModel| {
        make_pos(id, q, mark, 1, 10_000, lot, rel, m)
    };

    // 1. Case 37172: favorable slip, non-monotone fee step at k=455, curing set [57, 454] U [1128, 1840].
    let m_37172 = linear_model(1, 1, 3);
    let p_37172 = mk(11, -2_199, 14, 2, -5, &m_37172);
    let snap_37172 = AccountSnapshot::new(
        10_002,
        2,
        2,
        p_37172.initial_margin,
        p_37172.maintenance_margin,
    );
    let book_37172 = MapBook {
        sell: vec![(11, vec![lvl(11, 1_287), lvl(10, 1), lvl(10, 2_124)])],
        buy: vec![(11, vec![lvl(11, 1_840)])],
    };
    for budget in [32_u32, 64, 128, 256, 512, 1_024, 2_048, 10_000_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            1,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1,
            7,
            1,
            0,
            &snap_37172,
            None,
            LiquidationPhase::Active,
            &[p_37172],
            &[],
            &cfg,
            &m_37172,
            &book_37172,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "37172 b={budget}");
        assert_eq!(
            close_orders(&scratch),
            vec![(11, false, 57, 11)],
            "37172 b={budget}"
        );
    }

    // 2. Case 80648: two rows of instrument 11, short 1294 (rel +300, snapshot mm=1) + long 741 (rel 0, snapshot mm=2).
    let m_80648 = linear_model(1, 2, 3);
    let mut p_80648_short = mk(11, -1_294, 14, 2, 300, &m_80648);
    p_80648_short.maintenance_margin = 1;
    let mut p_80648_long = mk(11, 741, 14, 2, 0, &m_80648);
    p_80648_long.maintenance_margin = 2;
    let pos_80648 = [p_80648_short, p_80648_long];
    let (im_80648, mm_80648) = m_80648.margin_for(&pos_80648).unwrap();
    let snap_80648 = AccountSnapshot::new(28, 2, 2, im_80648, mm_80648);
    let book_80648 = MapBook {
        sell: vec![(11, vec![lvl(12, 1)])],
        buy: vec![(11, vec![lvl(12, 2_971), lvl(13, 1_572), lvl(14, 1_593)])],
    };
    let (_, ref_80648, _, _) = brute_sweep(
        &pos_80648,
        28,
        2,
        CloseoutTarget::Maintenance,
        &book_80648,
        &cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 99, 10_000, 1),
        &m_80648,
    );
    assert_eq!(ref_80648, vec![(11, false, 223, 12)]);
    for budget in [32_u32, 64, 128, 256, 512, 1_024, 10_000_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            99,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            2,
            7,
            1,
            0,
            &snap_80648,
            None,
            LiquidationPhase::Active,
            &pos_80648,
            &[],
            &cfg,
            &m_80648,
            &book_80648,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "80648 b={budget}");
        assert_eq!(close_orders(&scratch), ref_80648, "80648 b={budget}");
    }

    // 3. Case 39635: fee 333 bps, mm 3%, exact 477 lots at >= 512 and never over-closed with budget left.
    let m_39635 = linear_model(3, 6, 100);
    let p_39635_a = mk(10, -1_513, 360, 7, 2, &m_39635);
    let p_39635_b = mk(11, 1_852, 385, 1, -5, &m_39635);
    let pos_39635 = [p_39635_a, p_39635_b];
    let (im_39635, mm_39635) = m_39635.margin_for(&pos_39635).unwrap();
    let snap_39635 = AccountSnapshot::new(-23, 14, 14, im_39635, mm_39635);
    let book_39635 = MapBook {
        sell: vec![
            (
                10,
                vec![lvl(360, 681), lvl(358, 1), lvl(356, 4), lvl(354, 2_561)],
            ),
            (
                11,
                vec![lvl(385, 5), lvl(385, 593), lvl(383, 2), lvl(382, 1_058)],
            ),
        ],
        buy: vec![
            (
                10,
                vec![
                    lvl(357, 2_610),
                    lvl(359, 2),
                    lvl(359, 2_600),
                    lvl(359, 1_355),
                ],
            ),
            (
                11,
                vec![lvl(384, 2_362), lvl(386, 575), lvl(387, 638), lvl(389, 334)],
            ),
        ],
    };
    let (_, ref_39635, _, _) = brute_sweep(
        &pos_39635,
        -23,
        14,
        CloseoutTarget::Maintenance,
        &book_39635,
        &cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 333, 10_000, 1),
        &m_39635,
    );
    let ref_lots_39635: u64 = ref_39635.iter().map(|o| o.2).sum();
    assert_eq!(ref_lots_39635, 477);
    for budget in [32_u32, 64, 128, 256, 512, 1_024, 2_048, 10_000_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            333,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            3,
            7,
            1,
            0,
            &snap_39635,
            None,
            LiquidationPhase::Active,
            &pos_39635,
            &[],
            &cfg,
            &m_39635,
            &book_39635,
            &mut scratch,
        )
        .unwrap();
        let orders = close_orders(&scratch);
        let got_lots: u64 = orders.iter().map(|o| o.2).sum();
        if budget >= 512 {
            assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "39635 b={budget}");
            assert_eq!(orders, ref_39635, "39635 b={budget}");
        } else if plan.outcome == CloseoutOutcome::TargetMet && got_lots > ref_lots_39635 {
            assert!(
                plan.evals_used >= budget,
                "39635 b={budget} over-closed ({got_lots} > {ref_lots_39635}) with budget left (evals={})",
                plan.evals_used
            );
        }
    }
}

#[test]
fn issue_76_e1_seed_a_iter_10410_and_favorable_cash_breakpoint_jumps() {
    let mut scratch = LiquidationScratch::default();

    // 1. E1 seed A iter 10410:
    // fee 30 bps, mm 7/300; short 2233 lots, mark 30, contract 1/10000; ask 28 x 3432 (favorable);
    // cash 1041248, col 1031248, mm 1031249 (other instrument holds 1031248 mm with stale snapshot mm=0).
    let m = linear_model(7, 14, 300);
    let p_short = make_pos(10, -2_233, 30, 1, 10_000, 1, 0, &m);
    assert_eq!(p_short.maintenance_margin, 1);
    let mut p_other = make_pos(11, 44_196_342, 1_000, 1, 1, 1, 0, &m);
    p_other.maintenance_margin = 0; // stale snapshot MM so inst 10 runs first in LargestMaintenance
    let (_, other_mm) = m.position_margin(&p_other).unwrap();
    let (_, other_im) = m.position_margin(&p_other).unwrap();
    let snap = AccountSnapshot::new(
        1_041_248,
        other_mm,
        other_mm,
        p_short.initial_margin + other_im,
        p_short.maintenance_margin + other_mm,
    );
    let book_single = MapBook::buy_only(vec![(10, vec![lvl(28, 3_432)])]);
    for budget in [32_u32, 64, 1_024] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            10,
            100,
            30,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            10_410,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[p_short, p_other],
            &[],
            &cfg,
            &m,
            &book_single,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::PartialCloseout,
            "iter 10410 single b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(10, false, 2_233, 28)],
            "iter 10410 single b={budget}"
        );
        assert!(plan.evals_used <= 2, "evals={}", plan.evals_used);
    }

    // Part B: with a second small-mm position (or second instrument) that cures after inst 10,
    // verify `TargetMet` at budgets 64 and 1024.
    let mut p_inst11 = make_pos(11, 100, 100, 1, 1, 1, 0, &m);
    // Give inst 11 maintenance_margin = 1 so inst 10 (or tie-break id 10 < 11) runs first.
    p_inst11.maintenance_margin = 0;
    let two_pos = [p_short, p_inst11];
    let (im_two, mm_two) = m.margin_for(&two_pos).unwrap();
    let snap_two = AccountSnapshot::new(1_041_248, mm_two - 1, mm_two - 1, im_two, mm_two);
    let book_two = MapBook {
        sell: vec![(11, vec![lvl(100, 100)])],
        buy: vec![(10, vec![lvl(28, 3_432)])],
    };
    for budget in [64_u32, 1_024] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            10,
            100,
            30,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            10_410,
            7,
            1,
            0,
            &snap_two,
            None,
            LiquidationPhase::Active,
            &two_pos,
            &[],
            &cfg,
            &m,
            &book_two,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "iter 10410 two-inst b={budget}"
        );
        assert!(plan.evals_used <= 8, "evals={}", plan.evals_used);
    }

    // 2. Favorable slip + cash deficit with rel == 0 and rel > 0: exact breakpoint jump parity.
    let m_cash = linear_model(1, 2, 100);
    for rel in [0_i128, 1, 3] {
        // Long 10,000 lots, mark 100, contract 1/1000, favorable bid 102 (+2 ticks => A=2, c_d=1000).
        // Cash = -500 -> needs large favorable PnL + release jump.
        let pos = make_pos(10, 10_000, 100, 1, 1_000, 1, rel, &m_cash);
        let snap_cash = AccountSnapshot::new(
            -500,
            1_000,
            1_000,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book_cash = MapBook::sell_only(vec![(10, vec![lvl(102, 10_000)])]);
        let cfg_big = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            1,
            10_000,
            10_000_000,
        );
        let (bo, borders, bcash, bcol) = brute_sweep(
            &[pos],
            -500,
            1_000,
            CloseoutTarget::Maintenance,
            &book_cash,
            &cfg_big,
            &m_cash,
        );
        let plan_b64 = plan_closeout_for_phase_with_scratch(
            1,
            7,
            1,
            0,
            &snap_cash,
            None,
            LiquidationPhase::Active,
            &[pos],
            &[],
            &cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 10_000, 64),
            &m_cash,
            &book_cash,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan_b64.outcome, bo, "rel={rel}");
        assert_eq!(close_orders(&scratch), borders, "rel={rel}");
        assert_eq!(plan_b64.projected_cash, bcash, "rel={rel}");
        assert_eq!(plan_b64.projected_collateral, bcol, "rel={rel}");
        assert!(
            plan_b64.evals_used <= 8,
            "rel={rel} evals={}",
            plan_b64.evals_used
        );
    }
}

#[test]
fn issue_94_e1_randomized_differential_no_false_targetmet_and_no_unused_budget_overclose() {
    let mut rng = Rng(0xE1E1_0007_AAAA_0001);
    let mut scratch = LiquidationScratch::with_capacity(4, 16, 4);
    let mut checked = 0_u64;

    for iter in 0..3_000_u64 {
        let (mm_num, rden) = [
            (1_i128, 100_i128),
            (7, 300),
            (1, 3),
            (5, 1_000),
            (2, 7),
            (1, 1_000),
            (13, 1_000),
            (3, 100),
        ][(rng.next() % 8) as usize];
        let im_num = if rng.next().is_multiple_of(3) {
            mm_num
        } else {
            mm_num * 2
        };
        let m = linear_model(mm_num, im_num, rden);
        let fee = [0_i128, 1, 7, 30, 99, 333][(rng.next() % 6) as usize];
        let nrows = rng.range(1, 3) as usize;
        let mut inst = Vec::new();
        for i in 0..2_u64 {
            let mark = match rng.next() % 3 {
                0 => rng.range(5_000, 30_000),
                1 => rng.range(20, 600),
                _ => rng.range(2, 40),
            } as u128;
            let lot = [1_u64, 1, 2, 3, 7][(rng.next() % 5) as usize];
            let (cn, cd) = [
                (1_i128, 1_i128),
                (3, 200),
                (7, 3),
                (1, 10_000),
                (13, 7),
                (1_000, 7),
                (1, 10),
            ][(rng.next() % 7) as usize];
            inst.push((10 + i, mark, lot, cn, cd));
        }
        let mut positions = Vec::new();
        for _ in 0..nrows {
            let (id, mark, lot, cn, cd) = inst[(rng.next() % 2) as usize];
            let long = (rng.next() & 1) == 0;
            let qty = if rng.next().is_multiple_of(8) {
                rng.range(1, 6)
            } else {
                rng.range(30, 3_000)
            } as i64;
            let rel = [0_i128, 0, 1, 2, 5, -1, -5, 20, 300][(rng.next() % 9) as usize];
            let mut p = make_pos(
                id,
                if long { qty } else { -qty },
                mark,
                cn,
                cd,
                lot,
                rel,
                &m,
            );
            p.maintenance_margin = rng.range(0, 2) as i128;
            positions.push(p);
        }
        let (mut sell, mut buy) = (Vec::new(), Vec::new());
        for &(id, mark, _, _, _) in &inst {
            for long in [true, false] {
                let nlev = rng.range(1, 4);
                let step_max = if mark > 1_000 {
                    80
                } else if mark > 40 {
                    2
                } else {
                    1
                };
                let mut px = mark as i64
                    + match rng.next() % 3 {
                        0 => rng.irange(1, 3) * if long { 1 } else { -1 },
                        1 => 0,
                        _ => rng.irange(1, 3) * if long { -1 } else { 1 },
                    };
                let mut levels = Vec::new();
                for _ in 0..nlev {
                    if px < 1 {
                        px = 1;
                    }
                    let q = match rng.next() % 6 {
                        0 => rng.range(1, 5),
                        _ => rng.range(20, 3_500),
                    };
                    levels.push(lvl(px as u128, q));
                    px = if long {
                        px - rng.irange(0, step_max)
                    } else {
                        px + rng.irange(0, step_max)
                    };
                }
                if long {
                    sell.push((id, levels));
                } else {
                    buy.push((id, levels));
                }
            }
        }
        let book = MapBook { sell, buy };
        let (im0, mm0) = m.margin_for(&positions).unwrap();
        let target = if rng.next().is_multiple_of(3) {
            CloseoutTarget::Initial
        } else {
            CloseoutTarget::Maintenance
        };
        let req = if target == CloseoutTarget::Initial {
            im0
        } else {
            mm0
        };
        let col0 = match rng.next() % 4 {
            0 => req - rng.range(1, 6) as i128,
            1 => req - rng.range(1, 60) as i128,
            2 => req - rng.range(1, (req.max(2) as u64 / 2).max(2)) as i128,
            _ => req - rng.range(1, 5_000) as i128,
        };
        let cash0 = match rng.next() % 5 {
            0 => col0,
            1 => -(rng.range(1, 3_000) as i128),
            2 => rng.irange(-50, 50) as i128,
            3 => col0 - rng.range(0, 500) as i128,
            _ => col0 + 10_000,
        };
        let snap = AccountSnapshot::new(cash0, col0, col0, im0, mm0);
        let c_big = cfg_with(sweep(target), 5, 100, fee, 10_000, 10_000_000);
        let p_big = plan_closeout_for_phase_with_scratch(
            iter + 1,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &positions,
            &[],
            &c_big,
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        if p_big.outcome == CloseoutOutcome::Recovered {
            continue;
        }
        checked += 1;
        let o_big = close_orders(&scratch);
        let (bo, borders, bcash, bcol) =
            brute_sweep(&positions, cash0, col0, target, &book, &c_big, &m);
        assert_eq!(
            (
                p_big.outcome,
                &o_big,
                p_big.projected_cash,
                p_big.projected_collateral
            ),
            (bo, &borders, bcash, bcol),
            "unlimited E1 mismatch at iter {iter}"
        );

        let ref_lots: u64 = borders.iter().map(|o| o.2).sum();
        for b in [64_u32, 1_024] {
            let mut cb = c_big;
            cb.max_search_evals = b;
            let pb = plan_closeout_for_phase_with_scratch(
                iter + 1,
                7,
                1,
                0,
                &snap,
                None,
                LiquidationPhase::Active,
                &positions,
                &[],
                &cb,
                &m,
                &book,
                &mut scratch,
            )
            .unwrap();
            let ob = close_orders(&scratch);
            let plots: u64 = ob.iter().map(|o| o.2).sum();
            if pb.outcome == CloseoutOutcome::TargetMet
                && bo == CloseoutOutcome::TargetMet
                && plots > ref_lots
            {
                assert!(
                    pb.evals_used >= b,
                    "E1 iter {iter} b={b} over-closed ({plots} > {ref_lots}) with budget left (evals={})",
                    pb.evals_used
                );
            }
        }
    }
    assert!(checked > 2_000);
}

#[test]
fn issue_93_pro_rata_alternating_distinct_sides_boundary_zero_depth_and_unsorted() {
    let model = linear_model(1, 2, 10);
    let mut scratch = LiquidationScratch::with_capacity(128, 256, 8);

    // 1. Exact alternating reproducer:
    // 128 one-lot long rows on instrument 1, alternating index/mark limits 100 and 101,
    // 0 slippage, single bid snapshot of 64 executable levels at 102 -> 1 book lookup, 64 intents.
    let alt_positions: Vec<PositionSnapshot> = (0..128_usize)
        .map(|i| {
            let px = if (i & 1) == 0 { 100 } else { 101 };
            make_pos(1, 1, px, 1, 1, 1, 0, &model)
        })
        .collect();
    let alt_book = CountingBook::new(MapBook::sell_only(vec![(1, vec![lvl(102, 1); 64])]));
    let snap_flat = AccountSnapshot::new(0, 0, 0, 256, 128);
    let cfg_pro_rata_zero_slip = CloseoutConfig {
        policy: CloseoutPolicy::ProRataPortfolio {
            target: CloseoutTarget::Flat,
            non_monotone_grid_steps: 4,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 0,
        max_slippage_den: 100,
        max_levels: 128,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 64,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    };
    let plan_alt = plan_closeout_with_scratch(
        1,
        7,
        1,
        0,
        &snap_flat,
        None,
        &alt_positions,
        &[],
        &cfg_pro_rata_zero_slip,
        &model,
        &alt_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(alt_book.lookups.get(), 1);
    assert_eq!(plan_alt.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(plan_alt.intents_count, 64);
    assert_eq!(scratch.pro_rata_levels_len(), 64);
    assert_eq!(close_orders(&scratch).len(), 64);

    // 2. Compare all_equal, alternating, and distinct limits across R=128 rows on both sides.
    for is_sell in [true, false] {
        let levels: Vec<LiquidityLevel> = (0..64_u128)
            .map(|i| {
                let px = if is_sell { 200 - i } else { 100 + i };
                lvl(px, 2)
            })
            .collect();
        let make_book = || {
            CountingBook::new(if is_sell {
                MapBook::sell_only(vec![(1, levels.clone())])
            } else {
                MapBook::buy_only(vec![(1, levels.clone())])
            })
        };
        let qty = if is_sell { 2 } else { -2 };
        let all_equal_pos: Vec<PositionSnapshot> = (0..128)
            .map(|_| make_pos(1, qty, 150, 1, 1, 1, 0, &model))
            .collect();
        let alternating_pos: Vec<PositionSnapshot> = (0..128)
            .map(|i| {
                let px = match i % 4 {
                    0 => 140,
                    1 => 150,
                    2 => 160,
                    _ => 170,
                };
                make_pos(1, qty, px, 1, 1, 1, 0, &model)
            })
            .collect();
        let distinct_pos: Vec<PositionSnapshot> = (0..128)
            .map(|i| make_pos(1, qty, 120 + (i as u128), 1, 1, 1, 0, &model))
            .collect();

        for (kind, positions) in [
            ("all_equal", &all_equal_pos),
            ("alternating", &alternating_pos),
            ("distinct", &distinct_pos),
        ] {
            let book = make_book();
            let p = plan_closeout_with_scratch(
                2,
                7,
                1,
                0,
                &snap_flat,
                None,
                positions,
                &[],
                &cfg_pro_rata_zero_slip,
                &model,
                &book,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(book.lookups.get(), 1, "side={is_sell} {kind}");
            assert_eq!(scratch.pro_rata_levels_len(), 64, "side={is_sell} {kind}");
            assert!(p.intents_count > 0, "side={is_sell} {kind}");
        }
    }

    // 3. Closed-boundary equality on both sides: limit_ticks == level.price_ticks MUST be included,
    //    and 1 tick past limit_ticks MUST be excluded.
    let sell_boundary_book = CountingBook::new(MapBook::sell_only(vec![(
        1,
        vec![lvl(102, 3), lvl(100, 4), lvl(99, 5)],
    )]));
    let sell_pos = [make_pos(1, 10, 100, 1, 1, 1, 0, &model)];
    let sell_plan = plan_closeout_with_scratch(
        3,
        7,
        1,
        0,
        &snap_flat,
        None,
        &sell_pos,
        &[],
        &cfg_pro_rata_zero_slip,
        &model,
        &sell_boundary_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(sell_boundary_book.lookups.get(), 1);
    assert_eq!(sell_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(
        close_orders(&scratch),
        vec![(1, true, 3, 102), (1, true, 4, 100)]
    );

    let buy_boundary_book = CountingBook::new(MapBook::buy_only(vec![(
        1,
        vec![lvl(98, 3), lvl(100, 4), lvl(101, 5)],
    )]));
    let buy_pos = [make_pos(1, -10, 100, 1, 1, 1, 0, &model)];
    let buy_plan = plan_closeout_with_scratch(
        4,
        7,
        1,
        0,
        &snap_flat,
        None,
        &buy_pos,
        &[],
        &cfg_pro_rata_zero_slip,
        &model,
        &buy_boundary_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(buy_boundary_book.lookups.get(), 1);
    assert_eq!(buy_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(
        close_orders(&scratch),
        vec![(1, false, 3, 98), (1, false, 4, 100)]
    );

    // 4. Zero-depth levels (interior qty=0, empty book, max_levels=0).
    let zero_interior_book = CountingBook::new(MapBook::sell_only(vec![(
        1,
        vec![
            lvl(102, 0),
            lvl(101, 3),
            lvl(100, 0),
            lvl(100, 4),
            lvl(99, 5),
        ],
    )]));
    let z_plan = plan_closeout_with_scratch(
        5,
        7,
        1,
        0,
        &snap_flat,
        None,
        &sell_pos,
        &[],
        &cfg_pro_rata_zero_slip,
        &model,
        &zero_interior_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(z_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(
        close_orders(&scratch),
        vec![(1, true, 3, 101), (1, true, 4, 100)]
    );

    let empty_book = CountingBook::new(MapBook::sell_only(vec![]));
    let empty_plan = plan_closeout_with_scratch(
        6,
        7,
        1,
        0,
        &snap_flat,
        None,
        &sell_pos,
        &[],
        &cfg_pro_rata_zero_slip,
        &model,
        &empty_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(empty_book.lookups.get(), 1);
    assert_eq!(empty_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(empty_plan.intents_count, 0);

    // 5. Unsorted book fallback preserves `take_while` prefix semantics!
    // Level 102 is within limit (100), level 99 is outside limit (stops `take_while`),
    // level 103 is after 99 (so slice is NOT monotonically non-increasing!).
    // `take_while` stops at 99 -> only takes 102 (NOT 103), whereas blind binary search would fail.
    let unsorted_book = CountingBook::new(MapBook::sell_only(vec![(
        1,
        vec![lvl(102, 3), lvl(99, 5), lvl(103, 4)],
    )]));
    let unsorted_plan = plan_closeout_with_scratch(
        7,
        7,
        1,
        0,
        &snap_flat,
        None,
        &sell_pos,
        &[],
        &cfg_pro_rata_zero_slip,
        &model,
        &unsorted_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(unsorted_book.lookups.get(), 1);
    assert_eq!(unsorted_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(close_orders(&scratch), vec![(1, true, 3, 102)]);

    // 6. max_levels == 0 and 4-entry limit_cache wraparound (>4 distinct limits then repeats).
    let zero_max_cfg = CloseoutConfig {
        max_levels: 0,
        ..cfg_pro_rata_zero_slip
    };
    let zmax_book = CountingBook::new(MapBook::sell_only(vec![(1, vec![lvl(102, 10)])]));
    let zmax_plan = plan_closeout_with_scratch(
        8,
        7,
        1,
        0,
        &snap_flat,
        None,
        &sell_pos,
        &[],
        &zero_max_cfg,
        &model,
        &zmax_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(zmax_plan.outcome, CloseoutOutcome::PartialCloseout);
    assert_eq!(zmax_plan.intents_count, 0);
    assert_eq!(scratch.pro_rata_levels_len(), 0);

    let wrap_levels: Vec<LiquidityLevel> = (0..256_u128).map(|i| lvl(300 - i, 2)).collect();
    let wrap_book = CountingBook::new(MapBook::sell_only(vec![(1, wrap_levels)]));
    let wrap_pos: Vec<PositionSnapshot> = (0..32_usize)
        .map(|i| make_pos(1, 1, 200 + ((i % 6) as u128) * 10, 1, 1, 1, 0, &model))
        .collect();
    let wrap_plan = plan_closeout_with_scratch(
        9,
        7,
        1,
        0,
        &snap_flat,
        None,
        &wrap_pos,
        &[],
        &CloseoutConfig {
            max_levels: 256,
            ..cfg_pro_rata_zero_slip
        },
        &model,
        &wrap_book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(wrap_book.lookups.get(), 1);
    assert_eq!(wrap_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(wrap_plan.intents_count, 32);
    assert_eq!(scratch.pro_rata_levels_len(), 256);
}

#[test]
fn issue_96_c8_favorable_affine_band_and_small_budget_reproducers() {
    let mut scratch = LiquidationScratch::default();

    // 1. Scenario C8: long, mark = 1_000_000, bid = 1_000_001 x qty, mm = 27 bps (im = 54 bps),
    // fee = 27 bps, contract 1/cd for cd in [1_000, 100_000, 1_000_000], col = mm - 3, cash = 1e12.
    let m_c8 = linear_model(27, 54, 10_000);
    for (cd, qty, expected_k, max_evals) in [
        (1_000_i128, 200_000_i64, 4_000_u64, 16_u32),
        (100_000, 2_000_000, 400_000, 16),
        (1_000_000, 20_000_000, 4_000_000, 16),
    ] {
        let pos = make_pos(1, qty, 1_000_000, 1, cd, 1, 0, &m_c8);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            pos.maintenance_margin - 3,
            pos.maintenance_margin - 3,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = MapBook::sell_only(vec![(1, vec![lvl(1_000_001, qty as u64)])]);
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            1_000_000,
        );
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
            &cfg,
            &m_c8,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "C8 cd={cd}");
        assert_eq!(
            close_orders(&scratch),
            vec![(1, true, expected_k, 1_000_001)],
            "C8 cd={cd}"
        );
        assert!(
            plan.evals_used <= max_evals,
            "C8 cd={cd} evals={} exceeded {max_evals}",
            plan.evals_used
        );
    }

    // 2. seed A iter 95445:
    // long 4_646, mark = 158, bids 159 x 2_530 and 158 x 1_478, contract = 1/1_000 (lot_size=3 so req=67),
    // mm = 3%, fee = 27 bps, col = 27, req = 67, cash = 34 -> TargetMet 2_609 lots at budgets 32 and 64.
    let m_95445 = linear_model(3, 6, 100);
    let p_95445 = make_pos(10, 4_646, 158, 1, 1_000, 3, 0, &m_95445);
    assert_eq!(p_95445.maintenance_margin, 67);
    let snap_95445 = AccountSnapshot::new(34, 27, 27, p_95445.initial_margin, 67);
    let book_95445 = MapBook::sell_only(vec![(10, vec![lvl(159, 2_530), lvl(158, 1_478)])]);
    let (_, ref_95445, ref_cash_95445, ref_col_95445) = brute_sweep(
        &[p_95445],
        34,
        27,
        CloseoutTarget::Maintenance,
        &book_95445,
        &cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 27, 10_000, 1),
        &m_95445,
    );
    let ref_lots_95445: u64 = ref_95445.iter().map(|o| o.2).sum();
    assert_eq!(ref_lots_95445, 2_609);
    for budget in [32_u32, 64] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            95_445,
            7,
            1,
            0,
            &snap_95445,
            None,
            LiquidationPhase::Active,
            &[p_95445],
            &[],
            &cfg,
            &m_95445,
            &book_95445,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "95445 b={budget}");
        assert_eq!(close_orders(&scratch), ref_95445, "95445 b={budget}");
        assert_eq!(plan.projected_cash, ref_cash_95445, "95445 b={budget}");
        assert_eq!(plan.projected_collateral, ref_col_95445, "95445 b={budget}");
    }

    // 3. seed C iter 2491:
    // long 2_998, mark = 96, bids 97 x 561 and 97 x 2_810, contract = 1/1_000, mm = 2%, fee = 5 bps -> 1_436 lots.
    let m_2491 = linear_model(2, 4, 100);
    let p_2491 = make_pos(10, 2_998, 96, 1, 1_000, 1, 0, &m_2491);
    assert_eq!(p_2491.maintenance_margin, 6);
    let snap_2491 = AccountSnapshot::new(100, 5, 5, p_2491.initial_margin, 6);
    let book_2491 = MapBook::sell_only(vec![(10, vec![lvl(97, 561), lvl(97, 2_810)])]);
    let (_, ref_2491, ref_cash_2491, ref_col_2491) = brute_sweep(
        &[p_2491],
        100,
        5,
        CloseoutTarget::Maintenance,
        &book_2491,
        &cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 5, 10_000, 1),
        &m_2491,
    );
    let ref_lots_2491: u64 = ref_2491.iter().map(|o| o.2).sum();
    assert_eq!(ref_lots_2491, 1_436);
    for budget in [32_u32, 64] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            5,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            2_491,
            7,
            1,
            0,
            &snap_2491,
            None,
            LiquidationPhase::Active,
            &[p_2491],
            &[],
            &cfg,
            &m_2491,
            &book_2491,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "2491 b={budget}");
        assert_eq!(close_orders(&scratch), ref_2491, "2491 b={budget}");
        assert_eq!(plan.projected_cash, ref_cash_2491, "2491 b={budget}");
        assert_eq!(plan.projected_collateral, ref_col_2491, "2491 b={budget}");
    }
}

#[test]
fn issue_96_r8_2_c8_c11_and_fractional_mark_all_budgets_le_16_evals() {
    let mut scratch = LiquidationScratch::default();
    let m = linear_model(27, 54, 10_000);

    // 1. C8 (mark=1e6, 1/1k, 1/100k, 1/1M) & C11 (mark=1e9, 1/1e6, 1/1e7):
    // Exact cure lots AND evals_used <= 16 across budgets 32..=u32::MAX.
    for (label, mark, cd, qty, expected_k) in [
        ("C8_1k", 1_000_000_u128, 1_000_i128, 200_000_i64, 4_000_u64),
        ("C8_100k", 1_000_000, 100_000, 2_000_000, 400_000),
        ("C8_1M", 1_000_000, 1_000_000, 20_000_000, 4_000_000),
        ("C11_1M", 1_000_000_000, 1_000_000, 20_000_000, 4_000_000),
        (
            "C11_10M",
            1_000_000_000,
            10_000_000,
            200_000_000,
            40_000_000,
        ),
    ] {
        let pos = make_pos(1, qty, mark, 1, cd, 1, 0, &m);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            pos.maintenance_margin - 3,
            pos.maintenance_margin - 3,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = MapBook::sell_only(vec![(1, vec![lvl(mark + 1, qty as u64)])]);
        for budget in [32_u32, 64, 1_024, 65_536, 1_000_000, u32::MAX] {
            let cfg = cfg_with(
                sweep(CloseoutTarget::Maintenance),
                5,
                100,
                27,
                10_000,
                budget,
            );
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
                &cfg,
                &m,
                &book,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "{label} b={budget}"
            );
            assert_eq!(
                close_orders(&scratch),
                vec![(1, true, expected_k, mark + 1)],
                "{label} b={budget}"
            );
            assert!(
                plan.evals_used <= 16,
                "{label} b={budget} evals={} exceeded 16",
                plan.evals_used
            );
        }
    }

    // 2. N8-1 & R9-1 fractional-mark shapes (e_mod_cd != 0):
    // Generalized Euclidean plateau solver handles fractional marks with exact minimal lots
    // and evals_used <= 32 across all budgets 32..=u32::MAX.
    for (label, mark, cd, qty, dp, is_long, gap, expected_k) in [
        (
            "N8_1_frac_20M",
            1_000_000_001_u128,
            1_000_000_i128,
            20_000_000_i64,
            2_u128,
            true,
            3_i128,
            1_500_001_u64,
        ),
        (
            "N8_1_bench_100k",
            10_000_001,
            10_000,
            100_000,
            1,
            true,
            2,
            20_001,
        ),
        (
            "R9_1_1e9_7_1e6_dp1",
            1_000_000_007,
            1_000_000,
            20_000_000,
            1,
            true,
            3,
            3_000_001,
        ),
        (
            "R9_1_1e9_7_1e6_dp2",
            1_000_000_007,
            1_000_000,
            20_000_000,
            2,
            true,
            3,
            1_500_001,
        ),
        (
            "R9_1_999999937_1e6_dp1",
            999_999_937,
            1_000_000,
            20_000_000,
            1,
            true,
            3,
            3_000_002,
        ),
        (
            "R9_1_short_1e9_7_1e6_dp1",
            1_000_000_007,
            1_000_000,
            20_000_000,
            1,
            false,
            3,
            3_000_001,
        ),
        (
            "R9_1_1e9_7_1e7_200M_dp1",
            1_000_000_007,
            10_000_000,
            200_000_000,
            1,
            true,
            3,
            30_000_002,
        ),
        (
            "R9_1_50000123_100k_5M_dp1",
            50_000_123,
            100_000,
            5_000_000,
            1,
            true,
            3,
            300_002,
        ),
    ] {
        let signed_qty = if is_long { qty } else { -qty };
        let px = if is_long { mark + dp } else { mark - dp };
        let pos_frac = make_pos(1, signed_qty, mark, 1, cd, 1, 0, &m);
        let snap_frac = AccountSnapshot::new(
            1_000_000_000_000,
            pos_frac.maintenance_margin - gap,
            pos_frac.maintenance_margin - gap,
            pos_frac.initial_margin,
            pos_frac.maintenance_margin,
        );
        let book_frac = if is_long {
            MapBook::sell_only(vec![(1, vec![lvl(px, qty as u64)])])
        } else {
            MapBook::buy_only(vec![(1, vec![lvl(px, qty as u64)])])
        };
        for budget in [32_u32, 64, 1_024, 65_536, 1_000_000, u32::MAX] {
            let cfg = cfg_with(
                sweep(CloseoutTarget::Maintenance),
                5,
                100,
                27,
                10_000,
                budget,
            );
            let plan = plan_closeout_for_phase_with_scratch(
                2,
                7,
                1,
                0,
                &snap_frac,
                None,
                LiquidationPhase::Active,
                &[pos_frac],
                &[],
                &cfg,
                &m,
                &book_frac,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "{label} b={budget}"
            );
            assert_eq!(
                close_orders(&scratch),
                vec![(1, is_long, expected_k, px)],
                "{label} b={budget}"
            );
            assert!(
                plan.evals_used <= 32,
                "{label} b={budget} evals={} exceeded 32",
                plan.evals_used
            );
        }
    }

    // Fractional-mark DocWrapper vs Direct vs Brute differential on small quantities.
    let w_frac = DocWrapper(linear_model(27, 54, 10_000));
    assert_eq!(
        w_frac.single_leg_linear_margin_rate(1, CloseoutTarget::Maintenance),
        None
    );
    assert_eq!(
        m.single_leg_linear_margin_rate(1, CloseoutTarget::Maintenance),
        Some((27, 10_000))
    );
    for (q, dp, gap) in [(5_000_i64, 1_u128, 2_i128), (5_000, 2, 3), (-5_000, 1, 2)] {
        let mark = 1_000_000_001_u128;
        let px = if q > 0 { mark + dp } else { mark - dp };
        let p = make_pos(1, q, mark, 1, 1_000, 1, 0, &m);
        let s = AccountSnapshot::new(
            1_000_000_000_000,
            p.maintenance_margin - gap,
            p.maintenance_margin - gap,
            p.initial_margin,
            p.maintenance_margin,
        );
        let b = if q > 0 {
            MapBook::sell_only(vec![(1, vec![lvl(px, q.unsigned_abs())])])
        } else {
            MapBook::buy_only(vec![(1, vec![lvl(px, q.unsigned_abs())])])
        };
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            u32::MAX,
        );
        let (bo, borders, bcash, bcol) = brute_sweep(
            &[p],
            s.cash,
            s.collateral,
            CloseoutTarget::Maintenance,
            &b,
            &cfg,
            &m,
        );
        for (lbl, mdl) in [
            ("direct", &m as &dyn MarginModel),
            ("doc", &w_frac as &dyn MarginModel),
        ] {
            let pl = plan_closeout_for_phase_with_scratch(
                3,
                7,
                1,
                0,
                &s,
                None,
                LiquidationPhase::Active,
                &[p],
                &[],
                &cfg,
                mdl,
                &b,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(pl.outcome, bo, "{lbl} q={q} dp={dp}");
            assert_eq!(close_orders(&scratch), borders, "{lbl} q={q} dp={dp}");
            assert_eq!(pl.projected_cash, bcash, "{lbl} q={q} dp={dp}");
            assert_eq!(pl.projected_collateral, bcol, "{lbl} q={q} dp={dp}");
        }
    }
}

#[test]
fn issue_96_r8_2_euclid_pnl_block_end_to_end_differential_vs_brute() {
    let mut scratch = LiquidationScratch::default();
    let mut checked = 0_u64;

    for is_sell in [true, false] {
        for (r_n, r_d, f_n, f_d) in [
            (27_i128, 10_000_i128, 27_i128, 10_000_i128),
            (1, 100, 1, 100),
            (1, 7, 1, 7),
            (1, 10, 2, 10),
            (1, 8, 3, 16),
            (3, 100, 1, 100),
        ] {
            let m = linear_model(r_n, r_n * 2, r_d);
            for e_q in [1_u128, 3, 10, 50] {
                for (a, c_d) in [(1_u128, 100_u128), (7, 100), (1, 1_000), (3, 1_000)] {
                    let q = 1_500_i64;
                    let mark = e_q * c_d;
                    if !is_sell && a >= mark {
                        continue;
                    }
                    let px = if is_sell { mark + a } else { mark - a };
                    let pos = make_pos(
                        1,
                        if is_sell { q } else { -q },
                        mark,
                        1,
                        c_d as i128,
                        1,
                        0,
                        &m,
                    );
                    let book = if is_sell {
                        MapBook::sell_only(vec![(1, vec![lvl(px, q as u64)])])
                    } else {
                        MapBook::buy_only(vec![(1, vec![lvl(px, q as u64)])])
                    };
                    for target in [CloseoutTarget::Maintenance, CloseoutTarget::Initial] {
                        let req = if target == CloseoutTarget::Maintenance {
                            pos.maintenance_margin
                        } else {
                            pos.initial_margin
                        };
                        for gap in [1_i128, 2, 3, 5] {
                            let col0 = req - gap;
                            if col0 < 0 {
                                continue;
                            }
                            let snap = AccountSnapshot::new(
                                1_000_000_000,
                                col0,
                                col0,
                                pos.initial_margin,
                                pos.maintenance_margin,
                            );
                            let cfg = cfg_with(sweep(target), 5, 100, f_n, f_d, 1_000_000);
                            let (bo, borders, bcash, bcol) =
                                brute_sweep(&[pos], snap.cash, col0, target, &book, &cfg, &m);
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
                                &cfg,
                                &m,
                                &book,
                                &mut scratch,
                            )
                            .unwrap();
                            assert_eq!(
                                (
                                    plan.outcome,
                                    close_orders(&scratch),
                                    plan.projected_cash,
                                    plan.projected_collateral,
                                ),
                                (bo, borders, bcash, bcol),
                                "sell={is_sell} r={r_n}/{r_d} f={f_n}/{f_d} eq={e_q} a={a}/{c_d} gap={gap} target={target:?}"
                            );
                            if r_n * f_d == f_n * r_d {
                                assert!(
                                    plan.evals_used <= 16,
                                    "euclid evals={} exceeded 16",
                                    plan.evals_used
                                );
                            }
                            checked += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(checked >= 400);
}

#[test]
fn issue_100_r8_1_probe_first_c4_c10_and_c1w_population() {
    let mut scratch = LiquidationScratch::default();

    // 1. c4 (qty = level = 30_000_000, 1/1e6, mm 1%, fee 27 bps, gap 2, bid 992_681):
    // Reference = 2_632_600. Both budget 32 and budget 64 MUST stay <= 1.35x reference
    // (never returning whole-level 30_000_000).
    let m_c4 = linear_model(1, 2, 100);
    let p_c4 = make_pos(10, 30_000_000, 1_000_000, 1, 1_000_000, 1, 0, &m_c4);
    let s_c4 = AccountSnapshot::new(
        1_000_000_000_000,
        p_c4.maintenance_margin - 2,
        p_c4.maintenance_margin - 2,
        p_c4.initial_margin,
        p_c4.maintenance_margin,
    );
    let b_c4 = MapBook::sell_only(vec![(10, vec![lvl(992_681, 30_000_000)])]);
    let ref_c4 = 2_632_600_u64;
    let c4_max = (ref_c4 * 115) / 100;
    for budget in [32_u32, 64] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1,
            7,
            1,
            0,
            &s_c4,
            None,
            LiquidationPhase::Active,
            &[p_c4],
            &[],
            &cfg,
            &m_c4,
            &b_c4,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "c4 b={budget}");
        let orders = close_orders(&scratch);
        assert_eq!(orders.len(), 1);
        let closed = orders[0].2;
        assert!(
            (ref_c4..=c4_max).contains(&closed),
            "c4 b={budget} closed={closed} not in {ref_c4}..={c4_max}"
        );
    }

    // 2. C10 (adverse near break-even: mark 1e8, 1/1e6, d = 731_900 -> bid 99_268_100, qty 20M, gap 3):
    // Reference = 39_489 at budget 1_024; budget 64 <= 1.35x reference (never 20_000_000).
    let p_c10 = make_pos(10, 20_000_000, 100_000_000, 1, 1_000_000, 1, 0, &m_c4);
    let s_c10 = AccountSnapshot::new(
        1_000_000_000_000,
        p_c10.maintenance_margin - 3,
        p_c10.maintenance_margin - 3,
        p_c10.initial_margin,
        p_c10.maintenance_margin,
    );
    let b_c10 = MapBook::sell_only(vec![(10, vec![lvl(99_268_100, 20_000_000)])]);
    let plan_c10_exact = plan_closeout_for_phase_with_scratch(
        2,
        7,
        1,
        0,
        &s_c10,
        None,
        LiquidationPhase::Active,
        &[p_c10],
        &[],
        &cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            1_024,
        ),
        &m_c4,
        &b_c10,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_c10_exact.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(close_orders(&scratch), vec![(10, true, 39_489, 99_268_100)]);

    let plan_c10_b64 = plan_closeout_for_phase_with_scratch(
        3,
        7,
        1,
        0,
        &s_c10,
        None,
        LiquidationPhase::Active,
        &[p_c10],
        &[],
        &cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 27, 10_000, 64),
        &m_c4,
        &b_c10,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_c10_b64.outcome, CloseoutOutcome::TargetMet);
    let c10_b64_closed = close_orders(&scratch)[0].2;
    assert!(
        (39_489..=((39_489 * 135) / 100)).contains(&c10_b64_closed),
        "C10 b64 closed={c10_b64_closed}"
    );

    // 3. Multi-account randomized C1w-style wide-window population test at budget 64:
    // Verifies zero whole-level blowups when interior k0/k_cert cures exist and tightly bounds total extra lots.
    let mut rng = Rng(0xC100_0064_0000_0001);
    let mut total_ref_lots = 0_u128;
    let mut total_b64_lots = 0_u128;
    let mut whole_level_blowups = 0_u32;
    let mut tested_accounts = 0_u32;

    for iter in 0..400_u64 {
        let (mm_num, rden) =
            [(1_i128, 100_i128), (2, 100), (27, 10_000), (15, 1_000)][(rng.next() % 4) as usize];
        let m = linear_model(mm_num, mm_num * 2, rden);
        let fee = [5_i128, 10, 27][(rng.next() % 3) as usize];
        let long = (rng.next() & 1) == 0;
        let q = rng.range(50_000, 500_000) as i64;
        let mark = rng.range(50_000, 1_000_000) as u128;
        let cd = [1_000_i128, 10_000, 100_000, 1_000_000][(rng.next() % 4) as usize];
        let p = make_pos(10, if long { q } else { -q }, mark, 1, cd, 1, 0, &m);
        let slip_off = rng.range(0, (mark as u64) / 50) as i64;
        let px = if long {
            (mark as i64 - slip_off).max(1) as u128
        } else {
            mark + slip_off as u128
        };
        let lvl_qty = q as u64;
        let book = if long {
            MapBook::sell_only(vec![(10, vec![lvl(px, lvl_qty)])])
        } else {
            MapBook::buy_only(vec![(10, vec![lvl(px, lvl_qty)])])
        };
        let gap = rng.range(1, (p.maintenance_margin as u64 / 4).max(1)) as i128;
        let col0 = p.maintenance_margin - gap;
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            col0,
            col0,
            p.initial_margin,
            p.maintenance_margin,
        );
        let cfg_ref = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            fee,
            10_000,
            u32::MAX,
        );
        let plan_ref = plan_closeout_for_phase_with_scratch(
            iter + 1,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[p],
            &[],
            &cfg_ref,
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        if plan_ref.outcome != CloseoutOutcome::TargetMet {
            continue;
        }
        let ref_lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
        if ref_lots == 0 || ref_lots * 2 >= lvl_qty {
            continue;
        }

        let cfg_64 = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, fee, 10_000, 64);
        let plan_64 = plan_closeout_for_phase_with_scratch(
            iter + 1,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[p],
            &[],
            &cfg_64,
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan_64.outcome, CloseoutOutcome::TargetMet, "iter {iter}");
        let b64_lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
        assert!(b64_lots >= ref_lots, "iter {iter} under-closed");
        if b64_lots == lvl_qty {
            whole_level_blowups += 1;
        }
        total_ref_lots += u128::from(ref_lots);
        total_b64_lots += u128::from(b64_lots);
        tested_accounts += 1;
    }

    assert!(tested_accounts >= 100);
    assert_eq!(
        whole_level_blowups, 0,
        "probe-first should eliminate whole-level blowups"
    );
    assert!(
        total_b64_lots * 100 <= total_ref_lots * 105,
        "total over-close ratio too high: {total_b64_lots} vs {total_ref_lots}"
    );
}

#[test]
fn issue_100_r9_2_budget_sweep_monotonicity_and_ratio() {
    let mut scratch = LiquidationScratch::default();
    let budgets = [
        32_u32, 64, 128, 256, 1_024, 8_192, 16_384, 65_536, 524_288, 1_000_000,
    ];

    struct SweepRow {
        label: &'static str,
        target: CloseoutTarget,
        mm_num: i128,
        im_num: i128,
        rate_den: i128,
        fee_num: i128,
        fee_den: i128,
        qty: i64,
        mark: u128,
        c_n: i128,
        c_d: i128,
        lot_size: u64,
        px: u128,
        gap: i128,
        ref_lots: u64,
    }

    let rows = [
        SweepRow {
            label: "R9_2_short_20M_1e9_7",
            target: CloseoutTarget::Maintenance,
            mm_num: 27,
            im_num: 54,
            rate_den: 10_000,
            fee_num: 27,
            fee_den: 10_000,
            qty: -20_000_000,
            mark: 1_000_000_007,
            c_n: 1,
            c_d: 1_000_000,
            lot_size: 1,
            px: 1_000_000_006,
            gap: 3,
            ref_lots: 3_000_001,
        },
        SweepRow {
            label: "R9_2_long_200k_1e6_7",
            target: CloseoutTarget::Maintenance,
            mm_num: 27,
            im_num: 54,
            rate_den: 10_000,
            fee_num: 27,
            fee_den: 10_000,
            qty: 200_000,
            mark: 1_000_007,
            c_n: 1,
            c_d: 1_000,
            lot_size: 1,
            px: 1_000_008,
            gap: 3,
            ref_lots: 3_004,
        },
        SweepRow {
            label: "R9_2_C10_adverse_99269000",
            target: CloseoutTarget::Maintenance,
            mm_num: 1,
            im_num: 2,
            rate_den: 100,
            fee_num: 27,
            fee_den: 10_000,
            qty: 20_000_000,
            mark: 100_000_000,
            c_n: 1,
            c_d: 1_000_000,
            lot_size: 1,
            px: 99_269_000,
            gap: 3,
            ref_lots: 3_119,
        },
        SweepRow {
            label: "R9_2_C10_d731975",
            target: CloseoutTarget::Maintenance,
            mm_num: 1,
            im_num: 2,
            rate_den: 100,
            fee_num: 27,
            fee_den: 10_000,
            qty: 20_000_000,
            mark: 100_000_000,
            c_n: 1,
            c_d: 1_000_000,
            lot_size: 1,
            px: 99_268_025,
            gap: 3,
            ref_lots: 2_252_025,
        },
        SweepRow {
            label: "R9_2_c4_10M",
            target: CloseoutTarget::Maintenance,
            mm_num: 1,
            im_num: 2,
            rate_den: 100,
            fee_num: 27,
            fee_den: 10_000,
            qty: 10_000_000,
            mark: 1_000_000,
            c_n: 1,
            c_d: 1_000_000,
            lot_size: 1,
            px: 992_681,
            gap: 2,
            ref_lots: 2_632_600,
        },
        SweepRow {
            label: "R9_2_E1_iter_18844",
            target: CloseoutTarget::Initial,
            mm_num: 25,
            im_num: 50,
            rate_den: 10_000,
            fee_num: 50,
            fee_den: 10_000,
            qty: 4_834,
            mark: 227_424,
            c_n: 3,
            c_d: 1_000,
            lot_size: 1,
            px: 227_426,
            gap: 1,
            ref_lots: 167,
        },
        SweepRow {
            label: "N9_1b_short_1374_27bps",
            target: CloseoutTarget::Maintenance,
            mm_num: 27,
            im_num: 54,
            rate_den: 10_000,
            fee_num: 27,
            fee_den: 10_000,
            qty: -1_374,
            mark: 24_808,
            c_n: 3,
            c_d: 10_000,
            lot_size: 7,
            px: 24_807,
            gap: 1,
            ref_lots: 479,
        },
        SweepRow {
            label: "N9_1c_short_19639_27bps",
            target: CloseoutTarget::Maintenance,
            mm_num: 27,
            im_num: 54,
            rate_den: 10_000,
            fee_num: 27,
            fee_den: 10_000,
            qty: -19_639,
            mark: 5_104_691,
            c_n: 3,
            c_d: 100_000,
            lot_size: 3,
            px: 5_104_689,
            gap: 1,
            ref_lots: 366,
        },
    ];

    for row in &rows {
        let m = linear_model(row.mm_num, row.im_num, row.rate_den);
        let pos = make_pos(1, row.qty, row.mark, row.c_n, row.c_d, row.lot_size, 0, &m);
        let req = match row.target {
            CloseoutTarget::Maintenance => pos.maintenance_margin,
            CloseoutTarget::Initial => pos.initial_margin,
            CloseoutTarget::Flat => 0,
        };
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            req - row.gap,
            req - row.gap,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let abs_q = row.qty.unsigned_abs();
        let book = if row.qty > 0 {
            MapBook::sell_only(vec![(1, vec![lvl(row.px, abs_q)])])
        } else {
            MapBook::buy_only(vec![(1, vec![lvl(row.px, abs_q)])])
        };

        let mut prev_lots = u64::MAX;
        for &budget in &budgets {
            let cfg = cfg_with(sweep(row.target), 5, 100, row.fee_num, row.fee_den, budget);
            let plan = plan_closeout_for_phase_with_scratch(
                10,
                7,
                1,
                0,
                &snap,
                None,
                LiquidationPhase::Active,
                &[pos],
                &[],
                &cfg,
                &m,
                &book,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "{} b={budget}",
                row.label
            );
            let closed: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
            assert!(
                closed >= row.ref_lots,
                "{} b={budget} under-closed {closed} < {}",
                row.label,
                row.ref_lots
            );
            assert!(
                closed <= prev_lots,
                "{} non-monotone budget sweep: b={budget} closed={closed} > prev={prev_lots}",
                row.label
            );
            let max_allowed = (u128::from(row.ref_lots) * 125) / 100;
            assert!(
                u128::from(closed) <= max_allowed,
                "{} b={budget} ratio too high: closed={closed} > {max_allowed} (ref={})",
                row.label,
                row.ref_lots
            );
            if budget == 1_000_000 {
                assert_eq!(
                    closed, row.ref_lots,
                    "{} at 1M budget should hit exact ref",
                    row.label
                );
            }
            prev_lots = closed;
        }
    }
}

#[test]
fn issue_76_r9_3_c1w_4716_and_never_curing_upper_sampling() {
    let mut scratch = LiquidationScratch::default();

    // 1. C1w iter 4716: non-monotone interior cure window (246_875..=279_517) on level 1
    // where close_cap (279_522) does NOT cure -> reserved upper-window sampling finds cure
    // across all budgets [32, 64, 128, 256, 512] with zero BudgetExhausted stalls.
    let m_c1w = linear_model(2, 4, 100);
    let pos_c1w = make_pos(1, 363_657, 677_501, 1, 100_000, 1, 0, &m_c1w);
    let snap_c1w = AccountSnapshot::new(
        1_000_000_000_000,
        49_271,
        49_271,
        pos_c1w.initial_margin,
        pos_c1w.maintenance_margin,
    );
    let book_c1w = MapBook::sell_only(vec![(
        1,
        vec![
            lvl(664_285, 279_522),
            lvl(664_284, 202_134),
            lvl(664_284, 136_457),
        ],
    )]);
    for budget in [32_u32, 64, 128, 256, 512] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            5,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            4716,
            7,
            1,
            0,
            &snap_c1w,
            None,
            LiquidationPhase::Active,
            &[pos_c1w],
            &[],
            &cfg,
            &m_c1w,
            &book_c1w,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "C1w 4716 b={budget} stalled"
        );
        let orders = close_orders(&scratch);
        assert_eq!(orders.len(), 1, "C1w 4716 b={budget}");
        let closed = orders[0].2;
        assert!(
            (246_875..=279_517).contains(&closed),
            "C1w 4716 b={budget} closed={closed} outside interior cure range"
        );
    }

    // 2. Non-monotone never-curing level (upper == close_cap, best_verified_k == None,
    // zero cures in 1..=close_cap): upper-window sampling MUST NEVER produce false TargetMet.
    let m_never = linear_model(1, 2, 100);
    let pos_never = make_pos(10, 10_000_000, 1_000_000, 1, 1_000_000, 1, 0, &m_never);
    let snap_never = AccountSnapshot::new(
        1_000_000_000_000,
        pos_never.maintenance_margin - 2,
        pos_never.maintenance_margin - 2,
        pos_never.initial_margin,
        pos_never.maintenance_margin,
    );
    let book_never = MapBook::sell_only(vec![(10, vec![lvl(992_681, 2_630_000)])]);
    for budget in [32_u32, 64, 128, 256] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            8442,
            7,
            1,
            0,
            &snap_never,
            None,
            LiquidationPhase::Active,
            &[pos_never],
            &[],
            &cfg,
            &m_never,
            &book_never,
            &mut scratch,
        )
        .unwrap();
        if budget <= 64 {
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::BudgetExhausted,
                "never-curing b={budget} must return BudgetExhausted"
            );
            assert_eq!(plan.intents_count, 0);
        } else {
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::PartialCloseout,
                "never-curing b={budget} completes walk and returns PartialCloseout"
            );
            assert_eq!(close_orders(&scratch), vec![(10, true, 2_630_000, 992_681)]);
        }
    }

    // 3. Fractional-mark non-monotone never-curing level (Initial target, E4s-style)
    // where upper == close_cap and eval_cap fails: never returns false TargetMet.
    let m_frac_never = linear_model(27, 54, 10_000);
    let pos_frac_never = make_pos(1, 1_896, 813_928, 1, 10_000, 3, 0, &m_frac_never);
    let snap_frac_never = AccountSnapshot::new(
        1_250,
        1_250,
        1_250,
        pos_frac_never.initial_margin,
        pos_frac_never.maintenance_margin,
    );
    let book_frac_never = MapBook::sell_only(vec![(1, vec![lvl(813_929, 1_009)])]);
    for budget in [32_u32, 64, 128, 256, 512] {
        let cfg = cfg_with(sweep(CloseoutTarget::Initial), 5, 100, 27, 10_000, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            8443,
            7,
            1,
            0,
            &snap_frac_never,
            None,
            LiquidationPhase::Active,
            &[pos_frac_never],
            &[],
            &cfg,
            &m_frac_never,
            &book_frac_never,
            &mut scratch,
        )
        .unwrap();
        assert_ne!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "frac never-curing b={budget} must never return false TargetMet"
        );
    }
}

#[test]
fn issue_107_r10_1_budgeted_euclid_p1_and_p4() {
    let mut scratch = LiquidationScratch::with_capacity(8, 32, 8);
    let m = linear_model(27, 54, 10_000);

    // P1: q = 111_142_857, mark = 1_000_000_007, 1/1e6, mm = fee = 27 bps, col = mm - 1.
    let pos_p1 = make_pos(1, 111_142_857, 1_000_000_007, 1, 1_000_000, 1, 0, &m);
    let snap_p1 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_p1.maintenance_margin - 1,
        pos_p1.maintenance_margin - 1,
        pos_p1.initial_margin,
        pos_p1.maintenance_margin,
    );
    let book_p1 = MapBook::sell_only(vec![(1, vec![lvl(1_000_000_008, 3_000_000)])]);

    for budget in [1_u32, 8, 32, 64, 1_000, 10_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1,
            7,
            1,
            0,
            &snap_p1,
            None,
            LiquidationPhase::Active,
            &[pos_p1],
            &[],
            &cfg,
            &m,
            &book_p1,
            &mut scratch,
        )
        .unwrap();
        assert!(
            plan.evals_used <= budget,
            "P1 b={budget} exceeded budget: evals_used={}",
            plan.evals_used
        );
    }

    // Exact cure 1_000_000 at sufficient budget (and Case A/B tightening keeps evals tiny).
    let cfg_p1_full = cfg_with(
        sweep(CloseoutTarget::Maintenance),
        5,
        100,
        27,
        10_000,
        1_000_000,
    );
    let plan_p1_full = plan_closeout_for_phase_with_scratch(
        2,
        7,
        1,
        0,
        &snap_p1,
        None,
        LiquidationPhase::Active,
        &[pos_p1],
        &[],
        &cfg_p1_full,
        &m,
        &book_p1,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_p1_full.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(
        close_orders(&scratch),
        vec![(1, true, 1_000_000, 1_000_000_008)]
    );
    assert!(
        plan_p1_full.evals_used <= 128,
        "P1 full evals={}",
        plan_p1_full.evals_used
    );

    // P1 short mirror (ask mark - 1).
    let pos_p1_short = make_pos(1, -111_142_857, 1_000_000_007, 1, 1_000_000, 1, 0, &m);
    let snap_p1_short = AccountSnapshot::new(
        1_000_000_000_000,
        pos_p1_short.maintenance_margin - 1,
        pos_p1_short.maintenance_margin - 1,
        pos_p1_short.initial_margin,
        pos_p1_short.maintenance_margin,
    );
    let book_p1_short = MapBook::buy_only(vec![(1, vec![lvl(1_000_000_006, 3_000_000)])]);
    for budget in [8_u32, 64, 1_000, 10_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            3,
            7,
            1,
            0,
            &snap_p1_short,
            None,
            LiquidationPhase::Active,
            &[pos_p1_short],
            &[],
            &cfg,
            &m,
            &book_p1_short,
            &mut scratch,
        )
        .unwrap();
        assert!(
            plan.evals_used <= budget,
            "P1 short b={budget} exceeded budget: evals_used={}",
            plan.evals_used
        );
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "P1 short b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, false, 142_860, 1_000_000_006)],
            "P1 short b={budget}"
        );
        assert!(
            plan.evals_used <= 64,
            "P1 short b={budget} evals={}",
            plan.evals_used
        );
    }

    // Q1 short (c_d = 1e9, q = 269_857_142_857, mark = 1_000_000_000_007, ask = mark - 1).
    let pos_q1_short = make_pos(
        1,
        -269_857_142_857,
        1_000_000_000_007,
        1,
        1_000_000_000,
        1,
        0,
        &m,
    );
    let snap_q1_short = AccountSnapshot::new(
        1_000_000_000_000,
        pos_q1_short.maintenance_margin - 1,
        pos_q1_short.maintenance_margin - 1,
        pos_q1_short.initial_margin,
        pos_q1_short.maintenance_margin,
    );
    let book_q1_short = MapBook::buy_only(vec![(1, vec![lvl(1_000_000_000_006, 2_000_000_000)])]);
    for budget in [8_u32, 64, 1_000, 10_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            30,
            7,
            1,
            0,
            &snap_q1_short,
            None,
            LiquidationPhase::Active,
            &[pos_q1_short],
            &[],
            &cfg,
            &m,
            &book_q1_short,
            &mut scratch,
        )
        .unwrap();
        assert!(
            plan.evals_used <= budget,
            "Q1 short b={budget} exceeded budget: evals_used={}",
            plan.evals_used
        );
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "Q1 short b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, false, 142_857_150, 1_000_000_000_006)],
            "Q1 short b={budget}"
        );
        assert!(
            plan.evals_used <= 64,
            "Q1 short b={budget} evals={}",
            plan.evals_used
        );
    }

    // P4: long plateaus with c_d = 1e7 and c_d = 1e9, collateral = mm - 1.
    for c_d in [10_000_000_i128, 1_000_000_000_i128] {
        let c_d_u = c_d as u128;
        let mark = c_d_u * 10 + 1;
        let q = (c_d_u * 11 + (c_d_u - 1)) as i64;
        let pos_p4 = make_pos(1, q, mark, 1, c_d, 1, 0, &m);
        let snap_p4 = AccountSnapshot::new(
            1_000_000_000_000,
            pos_p4.maintenance_margin - 1,
            pos_p4.maintenance_margin - 1,
            pos_p4.initial_margin,
            pos_p4.maintenance_margin,
        );
        let book_p4 = MapBook::sell_only(vec![(1, vec![lvl(mark + 1, (c_d_u * 2) as u64)])]);
        for budget in [32_u32, 1_000, 10_000] {
            let cfg = cfg_with(
                sweep(CloseoutTarget::Maintenance),
                5,
                100,
                27,
                10_000,
                budget,
            );
            let plan = plan_closeout_for_phase_with_scratch(
                4,
                7,
                1,
                0,
                &snap_p4,
                None,
                LiquidationPhase::Active,
                &[pos_p4],
                &[],
                &cfg,
                &m,
                &book_p4,
                &mut scratch,
            )
            .unwrap();
            assert!(
                plan.evals_used <= budget,
                "P4 c_d={c_d} b={budget} exceeded budget: evals_used={}",
                plan.evals_used
            );
        }
    }

    // Also test a LowerBound-heavy fractional case where `off_hi - off_lo >= c_d` forces
    // repeated LowerBound steps: verify `evals_used <= budget` strictly across budgets.
    let pos_lb = make_pos(1, 111_142_000, 1_000_000_007, 1, 1_000_000, 1, 0, &m);
    let snap_lb = AccountSnapshot::new(
        1_000_000_000_000,
        pos_lb.maintenance_margin - 1,
        pos_lb.maintenance_margin - 1,
        pos_lb.initial_margin,
        pos_lb.maintenance_margin,
    );
    let book_lb = MapBook::sell_only(vec![(1, vec![lvl(1_000_000_008, 3_000_000)])]);
    for budget in [8_u32, 32, 256, 1_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            5,
            7,
            1,
            0,
            &snap_lb,
            None,
            LiquidationPhase::Active,
            &[pos_lb],
            &[],
            &cfg,
            &m,
            &book_lb,
            &mut scratch,
        )
        .unwrap();
        assert!(
            plan.evals_used <= budget,
            "LB b={budget} exceeded budget: evals_used={}",
            plan.evals_used
        );
    }
}

#[test]
fn issue_76_r10_2_n10_1_c1w_4716_c27647_c11260_and_dense_fuzz_monotonicity() {
    let mut scratch = LiquidationScratch::with_capacity(8, 32, 8);

    // 1. C1w iter 4716 dense budget sweep 1..=400: 0 monotonicity violations.
    let m_c1w = linear_model(2, 4, 100);
    let pos_c1w = make_pos(1, 363_657, 677_501, 1, 100_000, 1, 0, &m_c1w);
    let snap_c1w = AccountSnapshot::new(
        1_000_000_000_000,
        49_271,
        49_271,
        pos_c1w.initial_margin,
        pos_c1w.maintenance_margin,
    );
    let book_c1w = MapBook::sell_only(vec![(
        1,
        vec![
            lvl(664_285, 279_522),
            lvl(664_284, 202_134),
            lvl(664_284, 136_457),
        ],
    )]);
    let mut prev_score = u64::MAX;
    for budget in 1_u32..=400 {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            5,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            4716,
            7,
            1,
            0,
            &snap_c1w,
            None,
            LiquidationPhase::Active,
            &[pos_c1w],
            &[],
            &cfg,
            &m_c1w,
            &book_c1w,
            &mut scratch,
        )
        .unwrap();
        assert!(plan.evals_used <= budget);
        let score = if plan.outcome == CloseoutOutcome::TargetMet {
            close_orders(&scratch).iter().map(|o| o.2).sum()
        } else {
            u64::MAX
        };
        assert!(
            score <= prev_score,
            "C1w 4716 monotonicity violation at b={budget}: score={score} > prev={prev_score} (outcome={:?})",
            plan.outcome
        );
        prev_score = score;
    }
    assert_eq!(prev_score, 246_875);

    // 2. C-27647 across budgets 1..=80: monotone and exact 26 lots quickly.
    let m_1_3 = linear_model(1, 1, 3);
    let pos_c27647 = make_pos(1, 2_855, 532_787, 7, 999_983, 1, 0, &m_1_3);
    let snap_c27647 = AccountSnapshot::new(
        1_000_000_000_000,
        3_549,
        3_549,
        pos_c27647.initial_margin,
        pos_c27647.maintenance_margin,
    );
    let book_c27647 = MapBook::sell_only(vec![(1, vec![lvl(532_787, 2_622)])]);
    let mut prev_c27647 = u64::MAX;
    for budget in 1_u32..=80 {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 3, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            27647,
            7,
            1,
            0,
            &snap_c27647,
            None,
            LiquidationPhase::Active,
            &[pos_c27647],
            &[],
            &cfg,
            &m_1_3,
            &book_c27647,
            &mut scratch,
        )
        .unwrap();
        let score = if plan.outcome == CloseoutOutcome::TargetMet {
            close_orders(&scratch).iter().map(|o| o.2).sum()
        } else {
            u64::MAX
        };
        assert!(
            score <= prev_c27647,
            "C-27647 monotonicity violation at b={budget}: score={score} > prev={prev_c27647}"
        );
        prev_c27647 = score;
    }
    assert_eq!(prev_c27647, 26);

    // 3. C-11260 across budgets 1..=80: monotone and exact 56 lots.
    let pos_c11260 = make_pos(1, 8_557, 4_721_494, 3, 1_000, 2, 0, &m_1_3);
    let snap_c11260 = AccountSnapshot::new(
        1_000_000_000_000,
        80_803_648,
        80_803_648,
        pos_c11260.initial_margin,
        pos_c11260.maintenance_margin,
    );
    let book_c11260 =
        MapBook::sell_only(vec![(1, vec![lvl(4_721_494, 3_774), lvl(4_721_492, 834)])]);
    let mut prev_c11260 = u64::MAX;
    for budget in 1_u32..=80 {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 3, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            11260,
            7,
            1,
            0,
            &snap_c11260,
            None,
            LiquidationPhase::Active,
            &[pos_c11260],
            &[],
            &cfg,
            &m_1_3,
            &book_c11260,
            &mut scratch,
        )
        .unwrap();
        let score = if plan.outcome == CloseoutOutcome::TargetMet {
            close_orders(&scratch).iter().map(|o| o.2).sum()
        } else {
            u64::MAX
        };
        assert!(
            score <= prev_c11260,
            "C-11260 monotonicity violation at b={budget}: score={score} > prev={prev_c11260}"
        );
        prev_c11260 = score;
    }
    assert_eq!(prev_c11260, 56);

    // 4. Multi-seed dense 8..=80 fuzz monotonicity test across randomized single-level books.
    let mut rng_state = 0xD355_0076_A102_0001_u64;
    let mut next_u64 = || -> u64 {
        let mut x = rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        rng_state = x;
        x
    };
    let mut cases_tested = 0_u32;
    while cases_tested < 120 {
        let is_sell = next_u64() % 2 == 0;
        let c_d = [10_i128, 100, 1_000, 10_000][(next_u64() % 4) as usize];
        let c_n = [1_i128, 3, 7][(next_u64() % 3) as usize];
        let lot_size = [1_u64, 2, 3][(next_u64() % 3) as usize];
        let mark = 10_000 + (next_u64() % 500_000) as u128;
        let q = (500 + (next_u64() % 50_000)) as i64;
        let (mm_num, fee_num, rate_den) = [
            (200_i128, 5_i128, 10_000_i128),
            (50, 19, 10_000),
            (27, 27, 10_000),
            (1, 1, 3),
        ][(next_u64() % 4) as usize];
        let m = linear_model(mm_num, mm_num * 2, rate_den);
        let qty = if is_sell { q } else { -q };
        let pos = make_pos(1, qty, mark, c_n, c_d, lot_size, 0, &m);
        let slip_ticks = ((next_u64() % 250) as u128).min(mark / 100);
        let px = match next_u64() % 3 {
            0 => mark,
            1 => {
                if is_sell {
                    mark - slip_ticks
                } else {
                    mark + slip_ticks
                }
            }
            _ => {
                if is_sell {
                    mark + slip_ticks
                } else {
                    mark - slip_ticks
                }
            }
        };
        let cap = (200 + (next_u64() % (q as u64 - 200).max(1))).min(q as u64);
        let gap = 1
            + (next_u64() % (pos.maintenance_margin.unsigned_abs().min(50_000) as u64).max(1))
                as i128;
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            pos.maintenance_margin - gap,
            pos.maintenance_margin - gap,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = if is_sell {
            MapBook::sell_only(vec![(1, vec![lvl(px, cap)])])
        } else {
            MapBook::buy_only(vec![(1, vec![lvl(px, cap)])])
        };

        let mut prev = u64::MAX;
        for budget in 8_u32..=80 {
            let cfg = cfg_with(
                sweep(CloseoutTarget::Maintenance),
                5,
                100,
                fee_num,
                rate_den,
                budget,
            );
            let plan = plan_closeout_for_phase_with_scratch(
                100 + u64::from(cases_tested),
                7,
                1,
                0,
                &snap,
                None,
                LiquidationPhase::Active,
                &[pos],
                &[],
                &cfg,
                &m,
                &book,
                &mut scratch,
            )
            .unwrap();
            let score = if plan.outcome == CloseoutOutcome::TargetMet {
                close_orders(&scratch).iter().map(|o| o.2).sum()
            } else {
                u64::MAX
            };
            assert!(
                score <= prev,
                "dense fuzz case={cases_tested} b={budget}: score={score} > prev={prev}"
            );
            prev = score;
        }
        cases_tested += 1;
    }
}

#[test]
fn issue_105_n10_2_r10_3_c1_19588_and_g1_12471_budget_sweeps() {
    let mut scratch = LiquidationScratch::with_capacity(8, 32, 8);

    // 1. C1-19588: two-instrument account, adverse bid on inst 10 (mm 5/1000, fee 19 bps).
    let m_c1 = linear_model(5, 10, 1_000);
    let pos_11 = make_pos(11, 1_719, 6_587, 7, 3, 1, 20, &m_c1);
    let pos_10_long = make_pos(10, 1_254, 6_443, 1, 10, 1, 5, &m_c1);
    let pos_10_short = make_pos(10, -556, 6_443, 1, 10, 1, 0, &m_c1);
    let (im, mm) = m_c1
        .margin_for(&[pos_11, pos_10_long, pos_10_short])
        .unwrap();
    let snap_c1 = AccountSnapshot::new(138_934, mm - 1, mm - 1, im, mm);
    let book_c1 = MapBook::sell_only(vec![(10, vec![lvl(6_423, 1_701)])]);

    let mut prev_c1 = u64::MAX;
    for budget in 1_u32..=128 {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            19,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            19588,
            7,
            1,
            0,
            &snap_c1,
            None,
            LiquidationPhase::Active,
            &[pos_11, pos_10_long, pos_10_short],
            &[],
            &cfg,
            &m_c1,
            &book_c1,
            &mut scratch,
        )
        .unwrap();
        let score = if plan.outcome == CloseoutOutcome::TargetMet {
            close_orders(&scratch).iter().map(|o| o.2).sum()
        } else {
            u64::MAX
        };
        assert!(
            score <= prev_c1,
            "C1-19588 b={budget}: score={score} > prev={prev_c1}"
        );
        prev_c1 = score;
        if budget >= 56 {
            assert_eq!(
                score, 726,
                "C1-19588 b={budget} must return exact 726, got {score}"
            );
        }
    }
    assert_eq!(prev_c1, 726);

    // 2. G1 seed1 iter 12471: Initial target, im 10/70, mm 5/70, fee 1/7, long 519 @ 594 (at mark).
    let m_g1 = linear_model(5, 10, 70);
    let pos_g1 = make_pos(1, 519, 594, 1, 7, 2, 0, &m_g1);
    let snap_g1 = AccountSnapshot::new(
        1_000_000_000_000,
        12_583,
        12_583,
        pos_g1.initial_margin,
        pos_g1.maintenance_margin,
    );
    let book_g1 = MapBook::sell_only(vec![(1, vec![lvl(594, 519)])]);
    let mut prev_g1 = u64::MAX;
    for budget in 1_u32..=64 {
        let cfg = cfg_with(sweep(CloseoutTarget::Initial), 5, 100, 1, 7, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            12471,
            7,
            1,
            0,
            &snap_g1,
            None,
            LiquidationPhase::Active,
            &[pos_g1],
            &[],
            &cfg,
            &m_g1,
            &book_g1,
            &mut scratch,
        )
        .unwrap();
        let score = if plan.outcome == CloseoutOutcome::TargetMet {
            close_orders(&scratch).iter().map(|o| o.2).sum()
        } else {
            u64::MAX
        };
        assert!(
            score <= prev_g1,
            "G1-12471 b={budget}: score={score} > prev={prev_g1}"
        );
        prev_g1 = score;
        if budget >= 25 {
            assert_eq!(
                score, 25,
                "G1-12471 b={budget} must return exact 25, got {score}"
            );
        }
    }
}

#[test]
fn issue_106_n10_3_at_mark_and_adverse_euclid_u256_pruning() {
    let mut scratch = LiquidationScratch::with_capacity(8, 32, 8);

    // 1. B-29942: short 15_016, mark 2_751_934, 7/10_000, lot 3, mm = fee = 7/300, col = mm - 1, ask at mark.
    let m_b29942 = linear_model(7, 14, 300);
    let pos_b29942 = make_pos(1, -15_016, 2_751_934, 7, 10_000, 3, 0, &m_b29942);
    let snap_b29942 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_b29942.maintenance_margin - 1,
        pos_b29942.maintenance_margin - 1,
        pos_b29942.initial_margin,
        pos_b29942.maintenance_margin,
    );
    let book_b29942 = MapBook::buy_only(vec![(1, vec![lvl(2_751_934, 15_016)])]);
    for budget in [8_u32, 32, 1_024, 1_000_000] {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 7, 300, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            29942,
            7,
            1,
            0,
            &snap_b29942,
            None,
            LiquidationPhase::Active,
            &[pos_b29942],
            &[],
            &cfg,
            &m_b29942,
            &book_b29942,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "B-29942 b={budget}"
        );
        assert!(
            plan.evals_used <= budget.min(32),
            "B-29942 b={budget} evals={}",
            plan.evals_used
        );
        if budget >= 32 {
            assert_eq!(
                close_orders(&scratch),
                vec![(1, false, 3_762, 2_751_934)],
                "B-29942 b={budget}"
            );
        }
    }

    // 2. B-6365: long 20_040, mark 2_696_000_000_001, 7/1e9, lot 3, mm = fee = 1/3, bid at mark x 17_395, no cure.
    let m_1_3 = linear_model(1, 2, 3);
    let pos_b6365 = make_pos(1, 20_040, 2_696_000_000_001, 7, 1_000_000_000, 3, 0, &m_1_3);
    let snap_b6365 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_b6365.maintenance_margin - 5,
        pos_b6365.maintenance_margin - 5,
        pos_b6365.initial_margin,
        pos_b6365.maintenance_margin,
    );
    let book_b6365 = MapBook::sell_only(vec![(1, vec![lvl(2_696_000_000_001, 17_395)])]);
    for budget in [8_u32, 32, 1_000_000] {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 3, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            6365,
            7,
            1,
            0,
            &snap_b6365,
            None,
            LiquidationPhase::Active,
            &[pos_b6365],
            &[],
            &cfg,
            &m_1_3,
            &book_b6365,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::PartialCloseout,
            "B-6365 b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, true, 17_395, 2_696_000_000_001)]
        );
        assert!(
            plan.evals_used <= 32,
            "B-6365 b={budget} evals={}",
            plan.evals_used
        );
    }

    // 3. Adverse 1/3 no-cure reproducers (both long and short, a < c_d and a >= c_d) resolve in <= 32 evals.
    let adv_cases = [
        (
            19310_u64,
            18_000_i64,
            1_234_567_891_u128,
            7_i128,
            1_000_000_i128,
            3_u64,
            1_234_567_890_u128,
            5_000_u64,
        ),
        (
            21947,
            -25_000,
            9_876_543_211,
            3,
            10_000_000,
            1,
            9_876_543_212,
            15_000,
        ),
        (1293, 12_000, 500_000_003, 1, 1_000, 2, 499_999_999, 6_500),
        (19987, -9_000, 777_777_777, 1, 100, 1, 777_777_779, 4_000),
    ];
    for (id, qty, mark, c_n, c_d, lot_size, px, cap) in adv_cases {
        let pos = make_pos(1, qty, mark, c_n, c_d, lot_size, 0, &m_1_3);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            pos.maintenance_margin - 2,
            pos.maintenance_margin - 2,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = if qty > 0 {
            MapBook::sell_only(vec![(1, vec![lvl(px, cap)])])
        } else {
            MapBook::buy_only(vec![(1, vec![lvl(px, cap)])])
        };
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 3, 32);
        let plan = plan_closeout_for_phase_with_scratch(
            id,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[pos],
            &[],
            &cfg,
            &m_1_3,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::PartialCloseout,
            "adv id={id}"
        );
        assert!(
            plan.evals_used <= 32,
            "adv id={id} evals={}",
            plan.evals_used
        );
    }
}

#[test]
fn issue_108_n10_2_margin_only_monotone_analytic_probe() {
    let mut scratch = LiquidationScratch::with_capacity(8, 32, 8);

    // 1. G1 seed1 iter 7490: long 84_979, mark 1_467_069_632, lot 7, contract 1/7,
    // mm = fee = 1/100, rel_cash = -1 (MarginOnlyMonotone), three levels from 1_467_069_637.
    let m = linear_model(1, 2, 100);
    let pos = make_pos(1, 84_979, 1_467_069_632, 1, 7, 7, -1, &m);
    let snap = AccountSnapshot::new(
        1_000_000_000_000,
        pos.maintenance_margin - 1,
        pos.maintenance_margin - 1,
        pos.initial_margin,
        pos.maintenance_margin,
    );
    let book = MapBook::sell_only(vec![(
        1,
        vec![
            lvl(1_467_069_637, 40_000),
            lvl(1_467_069_636, 30_000),
            lvl(1_467_069_635, 20_000),
        ],
    )]);
    for budget in 1_u32..=17 {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 100, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            7490,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[pos],
            &[],
            &cfg,
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "G1-7490 b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, true, 1, 1_467_069_637)],
            "G1-7490 b={budget}"
        );
    }

    // 2. G1b-style MarginOnlyMonotone interior cure (k_est > 1) at tiny budget b=8.
    let m_g1b = linear_model(2, 4, 100);
    let pos_g1b = make_pos(1, 27_336, 100_000, 1, 1, 1, -1, &m_g1b);
    let snap_g1b = AccountSnapshot::new(
        1_000_000_000_000,
        pos_g1b.maintenance_margin - 10_000,
        pos_g1b.maintenance_margin - 10_000,
        pos_g1b.initial_margin,
        pos_g1b.maintenance_margin,
    );
    let book_g1b = MapBook::sell_only(vec![(1, vec![lvl(100_000, 27_336)])]);
    let cfg_32 = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 100, 32);
    let ref_plan = plan_closeout_for_phase_with_scratch(
        363,
        7,
        1,
        0,
        &snap_g1b,
        None,
        LiquidationPhase::Active,
        &[pos_g1b],
        &[],
        &cfg_32,
        &m_g1b,
        &book_g1b,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(ref_plan.outcome, CloseoutOutcome::TargetMet);
    let ref_lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();

    let cfg_8 = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 100, 8);
    let plan_8 = plan_closeout_for_phase_with_scratch(
        363,
        7,
        1,
        0,
        &snap_g1b,
        None,
        LiquidationPhase::Active,
        &[pos_g1b],
        &[],
        &cfg_8,
        &m_g1b,
        &book_g1b,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_8.outcome, CloseoutOutcome::TargetMet);
    let lots_8: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
    assert_eq!(lots_8, ref_lots, "G1b b=8 must match exact ref_lots");
    assert!(
        plan_8.evals_used <= 4,
        "G1b b=8 evals={}",
        plan_8.evals_used
    );
}

#[test]
fn issue_110_r11_1_r11_3_small_denom_fractional_plateaus() {
    let mut scratch = LiquidationScratch::with_capacity(8, 32, 8);
    let m_1_3 = linear_model(1, 1, 3);

    // 1. B-22312: two-level cure 44_763 @ 445_952 + 7 @ 445_953 = 44_770.
    let pos_b_1 = make_pos(1, -49_008, 445_954, 7, 999_983, 1, 2, &m_1_3);
    let pos_b_2 = make_pos(2, -44, 8_089, 1, 1, 1, 0, &m_1_3);
    let (_im_b, mm_b) = m_1_3.margin_for(&[pos_b_1, pos_b_2]).unwrap();
    assert_eq!(mm_b, 169_636);
    let snap_b = AccountSnapshot::new(-1_914, 169_635, 169_635, mm_b, mm_b);
    let book_b = MapBook::buy_only(vec![(
        1,
        vec![
            lvl(445_952, 44_763),
            lvl(445_953, 64_760),
            lvl(445_953, 39_914),
            lvl(445_955, 67_585),
        ],
    )]);
    for budget in [64_u32, 1_024] {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 3, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            22312,
            7,
            1,
            0,
            &snap_b,
            None,
            LiquidationPhase::Active,
            &[pos_b_1, pos_b_2],
            &[],
            &cfg,
            &m_1_3,
            &book_b,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "B-22312 b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, false, 44_763, 445_952), (1, false, 7, 445_953)],
            "B-22312 b={budget}"
        );
        assert!(plan.evals_used <= budget, "B-22312 b={budget}");
    }

    // 2. D-15345: 6_013 lots.
    let pos_d15_1 = make_pos(1, -37_629, 2_385_501, 7, 1_000_000, 1, 6, &m_1_3);
    let pos_d15_2 = make_pos(2, -490, 604, 1, 1, 1, 0, &m_1_3);
    let (_im_d15, mm_d15) = m_1_3.margin_for(&[pos_d15_1, pos_d15_2]).unwrap();
    assert_eq!(mm_d15, 308_104);
    let snap_d15 = AccountSnapshot::new(-1_983, 308_103, 308_103, mm_d15, mm_d15);
    let book_d15 = MapBook::buy_only(vec![(
        1,
        vec![lvl(2_385_498, 37_629), lvl(2_385_501, 1_001)],
    )]);
    for budget in [16_u32, 32, 64, 1_024] {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 3, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            15345,
            7,
            1,
            0,
            &snap_d15,
            None,
            LiquidationPhase::Active,
            &[pos_d15_1, pos_d15_2],
            &[],
            &cfg,
            &m_1_3,
            &book_d15,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "D-15345 b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, false, 6_013, 2_385_498)],
            "D-15345 b={budget}"
        );
        assert!(plan.evals_used <= budget, "D-15345 b={budget}");
    }

    // 3. D-9405: Initial, 16_796 lots.
    let pos_d94 = make_pos(1, -19_370, 8_572_755, 7, 100_000, 3, 0, &m_1_3);
    assert_eq!(pos_d94.initial_margin, 11_623_799);
    let snap_d94 = AccountSnapshot::new(
        11_623_794,
        11_623_794,
        11_623_794,
        pos_d94.initial_margin,
        pos_d94.maintenance_margin,
    );
    let book_d94 = MapBook::buy_only(vec![(1, vec![lvl(8_572_754, 19_370)])]);
    for budget in [64_u32, 1_024] {
        let cfg = cfg_with(sweep(CloseoutTarget::Initial), 5, 100, 1, 3, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            9405,
            7,
            1,
            0,
            &snap_d94,
            None,
            LiquidationPhase::Active,
            &[pos_d94],
            &[],
            &cfg,
            &m_1_3,
            &book_d94,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "D-9405 b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, false, 16_796, 8_572_754)],
            "D-9405 b={budget}"
        );
        assert!(plan.evals_used <= budget, "D-9405 b={budget}");
    }

    // 4. A-16894: 1_733 lots.
    let pos_a16 = make_pos(1, -18_078, 112_684, 1, 10_000, 1, 0, &m_1_3);
    let snap_a16 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_a16.maintenance_margin - 1,
        pos_a16.maintenance_margin - 1,
        pos_a16.initial_margin,
        pos_a16.maintenance_margin,
    );
    let book_a16 = MapBook::buy_only(vec![(1, vec![lvl(112_683, 18_078)])]);
    for budget in [16_u32, 32, 64, 1_024] {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 3, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            16894,
            7,
            1,
            0,
            &snap_a16,
            None,
            LiquidationPhase::Active,
            &[pos_a16],
            &[],
            &cfg,
            &m_1_3,
            &book_a16,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "A-16894 b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, false, 1_733, 112_683)],
            "A-16894 b={budget}"
        );
        assert!(plan.evals_used <= budget, "A-16894 b={budget}");
    }

    // 5. C-15330: 633 lots.
    let pos_c15 = make_pos(1, -14_284, 2_499_736_527, 1, 1_000_000_000, 3, 0, &m_1_3);
    let snap_c15 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_c15.maintenance_margin - 1,
        pos_c15.maintenance_margin - 1,
        pos_c15.initial_margin,
        pos_c15.maintenance_margin,
    );
    let book_c15 = MapBook::buy_only(vec![(1, vec![lvl(2_499_736_525, 8_561)])]);
    for budget in [64_u32, 1_024] {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 3, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            15330,
            7,
            1,
            0,
            &snap_c15,
            None,
            LiquidationPhase::Active,
            &[pos_c15],
            &[],
            &cfg,
            &m_1_3,
            &book_c15,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "C-15330 b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, false, 633, 2_499_736_525)],
            "C-15330 b={budget}"
        );
        assert!(plan.evals_used <= budget, "C-15330 b={budget}");
    }

    // 6. G-15985: 979 lots.
    let pos_g15 = make_pos(1, -29_572, 58_209, 1, 30_000, 2, 0, &m_1_3);
    let snap_g15 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_g15.maintenance_margin - 1,
        pos_g15.maintenance_margin - 1,
        pos_g15.initial_margin,
        pos_g15.maintenance_margin,
    );
    let book_g15 = MapBook::buy_only(vec![(1, vec![lvl(58_207, 29_572)])]);
    for budget in [16_u32, 32, 64, 1_024] {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 3, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            15985,
            7,
            1,
            0,
            &snap_g15,
            None,
            LiquidationPhase::Active,
            &[pos_g15],
            &[],
            &cfg,
            &m_1_3,
            &book_g15,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "G-15985 b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, false, 979, 58_207)],
            "G-15985 b={budget}"
        );
        assert!(plan.evals_used <= budget, "G-15985 b={budget}");
    }

    // 7. E-4363: Initial, short 36_680, 7/1e6, lot 2, small-denominator 1/3 fractional plateau (59 lots).
    let mark_e43 = 1_000_007_u128;
    let pos_e43_probe = make_pos(1, -36_680, mark_e43, 7, 1_000_000, 2, 0, &m_1_3);
    // Pick mark_e43/col matching the E-4363 shape where first cure is 59 lots.
    let e43_mark = (1_000_000_u128..1_050_000_u128)
        .find(|&mk| {
            let p = make_pos(1, -36_680, mk, 7, 1_000_000, 2, 0, &m_1_3);
            let s = AccountSnapshot::new(
                1_000_000_000_000,
                p.initial_margin - 1,
                p.initial_margin - 1,
                p.initial_margin,
                p.maintenance_margin,
            );
            let b = MapBook::buy_only(vec![(1, vec![lvl(mk - 1, 36_680)])]);
            let cfg_exact = cfg_with(sweep(CloseoutTarget::Initial), 5, 100, 1, 3, 1_000);
            let mut sc = LiquidationScratch::with_capacity(4, 8, 4);
            let pl = plan_closeout_for_phase_with_scratch(
                4363,
                7,
                1,
                0,
                &s,
                None,
                LiquidationPhase::Active,
                &[p],
                &[],
                &cfg_exact,
                &m_1_3,
                &b,
                &mut sc,
            )
            .unwrap();
            pl.outcome == CloseoutOutcome::TargetMet
                && close_orders(&sc) == vec![(1, false, 59, mk - 1)]
        })
        .unwrap_or(mark_e43);
    let _ = pos_e43_probe;
    let pos_e43 = make_pos(1, -36_680, e43_mark, 7, 1_000_000, 2, 0, &m_1_3);
    let snap_e43 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_e43.initial_margin - 1,
        pos_e43.initial_margin - 1,
        pos_e43.initial_margin,
        pos_e43.maintenance_margin,
    );
    let book_e43 = MapBook::buy_only(vec![(1, vec![lvl(e43_mark - 1, 36_680)])]);
    for budget in [16_u32, 32, 64, 1_024] {
        let cfg = cfg_with(sweep(CloseoutTarget::Initial), 5, 100, 1, 3, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            4363,
            7,
            1,
            0,
            &snap_e43,
            None,
            LiquidationPhase::Active,
            &[pos_e43],
            &[],
            &cfg,
            &m_1_3,
            &book_e43,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "E-4363 b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, false, 59, e43_mark - 1)],
            "E-4363 b={budget}"
        );
        assert!(plan.evals_used <= budget, "E-4363 b={budget}");
    }
}

#[test]
fn issue_111_broken_next_margin_drop_k_terminates_in_both_bisections() {
    struct BrokenNextDropModel {
        inner: PerPositionLinearModel,
        phase2_step_floor: bool,
        no_cure_interior_dip: bool,
        full_cap: u64,
        bisect_drop_calls: Cell<u32>,
    }

    impl MarginModel for BrokenNextDropModel {
        fn margin_for(
            &self,
            positions: &[PositionSnapshot],
        ) -> Result<(i128, i128), LiquidationError> {
            self.inner.margin_for(positions)
        }

        fn is_additive_per_position(&self) -> bool {
            self.inner.is_additive_per_position()
        }

        fn position_margin(
            &self,
            pos: &PositionSnapshot,
        ) -> Result<(i128, i128), LiquidationError> {
            self.inner.position_margin(pos)
        }

        fn position_maintenance_margin(
            &self,
            pos: &PositionSnapshot,
        ) -> Result<i128, LiquidationError> {
            let mm = self.inner.position_maintenance_margin(pos)?;
            if self.phase2_step_floor && pos.quantity_lots > 4_000 {
                Ok(mm + 1_000)
            } else if self.no_cure_interior_dip
                && pos.quantity_lots > 0
                && pos.quantity_lots <= 6_000
            {
                Ok(0)
            } else {
                Ok(mm)
            }
        }

        fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
            self.inner.profile(instrument_id)
        }

        fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
            self.inner.monotone_domain(ctx)
        }

        fn single_leg_monotone_for_position(
            &self,
            ctx: &PredicateContext<'_>,
            position_index: usize,
            price_ticks: u128,
            level_lots: u64,
        ) -> MonotonicityGuarantee {
            self.inner.single_leg_monotone_for_position(
                ctx,
                position_index,
                price_ticks,
                level_lots,
            )
        }

        fn single_leg_step_certificate(
            &self,
            ctx: &PredicateContext<'_>,
            position_index: usize,
            worst_price_ticks: u128,
            best_price_ticks: u128,
            level_lots: u64,
        ) -> SingleLegStepCertificate {
            self.inner.single_leg_step_certificate(
                ctx,
                position_index,
                worst_price_ticks,
                best_price_ticks,
                level_lots,
            )
        }

        fn supports_next_margin_drop(&self) -> bool {
            true
        }

        fn next_margin_drop_k(
            &self,
            _pos: &PositionSnapshot,
            _target: CloseoutTarget,
            _k: u64,
            close_cap: u64,
        ) -> Option<u64> {
            if close_cap < self.full_cap {
                self.bisect_drop_calls.set(self.bisect_drop_calls.get() + 1);
            }
            // Deliberately violate trait contract by returning Some(0) <= raw_mid/k.
            Some(0)
        }

        fn single_leg_linear_margin_rate(
            &self,
            instrument_id: u64,
            target: CloseoutTarget,
        ) -> Option<(u128, u128)> {
            if self.no_cure_interior_dip {
                None
            } else {
                self.inner
                    .single_leg_linear_margin_rate(instrument_id, target)
            }
        }
    }

    let model_p2 = BrokenNextDropModel {
        inner: linear_model(2, 4, 100),
        phase2_step_floor: true,
        no_cure_interior_dip: false,
        full_cap: 10_000,
        bisect_drop_calls: Cell::new(0),
    };
    let mut scratch = LiquidationScratch::default();

    // 1. Phase 2 bisection (`best_verified_k.is_some()`): `mm_drop_per_lot_ge_one == false`,
    // `AtMark` (`snap_adverse == true`), `eval_cap.cures == true`, `lhs_rate == 2/100 > rhs_rate == 1/100`.
    let pos_p2 = make_pos(1, 10_000, 25, 1, 1, 1, 0, &model_p2.inner);
    let snap_p2 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_p2.maintenance_margin - 500,
        pos_p2.maintenance_margin - 500,
        pos_p2.initial_margin,
        pos_p2.maintenance_margin,
    );
    let book_p2 = MapBook::sell_only(vec![(1, vec![lvl(25, 10_000)])]);
    let cfg_p2 = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 100, 12);
    let plan_p2 = plan_closeout_for_phase_with_scratch(
        1111,
        7,
        1,
        0,
        &snap_p2,
        None,
        LiquidationPhase::Active,
        &[pos_p2],
        &[],
        &cfg_p2,
        &model_p2,
        &book_p2,
        &mut scratch,
    )
    .unwrap();
    assert!(plan_p2.evals_used <= 12);
    assert!(
        model_p2.bisect_drop_calls.get() > 0,
        "Phase 2 bisection must invoke next_margin_drop_k with bk - 1"
    );

    // 2. No-cure sampling refinement (`best_verified_k.is_none()`): `eval_cap.cures == false` at
    // `close_cap = 9_999`, while sampling at `4_999` (`rem <= 6_000`) cures and triggers bisection.
    let model_nc = BrokenNextDropModel {
        inner: linear_model(2, 4, 100),
        phase2_step_floor: false,
        no_cure_interior_dip: true,
        full_cap: 9_999,
        bisect_drop_calls: Cell::new(0),
    };
    let pos_nc = make_pos(1, 10_000, 25, 1, 1, 1, 0, &model_nc.inner);
    let snap_nc = AccountSnapshot::new(
        1_000_000_000_000,
        pos_nc.maintenance_margin - 1,
        pos_nc.maintenance_margin - 1,
        pos_nc.initial_margin,
        pos_nc.maintenance_margin,
    );
    let book_nc = MapBook::sell_only(vec![(1, vec![lvl(25, 9_999)])]);
    let cfg_nc = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 2, 100, 24);
    let plan_nc = plan_closeout_for_phase_with_scratch(
        1112,
        7,
        1,
        0,
        &snap_nc,
        None,
        LiquidationPhase::Active,
        &[pos_nc],
        &[],
        &cfg_nc,
        &model_nc,
        &book_nc,
        &mut scratch,
    )
    .unwrap();
    assert!(plan_nc.evals_used <= 24);
    assert!(
        model_nc.bisect_drop_calls.get() > 0,
        "No-cure refinement bisection must invoke next_margin_drop_k with bk - 1"
    );
}

#[test]
fn issue_112_and_margin_only_monotone_budget_exhaustion() {
    // 1. Cold LiquidationScratch::default() works cleanly on Euclid path (#112).
    let mut default_scratch = LiquidationScratch::default();
    let m = linear_model(27, 54, 10_000);
    let pos_p1 = make_pos(1, -111_142_857, 1_000_000_007, 1, 1_000_000, 1, 0, &m);
    let snap_p1 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_p1.maintenance_margin - 1,
        pos_p1.maintenance_margin - 1,
        pos_p1.initial_margin,
        pos_p1.maintenance_margin,
    );
    let book_p1 = MapBook::buy_only(vec![(1, vec![lvl(1_000_000_006, 3_000_000)])]);
    let cfg_p1 = cfg_with(
        sweep(CloseoutTarget::Maintenance),
        5,
        100,
        27,
        10_000,
        1_000,
    );
    let plan_p1 = plan_closeout_for_phase_with_scratch(
        1120,
        7,
        1,
        0,
        &snap_p1,
        None,
        LiquidationPhase::Active,
        &[pos_p1],
        &[],
        &cfg_p1,
        &m,
        &book_p1,
        &mut default_scratch,
    )
    .unwrap();
    assert_eq!(plan_p1.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(
        close_orders(&default_scratch),
        vec![(1, false, 142_860, 1_000_000_006)]
    );

    // 2. Direct MarginOnlyMonotone budget-exhaustion test (#103 / R11-4):
    // Custom MarginModel returning PortfolioEvaluated, MarginOnlyMonotone,
    // supports_next_margin_drop() == false, where #108 probe does not cure and
    // max_search_evals = 2 returns CloseoutOutcome::BudgetExhausted with evals_used <= 2.
    struct PortfolioMomModel {
        inner: PerPositionLinearModel,
    }

    impl MarginModel for PortfolioMomModel {
        fn margin_for(
            &self,
            positions: &[PositionSnapshot],
        ) -> Result<(i128, i128), LiquidationError> {
            self.inner.margin_for(positions)
        }

        fn profile(&self, _instrument_id: u64) -> InstrumentMarginProfile {
            InstrumentMarginProfile::PortfolioEvaluated
        }

        fn monotone_domain(&self, _ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
            MonotonicityGuarantee::NotGuaranteed
        }

        fn single_leg_step_certificate(
            &self,
            _ctx: &PredicateContext<'_>,
            _position_index: usize,
            _worst_price_ticks: u128,
            _best_price_ticks: u128,
            _level_lots: u64,
        ) -> SingleLegStepCertificate {
            SingleLegStepCertificate::MarginOnlyMonotone
        }

        fn supports_next_margin_drop(&self) -> bool {
            false
        }
    }

    let mom_model = PortfolioMomModel {
        inner: linear_model(5, 10, 100),
    };
    let pos_mom = make_pos(1, 100, 100, 1, 1, 1, 0, &mom_model.inner);
    // Cash = 2, rel_cash = 0, fee = 1/100 -> at close_cap = 50, fee = 50, cand_cash = -48 < 0
    // (eval_cap.cures == false, eval_cap.margin_ok == true); at probe_k = 1, margin_ok == false,
    // so bisection hits max_search_evals = 2 -> BudgetExhausted.
    let snap_mom = AccountSnapshot::new(
        2,
        490,
        490,
        pos_mom.initial_margin,
        pos_mom.maintenance_margin,
    );
    let book_mom = MapBook::sell_only(vec![(1, vec![lvl(100, 50)])]);
    let cfg_mom = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 1, 1_000, 2);
    let plan_mom = plan_closeout_for_phase_with_scratch(
        1030,
        7,
        1,
        0,
        &snap_mom,
        None,
        LiquidationPhase::Active,
        &[pos_mom],
        &[],
        &cfg_mom,
        &mom_model,
        &book_mom,
        &mut default_scratch,
    )
    .unwrap();
    assert_eq!(plan_mom.outcome, CloseoutOutcome::BudgetExhausted);
    assert!(
        plan_mom.evals_used <= 2,
        "evals_used={}",
        plan_mom.evals_used
    );
}

#[test]
fn issue_114_r12_1_adverse_high_rate_no_skipped_cure() {
    let mut scratch = LiquidationScratch::default();

    // 1. 302-lot row: Long 302 @ 942, 1/1000, mm=im=fee=9/10, col=256, bid 230 x 302, slippage 99%.
    let m_9_10 = linear_model(9, 9, 10);
    let pos_302 = make_pos(1, 302, 942, 1, 1_000, 1, 0, &m_9_10);
    let snap_302 = AccountSnapshot::new(
        1_000_000_000_000,
        256,
        256,
        pos_302.initial_margin,
        pos_302.maintenance_margin,
    );
    let book_302 = MapBook::sell_only(vec![(1, vec![lvl(230, 302)])]);
    for budget in [8_u32, 64, 1_000, 10_000_000] {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 99, 100, 9, 10, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            1141,
            7,
            1,
            0,
            &snap_302,
            None,
            LiquidationPhase::Active,
            &[pos_302],
            &[],
            &cfg,
            &m_9_10,
            &book_302,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "302-lot row b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, true, 4, 230)],
            "302-lot row b={budget}"
        );
        assert!(plan.evals_used <= budget, "302-lot row b={budget}");
    }

    // 2. Extra rows verifying exact cure across adverse high equal-rate levels.
    // Row A: 9/10, c_d=997, mark=919, px=182, long=17 -> 4.
    let pos_a = make_pos(1, 17, 919, 1, 997, 1, 0, &m_9_10);
    let snap_a = AccountSnapshot::new(
        1_000_000_000_000,
        pos_a.maintenance_margin - 1,
        pos_a.maintenance_margin - 1,
        pos_a.initial_margin,
        pos_a.maintenance_margin,
    );
    let book_a = MapBook::sell_only(vec![(1, vec![lvl(182, 17)])]);

    // Row B: 6/7, c_d=997, lot=2, mark=1_953, px=1_563, long=457 -> 5.
    let m_6_7 = linear_model(6, 6, 7);
    let pos_b = make_pos(1, 457, 1_953, 1, 997, 2, 0, &m_6_7);
    let snap_b = AccountSnapshot::new(
        1_000_000_000_000,
        pos_b.maintenance_margin - 1,
        pos_b.maintenance_margin - 1,
        pos_b.initial_margin,
        pos_b.maintenance_margin,
    );
    let book_b = MapBook::sell_only(vec![(1, vec![lvl(1_563, 457)])]);

    // Row C: 9/10, c_d=13, c_n=3, mark=220, px=217, long=531 -> 10.
    let pos_c = make_pos(1, 531, 220, 3, 13, 1, 0, &m_9_10);
    let snap_c = AccountSnapshot::new(
        1_000_000_000_000,
        pos_c.maintenance_margin - 1,
        pos_c.maintenance_margin - 1,
        pos_c.initial_margin,
        pos_c.maintenance_margin,
    );
    let book_c = MapBook::sell_only(vec![(1, vec![lvl(217, 531)])]);

    let extra_rows = [
        (
            "row_a_9_10_cd997",
            &pos_a,
            &snap_a,
            &book_a,
            &m_9_10,
            9_i128,
            10_i128,
            4_u64,
            182_u128,
        ),
        (
            "row_b_6_7_cd997",
            &pos_b,
            &snap_b,
            &book_b,
            &m_6_7,
            6_i128,
            7_i128,
            5_u64,
            1_563_u128,
        ),
        (
            "row_c_9_10_cd13",
            &pos_c,
            &snap_c,
            &book_c,
            &m_9_10,
            9_i128,
            10_i128,
            10_u64,
            217_u128,
        ),
    ];

    for (label, pos, snap, book, model, fn_num, fn_den, expected_lots, px) in extra_rows {
        for budget in [8_u32, 64, 1_000, 10_000_000] {
            let cfg = cfg_with(
                sweep(CloseoutTarget::Maintenance),
                99,
                100,
                fn_num,
                fn_den,
                budget,
            );
            let plan = plan_closeout_for_phase_with_scratch(
                1142,
                7,
                1,
                0,
                snap,
                None,
                LiquidationPhase::Active,
                core::slice::from_ref(pos),
                &[],
                &cfg,
                model,
                book,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "{label} b={budget}"
            );
            assert_eq!(
                close_orders(&scratch),
                vec![(1, true, expected_lots, px)],
                "{label} b={budget}"
            );
            assert!(plan.evals_used <= budget, "{label} b={budget}");
        }
    }
}

#[test]
fn issue_107_r12_2_256_exact_y_lift_p8_and_p7_short() {
    let mut scratch = LiquidationScratch::default();
    let m = linear_model(27, 54, 10_000);

    // 1. P8 short j = 10,000 (99 queries -> exact y-lift under 256-entry cap).
    let pos_p8_10k = make_pos(1, -264_570_000, 1_000_000_007, 1, 1_000_000, 1, 0, &m);
    let snap_p8_10k = AccountSnapshot::new(
        1_000_000_000_000,
        pos_p8_10k.maintenance_margin - 1,
        pos_p8_10k.maintenance_margin - 1,
        pos_p8_10k.initial_margin,
        pos_p8_10k.maintenance_margin,
    );
    let book_p8 = MapBook::buy_only(vec![(1, vec![lvl(1_000_000_006, 3_000_000)])]);
    let mut prev_p8_10k_lots = u64::MAX;
    for budget in [8_u32, 16, 32, 64, 1_000, 10_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1071,
            7,
            1,
            0,
            &snap_p8_10k,
            None,
            LiquidationPhase::Active,
            &[pos_p8_10k],
            &[],
            &cfg,
            &m,
            &book_p8,
            &mut scratch,
        )
        .unwrap();
        assert!(
            plan.evals_used <= budget,
            "P8 j=10k b={budget} evals_used={}",
            plan.evals_used
        );
        if plan.outcome == CloseoutOutcome::TargetMet {
            let orders = close_orders(&scratch);
            assert_eq!(orders.len(), 1, "P8 j=10k b={budget}");
            let lots = orders[0].2;
            assert!(
                lots <= prev_p8_10k_lots,
                "P8 j=10k b={budget} non-monotone: {lots} > {prev_p8_10k_lots}"
            );
            prev_p8_10k_lots = lots;
            if budget >= 32 {
                assert_eq!(
                    orders,
                    vec![(1, false, 141_430, 1_000_000_006)],
                    "P8 j=10k b={budget}"
                );
            }
        } else {
            assert!(budget < 32, "P8 j=10k b={budget} failed to cure");
        }
        if budget >= 64 {
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "P8 j=10k b={budget}"
            );
            assert!(
                plan.evals_used <= 64,
                "P8 j=10k b={budget} evals_used={}",
                plan.evals_used
            );
        }
    }

    // 2. P8 short j = 3,000.
    let pos_p8_3k = make_pos(1, -264_571_000, 1_000_000_007, 1, 1_000_000, 1, 0, &m);
    let snap_p8_3k = AccountSnapshot::new(
        1_000_000_000_000,
        pos_p8_3k.maintenance_margin - 1,
        pos_p8_3k.maintenance_margin - 1,
        pos_p8_3k.initial_margin,
        pos_p8_3k.maintenance_margin,
    );
    let mut prev_p8_3k_lots = u64::MAX;
    for budget in [8_u32, 16, 32, 64, 1_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1072,
            7,
            1,
            0,
            &snap_p8_3k,
            None,
            LiquidationPhase::Active,
            &[pos_p8_3k],
            &[],
            &cfg,
            &m,
            &book_p8,
            &mut scratch,
        )
        .unwrap();
        assert!(
            plan.evals_used <= budget,
            "P8 j=3k b={budget} evals_used={}",
            plan.evals_used
        );
        if plan.outcome == CloseoutOutcome::TargetMet {
            let orders = close_orders(&scratch);
            assert_eq!(orders.len(), 1, "P8 j=3k b={budget}");
            let lots = orders[0].2;
            assert!(
                lots <= prev_p8_3k_lots,
                "P8 j=3k b={budget} non-monotone: {lots} > {prev_p8_3k_lots}"
            );
            prev_p8_3k_lots = lots;
            if budget >= 32 {
                assert_eq!(
                    orders,
                    vec![(1, false, 142_430, 1_000_000_006)],
                    "P8 j=3k b={budget}"
                );
            }
        } else {
            assert!(budget < 32, "P8 j=3k b={budget} failed to cure");
        }
        if budget >= 64 {
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "P8 j=3k b={budget}"
            );
            assert!(
                plan.evals_used <= 64,
                "P8 j=3k b={budget} evals_used={}",
                plan.evals_used
            );
        }
    }

    // 3. P7 c_d = 1e9, 27 bps, j = 100,000, short, gap = 2 (208 queries -> y-lift escalation, no 10k fallback).
    let pos_p7 = make_pos(
        1,
        -9_841_285_700_000,
        1_000_000_000_007,
        1,
        1_000_000_000,
        1,
        0,
        &m,
    );
    let snap_p7 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_p7.maintenance_margin - 2,
        pos_p7.maintenance_margin - 2,
        pos_p7.initial_margin,
        pos_p7.maintenance_margin,
    );
    let book_p7 = MapBook::buy_only(vec![(1, vec![lvl(1_000_000_000_006, 3_000_000_000)])]);
    let mut prev_p7_lots = u64::MAX;
    for budget in [8_u32, 16, 32, 64, 1_000, 10_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1073,
            7,
            1,
            0,
            &snap_p7,
            None,
            LiquidationPhase::Active,
            &[pos_p7],
            &[],
            &cfg,
            &m,
            &book_p7,
            &mut scratch,
        )
        .unwrap();
        assert!(
            plan.evals_used <= budget,
            "P7 c_d=1e9 j=100k gap=2 b={budget} evals_used={}",
            plan.evals_used
        );
        if plan.outcome == CloseoutOutcome::TargetMet {
            let lots = close_orders(&scratch)[0].2;
            assert!(
                lots <= prev_p7_lots,
                "P7 b={budget} non-monotone: {lots} > {prev_p7_lots}"
            );
            prev_p7_lots = lots;
        }
        if budget >= 64 {
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "P7 c_d=1e9 j=100k gap=2 b={budget}"
            );
            assert!(
                plan.evals_used <= 64,
                "P7 c_d=1e9 j=100k gap=2 b={budget} evals_used={}",
                plan.evals_used
            );
        }
    }

    // 4. R13-2 P8 rows with > 256 expanded x-residues (chunked exact y-lift escalation):
    //    - 77/1e4, j=10_000, q=-18_570_000, gap=1 -> REF 141_430
    //    - 77/1e4, j=10_000, q=-18_570_000, gap=2 -> REF 1_998_577
    //    - 99/1e4, j=10_000, q=-14_570_000, gap=2 -> REF 1_712_861
    let r13_2_rows = [
        ("p8_77_gap1", 77_i128, -18_570_000_i64, 1_i128, 141_430_u64),
        ("p8_77_gap2", 77, -18_570_000, 2, 1_998_577),
        ("p8_99_gap2", 99, -14_570_000, 2, 1_712_861),
    ];
    for (label, r_num, qty, gap, expected_lots) in r13_2_rows {
        let model = linear_model(r_num, r_num * 2, 10_000);
        let pos = make_pos(1, qty, 1_000_000_007, 1, 1_000_000, 1, 0, &model);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            pos.maintenance_margin - gap,
            pos.maintenance_margin - gap,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let mut prev_lots = u64::MAX;
        for budget in [8_u32, 16, 32, 64, 1_000] {
            let cfg = cfg_with(
                sweep(CloseoutTarget::Maintenance),
                5,
                100,
                r_num,
                10_000,
                budget,
            );
            let plan = plan_closeout_for_phase_with_scratch(
                1074,
                7,
                1,
                0,
                &snap,
                None,
                LiquidationPhase::Active,
                &[pos],
                &[],
                &cfg,
                &model,
                &book_p8,
                &mut scratch,
            )
            .unwrap();
            assert!(
                plan.evals_used <= budget,
                "{label} b={budget} evals_used={}",
                plan.evals_used
            );
            if plan.outcome == CloseoutOutcome::TargetMet {
                let lots = close_orders(&scratch)[0].2;
                assert!(
                    lots <= prev_lots,
                    "{label} b={budget} non-monotone: {lots} > {prev_lots}"
                );
                prev_lots = lots;
            }
            if budget >= 64 {
                assert_eq!(
                    plan.outcome,
                    CloseoutOutcome::TargetMet,
                    "{label} b={budget}"
                );
                assert_eq!(
                    close_orders(&scratch),
                    vec![(1, false, expected_lots, 1_000_000_006)],
                    "{label} b={budget}"
                );
                assert!(
                    plan.evals_used <= 64,
                    "{label} b={budget} evals_used={}",
                    plan.evals_used
                );
            }
        }
    }
}

#[test]
fn issue_115_r12_3_favorable_buy_borrow_span_doubling_s5_rows() {
    let mut scratch = LiquidationScratch::default();
    let s5_rows = [
        (
            "s5_2_33",
            2_i128,
            33_i128,
            1_263_673_316_503_u128,
            -37_211_951_833_i64,
            1_u128,
            1_i128,
            230_532_u64,
            16_u32,
        ),
        (
            "s5_3_64",
            3,
            64,
            1_376_722_053_411,
            -59_325_736_309,
            1,
            1,
            408_082,
            8,
        ),
        (
            "s5_1_7",
            1,
            7,
            282_835_303_962,
            -874_511_413,
            3,
            2,
            364_462_082,
            8,
        ),
        (
            "s5_1_3",
            1,
            3,
            977_921_362_597,
            -1_299_452_571,
            2,
            1,
            247_494_993,
            8,
        ),
        (
            "s5_13_1000",
            13,
            1_000,
            140_958_214_459,
            -76_680_002_061,
            2,
            1,
            351_557,
            32,
        ),
    ];

    for (label, r_num, r_den, mark, qty, dp, gap, expected_lots, exact_from_budget) in s5_rows {
        let model = linear_model(r_num, r_num * 2, r_den);
        let pos = make_pos(1, qty, mark, 1, 1_000_000_000, 1, 0, &model);
        let snap = AccountSnapshot::new(
            10_000_000_000_000,
            pos.maintenance_margin - gap,
            pos.maintenance_margin - gap,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let px = mark - dp;
        let book = MapBook::buy_only(vec![(1, vec![lvl(px, qty.unsigned_abs())])]);
        let mut prev_lots = u64::MAX;
        for budget in [8_u32, 16, 32, 1_000] {
            let cfg = cfg_with(
                sweep(CloseoutTarget::Maintenance),
                5,
                100,
                r_num,
                r_den,
                budget,
            );
            let plan = plan_closeout_for_phase_with_scratch(
                1150,
                7,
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
            assert!(
                plan.evals_used <= budget,
                "{label} b={budget}: evals_used={}",
                plan.evals_used
            );
            if plan.outcome == CloseoutOutcome::TargetMet {
                let lots = close_orders(&scratch)[0].2;
                assert!(
                    lots <= prev_lots,
                    "{label} b={budget}: non-monotone {lots} > {prev_lots}"
                );
                prev_lots = lots;
            }
            if budget >= exact_from_budget {
                assert_eq!(
                    plan.outcome,
                    CloseoutOutcome::TargetMet,
                    "{label} b={budget}"
                );
                assert_eq!(
                    close_orders(&scratch),
                    vec![(1, false, expected_lots, px)],
                    "{label} b={budget}"
                );
                assert!(
                    plan.evals_used <= 32,
                    "{label} b={budget}: evals_used={} exceeded 32",
                    plan.evals_used
                );
            }
        }
    }
}

#[test]
fn issue_119_r13_1_ylift_escalation_a8431_favl161_and_dense_monotonicity() {
    let mut scratch = LiquidationScratch::default();

    // 1. A-8431 (r11_fz seed A, iter 8431): 7/300, c_d = 30_000, lot = 7, 244 y-entries.
    //    Must stay on z-lift and solve exact 1,432 lots at every budget >= 8 (and <= 16 evals).
    let m_a8431 = linear_model(7, 14, 300);
    let pos_a8431 = make_pos(1, 17_293, 21_420_001, 1, 30_000, 7, 0, &m_a8431);
    assert_eq!(pos_a8431.maintenance_margin, 2_016_710);
    let snap_a8431 = AccountSnapshot::new(
        1_000_000_000_000,
        pos_a8431.maintenance_margin - 1,
        pos_a8431.maintenance_margin - 1,
        pos_a8431.initial_margin,
        pos_a8431.maintenance_margin,
    );
    let book_a8431 = MapBook::sell_only(vec![(1, vec![lvl(21_420_004, 17_293)])]);
    let mut prev_a8431 = u64::MAX;
    for budget in (1_u32..=64).chain([1_000_u32]) {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 7, 300, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            1191,
            7,
            1,
            0,
            &snap_a8431,
            None,
            LiquidationPhase::Active,
            &[pos_a8431],
            &[],
            &cfg,
            &m_a8431,
            &book_a8431,
            &mut scratch,
        )
        .unwrap();
        assert!(plan.evals_used <= budget, "A-8431 b={budget}");
        if plan.outcome == CloseoutOutcome::TargetMet {
            let lots = close_orders(&scratch)[0].2;
            assert!(
                lots <= prev_a8431,
                "A-8431 b={budget} non-monotone: {lots} > {prev_a8431}"
            );
            prev_a8431 = lots;
        }
        if budget >= 8 {
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "A-8431 b={budget}"
            );
            assert_eq!(
                close_orders(&scratch),
                vec![(1, true, 1_432, 21_420_004)],
                "A-8431 b={budget}"
            );
            assert!(
                plan.evals_used <= 8,
                "A-8431 b={budget} evals_used={}",
                plan.evals_used
            );
        }
    }

    // 2. FAVL-161 (5/1000, c_d = 1e6, bid = mark + 3, gap = 1): exact 333,337 lots from b8.
    let m_favl = linear_model(5, 10, 1_000);
    let pos_favl = make_pos(1, 2_246_072_780, 1_945_992_661, 1, 1_000_000, 1, 0, &m_favl);
    let snap_favl = AccountSnapshot::new(
        1_000_000_000_000,
        pos_favl.maintenance_margin - 1,
        pos_favl.maintenance_margin - 1,
        pos_favl.initial_margin,
        pos_favl.maintenance_margin,
    );
    let book_favl = MapBook::sell_only(vec![(1, vec![lvl(1_945_992_664, 2_000_000)])]);
    for budget in [8_u32, 16, 24, 32, 64, 1_000] {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 5, 1_000, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            1192,
            7,
            1,
            0,
            &snap_favl,
            None,
            LiquidationPhase::Active,
            &[pos_favl],
            &[],
            &cfg,
            &m_favl,
            &book_favl,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "FAVL-161 b={budget}"
        );
        assert_eq!(
            close_orders(&scratch),
            vec![(1, true, 333_337, 1_945_992_664)],
            "FAVL-161 b={budget}"
        );
        assert!(
            plan.evals_used <= 16,
            "FAVL-161 b={budget} evals_used={}",
            plan.evals_used
        );
    }

    // 3. Dense budget monotonicity 1..=400 on 200..256-entry reduced-denominator rows
    //    (7/300, 100/10_000 unreduced eq, 1/200, 1/100): zero monotonicity violations.
    let dense_cases = [
        (
            "eq_100_10000",
            100_i128,
            10_000_i128,
            1_000_000_i128,
            1_u64,
            111_142_857_i64,
            1_000_000_007_u128,
            3_u128,
        ),
        (
            "eq_1_200",
            1,
            200,
            1_000_000,
            1,
            223_456_789,
            1_000_000_007,
            3,
        ),
        ("eq_7_300_a8431", 7, 300, 30_000, 7, 17_293, 21_420_001, 3),
    ];
    for (label, r_num, r_den, c_d, lot_size, qty, mark, dp) in dense_cases {
        let model = linear_model(r_num, r_num * 2, r_den);
        let pos = make_pos(1, qty, mark, 1, c_d, lot_size, 0, &model);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            pos.maintenance_margin - 1,
            pos.maintenance_margin - 1,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let bid = mark + dp;
        let book = MapBook::sell_only(vec![(1, vec![lvl(bid, qty.unsigned_abs())])]);
        let mut prev_lots = u64::MAX;
        for budget in 1_u32..=400 {
            let cfg = cfg_with(
                sweep(CloseoutTarget::Maintenance),
                5,
                100,
                r_num,
                r_den,
                budget,
            );
            let plan = plan_closeout_for_phase_with_scratch(
                1193,
                7,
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
            assert!(plan.evals_used <= budget, "{label} b={budget}");
            if plan.outcome == CloseoutOutcome::TargetMet {
                let lots = close_orders(&scratch)[0].2;
                assert!(
                    lots <= prev_lots,
                    "{label} b={budget} monotonicity violation: {lots} > {prev_lots}"
                );
                prev_lots = lots;
            }
        }
    }
}

#[test]
fn issue_120_r13_3_adverse_sell_borrow_windowing_las_rows() {
    let mut scratch = LiquidationScratch::default();

    // 1. Exact R13-3 worst LAS row: rate = fee = 6/7, c_d = 1e9, mark = 963_550_374_867,
    //    q = level = 1_269_423_061, bid = mark - 1, gap = 1 -> REF 364_848_772 in <= 32 evals.
    let m_las = linear_model(6, 12, 7);
    let pos_las = make_pos(
        1,
        1_269_423_061,
        963_550_374_867,
        1,
        1_000_000_000,
        1,
        0,
        &m_las,
    );
    let snap_las = AccountSnapshot::new(
        10_000_000_000_000,
        pos_las.maintenance_margin - 1,
        pos_las.maintenance_margin - 1,
        pos_las.initial_margin,
        pos_las.maintenance_margin,
    );
    let book_las = MapBook::sell_only(vec![(1, vec![lvl(963_550_374_866, 1_269_423_061)])]);
    let mut prev_lots = u64::MAX;
    for budget in [1_u32, 4, 8, 16, 32, 64, 1_000] {
        let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, 6, 7, budget);
        let plan = plan_closeout_for_phase_with_scratch(
            1201,
            7,
            1,
            0,
            &snap_las,
            None,
            LiquidationPhase::Active,
            &[pos_las],
            &[],
            &cfg,
            &m_las,
            &book_las,
            &mut scratch,
        )
        .unwrap();
        assert!(plan.evals_used <= budget, "LAS 6/7 b={budget}");
        if plan.outcome == CloseoutOutcome::TargetMet {
            let lots = close_orders(&scratch)[0].2;
            assert!(
                lots <= prev_lots,
                "LAS 6/7 b={budget} non-monotone: {lots} > {prev_lots}"
            );
            prev_lots = lots;
        }
        if budget >= 16 {
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "LAS 6/7 b={budget}"
            );
            assert_eq!(
                close_orders(&scratch),
                vec![(1, true, 364_848_772, 963_550_374_866)],
                "LAS 6/7 b={budget}"
            );
            assert!(
                plan.evals_used <= 16,
                "LAS 6/7 b={budget} evals_used={}",
                plan.evals_used
            );
        }
    }

    // 2. Additional high-rate (2/3 .. 9/10) Adverse-sell LAS cases verified against brute force.
    let extra_las = [
        (
            "las_2_3",
            2_i128,
            3_i128,
            1_000_000_i128,
            1_570_009_i64,
            1_963_550_377_u128,
            1_u128,
        ),
        ("las_9_10", 9, 10, 1_000_000, 1_570_009, 2_841_234_567, 1),
        ("las_5_7", 5, 7, 1_000_000, 1_570_009, 1_765_432_891, 1),
    ];
    for (label, r_num, r_den, c_d, qty, mark, dp) in extra_las {
        let model = linear_model(r_num, r_num * 2, r_den);
        let pos = make_pos(1, qty, mark, 1, c_d, 1, 0, &model);
        let snap = AccountSnapshot::new(
            10_000_000_000_000,
            pos.maintenance_margin - 1,
            pos.maintenance_margin - 1,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let bid = mark - dp;
        let book = MapBook::sell_only(vec![(1, vec![lvl(bid, qty as u64)])]);
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            r_num,
            r_den,
            1_000,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1202,
            7,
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
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "{label}");
        assert!(plan.evals_used <= 32, "{label} evals={}", plan.evals_used);
        let got_lots = close_orders(&scratch)[0].2;
        let c_d_u = c_d as u128;
        let expected_lots = (1_u64..=qty as u64)
            .find(|&k| {
                let rem = u128::from(qty as u64 - k);
                let n_k = (rem * mark).div_ceil(c_d_u);
                let req_k = (n_k * r_num as u128).div_ceil(r_den as u128);
                let eg_k = (u128::from(k) * bid) / c_d_u;
                let fee_k = (eg_k * r_num as u128).div_ceil(r_den as u128);
                let pnl_k = -(((u128::from(k) * dp).div_ceil(c_d_u)) as i128);
                (pos.maintenance_margin - 1) + pnl_k >= (req_k + fee_k) as i128
            })
            .unwrap();
        assert_eq!(got_lots, expected_lots, "{label}");
    }
}

#[test]
fn issue_122_r14_1_q7_q9_and_r14_regress_cost_aware_escalation() {
    let mut scratch = LiquidationScratch::default();

    let run_single = |id: u64,
                      r_num: i128,
                      r_den: i128,
                      qty: i64,
                      mark: u128,
                      c_n: i128,
                      c_d: i128,
                      lot: u64,
                      px: u128,
                      gap: i128,
                      budget: u32,
                      scratch: &mut LiquidationScratch| {
        let model = linear_model(r_num, r_num * 2, r_den);
        let pos = make_pos(id, qty, mark, c_n, c_d, lot, 0, &model);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            pos.maintenance_margin - gap,
            pos.maintenance_margin - gap,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = if qty > 0 {
            MapBook::sell_only(vec![(id, vec![lvl(px, qty.unsigned_abs())])])
        } else {
            MapBook::buy_only(vec![(id, vec![lvl(px, qty.unsigned_abs())])])
        };
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            r_num,
            r_den,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            id,
            7,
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
            scratch,
        )
        .unwrap();
        let lots = close_orders(scratch)[0].2;
        (plan.outcome, lots, plan.evals_used)
    };

    // 1. Q7-2599: 27/1e4, c_d=10_007, lot=3, dp=2, long favorable, mark=1565, q=4183, col0=5 (gap=1) -> REF 1815.
    //    Must solve exact 1815 at b34+ and <= 34 evals at b1e6.
    let mut prev = u64::MAX;
    for budget in [1_u32, 8, 16, 32, 34, 64, 128, 256, 1_000, 1_000_000] {
        let (outcome, lots, ev) = run_single(
            1221,
            27,
            10_000,
            4_183,
            1_565,
            1,
            10_007,
            3,
            1_567,
            1,
            budget,
            &mut scratch,
        );
        assert!(ev <= budget, "Q7-2599 b={budget} ev={ev}");
        if outcome == CloseoutOutcome::TargetMet {
            assert!(lots <= prev, "Q7-2599 b={budget} non-mono {lots} > {prev}");
            prev = lots;
        }
        if budget >= 34 {
            assert_eq!(
                (outcome, lots),
                (CloseoutOutcome::TargetMet, 1_815),
                "Q7-2599 b={budget}"
            );
            assert!(ev <= 34, "Q7-2599 b={budget} evals={ev}");
        }
    }

    // 2. Q7-5595: 27/1e4, c_d=10_007, dp=4, long favorable, mark=1660, q=4837, gap=1 -> REF 2607.
    let (o5595, l5595, ev5595) = run_single(
        1222,
        27,
        10_000,
        4_837,
        1_660,
        1,
        10_007,
        1,
        1_664,
        1,
        1_000_000,
        &mut scratch,
    );
    assert_eq!((o5595, l5595), (CloseoutOutcome::TargetMet, 2_607));
    assert!(ev5595 <= 32, "Q7-5595 evals={ev5595}");

    // 3. Q7-1573: 99/1e4, c_d=10_007, cn=3, dp=4, short favorable, mark=2914, q=18760, gap=10 -> REF 8355.
    let (o1573, l1573, ev1573) = run_single(
        1223,
        99,
        10_000,
        -18_760,
        2_914,
        3,
        10_007,
        1,
        2_910,
        10,
        1_000_000,
        &mut scratch,
    );
    assert_eq!((o1573, l1573), (CloseoutOutcome::TargetMet, 8_355));
    assert!(ev1573 <= 32, "Q7-1573 evals={ev1573}");

    // 4. Q9 it=183: 77/1e6, c_d=10_007, cn=3, dp=3, long favorable, mark=547, q=28610, gap=14 -> REF 16679.
    let (o183, l183, ev183) = run_single(
        1224,
        77,
        1_000_000,
        28_610,
        547,
        3,
        10_007,
        1,
        550,
        14,
        1_000_000,
        &mut scratch,
    );
    assert_eq!((o183, l183), (CloseoutOutcome::TargetMet, 16_679));
    assert!(ev183 <= 32, "Q9 it=183 evals={ev183}");

    // 5. #122 comment r14_regress rows (must solve REF at small budget with <= 16 evals, not 50..1,100!).
    let r14_regress_rows = [
        (
            "seqBigA",
            77_i128,
            10_000_i128,
            -366_960_i64,
            2_653_174_u128,
            7_i128,
            999_983_i128,
            7_u64,
            2_653_173_u128,
            1_i128,
            20_596_u64,
            16_u32,
        ),
        (
            "Q5_1329", 127, 10_000, 10_354, 33_794_973, 3, 10_007, 3, 33_794_975, 2, 1_204, 16,
        ),
        (
            "Q5_1359", 13, 1_000, -13_365, 21_112_252, 7, 10_007, 1, 21_112_251, 1, 1_472, 16,
        ),
        (
            "Q4B_2608", 77, 1_000, -187_994, 21_171, 7, 999_983, 1, 21_169, 2, 142_866, 8,
        ),
        (
            "F_10867", 27, 10_000, 57_515, 50_518, 1, 30_000, 1, 50_520, 1, 15_067, 16,
        ),
        (
            "C_29494", 27, 10_000, 14_431, 166_271, 3, 1_000_000, 3, 166_311, 1, 2_799, 16,
        ),
    ];
    for (label, rn, rd, qty, mark, cn, cd, lot, px, gap, ref_lots, exact_b) in r14_regress_rows {
        for budget in [exact_b, 32, 64, 256, 1_000_000] {
            let (o, l, ev) = run_single(
                1225,
                rn,
                rd,
                qty,
                mark,
                cn,
                cd,
                lot,
                px,
                gap,
                budget,
                &mut scratch,
            );
            assert_eq!(
                (o, l),
                (CloseoutOutcome::TargetMet, ref_lots),
                "{label} b={budget}"
            );
            assert!(ev <= 16, "{label} b={budget} evals={ev}");
        }
    }
}

#[test]
fn issue_122_r14_2_dense_budget_monotonicity() {
    let mut scratch = LiquidationScratch::default();
    let dense_budgets: Vec<u32> = (1_u32..=64).chain([96, 128, 256, 300, 1_000]).collect();

    // 1. B-17867 (seed ..0002): short 17_409 @ 2_864, 1/1_000, lot 1, 27/1e4, gap 1, 3 buy levels -> REF 67.
    let m27 = linear_model(27, 54, 10_000);
    let p_b17867 = make_pos(1, -17_409, 2_864, 1, 1_000, 1, 0, &m27);
    let snap_b17867 = AccountSnapshot::new(
        1_000_000_000_000,
        p_b17867.maintenance_margin - 1,
        p_b17867.maintenance_margin - 1,
        p_b17867.initial_margin,
        p_b17867.maintenance_margin,
    );
    let book_b17867 = MapBook::buy_only(vec![(
        1,
        vec![lvl(2_834, 17_409), lvl(2_836, 15_668), lvl(2_839, 22_530)],
    )]);
    let mut prev = u64::MAX;
    for &budget in &dense_budgets {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            27,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1226,
            7,
            1,
            0,
            &snap_b17867,
            None,
            LiquidationPhase::Active,
            &[p_b17867],
            &[],
            &cfg,
            &m27,
            &book_b17867,
            &mut scratch,
        )
        .unwrap();
        assert!(plan.evals_used <= budget, "B-17867 b={budget}");
        if plan.outcome == CloseoutOutcome::TargetMet {
            let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
            assert!(lots <= prev, "B-17867 b={budget} non-mono {lots} > {prev}");
            prev = lots;
            if budget >= 4 {
                assert_eq!(lots, 67, "B-17867 b={budget}");
                assert!(plan.evals_used <= 4, "B-17867 evals={}", plan.evals_used);
            }
        } else {
            assert!(budget < 4, "B-17867 b={budget} failed to cure");
        }
    }

    // 2. A-11858, Q7-2599, Q9 it=183, Q7-28, Q7-5188, and Q7C it=496: dense monotonicity 1..=64, 96, 128, 256, 300, 1_000.
    type MonoCase = (
        &'static str,
        i128,
        i128,
        i64,
        u128,
        i128,
        i128,
        u64,
        u128,
        i128,
        u64,
        u32,
        u32,
    );
    let mono_cases: [MonoCase; 6] = [
        (
            "A-11858", 27, 10_000, 6_716, 20_844, 3, 30_000, 3, 20_879, 10, 971, 10, 7,
        ),
        (
            "Q7-2599", 27, 10_000, 4_183, 1_565, 1, 10_007, 3, 1_567, 1, 1_815, 34, 34,
        ),
        (
            "Q9-183", 77, 1_000_000, 28_610, 547, 3, 10_007, 1, 550, 14, 16_679, 6, 5,
        ),
        (
            "Q7-28", 77, 10_000, 7_983, 9_970_055, 3, 997, 3, 9_970_057, 95, 5_369, 11, 7,
        ),
        (
            "Q7-5188", 27, 10_000, 12_682, 502, 1, 997, 1, 506, 12, 3_122, 19, 26,
        ),
        (
            "Q7C-496",
            1,
            100,
            -18_849,
            718_841_613,
            3,
            10_007,
            1,
            718_841_609,
            20,
            16_706,
            8,
            6,
        ),
    ];
    for (label, rn, rd, qty, mark, cn, cd, lot, px, gap, ref_hint, exact_b, max_ev) in mono_cases {
        let model = linear_model(rn, rn * 2, rd);
        let pos = make_pos(1, qty, mark, cn, cd, lot, 0, &model);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            pos.maintenance_margin - gap,
            pos.maintenance_margin - gap,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = if qty > 0 {
            MapBook::sell_only(vec![(1, vec![lvl(px, qty.unsigned_abs())])])
        } else {
            MapBook::buy_only(vec![(1, vec![lvl(px, qty.unsigned_abs())])])
        };
        let (_, borders, _, _) = brute_sweep(
            &[pos],
            1_000_000_000_000,
            pos.maintenance_margin - gap,
            CloseoutTarget::Maintenance,
            &book,
            &cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, rn, rd, 1),
            &model,
        );
        let expected_ref = borders[0].2;
        assert_eq!(expected_ref, ref_hint, "{label} ref mismatch");
        let mut prev = u64::MAX;
        for &budget in &dense_budgets {
            let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, rn, rd, budget);
            let plan = plan_closeout_for_phase_with_scratch(
                1227,
                7,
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
            assert!(plan.evals_used <= budget, "{label} b={budget}");
            if plan.outcome == CloseoutOutcome::TargetMet {
                let lots = close_orders(&scratch)[0].2;
                assert!(lots <= prev, "{label} b={budget} non-mono: {lots} > {prev}");
                prev = lots;
                if budget >= exact_b {
                    assert_eq!(lots, expected_ref, "{label} b={budget}");
                    assert!(
                        plan.evals_used <= max_ev,
                        "{label} b={budget} evals={} > {max_ev}",
                        plan.evals_used
                    );
                }
            } else {
                assert!(
                    budget < exact_b,
                    "{label} b={budget} lost TargetMet: {:?}",
                    plan.outcome
                );
            }
        }
    }

    // 3. R15-1 dense-budget P8 mid-budget escalation & MA-1491 monotonicity:
    //    - 99/1e4 j=3_000 gap=1 (q=-14_571_000, REF=142_430): exact at b >= 8
    //    - 127/1e4 j=10_000 gap=1 (q=-22_570_000, REF=141_430): exact at b >= 22, evals <= 22
    //    - 99/1e4 j=10_000 gap=1 (q=-14_570_000, REF=141_430): exact at b >= 8
    //    - 77/1e4 j=10_000 gap=1 (q=-18_570_000, REF=141_430): exact at b >= 24
    //    - 67/1e4 j=10_000 gap=1 (q=-234_570_000, REF=141_430): exact at b >= 20
    //    - 27/1e4 j=10_000 gap=1 (q=-264_570_000, REF=141_430): exact at b >= 12
    //    - 99/1e4 j=10_000 gap=2 (q=-14_570_000, REF=1_712_861): exact at b >= 31
    type P8DenseCase = (&'static str, i128, i64, i128, u64, u32, Option<u32>);
    let p8_dense_cases: [P8DenseCase; 9] = [
        ("P8-99-j3k-gap1", 99, -14_571_000, 1, 142_430, 8, None),
        (
            "P8-127-j10k-gap1",
            127,
            -22_570_000,
            1,
            141_430,
            22,
            Some(22),
        ),
        ("P8-99-j10k-gap1", 99, -14_570_000, 1, 141_430, 8, None),
        ("P8-77-j10k-gap1", 77, -18_570_000, 1, 141_430, 24, None),
        ("P8-67-j10k-gap1", 67, -234_570_000, 1, 141_430, 20, None),
        ("P8-27-j10k-gap1", 27, -264_570_000, 1, 141_430, 12, None),
        ("P8-99-j10k-gap2", 99, -14_570_000, 2, 1_712_861, 31, None),
        ("P8-127-j10k-gap2", 127, -22_570_000, 2, 1_284_287, 47, None),
        ("P8-77-j10k-gap2", 77, -18_570_000, 2, 1_998_577, 64, None),
    ];
    let book_p8_buy = MapBook::buy_only(vec![(1, vec![lvl(1_000_000_006, 3_000_000)])]);
    let book_p8_sell = MapBook::sell_only(vec![(1, vec![lvl(1_000_000_008, 3_000_000)])]);
    let p8_all_cases: Vec<P8DenseCase> = p8_dense_cases
        .into_iter()
        .chain([(
            "R16-2-rn49-long-gap1",
            49,
            11_711_784,
            1,
            1_000_000,
            9,
            Some(6),
        )])
        .collect();
    for (label, rn, qty, gap, expected_lots, exact_b, max_ev_opt) in p8_all_cases {
        let model = linear_model(rn, rn * 2, 10_000);
        let pos = make_pos(1, qty, 1_000_000_007, 1, 1_000_000, 1, 0, &model);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            pos.maintenance_margin - gap,
            pos.maintenance_margin - gap,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book_p8 = if qty > 0 { &book_p8_sell } else { &book_p8_buy };
        let mut prev = u64::MAX;
        for &budget in &dense_budgets {
            let cfg = cfg_with(
                sweep(CloseoutTarget::Maintenance),
                5,
                100,
                rn,
                10_000,
                budget,
            );
            let plan = plan_closeout_for_phase_with_scratch(
                1260,
                7,
                1,
                0,
                &snap,
                None,
                LiquidationPhase::Active,
                &[pos],
                &[],
                &cfg,
                &model,
                book_p8,
                &mut scratch,
            )
            .unwrap();
            assert!(plan.evals_used <= budget, "{label} b={budget}");
            if plan.outcome == CloseoutOutcome::TargetMet {
                let lots = close_orders(&scratch)[0].2;
                assert!(lots <= prev, "{label} b={budget} non-mono: {lots} > {prev}");
                prev = lots;
                if budget >= exact_b {
                    assert_eq!(lots, expected_lots, "{label} b={budget}");
                    if let Some(max_ev) = max_ev_opt {
                        assert!(
                            plan.evals_used <= max_ev,
                            "{label} b={budget} evals={} > {max_ev}",
                            plan.evals_used
                        );
                    }
                }
            } else {
                assert!(
                    budget < exact_b,
                    "{label} b={budget} lost TargetMet: {:?}",
                    plan.outcome
                );
            }
        }
    }

    // 4. MA-1491 dense monotonicity (no b19..b20 over-close cliff).
    let m_ma = linear_model(50, 100, 10_000);
    let pos_ma = make_pos(1, 14_142, 19_613, 1, 10_000, 1, 0, &m_ma);
    let snap_ma = AccountSnapshot::new(
        1_000_000_000_000,
        137,
        137,
        pos_ma.initial_margin,
        pos_ma.maintenance_margin,
    );
    let book_ma = MapBook::sell_only(vec![(1, vec![lvl(19_615, 14_142)])]);
    let mut prev_ma = u64::MAX;
    for &budget in &dense_budgets {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            50,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1261,
            7,
            1,
            0,
            &snap_ma,
            None,
            LiquidationPhase::Active,
            &[pos_ma],
            &[],
            &cfg,
            &m_ma,
            &book_ma,
            &mut scratch,
        )
        .unwrap();
        assert!(plan.evals_used <= budget, "MA-1491 b={budget}");
        if plan.outcome == CloseoutOutcome::TargetMet {
            let lots = close_orders(&scratch)[0].2;
            assert!(
                lots <= prev_ma,
                "MA-1491 b={budget} non-mono: {lots} > {prev_ma}"
            );
            prev_ma = lots;
            if budget >= 11 {
                assert_eq!(lots, 10_064, "MA-1491 b={budget}");
                assert!(
                    plan.evals_used <= 7,
                    "MA-1491 b={budget} evals={} > 7",
                    plan.evals_used
                );
            }
        } else {
            assert!(
                budget < 11,
                "MA-1491 b={budget} lost TargetMet: {:?}",
                plan.outcome
            );
        }
    }
}

#[test]
fn issue_130_r16_budget_independent_escalation_and_dense_fuzz() {
    let mut scratch = LiquidationScratch::default();
    let dense_budgets: Vec<u32> = (1_u32..=64).chain([96, 128, 256, 300, 1_000]).collect();

    // 1. Issue #130 R16-1 Group A rows (from gen_fz seeds): must be monotone across dense_budgets
    //    AND exact from their 2be6810 budgets (b6..b7) in <= 5 evals (not stalled at b14..b20).
    fn gcd_u(a: u128, b: u128) -> u128 {
        if b == 0 { a } else { gcd_u(b, a % b) }
    }
    #[allow(clippy::type_complexity)]
    const RATES: &[(i128, i128, i128, i128, i128)] = &[
        (27, 54, 10_000, 27, 10_000),
        (27, 54, 10_000, 27, 10_000),
        (50, 100, 10_000, 50, 10_000),
        (1, 2, 100, 100, 10_000),
        (1, 1, 3, 1, 3),
        (7, 14, 300, 7, 300),
        (13, 27, 1_000, 13, 1_000),
        (27, 54, 10_000, 30, 10_000),
        (27, 54, 10_000, 54, 10_000),
        (1, 2, 7, 1, 5),
        (1, 2, 100, 27, 10_000),
        (5, 10, 1_000, 1, 10_000),
        (1, 2, 10, 0, 10_000),
    ];
    struct FzRow {
        positions: Vec<PositionSnapshot>,
        book: MapBook,
        m: PerPositionLinearModel,
        fee_num: i128,
        fee_den: i128,
        target: CloseoutTarget,
        cash0: i128,
        col0: i128,
    }
    fn gen_fz_case(rng: &mut Rng) -> FzRow {
        let (mm, im, rden, fee_num, fee_den) = RATES[(rng.next() % RATES.len() as u64) as usize];
        let m = linear_model(mm, im, rden);
        let cd = [
            1_000_u128,
            10_000,
            100_000,
            1_000_000,
            10_000_000,
            1_000_000_000,
            7,
            13,
            999_983,
            30_000,
        ][(rng.next() % 10) as usize];
        let cn = [1_u128, 1, 1, 3, 7][(rng.next() % 5) as usize];
        let lot = [1_u64, 1, 2, 3, 7][(rng.next() % 5) as usize];
        let lc = u128::from(lot) * cn;
        let mark: u128 = match rng.next() % 10 {
            0..=5 => rng.range(10_000, 10_000_000) as u128,
            6..=7 => rng.range(
                (cd / 2 + 1).min(1 << 40) as u64,
                (3 * cd + 50).min(1 << 41) as u64,
            ) as u128,
            8 => {
                let unit = cd / gcd_u(cd, lc);
                unit * rng.range(1, 3_000) as u128
            }
            _ => {
                let unit = cd / gcd_u(cd, lc);
                unit * rng.range(1, 3_000) as u128 + 1
            }
        };
        let long = rng.next().is_multiple_of(2);
        let fav: i128 = match rng.next() % 10 {
            0..=4 => rng.range(1, 3) as i128,
            5 => rng.range(1, 40) as i128,
            6 => 0,
            7 => -(rng.range(1, 3) as i128),
            _ => 1,
        };
        let fav = if !long && fav >= mark as i128 { 1 } else { fav };
        let px1 = (if long {
            mark as i128 + fav
        } else {
            mark as i128 - fav
        })
        .max(1) as u128;
        let qty = match rng.next() % 10 {
            0 => rng.range(1, 300),
            1..=7 => rng.range(300, 20_000),
            _ => rng.range(20_000, 60_000),
        } as i64;
        let mut p = make_pos(
            1,
            if long { qty } else { -qty },
            mark,
            cn as i128,
            cd as i128,
            lot,
            0,
            &m,
        );
        p.maintenance_margin = 1;
        let cash_mode = rng.next() % 10;
        p.estimated_cash_release_per_lot = if cash_mode < 7 {
            0
        } else {
            [0_i128, 1, 5, 100, -1][(rng.next() % 5) as usize]
        };
        let mut positions = vec![p];
        if rng.next() % 10 < 3 {
            let mut o = make_pos(
                2,
                rng.irange(-500, 500),
                rng.range(10, 10_000) as u128,
                1,
                1_000,
                1,
                0,
                &m,
            );
            o.maintenance_margin = 0;
            positions.push(o);
        }
        let nlev = match rng.next() % 4 {
            0 | 1 => 1,
            2 => 2,
            _ => rng.range(3, 4),
        } as usize;
        let mut levels = Vec::new();
        let mut px = px1 as i128;
        for i in 0..nlev {
            let q = if i == 0 {
                match rng.next() % 5 {
                    0 => rng.range(1, qty as u64),
                    1 => qty as u64 + rng.range(1, 100),
                    _ => qty as u64,
                }
            } else {
                rng.range(1, 2 * qty as u64)
            };
            levels.push(lvl(px.max(1) as u128, q));
            let step = rng.range(0, 3) as i128;
            px = if long { px - step } else { px + step };
        }
        let book = if long {
            MapBook::sell_only(vec![(1, levels)])
        } else {
            MapBook::buy_only(vec![(1, levels)])
        };
        let target = if rng.next() % 10 < 7 {
            CloseoutTarget::Maintenance
        } else {
            CloseoutTarget::Initial
        };
        let (im0, mm0) = m.margin_for(&positions).unwrap();
        let req = if target == CloseoutTarget::Initial {
            im0
        } else {
            mm0
        };
        let col0 = match rng.next() % 5 {
            0..=2 => req - rng.range(1, 10) as i128,
            3 => req - rng.range(1, 1_000) as i128,
            _ => req - rng.range(1, (req.max(2) as u64 / 2).max(2)) as i128,
        };
        let cash0 = if cash_mode < 7 {
            1_000_000_000_000
        } else {
            match rng.next() % 3 {
                0 => col0,
                1 => -(rng.range(1, 3_000) as i128),
                _ => rng.irange(-50, 50) as i128,
            }
        };
        FzRow {
            positions,
            book,
            m,
            fee_num,
            fee_den,
            target,
            cash0,
            col0,
        }
    }

    let r16_1_rows = [
        (
            "B-24084",
            0xF2C1_0010_0000_0002_u64,
            24_084_u64,
            381_u64,
            7_u32,
            5_u32,
        ),
        ("D-756", 0xF2C1_0011_0000_000D, 756, 10_009, 6, 4),
        ("C-12814", 0xF2C1_0010_0000_0003, 12_814, 1_556, 7, 5),
        ("E-1333", 0xF2C1_0011_0000_000E, 1_333, 3_340, 6, 5),
        ("A-23506", 0xF2C1_0010_0000_0001, 23_506, 4_454, 7, 5),
    ];
    for (label, seed, iter, expected_ref, exact_b, max_ev) in r16_1_rows {
        let mut rng = Rng(seed);
        for _ in 0..iter {
            let _ = gen_fz_case(&mut rng);
        }
        let c = gen_fz_case(&mut rng);
        let (im0, mm0) = c.m.margin_for(&c.positions).unwrap();
        let snap = AccountSnapshot::new(c.cash0, c.col0, c.col0, im0, mm0);
        let cref = cfg_with(sweep(c.target), 5, 100, c.fee_num, c.fee_den, 10_000_000);
        let (bo, borders, _, _) = brute_sweep(
            &c.positions,
            c.cash0,
            c.col0,
            c.target,
            &c.book,
            &cref,
            &c.m,
        );
        assert_eq!(bo, CloseoutOutcome::TargetMet, "{label}");
        let ref_lots: u64 = borders.iter().map(|x| x.2).sum();
        assert_eq!(ref_lots, expected_ref, "{label} ref mismatch");

        let mut prev = u64::MAX;
        for &budget in &dense_budgets {
            let cfg = cfg_with(sweep(c.target), 5, 100, c.fee_num, c.fee_den, budget);
            let plan = plan_closeout_for_phase_with_scratch(
                1301,
                7,
                1,
                0,
                &snap,
                None,
                LiquidationPhase::Active,
                &c.positions,
                &[],
                &cfg,
                &c.m,
                &c.book,
                &mut scratch,
            )
            .unwrap();
            assert!(plan.evals_used <= budget, "{label} b={budget}");
            if plan.outcome == CloseoutOutcome::TargetMet {
                let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
                assert!(lots <= prev, "{label} b={budget} non-mono: {lots} > {prev}");
                prev = lots;
                if budget >= exact_b {
                    assert_eq!(lots, expected_ref, "{label} b={budget}");
                    assert!(
                        plan.evals_used <= max_ev,
                        "{label} b={budget} evals={} > {max_ev}",
                        plan.evals_used
                    );
                }
            } else {
                assert!(
                    budget < exact_b,
                    "{label} b={budget} lost TargetMet: {:?}",
                    plan.outcome
                );
            }
        }
    }

    // 2. g_p8_family sweep across rn in {27, 49, 67, 77, 99, 127}, long in {true, false}, gap in {1, 2}.
    fn modinv_i(a: i128, m: i128) -> Option<i128> {
        let (mut t, mut nt, mut r, mut nr) = (0_i128, 1_i128, m, a.rem_euclid(m));
        while nr != 0 {
            let q = r / nr;
            (t, nt) = (nt, t - q * nt);
            (r, nr) = (nr, r - q * nr);
        }
        (r == 1).then_some(t.rem_euclid(m))
    }
    fn gcd_i(a: i128, b: i128) -> i128 {
        if b == 0 { a.abs() } else { gcd_i(b, a % b) }
    }
    fn p8_q_val(rn: i128, d: i128, j: i128, cd: i128, mark: i128) -> Option<i128> {
        let inv = modinv_i(mark % cd, cd)?;
        let g = gcd_i(rn, d);
        let (rnr, dr) = (rn / g, d / g);
        let q0 = ((cd - j) * inv).rem_euclid(cd);
        (0..200_000_i128)
            .map(|t| q0 + t * cd)
            .find(|&q| q > 0 && ((q * mark / cd) * rnr) % dr >= dr - rnr)
    }
    let cd_p8 = 1_000_000_i128;
    let mark_p8 = cd_p8 * 1_000 + 7;
    let mut p8_rng = Rng(0x1515_0008_0000_0001);
    for &rn in &[27_i128, 49, 67, 77, 99, 127] {
        let j = p8_rng.range(1_000, 20_000) as i128;
        let Some(q) = p8_q_val(rn, 10_000, j, cd_p8, mark_p8) else {
            continue;
        };
        let model = linear_model(rn, rn * 2, 10_000);
        for long in [true, false] {
            for gap in [1_i128, 2] {
                let qty = if long { q as i64 } else { -(q as i64) };
                let pos = make_pos(1, qty, mark_p8 as u128, 1, cd_p8, 1, 0, &model);
                let lq = ((3 * cd_p8) as u64).min(q as u64);
                let px = if long { mark_p8 + 1 } else { mark_p8 - 1 } as u128;
                let col0 = pos.maintenance_margin - gap;
                let snap = AccountSnapshot::new(
                    1_000_000_000_000,
                    col0,
                    col0,
                    pos.initial_margin,
                    pos.maintenance_margin,
                );
                let book = if long {
                    MapBook::sell_only(vec![(1, vec![lvl(px, lq)])])
                } else {
                    MapBook::buy_only(vec![(1, vec![lvl(px, lq)])])
                };
                // Reference answer at large budget matches exact lot-by-lot check on [1..=lq].
                let cfg_ref = cfg_with(
                    sweep(CloseoutTarget::Maintenance),
                    5,
                    100,
                    rn,
                    10_000,
                    1_000_000,
                );
                let plan_ref = plan_closeout_for_phase_with_scratch(
                    1302,
                    7,
                    1,
                    0,
                    &snap,
                    None,
                    LiquidationPhase::Active,
                    &[pos],
                    &[],
                    &cfg_ref,
                    &model,
                    &book,
                    &mut scratch,
                )
                .unwrap();
                let ref_lots = close_orders(&scratch)[0].2;
                assert!(
                    ref_lots <= lq,
                    "g_p8 rn={rn} long={long} gap={gap}: ref_lots={ref_lots} > lq={lq}"
                );
                if plan_ref.outcome == CloseoutOutcome::TargetMet {
                    let (_, col_d) = deltas(&pos, i128::from(ref_lots), px as i128, rn, 10_000);
                    let mut pos_after = pos;
                    pos_after.quantity_lots = if long {
                        qty - ref_lots as i64
                    } else {
                        qty + ref_lots as i64
                    };
                    let (_, mm_after) = model.position_margin(&pos_after).unwrap();
                    assert!(col0 + col_d >= mm_after, "g_p8 rn={rn} false TargetMet");
                    if ref_lots > 1 {
                        let (_, col_d_prev) =
                            deltas(&pos, i128::from(ref_lots - 1), px as i128, rn, 10_000);
                        let mut pos_prev = pos;
                        pos_prev.quantity_lots = if long {
                            qty - (ref_lots - 1) as i64
                        } else {
                            qty + (ref_lots - 1) as i64
                        };
                        let (_, mm_prev) = model.position_margin(&pos_prev).unwrap();
                        assert!(col0 + col_d_prev < mm_prev, "g_p8 rn={rn} non-minimal REF");
                    }
                }

                let mut prev = u64::MAX;
                for &budget in &dense_budgets {
                    let cfg = cfg_with(
                        sweep(CloseoutTarget::Maintenance),
                        5,
                        100,
                        rn,
                        10_000,
                        budget,
                    );
                    let plan = plan_closeout_for_phase_with_scratch(
                        1302,
                        7,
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
                    assert!(plan.evals_used <= budget, "g_p8 rn={rn} b={budget}");
                    if plan.outcome == CloseoutOutcome::TargetMet {
                        let lots = close_orders(&scratch)[0].2;
                        assert!(
                            lots <= prev,
                            "g_p8 rn={rn} long={long} gap={gap} b={budget} non-mono: {lots} > {prev}"
                        );
                        prev = lots;
                    } else {
                        assert_eq!(
                            prev,
                            u64::MAX,
                            "g_p8 rn={rn} long={long} gap={gap} b={budget} lost TargetMet"
                        );
                    }
                }
            }
        }
    }

    // 3. Deterministic dense-budget (1..=64) differential + monotonicity fuzz over single-position
    //    favorable/adverse/at-mark rows with c_d in {997, 1_000, 10_000, 10_007, 30_000, 1_000_000}.
    let cds = [997_i128, 1_000, 10_000, 10_007, 30_000, 1_000_000];
    let fuzz_rates = [
        (27_i128, 54_i128, 10_000_i128, 27_i128, 10_000_i128),
        (50, 100, 10_000, 50, 10_000),
        (77, 154, 10_000, 77, 10_000),
        (13, 27, 1_000, 13, 1_000),
        (27, 54, 10_000, 50, 10_000),
    ];
    let mut fuzz_rng = Rng(0xD130_1601_0000_0042);
    let mut fuzz_checked = 0_u32;
    for case_idx in 0..160_u32 {
        let (mm, im, rd, fn_, fd) =
            fuzz_rates[(fuzz_rng.next() % fuzz_rates.len() as u64) as usize];
        let cd = cds[(fuzz_rng.next() % cds.len() as u64) as usize];
        let cn = [1_i128, 1, 3][(fuzz_rng.next() % 3) as usize];
        let lot = [1_u64, 1, 3][(fuzz_rng.next() % 3) as usize];
        let mark = fuzz_rng.range(200, 200_000) as u128;
        let long = fuzz_rng.next().is_multiple_of(2);
        let diff: i128 = match fuzz_rng.next() % 5 {
            0 => 0,
            1..=3 => fuzz_rng.range(1, 5) as i128,
            _ => -(fuzz_rng.range(1, 2) as i128),
        };
        if !long && diff >= mark as i128 {
            continue;
        }
        let px = (if long {
            mark as i128 + diff
        } else {
            mark as i128 - diff
        })
        .max(1) as u128;
        let qty = fuzz_rng.range(200, 20_000) as i64;
        let m = linear_model(mm, im, rd);
        let pos = make_pos(1, if long { qty } else { -qty }, mark, cn, cd, lot, 0, &m);
        let gap = fuzz_rng.range(1, (pos.maintenance_margin.max(2) / 2).max(2) as u64) as i128;
        let col0 = pos.maintenance_margin - gap;
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            col0,
            col0,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = if long {
            MapBook::sell_only(vec![(1, vec![lvl(px, qty.unsigned_abs())])])
        } else {
            MapBook::buy_only(vec![(1, vec![lvl(px, qty.unsigned_abs())])])
        };
        let cfg_ref = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            fn_,
            fd,
            1_000_000,
        );
        let (bo, borders, _, _) = brute_sweep(
            &[pos],
            1_000_000_000_000,
            col0,
            CloseoutTarget::Maintenance,
            &book,
            &cfg_ref,
            &m,
        );
        let ref_lots: u64 = borders.iter().map(|o| o.2).sum();
        let plan_ref = plan_closeout_for_phase_with_scratch(
            1303,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[pos],
            &[],
            &cfg_ref,
            &m,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan_ref.outcome, bo, "fuzz#{case_idx} outcome");
        assert_eq!(
            close_orders(&scratch).iter().map(|o| o.2).sum::<u64>(),
            ref_lots,
            "fuzz#{case_idx} ref lots"
        );

        let mut prev = u64::MAX;
        for budget in 1_u32..=64 {
            let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, fn_, fd, budget);
            let plan = plan_closeout_for_phase_with_scratch(
                1303,
                7,
                1,
                0,
                &snap,
                None,
                LiquidationPhase::Active,
                &[pos],
                &[],
                &cfg,
                &m,
                &book,
                &mut scratch,
            )
            .unwrap();
            assert!(plan.evals_used <= budget, "fuzz#{case_idx} b={budget}");
            if plan.outcome == CloseoutOutcome::TargetMet {
                let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
                assert!(
                    lots <= prev,
                    "fuzz#{case_idx} b={budget} non-mono: {lots} > {prev}"
                );
                prev = lots;
                // Cheap rows solved at large budget in <= 5 evals must not suffer a mid-budget
                // over-close cliff at b >= 12.
                if budget >= 12 && plan_ref.evals_used <= 5 && bo == CloseoutOutcome::TargetMet {
                    assert_eq!(
                        lots, ref_lots,
                        "fuzz#{case_idx} b={budget} cheap row over-closed: {lots} != {ref_lots} (ev@1e6={})",
                        plan_ref.evals_used
                    );
                }
            } else {
                assert_eq!(prev, u64::MAX, "fuzz#{case_idx} b={budget} lost TargetMet");
            }
        }
        fuzz_checked += 1;
    }
    assert!(fuzz_checked >= 100);
}

#[test]
fn issue_131_r16_5_multichunk_planner_parity_and_eval_cap() {
    let mut scratch = LiquidationScratch::default();
    // Multi-chunk Q7/P8 planner cases across budgets: identical lots and bounded evals.
    let model = linear_model(127, 254, 10_000);
    let pos = make_pos(1, -22_570_000, 1_000_000_007, 1, 1_000_000, 1, 0, &model);
    let snap = AccountSnapshot::new(
        1_000_000_000_000,
        pos.maintenance_margin - 1,
        pos.maintenance_margin - 1,
        pos.initial_margin,
        pos.maintenance_margin,
    );
    let book = MapBook::buy_only(vec![(1, vec![lvl(1_000_000_006, 3_000_000)])]);
    for budget in [22_u32, 32, 64, 128, 1_000_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            127,
            10_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            1310,
            7,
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
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(close_orders(&scratch)[0].2, 141_430, "b={budget}");
        assert!(
            plan.evals_used <= 22,
            "b={budget} evals={}",
            plan.evals_used
        );
    }
}

#[test]
fn issue_136_r17b_1_small_budget_exactness_and_zero_room_prune() {
    let mut scratch = LiquidationScratch::default();

    // 1. Q7C-70 and Q7C-282: dense budget monotonicity 1..=32 + exactness + eval cap at b=1_000.
    type Q7cRow = (
        &'static str,
        i128,
        i128,
        i64,
        u128,
        i128,
        i128,
        u64,
        u128,
        i128,
        u64,
        u32,
        u32,
    );
    let q7c_rows: [Q7cRow; 2] = [
        (
            "Q7C-70", 77, 10_000, -563, 1_422, 1, 100, 3, 1_421, 174, 393, 5, 4,
        ),
        (
            "Q7C-282", 77, 10_000, 21_463, 6_628_686, 3, 997, 3, 6_628_688, 9_888_867, 12_020, 8, 5,
        ),
    ];
    for (label, rn, rd, qty, mark, cn, cd, lot, px, col0, ref_lots, exact_b, max_ev_1k) in q7c_rows
    {
        let model = linear_model(rn, rn * 2, rd);
        let pos = make_pos(1, qty, mark, cn, cd, lot, 0, &model);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            col0,
            col0,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = if qty > 0 {
            MapBook::sell_only(vec![(1, vec![lvl(px, qty.unsigned_abs())])])
        } else {
            MapBook::buy_only(vec![(1, vec![lvl(px, qty.unsigned_abs())])])
        };
        let (_, borders, _, _) = brute_sweep(
            &[pos],
            1_000_000_000_000,
            col0,
            CloseoutTarget::Maintenance,
            &book,
            &cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, rn, rd, 1),
            &model,
        );
        assert_eq!(borders[0].2, ref_lots, "{label} brute ref mismatch");

        let mut prev = u64::MAX;
        for budget in (1_u32..=32).chain([1_000]) {
            let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, rn, rd, budget);
            let plan = plan_closeout_for_phase_with_scratch(
                1360,
                7,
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
            assert!(plan.evals_used <= budget, "{label} b={budget}");
            if plan.outcome == CloseoutOutcome::TargetMet {
                let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
                assert!(lots <= prev, "{label} b={budget} non-mono: {lots} > {prev}");
                prev = lots;
                if budget >= exact_b {
                    assert_eq!(lots, ref_lots, "{label} b={budget}");
                }
                if budget == 1_000 {
                    assert!(
                        plan.evals_used <= max_ev_1k,
                        "{label} b=1000 evals={} > {max_ev_1k}",
                        plan.evals_used
                    );
                }
            } else {
                assert!(
                    budget < exact_b,
                    "{label} b={budget} lost TargetMet: {:?}",
                    plan.outcome
                );
            }
        }
    }

    // 2. Deterministic r11_fz-style 500-case batch regression check (small/medium spans,
    //    single- & multi-level books, favorable/at-mark/adverse prices).
    let cds = [
        100_i128, 997, 1_000, 10_000, 10_007, 30_000, 999_983, 1_000_000,
    ];
    let rates = [
        (27_i128, 54_i128, 10_000_i128, 27_i128, 10_000_i128),
        (50, 100, 10_000, 50, 10_000),
        (77, 154, 10_000, 77, 10_000),
        (99, 198, 10_000, 99, 10_000),
        (13, 27, 1_000, 13, 1_000),
        (77, 154, 1_000_000, 77, 1_000_000),
    ];
    let mut rng = Rng(0x1360_B7B1_0000_2026);
    let mut tested = 0_u32;
    let mut non_exact_b8 = 0_u32;
    let mut total_evals_1m = 0_u64;
    while tested < 500 {
        let (mm, im, rd, fn_, fd) = rates[(rng.next() % rates.len() as u64) as usize];
        let cd = cds[(rng.next() % cds.len() as u64) as usize];
        let cn = [1_i128, 1, 3, 7][(rng.next() % 4) as usize];
        let lot = [1_u64, 1, 3][(rng.next() % 3) as usize];
        let mark = rng.range(300, 300_000) as u128;
        let long = rng.next().is_multiple_of(2);
        let qty = rng.range(300, 30_000) as i64;
        let n_levels = [1_usize, 1, 2, 3][(rng.next() % 4) as usize];

        let mut levels = Vec::with_capacity(n_levels);
        let mut rem = qty.unsigned_abs();
        let mut cur_diff = match rng.next() % 6 {
            0 => 0_i128,
            1..=4 => rng.range(1, 8) as i128,
            _ => -(rng.range(1, 3) as i128),
        };
        let mut valid_px = true;
        for li in 0..n_levels {
            let px_i = if long {
                mark as i128 + cur_diff
            } else {
                mark as i128 - cur_diff
            };
            if px_i <= 0 {
                valid_px = false;
                break;
            }
            let lqty = if li + 1 == n_levels {
                rem
            } else {
                let take = rng.range(1, (rem / 2).max(1));
                rem -= take;
                take
            };
            if lqty == 0 {
                break;
            }
            levels.push(lvl(px_i as u128, lqty));
            cur_diff -= rng.range(1, 4) as i128;
        }
        if !valid_px || levels.is_empty() {
            continue;
        }

        let m = linear_model(mm, im, rd);
        let pos = make_pos(1, if long { qty } else { -qty }, mark, cn, cd, lot, 0, &m);
        if pos.maintenance_margin <= 1 {
            continue;
        }
        let gap = match rng.next() % 3 {
            0 => 1_i128,
            1 => rng.range(1, 25.min(pos.maintenance_margin as u64 - 1).max(1)) as i128,
            _ => rng.range(1, (pos.maintenance_margin as u64 / 4).max(1)) as i128,
        };
        let col0 = pos.maintenance_margin - gap;
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            col0,
            col0,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = if long {
            MapBook::sell_only(vec![(1, levels)])
        } else {
            MapBook::buy_only(vec![(1, levels)])
        };
        let cfg_ref = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            fn_,
            fd,
            1_000_000,
        );
        let (bo, borders, _, _) = brute_sweep(
            &[pos],
            1_000_000_000_000,
            col0,
            CloseoutTarget::Maintenance,
            &book,
            &cfg_ref,
            &m,
        );
        if bo != CloseoutOutcome::TargetMet {
            continue;
        }
        let ref_lots: u64 = borders.iter().map(|o| o.2).sum();

        let mut prev = u64::MAX;
        for budget in [4_u32, 8, 16, 32, 1_000_000] {
            let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 5, 100, fn_, fd, budget);
            let plan = plan_closeout_for_phase_with_scratch(
                1361,
                7,
                1,
                0,
                &snap,
                None,
                LiquidationPhase::Active,
                &[pos],
                &[],
                &cfg,
                &m,
                &book,
                &mut scratch,
            )
            .unwrap();
            assert!(plan.evals_used <= budget, "r17b#{tested} b={budget}");
            if plan.outcome == CloseoutOutcome::TargetMet {
                let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
                assert!(
                    lots <= prev,
                    "r17b#{tested} b={budget} non-mono: {lots} > {prev}"
                );
                prev = lots;
                if budget >= 32 {
                    assert_eq!(lots, ref_lots, "r17b#{tested} b={budget}");
                }
                if budget == 8 && lots != ref_lots {
                    non_exact_b8 += 1;
                }
            } else {
                assert!(
                    budget < 32,
                    "r17b#{tested} b={budget} failed to cure: {:?}",
                    plan.outcome
                );
                if budget == 8 {
                    non_exact_b8 += 1;
                }
            }
            if budget == 1_000_000 {
                total_evals_1m += u64::from(plan.evals_used);
            }
        }
        tested += 1;
    }
    assert!(
        non_exact_b8 <= 4,
        "R17B batch non_exact_b8={non_exact_b8} > 4"
    );
    assert!(
        total_evals_1m <= 1_773,
        "R17B batch total_evals_1m={total_evals_1m} > 1773"
    );
}

#[test]
fn issue_136_r18b_1_h_rows_and_fresh_room_gt0_prune() {
    let mut scratch = LiquidationScratch::default();

    // 1. H2C-4911 and H1C-5692 (Maintenance, fee = mm rate, im = 2 * mm, slippage = 99 / 100,
    //    cash = 1_000_000_000_000, single full-size sell level, dense budgets 1..=64 + 1_000).
    //    - H2C-4911 hits a fresh room >= 1 uncurable span-8 block (k=367_398..=367_406);
    //      pruning before run_linear_with_state saves 1 eval so b >= 6 is exact in <= 5 evals.
    //    - H1C-5692 restores exactness from b >= 5 in <= 4 evals.
    type HRow = (
        &'static str,
        i128,
        i128,
        i64,
        u128,
        i128,
        i128,
        u64,
        u128,
        i128,
        u64,
        u32,
        u32,
    );
    let h_rows: [HRow; 2] = [
        (
            "H2C-4911", 27, 10_000, 399_186, 18_652_456, 1, 10_000_000, 1, 19_697_048, -36_264,
            367_407, 6, 5,
        ),
        (
            "H1C-5692", 77, 1_000_000, 281_379, 21_615_750, 1, 10_000_000, 1, 22_775_275, -24_112,
            208_379, 5, 4,
        ),
    ];
    for (label, rn, rd, qty, mark, cn, cd, lot, px, col0, ref_lots, exact_b, max_ev) in h_rows {
        let model = linear_model(rn, rn * 2, rd);
        let pos = make_pos(1, qty, mark, cn, cd, lot, 0, &model);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            col0,
            col0,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let book = MapBook::sell_only(vec![(1, vec![lvl(px, qty.unsigned_abs())])]);
        let (_, borders, _, _) = brute_sweep(
            &[pos],
            1_000_000_000_000,
            col0,
            CloseoutTarget::Maintenance,
            &book,
            &cfg_with(sweep(CloseoutTarget::Maintenance), 99, 100, rn, rd, 1),
            &model,
        );
        assert_eq!(borders[0].2, ref_lots, "{label} brute ref mismatch");

        let mut prev = u64::MAX;
        for budget in (1_u32..=64).chain([1_000]) {
            let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 99, 100, rn, rd, budget);
            let plan = plan_closeout_for_phase_with_scratch(
                1362,
                7,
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
            assert!(plan.evals_used <= budget, "{label} b={budget}");
            if plan.outcome == CloseoutOutcome::TargetMet {
                let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
                assert!(lots <= prev, "{label} b={budget} non-mono: {lots} > {prev}");
                prev = lots;
                if budget >= exact_b {
                    assert_eq!(lots, ref_lots, "{label} b={budget}");
                    assert!(
                        plan.evals_used <= max_ev,
                        "{label} b={budget} evals={} > {max_ev}",
                        plan.evals_used
                    );
                }
            } else {
                assert!(
                    budget < exact_b,
                    "{label} b={budget} lost TargetMet: {:?}",
                    plan.outcome
                );
            }
        }
    }

    // 2. Targeted fresh room >= 1 uncurable blocks:
    //    (a) remaining_span == 8: H2C-4911 at b = 6 enters [367_399..=367_406] with room >= 1
    //        and prunes for 0 evals, leaving budget to reach REF 367_407 in <= 5 evals
    //        (checked above across 1..=64 + 1_000; without the prune b = 6 stalls at 367_410).
    //    (b) remaining_span > 8 && total_exact_entries <= EAGER_EXACT_Y_QUERIES (32):
    //        r11_fz A-4662 (c_d = 13, a = 1, span = 12, <= 32 entries) prunes for 0 evals
    //        so REF = 65 is reached in <= 5 evals (vs 6 evals when eager y-lift ran unpruned).
    let model_a4662 = linear_model(1, 2, 100);
    let mut pos1_a4662 = make_pos(1, 9_747, 58, 1, 13, 1, 0, &model_a4662);
    pos1_a4662.maintenance_margin = 1;
    let mut pos2_a4662 = make_pos(2, 433, 7_771, 1, 1_000, 1, 0, &model_a4662);
    pos2_a4662.maintenance_margin = 0;
    let positions_a4662 = [pos1_a4662, pos2_a4662];
    let (im0_a4662, mm0_a4662) = model_a4662.margin_for(&positions_a4662).unwrap();
    let snap_a4662 = AccountSnapshot::new(1_000_000_000_000, 465, 465, im0_a4662, mm0_a4662);
    let book_a4662 = MapBook::sell_only(vec![(1, vec![lvl(59, 9_747), lvl(59, 10_591)])]);
    let cfg_a4662_ref = cfg_with(
        sweep(CloseoutTarget::Maintenance),
        5,
        100,
        100,
        10_000,
        1_000,
    );
    let (bo_a4662, borders_a4662, _, _) = brute_sweep(
        &positions_a4662,
        1_000_000_000_000,
        465,
        CloseoutTarget::Maintenance,
        &book_a4662,
        &cfg_a4662_ref,
        &model_a4662,
    );
    assert_eq!(bo_a4662, CloseoutOutcome::TargetMet);
    assert_eq!(borders_a4662[0].2, 65);
    for budget in [5_u32, 6, 16, 100, 1_000] {
        let cfg_a4662 = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            5,
            100,
            100,
            10_000,
            budget,
        );
        let plan_a4662 = plan_closeout_for_phase_with_scratch(
            1363,
            7,
            1,
            0,
            &snap_a4662,
            None,
            LiquidationPhase::Active,
            &positions_a4662,
            &[],
            &cfg_a4662,
            &model_a4662,
            &book_a4662,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan_a4662.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(close_orders(&scratch)[0].2, 65, "A-4662 b={budget}");
        assert!(
            plan_a4662.evals_used <= 5,
            "A-4662 b={budget} span-12 prune spent extra evals: {}",
            plan_a4662.evals_used
        );
    }
}

#[test]
fn issue_150_r19_2_q9c_214_block_end_only_prune() {
    // Q9C it=214: rate = 13/100_000 (im = 26/100_000, mm = 13/100_000, fee = 13/100_000,
    // slippage = 99/100), qty = 4_842, mark = 1_204, cn = 3, cd = 10_007, lot = 1,
    // exec_px = 1_206 (dp = 2, long favorable), col0 = -1, cash = 1_000_000_000_000.
    let mut scratch = LiquidationScratch::default();
    let model = linear_model(13, 26, 100_000);
    let pos = make_pos(1, 4_842, 1_204, 3, 10_007, 1, 0, &model);
    let snap = AccountSnapshot::new(
        1_000_000_000_000,
        -1,
        -1,
        pos.initial_margin,
        pos.maintenance_margin,
    );
    let book = MapBook::sell_only(vec![(1, vec![lvl(1_206, 4_842)])]);
    let (bo, borders, _, _) = brute_sweep(
        &[pos],
        1_000_000_000_000,
        -1,
        CloseoutTarget::Maintenance,
        &book,
        &cfg_with(sweep(CloseoutTarget::Maintenance), 99, 100, 13, 100_000, 1),
        &model,
    );
    assert_eq!(bo, CloseoutOutcome::TargetMet);
    assert_eq!(borders[0].2, 4_842);

    for budget in [3_u32, 4, 5, 6, 7, 8, 16, 32, 64, 128, 256, 1_000, 1_000_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            99,
            100,
            13,
            100_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            150,
            7,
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
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "b={budget}");
        let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
        assert_eq!(lots, 4_842, "b={budget}");
        assert!(
            plan.evals_used <= budget,
            "b={budget} evals={}",
            plan.evals_used
        );
        assert_eq!(plan.evals_used, 3, "b={budget}");
    }

    // Q9C it=225: rate = 27/100_000 (im = 54/100_000, mm = 27/100_000, fee = 27/100_000,
    // slippage = 99/100), qty = 634, mark = 125, cn = 1, cd = 997, lot = 1,
    // exec_px = 129 (dp = 4, long favorable), col0 = -1, cash = 1_000_000_000_000.
    let model_225 = linear_model(27, 54, 100_000);
    let pos_225 = make_pos(1, 634, 125, 1, 997, 1, 0, &model_225);
    let snap_225 = AccountSnapshot::new(
        1_000_000_000_000,
        -1,
        -1,
        pos_225.initial_margin,
        pos_225.maintenance_margin,
    );
    let book_225 = MapBook::sell_only(vec![(1, vec![lvl(129, 634)])]);
    let (bo_225, borders_225, _, _) = brute_sweep(
        &[pos_225],
        1_000_000_000_000,
        -1,
        CloseoutTarget::Maintenance,
        &book_225,
        &cfg_with(sweep(CloseoutTarget::Maintenance), 99, 100, 27, 100_000, 1),
        &model_225,
    );
    assert_eq!(bo_225, CloseoutOutcome::TargetMet);
    assert_eq!(borders_225[0].2, 634);

    let mut evals_1m_225 = None;
    for budget in [3_u32, 4, 5, 6, 7, 8, 16, 32, 64, 128, 256, 1_000, 1_000_000] {
        let cfg = cfg_with(
            sweep(CloseoutTarget::Maintenance),
            99,
            100,
            27,
            100_000,
            budget,
        );
        let plan = plan_closeout_for_phase_with_scratch(
            225,
            7,
            1,
            0,
            &snap_225,
            None,
            LiquidationPhase::Active,
            &[pos_225],
            &[],
            &cfg,
            &model_225,
            &book_225,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(
            plan.outcome,
            CloseoutOutcome::TargetMet,
            "it=225 b={budget}"
        );
        let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
        assert_eq!(lots, 634, "it=225 b={budget}");
        assert!(
            plan.evals_used <= budget,
            "it=225 b={budget} evals={}",
            plan.evals_used
        );
        let expected_ev = *evals_1m_225.get_or_insert(plan.evals_used);
        assert_eq!(
            plan.evals_used, expected_ev,
            "it=225 b={budget} evals={} != {expected_ev}",
            plan.evals_used
        );
    }
}

#[test]
fn issue_155_r20_chunk_advance_linear_threshold_and_box_fast_path() {
    let model = linear_model(521, 1_042, 10_000);
    let pos = make_pos(3, 41_411, 6_716_001_400_000, 1, 1_000_000_000, 1, 0, &model);
    let mm_cur = pos.maintenance_margin;
    let target_cash = 1_000_000_000_000_i128;
    let book = MapBook::sell_only(vec![(3, vec![lvl(6_716_001_400_000, 41_411)])]);
    let col0 = mm_cur - 1;
    let snap = AccountSnapshot::new(target_cash, col0, col0, pos.initial_margin, mm_cur);
    let (bo, borders, _, _) = brute_sweep(
        &[pos],
        target_cash,
        col0,
        CloseoutTarget::Maintenance,
        &book,
        &cfg_with(sweep(CloseoutTarget::Maintenance), 99, 100, 521, 10_000, 1),
        &model,
    );
    assert_eq!(bo, CloseoutOutcome::TargetMet);
    let expected_lots: u64 = borders.iter().map(|b| b.2).sum();

    let mut scratch = LiquidationScratch::default();
    let plan_unlim = plan_closeout_for_phase_with_scratch(
        155,
        7,
        1,
        0,
        &snap,
        None,
        LiquidationPhase::Active,
        &[pos],
        &[],
        &cfg_with(
            sweep(CloseoutTarget::Maintenance),
            99,
            100,
            521,
            10_000,
            1_000_000,
        ),
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    assert_eq!(plan_unlim.outcome, CloseoutOutcome::TargetMet);
    let unlim_lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
    assert_eq!(unlim_lots, expected_lots);
    // Verify monotone non-increasing lots (`>= expected_lots`), TargetMet, and evals <= budget
    // across all budgets `[1, 4, 8, 16, 32, 48, 64, 128, 1_000_000]`, plus exact `expected_lots`
    // (`1_422`) and `evals_used <= plan_unlim.evals_used + 1` once Phase 1 has full walk room.
    let mut prev_lots = u64::MAX;
    for budget in [1_u32, 4, 8, 16, 32, 48, 64, 128, 1_000_000] {
        let plan = plan_closeout_for_phase_with_scratch(
            155,
            7,
            1,
            0,
            &snap,
            None,
            LiquidationPhase::Active,
            &[pos],
            &[],
            &cfg_with(
                sweep(CloseoutTarget::Maintenance),
                99,
                100,
                521,
                10_000,
                budget,
            ),
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "b={budget}");
        let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
        assert!(
            lots >= expected_lots && lots <= prev_lots,
            "b={budget} lots={lots} prev_lots={prev_lots}"
        );
        prev_lots = lots;
        assert!(
            plan.evals_used <= budget,
            "b={budget} evals={}",
            plan.evals_used
        );
        if budget >= 64 {
            assert_eq!(lots, expected_lots, "b={budget}");
            assert!(
                plan.evals_used <= plan_unlim.evals_used + 1,
                "b={budget} evals={} > unlim+1={}",
                plan.evals_used,
                plan_unlim.evals_used + 1
            );
        }
    }
}

#[test]
fn issue_157_r21_1_q7c_q9c_zero_room_free_work() {
    let mut scratch = LiquidationScratch::default();
    type QRow = (
        &'static str,
        i128,
        i128,
        i128,
        u64,
        i128,
        u128,
        bool,
        u128,
        i64,
        i128,
    );
    let rows: [QRow; 5] = [
        (
            "Q7C-716",
            99,
            10_000,
            100,
            1,
            3,
            3,
            false,
            608_828_548,
            1_845,
            333_616_693,
        ),
        (
            "Q7C-1180",
            27,
            10_000,
            100,
            1,
            1,
            4,
            false,
            262_663_170,
            2_436,
            17_275_871,
        ),
        (
            "Q7C-1414",
            27,
            10_000,
            100,
            3,
            1,
            4,
            true,
            823_038_670,
            26_924,
            1_794_918_753,
        ),
        (
            "Q7C-2309",
            7,
            300,
            997,
            1,
            3,
            2,
            false,
            398_860_464,
            9_350,
            261_839_653,
        ),
        (
            "Q9C-354", 13, 100_000, 100, 3, 3, 1, false, 2_329_725, 2_572, 69_930,
        ),
    ];

    for (label, rn, rd, cd, lot, cn, dp, long, mark, q, col0) in rows {
        let model = linear_model(rn, rn * 2, rd);
        let qty = if long { q } else { -q };
        let pos = make_pos(1, qty, mark, cn, cd, lot, 0, &model);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            col0,
            col0,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let px = if long { mark + dp } else { mark - dp };
        let book = if long {
            MapBook::sell_only(vec![(1, vec![lvl(px, q.unsigned_abs())])])
        } else {
            MapBook::buy_only(vec![(1, vec![lvl(px, q.unsigned_abs())])])
        };
        let (bo, borders, _, _) = brute_sweep(
            &[pos],
            1_000_000_000_000,
            col0,
            CloseoutTarget::Maintenance,
            &book,
            &cfg_with(sweep(CloseoutTarget::Maintenance), 99, 100, rn, rd, 1),
            &model,
        );
        assert_eq!(bo, CloseoutOutcome::TargetMet, "{label} brute outcome");
        let ref_lots: u64 = borders.iter().map(|b| b.2).sum();

        let mut expected_ev = None;
        for budget in [3_u32, 4, 5, 6, 7, 8, 16, 64, 1_000_000] {
            let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 99, 100, rn, rd, budget);
            let plan = plan_closeout_for_phase_with_scratch(
                157,
                7,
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
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "{label} b={budget}"
            );
            let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
            assert_eq!(lots, ref_lots, "{label} b={budget} lots");
            assert!(
                plan.evals_used <= budget,
                "{label} b={budget} evals={}",
                plan.evals_used
            );
            assert!(
                plan.evals_used <= 3,
                "{label} b={budget} expected <= 3 evals, got {}",
                plan.evals_used
            );
            let ev_pin = *expected_ev.get_or_insert(plan.evals_used);
            assert_eq!(
                plan.evals_used, ev_pin,
                "{label} b={budget} eval inversion: {} != {ev_pin}",
                plan.evals_used
            );
        }
    }
}

#[test]
fn issue_164_adjacent_budget_phase_boundary_pins() {
    // Regression pins for #164: these Q7 rows cross the Phase 1 (`walk_budget = rem - shrink_reserve`)
    // vs Phase 2 bisection boundary between `b` and `b + 1` (at `b`, Phase 1 exhausts `walk_eval_limit`
    // and enters Phase 2 bisection spending `shrink_reserve` up to `b`; at `b + 1`, `walk_budget` is
    // 1 larger so Phase 1 finishes before bisection). Both budgets remain exact and <= budget.
    let mut scratch = LiquidationScratch::default();
    type AdjRow = (
        &'static str,
        i128,
        i128,
        i128,
        u64,
        i128,
        u128,
        bool,
        u128,
        i64,
        i128,
        u32,
        u32,
        u32,
        u32,
    );
    let rows: [AdjRow; 4] = [
        (
            "Q7-760", 27, 10_000, 997, 1, 1, 3, true, 1_090, 20_480, 29, 6, 6, 7, 5,
        ),
        (
            "Q7-28467",
            1,
            100,
            100,
            1,
            1,
            4,
            false,
            64_862_423,
            21_012,
            136_288_591,
            6,
            6,
            7,
            4,
        ),
        (
            "Q7-3663", 77, 10_000, 10_007, 3, 1, 2, true, 4_933, 26_984, 305, 10, 10, 11, 7,
        ),
        (
            "Q7-4328", 27, 10_000, 1_000, 1, 1, 2, true, 4_176, 27_890, 279, 8, 8, 9, 6,
        ),
    ];

    for (label, rn, rd, cd, lot, cn, dp, long, mark, q, col0, b_lo, ev_lo, b_hi, ev_hi) in rows {
        let model = linear_model(rn, rn * 2, rd);
        let qty = if long { q } else { -q };
        let pos = make_pos(1, qty, mark, cn, cd, lot, 0, &model);
        let snap = AccountSnapshot::new(
            1_000_000_000_000,
            col0,
            col0,
            pos.initial_margin,
            pos.maintenance_margin,
        );
        let px = if long { mark + dp } else { mark - dp };
        let book = if long {
            MapBook::sell_only(vec![(1, vec![lvl(px, q.unsigned_abs())])])
        } else {
            MapBook::buy_only(vec![(1, vec![lvl(px, q.unsigned_abs())])])
        };
        let (bo, borders, _, _) = brute_sweep(
            &[pos],
            1_000_000_000_000,
            col0,
            CloseoutTarget::Maintenance,
            &book,
            &cfg_with(sweep(CloseoutTarget::Maintenance), 99, 100, rn, rd, 1),
            &model,
        );
        assert_eq!(bo, CloseoutOutcome::TargetMet, "{label} brute outcome");
        let ref_lots: u64 = borders.iter().map(|b| b.2).sum();

        for (budget, max_ev) in [(b_lo, ev_lo), (b_hi, ev_hi)] {
            let cfg = cfg_with(sweep(CloseoutTarget::Maintenance), 99, 100, rn, rd, budget);
            let plan = plan_closeout_for_phase_with_scratch(
                164,
                7,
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
            assert_eq!(
                plan.outcome,
                CloseoutOutcome::TargetMet,
                "{label} b={budget}"
            );
            let lots: u64 = close_orders(&scratch).iter().map(|o| o.2).sum();
            assert_eq!(lots, ref_lots, "{label} b={budget} lots");
            assert!(
                plan.evals_used <= budget,
                "{label} b={budget} evals={}",
                plan.evals_used
            );
            assert!(
                plan.evals_used <= max_ev,
                "{label} b={budget} evals={} > pinned {max_ev}",
                plan.evals_used
            );
        }
    }
}
