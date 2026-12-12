use super::sim::{ConsumeDepthContext, consume_depth, replenish_level};
use super::types::DepthCursor;

fn eager_step(initial_qty: f64, mut remaining_qty: f64, rho: f64, steps: u32) -> f64 {
    if rho == 0.0 {
        return remaining_qty;
    }
    for _ in 0..steps {
        let consumed = initial_qty - remaining_qty;
        if consumed > 0.0 {
            remaining_qty += rho * consumed;
        }
    }
    remaining_qty
}

#[test]
fn lazy_replenish_level_handles_rho_zero_partial_full_and_ulp_ties() {
    // 1. rho = 0.0 leaves remaining_qty and last_round untouched.
    let mut lvl_zero = DepthCursor {
        price: 100.0,
        initial_qty: 100.0,
        remaining_qty: 25.0,
        last_round: 0,
    };
    replenish_level(&mut lvl_zero, 0.0, 10);
    assert_eq!(lvl_zero.remaining_qty.to_bits(), 25.0_f64.to_bits());
    assert_eq!(lvl_zero.last_round, 0);

    // 2. Partial rho (0.25, 0.5) across delta = 1, 2, 1000.
    for rho in [0.25_f64, 0.5_f64] {
        for delta in [1_u32, 2_u32] {
            let mut lvl = DepthCursor {
                price: 100.0,
                initial_qty: 100.0,
                remaining_qty: 20.0,
                last_round: 5,
            };
            replenish_level(&mut lvl, rho, 5 + delta);
            let expected = eager_step(100.0, 20.0, rho, delta);
            assert_eq!(
                lvl.remaining_qty.to_bits(),
                expected.to_bits(),
                "rho={rho} delta={delta} must be bit-identical to eager steps"
            );
            assert_eq!(lvl.last_round, 5 + delta);

            // Calling again in the same round is idempotent.
            replenish_level(&mut lvl, rho, 5 + delta);
            assert_eq!(lvl.remaining_qty.to_bits(), expected.to_bits());
        }

        // delta = 1000 (> 32) uses closed-form libm::pow decay and stays within 1e-12 relative error.
        let mut lvl_far = DepthCursor {
            price: 100.0,
            initial_qty: 100.0,
            remaining_qty: 12.5,
            last_round: 3,
        };
        replenish_level(&mut lvl_far, rho, 1003);
        let eager_far = eager_step(100.0, 12.5, rho, 1000);
        let rel_err = (lvl_far.remaining_qty - eager_far).abs() / eager_far.abs().max(1.0);
        assert!(
            rel_err <= 1.0e-12,
            "rho={rho} delta=1000 rel_err={rel_err} exceeded 1e-12"
        );
        assert!(lvl_far.remaining_qty >= 0.0 && lvl_far.remaining_qty <= lvl_far.initial_qty);
        assert_eq!(lvl_far.last_round, 1003);
    }

    // 3. rho = 1.0 across delta = 1, 2, 1000.
    let mut full_one = DepthCursor {
        price: 100.0,
        initial_qty: 10.0,
        remaining_qty: 2.5,
        last_round: 0,
    };
    replenish_level(&mut full_one, 1.0, 1);
    assert_eq!(full_one.remaining_qty.to_bits(), 10.0_f64.to_bits());
    assert_eq!(full_one.last_round, 1);

    for delta in [2_u32, 1000_u32] {
        let mut full_multi = DepthCursor {
            price: 100.0,
            initial_qty: 10.0,
            remaining_qty: 0.0,
            last_round: 4,
        };
        replenish_level(&mut full_multi, 1.0, 4 + delta);
        assert_eq!(
            full_multi.remaining_qty.to_bits(),
            full_multi.initial_qty.to_bits()
        );
        assert_eq!(full_multi.last_round, 4 + delta);
    }

    // 4. IEEE-754 1-ULP tie cases at rho = 1.0:
    // Case A: initial_qty = 1.0 + EPSILON, remaining_qty = EPSILON / 2.0
    // delta = 1: consumed = 1.0 (tie to even), remaining_qty = 1.0 (< initial_qty by 1 ULP).
    // Next delta = 1: remaining_qty = initial_qty.
    let mut tie_plus = DepthCursor {
        price: 100.0,
        initial_qty: 1.0 + f64::EPSILON,
        remaining_qty: f64::EPSILON / 2.0,
        last_round: 0,
    };
    replenish_level(&mut tie_plus, 1.0, 1);
    assert!(tie_plus.remaining_qty < tie_plus.initial_qty);
    assert_eq!(
        tie_plus.remaining_qty.to_bits(),
        eager_step(1.0 + f64::EPSILON, f64::EPSILON / 2.0, 1.0, 1).to_bits()
    );
    assert_eq!(tie_plus.last_round, 1);
    replenish_level(&mut tie_plus, 1.0, 2);
    assert_eq!(
        tie_plus.remaining_qty.to_bits(),
        tie_plus.initial_qty.to_bits()
    );
    assert_eq!(tie_plus.last_round, 2);

    // With delta = 2 or 1000 directly, rho = 1.0 restores initial_qty exactly.
    for delta in [2_u32, 1000_u32] {
        let mut tie_jump = DepthCursor {
            price: 100.0,
            initial_qty: 1.0 + f64::EPSILON,
            remaining_qty: f64::EPSILON / 2.0,
            last_round: 0,
        };
        replenish_level(&mut tie_jump, 1.0, delta);
        assert_eq!(
            tie_jump.remaining_qty.to_bits(),
            tie_jump.initial_qty.to_bits()
        );
        assert_eq!(tie_jump.last_round, delta);
    }

    // Case B: initial_qty = 1.0 - EPSILON / 2.0, remaining_qty = EPSILON / 4.0
    let mut tie_half = DepthCursor {
        price: 100.0,
        initial_qty: 1.0 - f64::EPSILON / 2.0,
        remaining_qty: f64::EPSILON / 4.0,
        last_round: 0,
    };
    replenish_level(&mut tie_half, 1.0, 1);
    assert!(tie_half.remaining_qty < tie_half.initial_qty);
    assert_eq!(
        tie_half.remaining_qty.to_bits(),
        eager_step(1.0 - f64::EPSILON / 2.0, f64::EPSILON / 4.0, 1.0, 1).to_bits()
    );
    replenish_level(&mut tie_half, 1.0, 2);
    assert_eq!(
        tie_half.remaining_qty.to_bits(),
        tie_half.initial_qty.to_bits()
    );

    // Case C: initial_qty = 1.0 - EPSILON, remaining_qty = EPSILON / 2.0
    let mut tie_minus = DepthCursor {
        price: 100.0,
        initial_qty: 1.0 - f64::EPSILON,
        remaining_qty: f64::EPSILON / 2.0,
        last_round: 0,
    };
    replenish_level(&mut tie_minus, 1.0, 1);
    assert_eq!(
        tie_minus.remaining_qty.to_bits(),
        tie_minus.initial_qty.to_bits()
    );
}

