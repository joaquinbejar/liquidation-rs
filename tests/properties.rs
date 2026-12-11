//! Property-based oracle tests for `liquidation-rs v0.2.0` (`proptest`).

use liquidation_rs::{
    AccountSnapshot, BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOrdering,
    CloseoutOutcome, CloseoutPolicy, CloseoutTarget, I256, LinearInstrumentRates,
    LinearPositionParams, LiquidationIntent, LiquidationPriceResult, LiquidationScratch,
    LiquidityLevel, MarginModel, PerPositionLinearModel, PositionSnapshot, ReferencePriceMode,
    RoundingMode, U256, linear_liquidation_price, plan_closeout_with_scratch,
};
use proptest::prelude::*;

struct SingleBook {
    sell: Vec<LiquidityLevel>,
    buy: Vec<LiquidityLevel>,
}

impl BookLiquidityView for SingleBook {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if is_sell_close { &self.sell } else { &self.buy }
    }
}

proptest! {
    #[test]
    fn prop_u256_division_identity(a in any::<u128>(), b in any::<u128>(), d in 1_u128..=u128::MAX) {
        let p = U256::mul_u128(a, b);
        let (q, r) = p.div_rem_u128(d).unwrap();
        prop_assert!(r < d);
        let recomposed = q.mul_u256_u128(d).unwrap().checked_add(U256::from_u128(r)).unwrap();
        prop_assert_eq!(recomposed, p);
    }

    #[test]
    fn prop_i256_rounding_order(a in i64::MIN as i128..=i64::MAX as i128, b in i64::MIN as i128..=i64::MAX as i128, d in 1_i128..=1_000_000_i128) {
        let p = I256::mul_i128(a, b);
        let f = p.div_round_i128(d, RoundingMode::Floor).unwrap();
        let u = p.div_round_i128(d, RoundingMode::Up).unwrap();
        let h = p.div_round_i128(d, RoundingMode::HalfToEven).unwrap();
        prop_assert!(f <= h && h <= u);
        prop_assert!(u - f <= 1);
    }

    #[test]
    fn prop_linear_liquidation_price_self_consistent(
        entry in 1_000_u128..100_000_u128,
        qty in 1_i64..50_i64,
        is_long in any::<bool>(),
        m_bps in 10_i128..300_i128,
        f_bps in 0_i128..50_i128,
        tick_size in 1_u128..10_u128,
        col_ratio_pct in 5_i128..90_i128,
    ) {
        let signed_qty = if is_long { qty } else { -qty };
        let notional = i128::from(qty) * (entry as i128);
        let col = (notional * col_ratio_pct) / 100;
        let params = LinearPositionParams {
            quantity_lots: signed_qty,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            entry_price_ticks: entry,
            allocated_collateral: col,
            maintenance_rate_num: m_bps,
            fee_rate_num: f_bps,
            rate_den: 1_000,
            tick_size,
        };
        if let LiquidationPriceResult::Found(p_liq) = linear_liquidation_price(&params).unwrap() {
            // Margin excess function g(P) = (col + signed_qty * (P - entry)) * rate_den - qty * P * (m_bps + f_bps).
            let excess = |p: u128| -> i128 {
                let p_i = p as i128;
                let pnl = i128::from(signed_qty) * (p_i - (entry as i128));
                (col + pnl) * 1_000 - i128::from(qty) * p_i * (m_bps + f_bps)
            };
            // Both long (ceil) and short (floor) round conservatively toward entry:
            // at P_liq itself excess >= 0 (unless exact equality), and one tick past P_liq
            // away from entry excess <= 0 (or == 0 at exact grid point).
            prop_assert!(excess(p_liq) >= 0);
            let past = if is_long { p_liq.saturating_sub(tick_size) } else { p_liq + tick_size };
            if past > 0 {
                prop_assert!(excess(past) <= 0);
            }
        }
    }

    #[test]
    fn prop_stepped_closeout_minimality(
        qty in 5_i64..100_i64,
        mark in 100_u128..2_000_u128,
        col_pct in 1_i128..90_i128,
    ) {
        let model = PerPositionLinearModel::new([], LinearInstrumentRates {
            im_rate_num: 20,
            mm_rate_num: 10,
            rate_den: 100,
        }).unwrap();
        let mut pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: qty,
            mark_price_ticks: mark,
            index_price_ticks: mark,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1,
            lot_size: 1,
            initial_margin: 0,
            maintenance_margin: 0,
            estimated_cash_release_per_lot: 0,
            delta_notional: i128::from(qty) * (mark as i128),
            estimated_slippage_bps: 0,
        };
        let (im, mm) = model.margin_for(&[pos]).unwrap();
        pos.initial_margin = im;
        pos.maintenance_margin = mm;
        let col = (mm * col_pct) / 100;
        let snap = AccountSnapshot::new(col + 1_000_000, col, col, im, mm);
        let book = SingleBook {
            sell: vec![LiquidityLevel { price_ticks: mark, qty_lots: qty as u64 }],
            buy: vec![],
        };
        let cfg = CloseoutConfig {
            policy: CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            reference_mode: ReferencePriceMode::Index,
            max_slippage_num: 10,
            max_slippage_den: 100,
            max_levels: 4,
            taker_fee_num: 0,
            taker_fee_den: 1_000,
            max_search_evals: 64,
            allow_non_monotone_fallback: false,
            tif: CloseTimeInForce::Ioc,
        };
        let mut scratch = LiquidationScratch::with_capacity(2, 8, 2);
        let plan = plan_closeout_with_scratch(
            1, 1, 1, 0, &snap, None, &[pos], &[], &cfg, &model, &book, &mut scratch,
        ).unwrap();
        if plan.outcome == CloseoutOutcome::TargetMet && scratch.intents_buf.len() == 1 {
            if let LiquidationIntent::SubmitCloseOrder { qty_lots, .. } = scratch.intents_buf[0] {
                if qty_lots > 1 {
                    let mut p_less = pos;
                    p_less.quantity_lots = qty - (qty_lots as i64 - 1);
                    let (_, new_mm) = model.margin_for(&[p_less]).unwrap();
                    prop_assert!(col < new_mm);
                }
            }
        }
    }
}
