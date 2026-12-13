//! End-to-end demonstration of Phase-1 batch cancellation, Stage-3 stepped book
//! sweep, phase-aware closeout to Initial/Flat targets, and full-flatten flows.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use liquidation_examples::{DemoOrderBook, sample_position, standard_linear_model};
use liquidation_rs::prelude::*;

fn main() -> Result<(), LiquidationError> {
    let model = standard_linear_model()?;
    let book = DemoOrderBook {
        bids: vec![
            LiquidityLevel {
                price_ticks: 100,
                qty_lots: 12,
            },
            LiquidityLevel {
                price_ticks: 98,
                qty_lots: 20,
            },
        ],
        asks: vec![LiquidityLevel {
            price_ticks: 101,
            qty_lots: 20,
        }],
    };
    let mut scratch = LiquidationScratch::with_capacity(8, 16, 8);

    // 1. Phase-1 deterministic batch cancellation.
    let due = [303_u64, 101, 202, 101];
    let queue = plan_batch_with_scratch(&due, 1, &mut scratch)?;
    assert_eq!(queue, &[101, 202, 303]);
    assert_eq!(scratch.intents_buf.len(), 3);

    // 2. Partial stepped closeout curing to Maintenance.
    let pos = sample_position(1, 20, 100);
    let snap = AccountSnapshot::new(100, 70, 70, 200, 100);
    let stepped_cfg = CloseoutConfig {
        policy: CloseoutPolicy::SteppedBookSweep {
            ordering: CloseoutOrdering::LargestMaintenance,
            target: CloseoutTarget::Maintenance,
        },
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 50,
        max_slippage_den: 1_000,
        max_levels: 10,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 64,
        allow_non_monotone_fallback: false,
        tif: CloseTimeInForce::Ioc,
    };

    let plan = plan_closeout_with_scratch(
        10,
        42,
        7,
        0,
        &snap,
        None,
        &[pos],
        &[],
        &stepped_cfg,
        &model,
        &book,
        &mut scratch,
    )?;
    plan.header.validate_confirmed_seq(7)?;
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan.intents_count, 1);
    assert_eq!(plan.projected_remaining_positions, 1);

    // 3. Phase-aware closeout continuing to Flat even after returning above MM.
    let healthy_open = AccountSnapshot::new(150, 150, 150, 200, 100);
    let flat_cfg = CloseoutConfig {
        policy: CloseoutPolicy::FullFlatten,
        ..stepped_cfg
    };
    let flat_plan = plan_closeout_for_phase_with_scratch(
        11,
        42,
        8,
        0,
        &healthy_open,
        Some(AccountHealth::ReduceOnly),
        LiquidationPhase::Active,
        &[pos],
        &[],
        &flat_cfg,
        &model,
        &book,
        &mut scratch,
    )?;
    assert_eq!(flat_plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(flat_plan.projected_remaining_positions, 0);

    println!("partial_and_full_closeout_flow: OK");
    Ok(())
}
