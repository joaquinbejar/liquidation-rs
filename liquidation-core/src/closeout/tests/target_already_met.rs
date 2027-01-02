use super::super::*;
use crate::traits::{LinearInstrumentRates, LiquidityLevel, PerPositionLinearModel};

const COLLATERAL_ASSET: u64 = 9;

struct BidBook([LiquidityLevel; 1]);

impl BookLiquidityView for BidBook {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if is_sell_close { &self.0 } else { &[] }
    }
}

/// Ten lots at 100: the model requires IM 200 and MM 100.
fn long_position() -> PositionSnapshot {
    PositionSnapshot {
        instrument_id: 1,
        quantity_lots: 10,
        mark_price_ticks: 100,
        index_price_ticks: 100,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: 200,
        maintenance_margin: 100,
        estimated_cash_release_per_lot: 0,
        delta_notional: 1_000,
        estimated_slippage_bps: 0,
    }
}

fn collateral_asset(available_lots: u64) -> CollateralPriority {
    CollateralPriority {
        asset_id: COLLATERAL_ASSET,
        available_lots,
        min_lot: 1,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        index_price_ticks: 100,
        mark_price_ticks: 100,
        tick_size: 1,
        credited_collateral_per_lot: 0,
        max_slippage_num: 50,
        max_slippage_den: 1_000,
        reference_mode: ReferencePriceMode::Index,
    }
}

fn plan(
    policy: CloseoutPolicy,
    phase: LiquidationPhase,
    snapshot: &AccountSnapshot,
    positions: &[PositionSnapshot],
    priorities: &[CollateralPriority],
) -> (CloseoutPlan, Vec<LiquidationIntent>) {
    let model = PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 20,
            mm_rate_num: 10,
            rate_den: 100,
        },
    )
    .unwrap();
    let book = BidBook([LiquidityLevel {
        price_ticks: 100,
        qty_lots: 1_000,
    }]);
    let config = CloseoutConfig {
        policy,
        reference_mode: ReferencePriceMode::Index,
        max_slippage_num: 50,
        max_slippage_den: 1_000,
        max_levels: 4,
        taker_fee_num: 0,
        taker_fee_den: 1,
        max_search_evals: 64,
        allow_non_monotone_fallback: true,
        tif: CloseTimeInForce::Ioc,
    };
    let mut scratch = LiquidationScratch::default();
    let plan = plan_closeout_for_phase_with_scratch(
        1,
        42,
        7,
        0,
        snapshot,
        None,
        phase,
        positions,
        priorities,
        &config,
        &model,
        &book,
        &mut scratch,
    )
    .unwrap();
    (plan, scratch.intents_buf)
}

fn stepped(target: CloseoutTarget) -> CloseoutPolicy {
    CloseoutPolicy::SteppedBookSweep {
        ordering: CloseoutOrdering::LargestMaintenance,
        target,
    }
}

fn pro_rata(target: CloseoutTarget) -> CloseoutPolicy {
    CloseoutPolicy::ProRataPortfolio {
        target,
        non_monotone_grid_steps: 16,
    }
}

/// Plans without priorities and with a 0-lot asset, and requires the same `TargetMet` plan with no
/// intents from both.
fn assert_met_without_intents(
    policy: CloseoutPolicy,
    phase: LiquidationPhase,
    snapshot: &AccountSnapshot,
) {
    let positions = [long_position()];
    let without_asset = plan(policy, phase, snapshot, &positions, &[]);
    let with_empty_asset = plan(policy, phase, snapshot, &positions, &[collateral_asset(0)]);

    assert_eq!(without_asset, with_empty_asset, "{policy:?}");
    let (plan, intents) = without_asset;
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "{policy:?}");
    assert_eq!(plan.intents_count, 0, "{policy:?}");
    assert!(intents.is_empty(), "{policy:?}");
    assert_eq!(plan.projected_cash, snapshot.cash);
    assert_eq!(plan.projected_collateral, snapshot.collateral);
    assert_eq!(plan.projected_deficit, (-snapshot.equity).max(0));
    assert_eq!(plan.projected_remaining_positions, 1);
    assert_eq!(plan.evals_used, 0);
}

