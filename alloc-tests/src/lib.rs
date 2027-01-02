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

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    struct CountingResetGuard;

    impl Drop for CountingResetGuard {
        fn drop(&mut self) {
            COUNTING.store(false, Ordering::SeqCst);
        }
    }

    fn assert_zero_allocs<R>(label: &str, f: impl FnOnce() -> R) -> R {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ALLOC_COUNT.store(0, Ordering::SeqCst);
        COUNTING.store(true, Ordering::SeqCst);
        let _reset = CountingResetGuard;
        let out = f();
        COUNTING.store(false, Ordering::SeqCst);
        let allocs = ALLOC_COUNT.load(Ordering::SeqCst);
        assert_eq!(
            allocs, 0,
            "{label}: expected 0 heap allocations on warm path, observed {allocs}"
        );
        out
    }
    use liquidation_rs::{
        AccountHealth, AccountSnapshot, AdlInstrumentInput, AdlPolicy, Adr0014Ranking,
        BookLiquidityView, CcpWaterfallResult, CloseTimeInForce, CloseoutConfig, CloseoutOrdering,
        CloseoutOutcome, CloseoutPolicy, CloseoutTarget, CollateralPriority, CounterpartyCandidate,
        DefaultWaterfallPolicy, DutchAuctionConfig, InstrumentMarginProfile, InsuranceFund,
        InsuranceFundConfig, InversePositionParams, LeftoverQuantaPolicy, LinearInstrumentRates,
        LinearPositionParams, LiquidationError, LiquidationIntent, LiquidationPriceResult,
        LiquidationScratch, LiquidationStateTracker, LiquidityLevel, MaintenanceMarginTier,
        MarginCallConfig, MarginModel, MonotonicityGuarantee, MonotonicityQuery, OptionLiqParams,
        PenaltySplitConfig, PerPositionLinearModel, PositionSnapshot, PredicateContext,
        ProfitableAccount, ReferencePriceMode, SocializedResidualPolicy, SurvivorDfMember,
        TieredLinearPositionParams, TimestampNs, assess_health, compute_insurance_draw,
        decide_residual, dutch_auction_clearing_price, evaluate_ccp_waterfall,
        inverse_liquidation_price, linear_liquidation_price, linear_liquidation_price_tiered,
        option_liquidation_price, plan_adl_with_scratch, plan_batch_with_scratch,
        plan_closeout_with_scratch, plan_socialized_loss, split_liquidation_penalty,
    };

    struct StaticBook {
        levels: [LiquidityLevel; 2],
    }

    impl BookLiquidityView for StaticBook {
        fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
            if is_sell_close { &self.levels } else { &[] }
        }
    }

    struct TenLevelBook {
        bids: [LiquidityLevel; 10],
        asks: [LiquidityLevel; 10],
    }

    impl BookLiquidityView for TenLevelBook {
        fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
            if is_sell_close {
                &self.bids
            } else {
                &self.asks
            }
        }
    }

    struct OptionMonotoneModel {
        inner: PerPositionLinearModel,
    }

    impl MarginModel for OptionMonotoneModel {
        fn margin_for(
            &self,
            positions: &[PositionSnapshot],
        ) -> Result<(i128, i128), LiquidationError> {
            self.inner.margin_for(positions)
        }

        fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
            self.inner.profile(instrument_id)
        }

        fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
            match ctx.query {
                MonotonicityQuery::OptionLiquidationPrice { .. } => {
                    MonotonicityGuarantee::PredicateMonotone
                }
                _ => self.inner.monotone_domain(ctx),
            }
        }
    }

    fn make_positions(count: u64, lots: i64) -> Vec<PositionSnapshot> {
        (1..=count)
            .map(|id| PositionSnapshot {
                instrument_id: id,
                quantity_lots: if id % 3 == 0 { -lots } else { lots },
                mark_price_ticks: 100,
                index_price_ticks: 100,
                tick_size: 1,
                contract_num: 1,
                contract_den: 1,
                lot_size: 1,
                initial_margin: 200,
                maintenance_margin: 100 + i128::from(id),
                estimated_cash_release_per_lot: 0,
                delta_notional: 2_000,
                estimated_slippage_bps: 10,
            })
            .collect()
    }

    fn check_native_hot_paths() {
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
        let _ = plan_batch_with_scratch(&due, 1, &mut scratch).unwrap();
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

        let tiers = [
            MaintenanceMarginTier {
                notional_floor: 0,
                maintenance_rate_num: 50,
            },
            MaintenanceMarginTier {
                notional_floor: 50_000,
                maintenance_rate_num: 100,
            },
        ];
        let tiered = TieredLinearPositionParams {
            quantity_lots: 10,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            entry_price_ticks: 10_000,
            allocated_collateral: 10_000,
            tiers: &tiers,
            fee_rate_num: 10,
            rate_den: 10_000,
            tick_size: 1,
        };
        let tiered_price = assert_zero_allocs("linear_liquidation_price_tiered", || {
            linear_liquidation_price_tiered(&tiered).unwrap()
        });
        assert!(matches!(tiered_price, LiquidationPriceResult::Found(_)));

        let (h, d, p, batch_len, plan, adl_plan) = assert_zero_allocs("native_hot_paths", || {
            let h = assess_health(&snap, Some(AccountHealth::Healthy));
            let d = compute_insurance_draw(500, 200);
            let p = linear_liquidation_price(&linear).unwrap();
            let batch = plan_batch_with_scratch(&due, 1, &mut scratch).unwrap();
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
            (h, d, p, batch_len, plan, adl_plan)
        });

        assert_eq!(h, AccountHealth::ReduceOnly);
        assert_eq!(d.drawn, 200);
        assert!(matches!(p, LiquidationPriceResult::Found(_)));
        assert_eq!(batch_len, 3);
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert_eq!(adl_plan.intents_count, 40);
    }

    fn check_multi_position_closeout_policies() {
        let model = PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 10,
                mm_rate_num: 5,
                rate_den: 100,
            },
        )
        .unwrap();
        let book = TenLevelBook {
            bids: core::array::from_fn(|i| LiquidityLevel {
                price_ticks: 100 - (i as u128 / 2),
                qty_lots: 2,
            }),
            asks: core::array::from_fn(|i| LiquidityLevel {
                price_ticks: 100 + (i as u128 / 2),
                qty_lots: 2,
            }),
        };
        let positions = make_positions(5, 20);
        let never_curing = AccountSnapshot::new(-1_000_000, -1_000_000, -1_000_000, 1_000, 500);
        let curable = AccountSnapshot::new(1_000, 460, 460, 1_000, 500);
        let prios = [CollateralPriority {
            asset_id: 900,
            available_lots: 50,
            min_lot: 1,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            index_price_ticks: 100,
            mark_price_ticks: 100,
            tick_size: 1,
            credited_collateral_per_lot: 0,
            max_slippage_num: 5,
            max_slippage_den: 100,
            reference_mode: ReferencePriceMode::Index,
        }];
        let mut scratch = LiquidationScratch::with_capacity(16, 128, 64);

        let policies: [(
            &str,
            CloseoutPolicy,
            &AccountSnapshot,
            &[CollateralPriority],
        ); 6] = [
            (
                "SteppedBookSweep 5pos x 10lvl never-curing",
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LargestMaintenance,
                    target: CloseoutTarget::Maintenance,
                },
                &never_curing,
                &[],
            ),
            (
                "SteppedBookSweep 5pos x 10lvl curable + bisection",
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::HighestDeltaRisk,
                    target: CloseoutTarget::Maintenance,
                },
                &curable,
                &[],
            ),
            (
                "SteppedBookSweep 5pos x 10lvl Flat",
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::CashFirst,
                    target: CloseoutTarget::Flat,
                },
                &never_curing,
                &[],
            ),
            (
                "FullFlatten 5pos",
                CloseoutPolicy::FullFlatten,
                &never_curing,
                &[],
            ),
            (
                "ProRataPortfolio 5pos grid=16",
                CloseoutPolicy::ProRataPortfolio {
                    target: CloseoutTarget::Maintenance,
                    non_monotone_grid_steps: 16,
                },
                &curable,
                &[],
            ),
            (
                "SteppedBookSweep + Stage-2 waterfall 5pos",
                CloseoutPolicy::SteppedBookSweep {
                    ordering: CloseoutOrdering::LowestSlippage,
                    target: CloseoutTarget::Initial,
                },
                &curable,
                &prios,
            ),
        ];

        for (label, policy, snap, collateral_prios) in policies {
            let cfg = CloseoutConfig {
                policy,
                reference_mode: ReferencePriceMode::Index,
                max_slippage_num: 5,
                max_slippage_den: 100,
                max_levels: 10,
                taker_fee_num: 5,
                taker_fee_den: 10_000,
                max_search_evals: 1_024,
                allow_non_monotone_fallback: true,
                tif: CloseTimeInForce::Ioc,
            };
            let warm = plan_closeout_with_scratch(
                1,
                1,
                1,
                0,
                snap,
                None,
                &positions,
                collateral_prios,
                &cfg,
                &model,
                &book,
                &mut scratch,
            )
            .unwrap();
            let hot = assert_zero_allocs(label, || {
                plan_closeout_with_scratch(
                    1,
                    1,
                    1,
                    0,
                    snap,
                    None,
                    &positions,
                    collateral_prios,
                    &cfg,
                    &model,
                    &book,
                    &mut scratch,
                )
                .unwrap()
            });
            assert_eq!(warm, hot);
        }
    }

    fn check_generic_prorata_adl() {
        let mk = |n: u64, sign: i64| -> Vec<CounterpartyCandidate> {
            (1..=n)
                .map(|id| CounterpartyCandidate {
                    account_id: id + 10,
                    position_lots: sign * 3,
                    mark_value_quanta: 300 + i128::from(id % 97),
                    basis_quanta: 250 + i128::from(id % 89),
                    upnl_quanta: i128::from(id % 400) - 100,
                    collateral_quanta: 1_000 + i128::from(id % 1_000),
                    equity_quanta: 1_000,
                    margin_quanta: 100,
                    in_liquidation: id % 20 == 0,
                    shortfall_x_quanta: if id % 50 == 0 { 5 } else { 0 },
                })
                .collect()
        };
        let c_short = mk(500, -1);
        let c_long = mk(500, 1);
        let inputs = [
            AdlInstrumentInput {
                instrument_id: 1,
                bankrupt_qty_lots: 900,
                mark_price_ticks: 101,
                lot_size: 1,
                contract_num: 3,
                contract_den: 7,
                is_option: false,
                candidates: &c_short,
            },
            AdlInstrumentInput {
                instrument_id: 2,
                bankrupt_qty_lots: -600,
                mark_price_ticks: 55,
                lot_size: 2,
                contract_num: 1,
                contract_den: 1,
                is_option: true,
                candidates: &c_long,
            },
            AdlInstrumentInput {
                instrument_id: 3,
                bankrupt_qty_lots: 1_500,
                mark_price_ticks: 9,
                lot_size: 1,
                contract_num: 1,
                contract_den: 3,
                is_option: false,
                candidates: &c_short,
            },
        ];
        let mut scratch = LiquidationScratch::with_capacity(16, 2_048, 2_048);

        for (label, policy) in [
            (
                "GenericProRata + LargestRemainderByAccountId",
                AdlPolicy::GenericProRata {
                    max_shift_num: 3,
                    max_shift_den: 2,
                    leftover_policy: LeftoverQuantaPolicy::LargestRemainderByAccountId,
                },
            ),
            (
                "GenericProRata + CcpAbsorbs",
                AdlPolicy::GenericProRata {
                    max_shift_num: 1,
                    max_shift_den: 4,
                    leftover_policy: LeftoverQuantaPolicy::CcpAbsorbs,
                },
            ),
            (
                "GenericProRata + RemainUncovered",
                AdlPolicy::GenericProRata {
                    max_shift_num: 1,
                    max_shift_den: 2,
                    leftover_policy: LeftoverQuantaPolicy::RemainUncovered,
                },
            ),
        ] {
            let warm = plan_adl_with_scratch(
                1,
                1,
                1,
                0,
                &[],
                123_457,
                &inputs,
                policy,
                &Adr0014Ranking,
                &mut scratch,
            )
            .unwrap();
            let hot = assert_zero_allocs(label, || {
                plan_adl_with_scratch(
                    1,
                    1,
                    1,
                    0,
                    &[],
                    123_457,
                    &inputs,
                    policy,
                    &Adr0014Ranking,
                    &mut scratch,
                )
                .unwrap()
            });
            assert_eq!(warm, hot);
        }
    }

    fn check_socialized_loss_and_ccp_waterfall() {
        let winners: Vec<ProfitableAccount> = (0..1_000_u64)
            .map(|i| ProfitableAccount {
                account_id: 2_000 - i,
                profit_quanta: 1 + i128::from(i % 77),
            })
            .collect();
        let mut sorted_winners = Vec::with_capacity(1_000);
        let mut intents_out: Vec<LiquidationIntent> = Vec::with_capacity(1_000);
        let mut next_id = 1_u64;
        let warm_sl = plan_socialized_loss(
            31_337,
            &winners,
            SocializedResidualPolicy::CcpAbsorbs,
            &mut next_id,
            &mut sorted_winners,
            &mut intents_out,
        )
        .unwrap();
        let hot_sl = assert_zero_allocs("plan_socialized_loss", || {
            intents_out.clear();
            next_id = 1;
            plan_socialized_loss(
                31_337,
                &winners,
                SocializedResidualPolicy::CcpAbsorbs,
                &mut next_id,
                &mut sorted_winners,
                &mut intents_out,
            )
            .unwrap()
        });
        assert_eq!(warm_sl, hot_sl);

        let survivors: Vec<SurvivorDfMember> = (0..1_000_u64)
            .map(|i| SurvivorDfMember {
                account_id: 5_000 - i,
                contribution_quanta: 10 + i128::from(i % 13),
            })
            .collect();
        let mut sorted_survivors = Vec::with_capacity(1_000);
        let mut debits_out = Vec::with_capacity(1_000);
        let warm_wf: CcpWaterfallResult = evaluate_ccp_waterfall(
            50_000,
            100,
            100,
            100,
            &survivors,
            &mut sorted_survivors,
            &mut debits_out,
        )
        .unwrap();
        let hot_wf = assert_zero_allocs("evaluate_ccp_waterfall", || {
            debits_out.clear();
            evaluate_ccp_waterfall(
                50_000,
                100,
                100,
                100,
                &survivors,
                &mut sorted_survivors,
                &mut debits_out,
            )
            .unwrap()
        });
        assert_eq!(warm_wf, hot_wf);
    }

    fn check_insurance_fund_warm_operations() {
        let mut fund = InsuranceFund::with_capacity(1_000_000, 256).unwrap();
        // Preallocated open-addressing earmark table holds 256 concurrent accounts with 0 allocs.
        assert_zero_allocs("InsuranceFund::with_capacity initial 256 earmarks", || {
            for a in (0..256_u64).rev() {
                let _ = fund.set_earmark(a, 10, a + 1).unwrap();
            }
        });

        assert_zero_allocs(
            "InsuranceFund warm 10-wave drain-and-refill (256 accounts)",
            || {
                // 1. Update existing earmarks and query balances.
                for a in 0..256_u64 {
                    let _ = fund.earmark_of(a);
                    let _ = fund.free_balance_for(a);
                    let _ = fund.set_earmark(a, 12, a + 1_000).unwrap();
                }
                // 2. 10-wave drain-and-refill: apply_draw all 256 then set_earmark same 256.
                for wave in 0..10_u64 {
                    let base = (wave + 1) * 1_000;
                    for a in 0..256_u64 {
                        let (draw, _) = fund.apply_draw(a, 7, base + a);
                        assert_eq!(draw.drawn, 7);
                    }
                    for a in 0..256_u64 {
                        let _ = fund.set_earmark(a, 10, base + 500 + a).unwrap();
                    }
                }
                // 3. Release earmarks and re-earmark within preallocated open-addressing table.
                for a in 0..128_u64 {
                    let _ = fund.release_earmark(a, a + 20_000);
                    let _ = fund.set_earmark(a, 10, a + 30_000).unwrap();
                }
            },
        );

        let mut rolling_release = InsuranceFund::with_capacity(10_000_000, 64).unwrap();
        let mut rolling_draw =
            InsuranceFund::with_config_and_capacity(10_000_000, InsuranceFundConfig::default(), 64)
                .unwrap();
        for i in 0..64_u64 {
            let _ = rolling_release.set_earmark(i + 1, 10, i + 1).unwrap();
        }
        let mut id_seq = 0_u64;
        let mut next_arbitrary_id = || -> u64 {
            id_seq = id_seq.wrapping_add(1);
            id_seq.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0xbf58_476d_1ce4_e5b9
        };
        let mut draw_ids = [0_u64; 64];
        for (i, slot) in draw_ids.iter_mut().enumerate() {
            let id = next_arbitrary_id();
            *slot = id;
            let _ = rolling_draw.set_earmark(id, 10, i as u64 + 1).unwrap();
        }

        assert_zero_allocs(
            "InsuranceFund 10,000-step rolling window of 64 live earmarks",
            || {
                for step in 0..10_000_u64 {
                    let released = rolling_release.release_earmark(step + 1, step + 1_000);
                    assert!(released.is_some());
                    let _ = rolling_release
                        .set_earmark(step + 65, 10, step + 20_000)
                        .unwrap();

                    let slot = (step as usize) & 63;
                    let old_id = draw_ids[slot];
                    let (draw, _) = rolling_draw.apply_draw(old_id, 5, step + 40_000);
                    assert_eq!(draw.drawn, 5);
                    let new_id = next_arbitrary_id();
                    draw_ids[slot] = new_id;
                    let _ = rolling_draw.set_earmark(new_id, 10, step + 60_000).unwrap();
                }
            },
        );

        let check_load_075 = |capacity: usize, label: &str| {
            let mut load_fund = InsuranceFund::with_capacity(1_000_000_000, capacity).unwrap();
            let mut live_ids: Vec<u64> = (1..=(capacity as u64)).collect();
            let mut next_id = (capacity as u64) + 1;
            let mut slot = 0_usize;

            assert_zero_allocs(label, || {
                // 1. Fill all the way to declared load-0.75 capacity.
                for &id in &live_ids {
                    let _ = load_fund.set_earmark(id, 10, id).unwrap();
                }
                // 2. Query and update existing earmarks at full load 0.75.
                for &id in &live_ids {
                    let _ = load_fund.earmark_of(id);
                    let _ = load_fund.free_balance_for(id);
                    let _ = load_fund.set_earmark(id, 12, id + 1_000_000).unwrap();
                }
                // 3. Release a quarter of the table and refill back to declared load 0.75.
                let quarter = capacity / 4;
                for live in live_ids.iter_mut().take(quarter) {
                    let released = load_fund.release_earmark(*live, *live + 2_000_000);
                    assert!(released.is_some());
                    let new_id = next_id;
                    next_id += 1;
                    *live = new_id;
                    let _ = load_fund
                        .set_earmark(new_id, 12, new_id + 2_000_000)
                        .unwrap();
                }
                // 4. Rolling apply_draw + set_earmark churn at constant load 0.75.
                let steps = capacity * 4;
                for step in 0..steps {
                    let old_id = live_ids[slot];
                    let (draw, _) = load_fund.apply_draw(old_id, 5, (step as u64) + 3_000_000);
                    assert_eq!(draw.drawn, 5);
                    let new_id = next_id;
                    next_id += 1;
                    live_ids[slot] = new_id;
                    let _ = load_fund
                        .set_earmark(new_id, 12, (step as u64) + 4_000_000)
                        .unwrap();
                    slot += 1;
                    if slot == capacity {
                        slot = 0;
                    }
                }
            });
            assert_eq!(load_fund.earmark_of(live_ids[0]), 12);
        };

        check_load_075(
            6_144,
            "InsuranceFund::with_capacity load 0.75 fill/update/release/rolling (6,144 / 8,192)",
        );
        check_load_075(
            49_152,
            "InsuranceFund::with_capacity load 0.75 fill/update/release/rolling (49,152 / 65,536)",
        );

        // Overflow tree warm arena reuse at load 0.75: pre-warm colliding keys into the
        // AVL overflow arena, release them onto the free list, then insert/update/draw/release
        // up to declared capacity with zero heap allocations.
        const M1: u64 = 0xbf58_476d_1ce4_e5b9;
        const M2: u64 = 0x94d0_49bb_1331_11eb;
        const C0: u64 = 0x9e37_79b9_7f4a_7c15;
        const fn mod_inv_odd(a: u64) -> u64 {
            let mut x = a;
            let mut i = 0;
            while i < 6 {
                x = x.wrapping_mul(2_u64.wrapping_sub(a.wrapping_mul(x)));
                i += 1;
            }
            x
        }
        const fn inv_xr(mut y: u64, shift: u32) -> u64 {
            let mut s = shift;
            while s < 64 {
                y ^= y >> s;
                s <<= 1;
            }
            y
        }
        const fn inv_sm(z: u64) -> u64 {
            let x = inv_xr(z, 31).wrapping_mul(mod_inv_odd(M2));
            let x = inv_xr(x, 27).wrapping_mul(mod_inv_odd(M1));
            inv_xr(x, 30).wrapping_sub(C0)
        }
        let invert_hash_zero_seed = |target: u64| -> u64 {
            let h1 = inv_sm(target) ^ 0x517c_c1b7_2722_0a95;
            inv_sm(h1)
        };

        const OVERFLOW_CLUSTER: usize = 256;
        const CAP_075: usize = 6_144;
        let colliding_ids: Vec<u64> = (1..=OVERFLOW_CLUSTER)
            .map(|i| invert_hash_zero_seed((i as u64) << 24))
            .collect();
        let mut overflow_fund = InsuranceFund::with_capacity(1_000_000_000, CAP_075).unwrap();
        // Warm AVL overflow arena outside the allocation guard, then release back to free list.
        for (i, &id) in colliding_ids.iter().enumerate() {
            let _ = overflow_fund.set_earmark(id, 10, (i as u64) + 1).unwrap();
        }
        for (i, &id) in colliding_ids.iter().enumerate() {
            let released = overflow_fund.release_earmark(id, (i as u64) + 1_000);
            assert!(released.is_some());
        }
        let mut benign_live: Vec<u64> = (1..=((CAP_075 - OVERFLOW_CLUSTER) as u64)).collect();
        for &id in &benign_live {
            let _ = overflow_fund.set_earmark(id, 10, id + 10_000).unwrap();
        }
        let mut next_benign_id = (CAP_075 as u64) + 1;

        assert_zero_allocs(
            "InsuranceFund load 0.75 + warm AVL overflow free-list reuse (6,144 / 8,192)",
            || {
                for (i, &id) in colliding_ids.iter().enumerate() {
                    let _ = overflow_fund
                        .set_earmark(id, 15, (i as u64) + 20_000)
                        .unwrap();
                }
                for (i, &id) in colliding_ids.iter().enumerate() {
                    let _ = overflow_fund.earmark_of(id);
                    let _ = overflow_fund
                        .set_earmark(id, 20, (i as u64) + 30_000)
                        .unwrap();
                }
                for step in 0..1_024_usize {
                    let c_id = colliding_ids[step & (OVERFLOW_CLUSTER - 1)];
                    if step & 1 == 0 {
                        let (draw, _) = overflow_fund.apply_draw(c_id, 5, (step as u64) + 40_000);
                        assert_eq!(draw.drawn, 5);
                    } else {
                        let released = overflow_fund.release_earmark(c_id, (step as u64) + 40_000);
                        assert!(released.is_some());
                    }
                    let _ = overflow_fund
                        .set_earmark(c_id, 20, (step as u64) + 50_000)
                        .unwrap();

                    let b_idx = step % benign_live.len();
                    let old_b = benign_live[b_idx];
                    let (b_draw, _) = overflow_fund.apply_draw(old_b, 5, (step as u64) + 60_000);
                    assert_eq!(b_draw.drawn, 5);
                    let new_b = next_benign_id;
                    next_benign_id += 1;
                    benign_live[b_idx] = new_b;
                    let _ = overflow_fund
                        .set_earmark(new_b, 10, (step as u64) + 70_000)
                        .unwrap();
                }
            },
        );

        // Consecutive-home 40k run fill + head set_earmark / release_earmark churn at seed=0
        // (issue #44 / R6-P1, load ~0.61 -> 0.75 in 65,536-slot 2-choice 8-slot bucket table).
        const CONSEC_CAP: usize = 49_152;
        const CONSEC_RUN: usize = 40_000;
        let consec_run_ids: Vec<u64> = (0..CONSEC_CAP)
            .map(|i| invert_hash_zero_seed(i as u64))
            .collect();
        let consec_head_ids: Vec<u64> = (1..=1_024_u64)
            .map(|k| invert_hash_zero_seed(k << 16))
            .collect();
        let mut consec_fund = InsuranceFund::with_capacity(1_000_000_000, CONSEC_CAP).unwrap();
        assert_eq!(consec_fund.hash_seed(), 0);

        assert_zero_allocs(
            "InsuranceFund consecutive-home 40k fill + head set/release (seed=0, load 0.61-0.75)",
            || {
                for (i, &id) in consec_run_ids[..CONSEC_RUN].iter().enumerate() {
                    let _ = consec_fund.set_earmark(id, 100, i as u64).unwrap();
                }
                for (step, &head_id) in consec_head_ids.iter().enumerate() {
                    let _ = consec_fund
                        .set_earmark(head_id, 250, 100_000 + step as u64)
                        .unwrap();
                    let rel = consec_fund.release_earmark(head_id, 200_000 + step as u64);
                    assert!(rel.is_some());
                }
                for (i, &id) in consec_run_ids[CONSEC_RUN..CONSEC_CAP].iter().enumerate() {
                    let _ = consec_fund
                        .set_earmark(id, 100, 300_000 + i as u64)
                        .unwrap();
                }
                let head0 = consec_run_ids[0];
                for step in 0..1_024_u64 {
                    let rel = consec_fund.release_earmark(head0, 400_000 + step);
                    assert!(rel.is_some());
                    let _ = consec_fund.set_earmark(head0, 100, 500_000 + step).unwrap();
                }
            },
        );
        assert_eq!(consec_fund.earmark_of(consec_run_ids[0]), 100);
        assert_eq!(consec_fund.hash_seed(), 0);
    }

    fn check_pure_helpers_and_option_bisection() {
        let opt_model = OptionMonotoneModel {
            inner: PerPositionLinearModel::new(
                [],
                LinearInstrumentRates {
                    im_rate_num: 10,
                    mm_rate_num: 5,
                    rate_den: 100,
                },
            )
            .unwrap(),
        };
        let opt_snap = AccountSnapshot::new(500, 500, 500, 100, 50);
        let opt_pos = [PositionSnapshot {
            instrument_id: 10,
            quantity_lots: -2,
            mark_price_ticks: 20,
            index_price_ticks: 50_000,
            tick_size: 1,
            contract_num: 1,
            contract_den: 1,
            lot_size: 10,
            initial_margin: 100,
            maintenance_margin: 50,
            estimated_cash_release_per_lot: 0,
            delta_notional: -100_000,
            estimated_slippage_bps: 0,
        }];
        let opt_params = OptionLiqParams {
            instrument_id: 10,
            is_call: true,
            index_lo_ticks: 1,
            index_hi_ticks: 1_000_000_000,
            tick_size: 1,
            taker_fee_num: 1,
            taker_fee_den: 1_000,
            max_search_evals: 32,
        };
        let inv = InversePositionParams {
            notional_units: 100_000,
            entry_price_ticks: 50_000,
            is_long: true,
            coin_collateral_num: 1,
            coin_collateral_den: 2,
            maintenance_rate_num: 50,
            fee_rate_num: 5,
            rate_den: 1_000,
            tick_size: 5,
        };
        let auc = DutchAuctionConfig {
            auction_id: 1,
            account: 2,
            start_ts: TimestampNs(0),
            duration_ns: 1_000,
            start_discount_bps: 10,
            max_discount_bps: 900,
            tick_size: 5,
            is_sell: true,
        };
        let split = PenaltySplitConfig {
            liquidator_bps: 5_000,
            insurance_bps: 3_000,
            venue_bps: 2_000,
            insurance_inflows_enabled: true,
        };
        let mut tracker = LiquidationStateTracker::new(MarginCallConfig {
            grace_duration_ns: Some(10),
            cure_target: CloseoutTarget::Maintenance,
            hard_mm_bps: Some(5_000),
        });
        let _ = tracker.on_snapshot(&opt_snap, TimestampNs(1)).unwrap();

        let opt_res = assert_zero_allocs("pure helpers + option_liquidation_price", || {
            let opt =
                option_liquidation_price(&opt_model, &opt_snap, &opt_pos, &opt_params, |idx| {
                    Ok(idx >= 543_210_987)
                })
                .unwrap();
            let _ = inverse_liquidation_price(&inv).unwrap();
            let _ = dutch_auction_clearing_price(&auc, 12_345, TimestampNs(500)).unwrap();
            let _ = split_liquidation_penalty(1_000_003, &split).unwrap();
            let _ = tracker.on_snapshot(&opt_snap, TimestampNs(5)).unwrap();
            let _ = decide_residual(
                AccountHealth::Bankrupt,
                10,
                5,
                true,
                false,
                DefaultWaterfallPolicy::XynthexAdr0014,
            );
            opt
        });
        assert_eq!(opt_res, LiquidationPriceResult::Found(543_210_987));
    }

    fn check_cold_default_scratch_euclid_zero_allocs() {
        struct OneSideBook {
            levels: [LiquidityLevel; 1],
        }
        impl BookLiquidityView for OneSideBook {
            fn opposite_levels(
                &self,
                _instrument_id: u64,
                is_sell_close: bool,
            ) -> &[LiquidityLevel] {
                if is_sell_close { &[] } else { &self.levels }
            }
        }

        let model = PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 54,
                mm_rate_num: 27,
                rate_den: 10_000,
            },
        )
        .unwrap();
        let pos = PositionSnapshot {
            instrument_id: 1,
            quantity_lots: -111_142_857,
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
        let (im, mm) = model.position_margin(&pos).unwrap();
        let pos = PositionSnapshot {
            initial_margin: im,
            maintenance_margin: mm,
            ..pos
        };
        let snap = AccountSnapshot::new(1_000_000_000_000, mm - 1, mm - 1, im, mm);
        let book = OneSideBook {
            levels: [LiquidityLevel {
                price_ticks: 1_000_000_006,
                qty_lots: 3_000_000,
            }],
        };
        let mut scratch = LiquidationScratch::default();
        // Warm general closeout buffers via CloseoutTarget::Flat (never touches euclid_frames_buf
        // or euclid_queries_buf), keeping the Euclid buffers cold from `LiquidationScratch::default()`.
        let warm_cfg = CloseoutConfig {
            policy: CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Flat,
            },
            reference_mode: ReferencePriceMode::Index,
            max_slippage_num: 5,
            max_slippage_den: 100,
            max_levels: 4,
            taker_fee_num: 27,
            taker_fee_den: 10_000,
            max_search_evals: 1_000,
            allow_non_monotone_fallback: true,
            tif: CloseTimeInForce::Ioc,
        };
        let _ = plan_closeout_with_scratch(
            1,
            7,
            1,
            0,
            &snap,
            None,
            &[pos],
            &[],
            &warm_cfg,
            &model,
            &book,
            &mut scratch,
        )
        .unwrap();

        let euclid_cfg = CloseoutConfig {
            policy: CloseoutPolicy::SteppedBookSweep {
                ordering: CloseoutOrdering::LargestMaintenance,
                target: CloseoutTarget::Maintenance,
            },
            ..warm_cfg
        };
        let plan = assert_zero_allocs("cold LiquidationScratch::default() Euclid", || {
            plan_closeout_with_scratch(
                2,
                7,
                1,
                0,
                &snap,
                None,
                &[pos],
                &[],
                &euclid_cfg,
                &model,
                &book,
                &mut scratch,
            )
            .unwrap()
        });
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
        assert!(matches!(
            scratch.intents_buf.first(),
            Some(LiquidationIntent::SubmitCloseOrder {
                qty_lots: 142_860,
                ..
            })
        ));

        // Also verify cold `LiquidationScratch::default()` on #115 S5 2/33 borrow span-doubling.
        let s5_model = PerPositionLinearModel::new(
            [],
            LinearInstrumentRates {
                im_rate_num: 4,
                mm_rate_num: 2,
                rate_den: 33,
            },
        )
        .unwrap();
        let s5_pos = PositionSnapshot {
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
        let (s5_im, s5_mm) = s5_model.position_margin(&s5_pos).unwrap();
        let s5_pos = PositionSnapshot {
            initial_margin: s5_im,
            maintenance_margin: s5_mm,
            ..s5_pos
        };
        let s5_snap = AccountSnapshot::new(10_000_000_000_000, s5_mm - 1, s5_mm - 1, s5_im, s5_mm);
        let s5_book = OneSideBook {
            levels: [LiquidityLevel {
                price_ticks: 1_263_673_316_502,
                qty_lots: 37_211_951_833,
            }],
        };
        let mut s5_scratch = LiquidationScratch::default();
        let s5_warm_cfg = CloseoutConfig {
            taker_fee_num: 2,
            taker_fee_den: 33,
            ..warm_cfg
        };
        let _ = plan_closeout_with_scratch(
            3,
            7,
            1,
            0,
            &s5_snap,
            None,
            &[s5_pos],
            &[],
            &s5_warm_cfg,
            &s5_model,
            &s5_book,
            &mut s5_scratch,
        )
        .unwrap();
        let s5_euclid_cfg = CloseoutConfig {
            taker_fee_num: 2,
            taker_fee_den: 33,
            ..euclid_cfg
        };
        let s5_plan = assert_zero_allocs(
            "cold LiquidationScratch::default() #115 borrow span-doubling",
            || {
                plan_closeout_with_scratch(
                    4,
                    7,
                    1,
                    0,
                    &s5_snap,
                    None,
                    &[s5_pos],
                    &[],
                    &s5_euclid_cfg,
                    &s5_model,
                    &s5_book,
                    &mut s5_scratch,
                )
                .unwrap()
            },
        );
        assert_eq!(s5_plan.outcome, CloseoutOutcome::TargetMet);
        assert!(matches!(
            s5_scratch.intents_buf.first(),
            Some(LiquidationIntent::SubmitCloseOrder {
                qty_lots: 230_532,
                ..
            })
        ));

        // Verify cold `LiquidationScratch::default()` on R13-1 (A-8431 z-lift),
        // R13-2 (P8 77/1e4 gap=2 chunked exact y-lift > 256), and R13-3 (LAS 6/7 adverse sell).
        let run_cold_check = |label: &'static str,
                              rates: LinearInstrumentRates,
                              pos: PositionSnapshot,
                              gap: i128,
                              book_px: u128,
                              book_qty: u64,
                              is_sell: bool,
                              expected_lots: u64| {
            struct SingleBook {
                is_sell: bool,
                levels: [LiquidityLevel; 1],
            }
            impl BookLiquidityView for SingleBook {
                fn opposite_levels(
                    &self,
                    _instrument_id: u64,
                    is_sell_close: bool,
                ) -> &[LiquidityLevel] {
                    if is_sell_close == self.is_sell {
                        &self.levels
                    } else {
                        &[]
                    }
                }
            }
            let model = PerPositionLinearModel::new([], rates).unwrap();
            let (im, mm) = model.position_margin(&pos).unwrap();
            let pos = PositionSnapshot {
                initial_margin: im,
                maintenance_margin: mm,
                ..pos
            };
            let snap = AccountSnapshot::new(10_000_000_000_000, mm - gap, mm - gap, im, mm);
            let book = SingleBook {
                is_sell,
                levels: [LiquidityLevel {
                    price_ticks: book_px,
                    qty_lots: book_qty,
                }],
            };
            let mut sc = LiquidationScratch::default();
            let w_cfg = CloseoutConfig {
                taker_fee_num: i128::from(rates.mm_rate_num),
                taker_fee_den: i128::from(rates.rate_den),
                ..warm_cfg
            };
            let _ = plan_closeout_with_scratch(
                10,
                7,
                1,
                0,
                &snap,
                None,
                &[pos],
                &[],
                &w_cfg,
                &model,
                &book,
                &mut sc,
            )
            .unwrap();
            let e_cfg = CloseoutConfig {
                taker_fee_num: i128::from(rates.mm_rate_num),
                taker_fee_den: i128::from(rates.rate_den),
                ..euclid_cfg
            };
            let pl = assert_zero_allocs(label, || {
                plan_closeout_with_scratch(
                    11,
                    7,
                    1,
                    0,
                    &snap,
                    None,
                    &[pos],
                    &[],
                    &e_cfg,
                    &model,
                    &book,
                    &mut sc,
                )
                .unwrap()
            });
            assert_eq!(pl.outcome, CloseoutOutcome::TargetMet);
            assert!(matches!(
                sc.intents_buf.first(),
                Some(LiquidationIntent::SubmitCloseOrder { qty_lots, .. }) if *qty_lots == expected_lots
            ));
        };

        run_cold_check(
            "cold LiquidationScratch::default() #119 R13-1 A-8431 z-lift",
            LinearInstrumentRates {
                im_rate_num: 14,
                mm_rate_num: 7,
                rate_den: 300,
            },
            PositionSnapshot {
                instrument_id: 1,
                quantity_lots: 17_293,
                mark_price_ticks: 21_420_001,
                index_price_ticks: 21_420_001,
                tick_size: 1,
                contract_num: 1,
                contract_den: 30_000,
                lot_size: 7,
                initial_margin: 0,
                maintenance_margin: 0,
                estimated_cash_release_per_lot: 0,
                delta_notional: 0,
                estimated_slippage_bps: 0,
            },
            1,
            21_420_004,
            17_293,
            true,
            1_432,
        );
        run_cold_check(
            "cold LiquidationScratch::default() #107 R13-2 P8 77/1e4 chunked y-lift",
            LinearInstrumentRates {
                im_rate_num: 154,
                mm_rate_num: 77,
                rate_den: 10_000,
            },
            PositionSnapshot {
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
            },
            2,
            1_000_000_006,
            3_000_000,
            false,
            1_998_577,
        );
        run_cold_check(
            "cold LiquidationScratch::default() #120 R13-3 LAS 6/7 adverse sell",
            LinearInstrumentRates {
                im_rate_num: 12,
                mm_rate_num: 6,
                rate_den: 7,
            },
            PositionSnapshot {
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
            },
            1,
            963_550_374_866,
            1_269_423_061,
            true,
            364_848_772,
        );
        run_cold_check(
            "cold LiquidationScratch::default() #122 R14-1 Q7-2599 cost-aware z-lift",
            LinearInstrumentRates {
                im_rate_num: 54,
                mm_rate_num: 27,
                rate_den: 10_000,
            },
            PositionSnapshot {
                instrument_id: 1,
                quantity_lots: 4_183,
                mark_price_ticks: 1_565,
                index_price_ticks: 1_565,
                tick_size: 1,
                contract_num: 1,
                contract_den: 10_007,
                lot_size: 3,
                initial_margin: 0,
                maintenance_margin: 0,
                estimated_cash_release_per_lot: 0,
                delta_notional: 0,
                estimated_slippage_bps: 0,
            },
            1,
            1_567,
            4_183,
            true,
            1_815,
        );
        run_cold_check(
            "cold LiquidationScratch::default() #122 R14-1 Q9 it=183 cost-aware z-lift",
            LinearInstrumentRates {
                im_rate_num: 154,
                mm_rate_num: 77,
                rate_den: 1_000_000,
            },
            PositionSnapshot {
                instrument_id: 1,
                quantity_lots: 28_610,
                mark_price_ticks: 547,
                index_price_ticks: 547,
                tick_size: 1,
                contract_num: 3,
                contract_den: 10_007,
                lot_size: 1,
                initial_margin: 0,
                maintenance_margin: 0,
                estimated_cash_release_per_lot: 0,
                delta_notional: 0,
                estimated_slippage_bps: 0,
            },
            14,
            550,
            28_610,
            true,
            16_679,
        );
    }

    fn check_ffi_hot_paths() {
        use core::mem::size_of;
        use liquidation_ffi::*;

        let defaults = liq_linear_instrument_rates_t {
            im_rate_num: liq_i128_t { lo: 10, hi: 0 },
            mm_rate_num: liq_i128_t { lo: 5, hi: 0 },
            rate_den: liq_i128_t { lo: 100, hi: 0 },
        };
        let mut model: *mut liq_linear_model_t = core::ptr::null_mut();
        assert_eq!(
            unsafe { liq_linear_model_create(core::ptr::null(), 0, &defaults, &mut model) },
            LIQ_STATUS_OK
        );

        let mut scratch: *mut liq_scratch_t = core::ptr::null_mut();
        assert_eq!(
            unsafe { liq_scratch_create(8, 64, 64, &mut scratch) },
            LIQ_STATUS_OK
        );

        let snap = liq_account_snapshot_t {
            struct_size: size_of::<liq_account_snapshot_t>() as u32,
            marks_known: 1,
            _pad0: [0; 3],
            cash: liq_i128_t { lo: 100, hi: 0 },
            equity: liq_i128_t { lo: 70, hi: 0 },
            collateral: liq_i128_t { lo: 70, hi: 0 },
            initial_margin: liq_i128_t { lo: 200, hi: 0 },
            maintenance_margin: liq_i128_t { lo: 100, hi: 0 },
        };
        let pos = liq_position_snapshot_t {
            instrument_id: 1,
            quantity_lots: 20,
            lot_size: 1,
            estimated_slippage_bps: 10,
            _pad0: 0,
            mark_price_ticks: liq_u128_t { lo: 100, hi: 0 },
            index_price_ticks: liq_u128_t { lo: 100, hi: 0 },
            tick_size: liq_u128_t { lo: 1, hi: 0 },
            contract_num: liq_i128_t { lo: 1, hi: 0 },
            contract_den: liq_i128_t { lo: 1, hi: 0 },
            initial_margin: liq_i128_t { lo: 200, hi: 0 },
            maintenance_margin: liq_i128_t { lo: 100, hi: 0 },
            estimated_cash_release_per_lot: liq_i128_t { lo: 0, hi: 0 },
            delta_notional: liq_i128_t { lo: 2000, hi: 0 },
        };
        let cfg = liq_closeout_config_t {
            struct_size: size_of::<liq_closeout_config_t>() as u32,
            policy_kind: liq_closeout_policy_kind_t::LIQ_CLOSEOUT_POLICY_STEPPED_BOOK_SWEEP as u32,
            ordering: liq_closeout_ordering_t::LIQ_CLOSEOUT_ORDER_LARGEST_MAINTENANCE as u32,
            target: liq_closeout_target_t::LIQ_CLOSEOUT_TARGET_MAINTENANCE as u32,
            non_monotone_grid_steps: 0,
            reference_mode: liq_reference_price_mode_t::LIQ_REF_PRICE_INDEX as u32,
            max_search_evals: 32,
            tif: liq_close_tif_t::LIQ_CLOSE_TIF_IOC as u32,
            allow_non_monotone_fallback: 0,
            _pad0: [0; 7],
            max_levels: 4,
            auction_id: 0,
            duration_ns: 0,
            backstop_pool_id: 0,
            reserve_price_ticks: liq_u128_t { lo: 0, hi: 0 },
            max_slippage_num: liq_u128_t { lo: 5, hi: 0 },
            max_slippage_den: liq_u128_t { lo: 100, hi: 0 },
            taker_fee_num: liq_i128_t { lo: 1, hi: 0 },
            taker_fee_den: liq_i128_t { lo: 1000, hi: 0 },
        };
        let bids = [
            liq_liquidity_level_t {
                price_ticks: liq_u128_t { lo: 100, hi: 0 },
                qty_lots: 10,
            },
            liq_liquidity_level_t {
                price_ticks: liq_u128_t { lo: 98, hi: 0 },
                qty_lots: 20,
            },
        ];
        let book_instrs = [liq_book_instrument_t {
            instrument_id: 1,
            bids: bids.as_ptr(),
            bids_len: bids.len(),
            asks: core::ptr::null(),
            asks_len: 0,
        }];
        let book = liq_book_snapshot_t {
            struct_size: size_of::<liq_book_snapshot_t>() as u32,
            _pad0: 0,
            instruments: book_instrs.as_ptr(),
            instruments_len: book_instrs.len(),
        };

        let mut intents = [liq_intent_t::default(); 32];
        let mut intents_len: usize = 0;
        let mut cplan = liq_closeout_plan_t {
            struct_size: size_of::<liq_closeout_plan_t>() as u32,
            ..liq_closeout_plan_t::default()
        };
        let due = [3_u64, 1, 2];
        let mut due_out = [0_u64; 8];
        let mut due_len: usize = 0;
        let mut bplan = liq_batch_plan_t {
            struct_size: size_of::<liq_batch_plan_t>() as u32,
            ..liq_batch_plan_t::default()
        };

        let adl_cands: Vec<liq_adl_candidate_t> = (1..=32_u64)
            .map(|id| liq_adl_candidate_t {
                account_id: id + 10,
                position_lots: -5,
                in_liquidation: 0,
                _pad0: [0; 7],
                mark_value_quanta: liq_i128_t { lo: 500, hi: 0 },
                basis_quanta: liq_i128_t { lo: 450, hi: 0 },
                upnl_quanta: liq_i128_t { lo: 200, hi: 0 },
                collateral_quanta: liq_i128_t { lo: 1000, hi: 0 },
                equity_quanta: liq_i128_t { lo: 1000, hi: 0 },
                margin_quanta: liq_i128_t { lo: 100, hi: 0 },
                shortfall_x_quanta: liq_i128_t { lo: 0, hi: 0 },
            })
            .collect();
        let adl_instrs = [liq_adl_instrument_input_t {
            instrument_id: 1,
            bankrupt_qty_lots: 20,
            lot_size: 1,
            is_option: 0,
            _pad0: [0; 7],
            mark_price_ticks: liq_u128_t { lo: 100, hi: 0 },
            contract_num: liq_i128_t { lo: 1, hi: 0 },
            contract_den: liq_i128_t { lo: 1, hi: 0 },
            candidates: adl_cands.as_ptr(),
            candidates_len: adl_cands.len(),
        }];
        let adl_pol = liq_adl_policy_t {
            struct_size: size_of::<liq_adl_policy_t>() as u32,
            kind: liq_adl_policy_kind_t::LIQ_ADL_POLICY_ADR0014 as u32,
            leftover_policy: 0,
            _pad0: 0,
            max_shift_num: liq_i128_t { lo: 1, hi: 0 },
            max_shift_den: liq_i128_t { lo: 2, hi: 0 },
        };
        let mut adl_plan = liq_adl_plan_t {
            struct_size: size_of::<liq_adl_plan_t>() as u32,
            ..liq_adl_plan_t::default()
        };

        // Warm-up passes outside allocation counting.
        assert_eq!(
            unsafe {
                liq_plan_batch(
                    scratch,
                    due.as_ptr(),
                    due.len(),
                    1,
                    intents.as_mut_ptr(),
                    intents.len(),
                    &mut intents_len,
                    due_out.as_mut_ptr(),
                    due_out.len(),
                    &mut due_len,
                    &mut bplan,
                )
            },
            LIQ_STATUS_OK
        );
        assert_eq!(
            unsafe {
                liq_plan_closeout(
                    scratch,
                    1,
                    1,
                    1,
                    0,
                    &snap,
                    0,
                    0,
                    &pos,
                    1,
                    core::ptr::null(),
                    0,
                    &cfg,
                    model,
                    &book,
                    intents.as_mut_ptr(),
                    intents.len(),
                    &mut intents_len,
                    &mut cplan,
                )
            },
            LIQ_STATUS_OK
        );
        assert_eq!(
            unsafe {
                liq_plan_adl(
                    scratch,
                    2,
                    1,
                    2,
                    0,
                    core::ptr::null(),
                    0,
                    liq_i128_t { lo: 100, hi: 0 },
                    adl_instrs.as_ptr(),
                    adl_instrs.len(),
                    &adl_pol,
                    intents.as_mut_ptr(),
                    intents.len(),
                    &mut intents_len,
                    &mut adl_plan,
                )
            },
            LIQ_STATUS_OK
        );

        let mut meta = liq_plan_meta_t {
            struct_size: size_of::<liq_plan_meta_t>() as u32,
            ..liq_plan_meta_t::default()
        };

        assert_zero_allocs("ffi_hot_paths", || unsafe {
            assert_eq!(
                liq_plan_batch(
                    scratch,
                    due.as_ptr(),
                    due.len(),
                    10,
                    intents.as_mut_ptr(),
                    intents.len(),
                    &mut intents_len,
                    due_out.as_mut_ptr(),
                    due_out.len(),
                    &mut due_len,
                    &mut bplan,
                ),
                LIQ_STATUS_OK
            );
            assert_eq!(
                liq_plan_closeout(
                    scratch,
                    3,
                    1,
                    3,
                    0,
                    &snap,
                    0,
                    0,
                    &pos,
                    1,
                    core::ptr::null(),
                    0,
                    &cfg,
                    model,
                    &book,
                    intents.as_mut_ptr(),
                    intents.len(),
                    &mut intents_len,
                    &mut cplan,
                ),
                LIQ_STATUS_OK
            );
            assert_eq!(
                liq_scratch_copy_intents(
                    scratch,
                    cplan.result_gen,
                    intents.as_mut_ptr(),
                    intents.len(),
                    &mut intents_len,
                    &mut meta,
                ),
                LIQ_STATUS_OK
            );
            assert_eq!(
                liq_plan_adl(
                    scratch,
                    4,
                    1,
                    4,
                    0,
                    core::ptr::null(),
                    0,
                    liq_i128_t { lo: 100, hi: 0 },
                    adl_instrs.as_ptr(),
                    adl_instrs.len(),
                    &adl_pol,
                    intents.as_mut_ptr(),
                    intents.len(),
                    &mut intents_len,
                    &mut adl_plan,
                ),
                LIQ_STATUS_OK
            );
        });

        unsafe {
            liq_scratch_destroy(scratch);
            liq_linear_model_destroy(model);
        }
    }

    #[test]
    fn native_hot_paths_perform_zero_heap_allocations() {
        check_native_hot_paths();
        check_multi_position_closeout_policies();
        check_generic_prorata_adl();
        check_socialized_loss_and_ccp_waterfall();
        check_insurance_fund_warm_operations();
        check_pure_helpers_and_option_bisection();
        check_cold_default_scratch_euclid_zero_allocs();
        check_ffi_hot_paths();
    }
}