#[test]
fn consume_depth_lazy_replenish_only_touches_visited_prefix() {
    let mut levels = vec![
        DepthCursor {
            price: 100.0,
            initial_qty: 10.0,
            remaining_qty: 0.0,
            last_round: 0,
        },
        DepthCursor {
            price: 99.0,
            initial_qty: 10.0,
            remaining_qty: 2.0,
            last_round: 0,
        },
        DepthCursor {
            price: 98.0,
            initial_qty: 10.0,
            remaining_qty: 0.0,
            last_round: 0,
        },
    ];

    // Round 1: consume 1 unit -> only level 0 is visited & replenished (last_round=1).
    let mut cursor = 0_usize;
    let fallback_price = levels.last().map(|l| l.price);
    let ctx_r1 = ConsumeDepthContext {
        rho: 0.5,
        current_round: 1,
        mark_price: 100.0,
        fallback_price,
        max_unfilled_slippage_pct: 0.1,
        is_sell: true,
    };
    let (notional_r1, vwap_r1) = consume_depth(&mut levels, &mut cursor, 1.0, ctx_r1);
    assert_eq!(notional_r1, 100.0);
    assert_eq!(vwap_r1, 100.0);
    assert_eq!(cursor, 0);
    assert_eq!(levels[0].last_round, 1);
    assert_eq!(levels[0].remaining_qty, 4.0);
    // Untouched deep levels keep last_round = 0 until visited.
    assert_eq!(levels[1].last_round, 0);
    assert_eq!(levels[2].last_round, 0);

    // Same round (round 1): second fill of 3 units must NOT replenish level 0 again.
    let (notional_r1b, _) = consume_depth(&mut levels, &mut cursor, 3.0, ctx_r1);
    assert_eq!(notional_r1b, 300.0);
    assert_eq!(levels[0].remaining_qty, 1.0);
    assert_eq!(levels[1].last_round, 0);

    // Round 50 (delta = 50 on level 2): reset cursor, sweep past all levels.
    cursor = 0;
    let ctx_r50 = ConsumeDepthContext {
        rho: 0.5,
        current_round: 50,
        mark_price: 100.0,
        fallback_price,
        max_unfilled_slippage_pct: 0.1,
        is_sell: true,
    };
    let (notional_r50, _) = consume_depth(&mut levels, &mut cursor, 20.0, ctx_r50);
    assert!(notional_r50.is_finite());
    assert_eq!(levels[0].last_round, 50);
    assert_eq!(levels[1].last_round, 50);
    assert_eq!(levels[2].last_round, 50);
}