fn maintenance_policies() -> [CloseoutPolicy; 4] {
    [
        stepped(CloseoutTarget::Maintenance),
        pro_rata(CloseoutTarget::Maintenance),
        CloseoutPolicy::StartDutchAuction {
            auction_id: 1,
            reserve_price_ticks: 100,
            duration_ns: 10,
        },
        CloseoutPolicy::TransferToBackstop {
            backstop_pool_id: 2,
        },
    ]
}

#[test]
fn negative_equity_with_covered_model_margin_emits_no_intents() {
    let snapshot = AccountSnapshot::new(0, -1, 150, 200, 100);
    for policy in maintenance_policies() {
        for phase in [LiquidationPhase::Inactive, LiquidationPhase::Active] {
            assert_met_without_intents(policy, phase, &snapshot);
        }
    }
}

#[test]
fn snapshot_maintenance_above_model_maintenance_emits_no_intents() {
    let snapshot = AccountSnapshot::new(0, 100, 100, 200, 101);
    for policy in maintenance_policies() {
        for phase in [LiquidationPhase::Inactive, LiquidationPhase::Active] {
            assert_met_without_intents(policy, phase, &snapshot);
        }
    }
}

#[test]
fn initial_target_covered_by_model_margin_emits_no_intents() {
    let snapshot = AccountSnapshot::new(0, -1, 200, 200, 100);
    for policy in [
        stepped(CloseoutTarget::Initial),
        pro_rata(CloseoutTarget::Initial),
    ] {
        assert_met_without_intents(policy, LiquidationPhase::Active, &snapshot);
    }
}

#[test]
fn unmet_maintenance_plan_ignores_an_asset_with_no_lots() {
    let snapshot = AccountSnapshot::new(0, 99, 99, 200, 100);
    for policy in maintenance_policies() {
        let positions = [long_position()];
        let phase = LiquidationPhase::Active;
        let without_asset = plan(policy, phase, &snapshot, &positions, &[]);
        let with_empty_asset = plan(policy, phase, &snapshot, &positions, &[collateral_asset(0)]);
        assert_eq!(without_asset, with_empty_asset, "{policy:?}");
        assert_eq!(without_asset.0.intents_count, 1, "{policy:?}");
    }
}

#[test]
fn flat_target_closes_open_positions_when_margin_is_covered() {
    let snapshot = AccountSnapshot::new(0, -1, 150, 200, 100);
    for policy in [
        stepped(CloseoutTarget::Flat),
        pro_rata(CloseoutTarget::Flat),
        CloseoutPolicy::FullFlatten,
    ] {
        let positions = [long_position()];
        let phase = LiquidationPhase::Active;
        let without_asset = plan(policy, phase, &snapshot, &positions, &[]);
        let with_empty_asset = plan(policy, phase, &snapshot, &positions, &[collateral_asset(0)]);
        assert_eq!(without_asset, with_empty_asset, "{policy:?}");
        let (plan, intents) = without_asset;
        assert_eq!(plan.outcome, CloseoutOutcome::TargetMet, "{policy:?}");
        assert_eq!(plan.projected_remaining_positions, 0, "{policy:?}");
        assert!(
            matches!(
                intents[..],
                [LiquidationIntent::SubmitCloseOrder { qty_lots: 10, .. }]
            ),
            "{policy:?}"
        );
    }
}

#[test]
fn flat_target_without_positions_still_sells_collateral_for_a_cash_deficit() {
    let snapshot = AccountSnapshot::new(-150, -150, 0, 0, 0);
    let (plan, intents) = plan(
        CloseoutPolicy::FullFlatten,
        LiquidationPhase::Active,
        &snapshot,
        &[],
        &[collateral_asset(5)],
    );
    assert_eq!(plan.outcome, CloseoutOutcome::TargetMet);
    assert_eq!(plan.projected_cash, 50);
    assert!(matches!(
        intents[..],
        [LiquidationIntent::SubmitSpotCollateralSale { .. }]
    ));
}
