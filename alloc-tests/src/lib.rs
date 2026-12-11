//! Companion crate verifying zero heap allocations on native `liquidation-rs` hot paths
//! while keeping `#![forbid(unsafe_code)]` intact in `liquidation-rs`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct CountingAlloc;

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

#[cfg(test)]
mod tests {
    use super::*;
    use liquidation_rs::{
        AccountHealth, AccountSnapshot, AdlInstrumentInput, AdlPolicy, Adr0014Ranking,
        BookLiquidityView, CloseTimeInForce, CloseoutConfig, CloseoutOrdering, CloseoutOutcome,
        CloseoutPolicy, CloseoutTarget, CounterpartyCandidate, LinearInstrumentRates,
        LinearPositionParams, LiquidationPriceResult, LiquidationScratch, LiquidityLevel,
        PerPositionLinearModel, PositionSnapshot, ReferencePriceMode, assess_health,
        compute_insurance_draw, linear_liquidation_price, plan_adl_with_scratch,
        plan_batch_with_scratch, plan_closeout_with_scratch,
    };

    struct StaticBook {
        levels: [LiquidityLevel; 2],
    }

    impl BookLiquidityView for StaticBook {
        fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
            if is_sell_close { &self.levels } else { &[] }
        }
    }

    #[test]
    fn native_hot_paths_perform_zero_heap_allocations() {
        let model = PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 10,
                mm_rate_num: 5,
                rate_den: 100,
            },
        )
        .unwrap();
        let book = StaticBook {
            levels: [
                LiquidityLevel {
                    price_ticks: 100,
                    qty_lots: 10,
                },
                LiquidityLevel {
                    price_ticks: 98,
                    qty_lots: 20,
                },
            ],
        };
        let pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: 20,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1,
            lot_size: 1,
            initial_margin: 200,
            maintenance_margin: 100,
            estimated_cash_release_per_lot: 0,
            delta_notional: 2_000,
            estimated_slippage_bps: 10,
        };
        let snap = AccountSnapshot::new(100, 70, 70, 200, 100);
        let cfg = CloseoutConfig {
            policy: CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            reference_mode: ReferencePriceMode::Index,
            max_slippage_num: 5,
            max_slippage_den: 100,
            max_levels: 4,
            taker_fee_num: 1,
            taker_fee_den: 1_000,
            max_search_evals: 32,
            allow_non_monotone_fallback: false,
            tif: CloseTimeInForce::Ioc,
        };
        let mut scratch = LiquidationScratch::with_capacity(8, 32, 8);
        let due = [3_u64, 1, 2];

        // Warm-up passes outside allocation counting.
        let _ = plan_batch_with_scratch(&due, 1, &mut scratch);
        let _ = plan_closeout_with_scratch(
            1,
            1,
            1,
            0,
            &snap,
            None,
            &[pos],
            &[],
            &cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();

        let linear = LinearPositionParams {
            quantity_lots: 10,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            entry_price_ticks: 100,
            allocated_collateral: 300,
            maintenance_rate_num: 50,
            fee_rate_num: 10,
            rate_den: 1_000,
            tick_size: 1,
        };
        let cp: Vec<CounterpartyCandidate> = (1..=256_u64)
            .map(|id| CounterpartyCandidate {
                account_id: id + 10,
                position_lots: -5,
                mark_value_quanta: 500,
                basis_quanta: 450,
                upnl_quanta: 200,
                collateral_quanta: 1_000,
                equity_quanta: 1_000,
                margin_quanta: 100,
                in_liquidation: false,
                shortfall_x_quanta: 0,
            })
            .collect();
        let adl_inputs = [AdlInstrumentInput {
            instrument_id: 1,
            bankrupt_qty_lots: 200,
            mark_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            is_option: false,
            candidates: &cp,
        }];
        let mut adl_scratch = LiquidationScratch::with_capacity(8, 512, 512);
        // Warm-up ADL pass into scratch.
        let _ = plan_adl_with_scratch(
            9,
            1,
            9,
            0,
            &[],
            500,
            &adl_inputs,
            AdlPolicy::Adr0014 {
                max_shift_num: 1,
                max_shift_den: 2,
            },
            &Adr0014Ranking,
            &mut adl_scratch,
        )
        .unwrap();

        ALLOC_COUNT.store(0, Ordering::SeqCst);
        COUNTING.store(true, Ordering::SeqCst);

        let h = assess_health(&snap, Some(AccountHealth::Healthy));
        let d = compute_insurance_draw(500, 200);
        let p = linear_liquidation_price(&linear).unwrap();
        let batch = plan_batch_with_scratch(&due, 1, &mut scratch);
        let batch_len = batch.len();
        let plan = plan_closeout_with_scratch(
            2,
            1,
            2,
            0,
            &snap,
            None,
            &[pos],
            &[],
            &cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();
        let adl_plan = plan_adl_with_scratch(
            10,
            1,
            10,
            0,
            &[],
            500,
            &adl_inputs,
            AdlPolicy::Adr0014 {
                max_shift_num: 1,
                max_shift_den: 2,
            },
            &Adr0014Ranking,
            &mut adl_scratch,
        )
        .unwrap();

        COUNTING.store(false, Ordering::SeqCst);
        let allocs = ALLOC_COUNT.load(Ordering::SeqCst);

        assert_eq!(h, AccountHealth::ReduceOnly);
        assert_eq!(d.drawn, 200);
        assert!(matches!(p, LiquidationPriceResult::Found(_)));
        assert_eq!(batch_len, 3);
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(adl_plan.intents_count, 40);
        assert_eq!(allocs, 0, "expected 0 heap allocations on native hot paths");
    }
}
