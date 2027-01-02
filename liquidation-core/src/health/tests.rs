use super::*;
use crate::types::{
    AccountHealth, AccountSnapshot, CloseoutTarget, LiquidationError, LiquidationPhase, TimestampNs,
};

#[test]
fn health_and_tracker_basic_transitions() {
    let healthy = AccountSnapshot::new(1_000, 1_000, 1_000, 200, 100);
    assert_eq!(assess_health(&healthy, None), AccountHealth::Healthy);

    let mut stale = healthy;
    stale.marks_known = false;
    assert_eq!(assess_health(&stale, None), AccountHealth::ReduceOnly);
    assert_eq!(
        assess_health(&stale, Some(AccountHealth::Bankrupt)),
        AccountHealth::Bankrupt
    );

    let mut tracker = LiquidationStateTracker::new(MarginCallConfig {
        grace_duration_ns: Some(1_000),
        cure_target: CloseoutTarget::Maintenance,
        hard_mm_bps: Some(5_000),
    });
    let breach = AccountSnapshot::new(500, 500, 80, 200, 100);
    assert_eq!(
        tracker.on_snapshot(&breach, TimestampNs(100)).unwrap(),
        LiquidationPhase::MarginCall {
            since: TimestampNs(100),
            deadline: TimestampNs(1_100),
        }
    );
    assert_eq!(
        tracker.on_snapshot(&breach, TimestampNs(1_100)).unwrap(),
        LiquidationPhase::Active
    );
    assert_eq!(compute_insurance_draw(500, 200).drawn, 200);
}

#[test]
fn margin_call_config_validate_checks_hard_mm_bps() {
    let config = |hard_mm_bps| MarginCallConfig {
        hard_mm_bps,
        ..MarginCallConfig::default()
    };
    for valid in [None, Some(0), Some(10_000)] {
        assert_eq!(config(valid).validate(), Ok(()));
    }
    assert!(matches!(
        config(Some(10_001)).validate(),
        Err(LiquidationError::InvalidParameters(_))
    ));
}
