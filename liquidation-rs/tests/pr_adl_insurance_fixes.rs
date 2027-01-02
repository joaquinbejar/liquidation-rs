//! Regression tests for PR-L2 (`fix/adl-socialized-insurance`):
//! issues #9, #10, #12, #13, #17, and #19.

use std::cmp::Ordering;

use liquidation_rs::{
    AdlInstrumentInput, AdlPolicy, AdlRankingPolicy, Adr0014Ranking, CounterpartyCandidate,
    InsuranceFund, InsuranceFundConfig, LeftoverQuantaPolicy, LiquidationError, LiquidationIntent,
    LiquidationScratch, ProfitableAccount, SocializedResidualPolicy, ValidatedAdlCandidate,
    plan_adl_with_scratch, plan_socialized_loss,
};

fn cand(account_id: u64, position_lots: i64, mark_value: i128) -> CounterpartyCandidate {
    CounterpartyCandidate {
        account_id,
        position_lots,
        mark_value_quanta: mark_value,
        basis_quanta: mark_value,
        upnl_quanta: 1,
        collateral_quanta: 1_000,
        equity_quanta: 1_000,
        margin_quanta: 10,
        in_liquidation: false,
        shortfall_x_quanta: 0,
    }
}

fn adl_flows(scratch: &LiquidationScratch) -> Vec<(u64, i128, i128)> {
    scratch
        .intents_buf
        .iter()
        .filter_map(|i| match *i {
            LiquidationIntent::ExecuteAdlClose {
                counterparty,
                bankrupt_cash_quanta,
                counterparty_cash_quanta,
                ..
            } => Some((counterparty, bankrupt_cash_quanta, counterparty_cash_quanta)),
            _ => None,
        })
        .collect()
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
}

/// Issue #9 (`b7`): GenericProRata option clamp sets `own = 0, other = 0`, records the
/// delivered shift (`own - base`) on the match, and computes `actual_assigned` and
/// `remaining_uncovered` strictly from actually emitted flows.
#[test]
fn issue_9_generic_prorata_option_clamp_reports_accurate_uncovered() {
    let cp = [cand(2, 1, 100)];
    let inputs = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: -1,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: true,
        candidates: &cp,
    }];
    let mut scratch = LiquidationScratch::default();
    let plan = plan_adl_with_scratch(
        1,
        99,
        1,
        0,
        &[],
        150,
        &inputs,
        AdlPolicy::GenericProRata {
            max_shift_num: 2,
            max_shift_den: 1,
            leftover_policy: LeftoverQuantaPolicy::RemainUncovered,
        },
        &Adr0014Ranking,
        &mut scratch,
    )
    .unwrap();

    assert_eq!(adl_flows(&scratch), vec![(2, 0, 0)]);
    assert_eq!(plan.record.max_shift_clamped, Some(true));
    assert_eq!(scratch.adl_matches_buf[0].applied_shift, 100);
    assert_eq!(plan.record.actual_assigned, 100);
    assert_eq!(plan.record.remaining_uncovered, 50);
    assert_eq!(plan.record.expected_confirmed_residual, 50);
    assert_eq!(plan.record.ccp_top_up, 0);
    assert_eq!(plan.record.ccp_rounding_residual, 0);
}

/// Issue #9 + #12 combined: option clamp alongside `CcpAbsorbs` accounts for both
/// clamped close flows and emitted `CcpAdlTopUp` without masking the clamped shortfall.
#[test]
fn issue_9_and_12_option_clamp_with_ccp_absorbs_accounts_emitted_flows() {
    let cp = [cand(1, 1, 100), cand(2, 1, 100)];
    let inputs = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: -2,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: true,
        candidates: &cp,
    }];
    let mut scratch = LiquidationScratch::default();
    // Y = 251 over 2 equal option matches (100 each => N = 200).
    // floor_share = 125 each, leftover = 1 => CcpAbsorbs emits CcpAdlTopUp(1).
    // Option clamp caps each match's own cash flow at 0 (delivered shift = 100 each, 200 total).
    // Total covered = 200 + 1 = 201, so 50 remains uncovered!
    let plan = plan_adl_with_scratch(
        1,
        99,
        1,
        0,
        &[],
        251,
        &inputs,
        AdlPolicy::GenericProRata {
            max_shift_num: 2,
            max_shift_den: 1,
            leftover_policy: LeftoverQuantaPolicy::CcpAbsorbs,
        },
        &Adr0014Ranking,
        &mut scratch,
    )
    .unwrap();

    assert_eq!(plan.record.max_shift_clamped, Some(true));
    assert_eq!(plan.record.ccp_top_up, 1);
    assert_eq!(plan.record.ccp_rounding_residual, -1);
    assert_eq!(plan.record.actual_assigned, 200);
    assert_eq!(plan.record.remaining_uncovered, 50);
    assert_eq!(plan.record.expected_confirmed_residual, 50);
    assert_eq!(
        scratch.intents_buf.last(),
        Some(&LiquidationIntent::CcpAdlTopUp {
            intent_id: 3,
            bankrupt_account: 99,
            amount: 1,
        })
    );
}

/// Issue #10 (`b6`): `rounding_residual = y_cap - actual_collected`, structural excess
/// `y_deficit - y_cap` always stays in `remaining_uncovered`, and `summary.ccp_absorbed`
/// is emitted as [`LiquidationIntent::CcpSocializedResidual`] when all haircuts floor to `0`.
#[test]
fn issue_10_socialized_loss_ccp_absorbs_only_rounding_residual() {
    let mut next_id = 1_u64;
    let mut sort_buf = Vec::new();
    let mut intents = Vec::new();

    // Case 1: structural deficit exceeds total profit under CcpAbsorbs.
    let one = [ProfitableAccount {
        account_id: 1,
        profit_quanta: 100,
    }];
    let s = plan_socialized_loss(
        1_000_000,
        &one,
        SocializedResidualPolicy::CcpAbsorbs,
        &mut next_id,
        &mut sort_buf,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s.actual_collected, 100);
    assert_eq!(s.rounding_residual, 0);
    assert_eq!(s.ccp_absorbed, 0);
    assert_eq!(s.remaining_uncovered, 999_900);
    assert_eq!(s.intents_emitted, 1);
    assert_eq!(
        intents,
        vec![LiquidationIntent::ApplySocializedHaircut {
            intent_id: 1,
            account: 1,
            amount: 100,
            ccp_residual: 0,
        }]
    );

    // Case 2: empty winner set leaves the full deficit uncovered.
    intents.clear();
    let s0 = plan_socialized_loss(
        1_000_000,
        &[],
        SocializedResidualPolicy::CcpAbsorbs,
        &mut next_id,
        &mut sort_buf,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s0.actual_collected, 0);
    assert_eq!(s0.rounding_residual, 0);
    assert_eq!(s0.ccp_absorbed, 0);
    assert_eq!(s0.remaining_uncovered, 1_000_000);
    assert!(intents.is_empty());

    // Case 3: Y = 1 across two equal winners -> 0 haircut intents, emits CcpSocializedResidual(1).
    intents.clear();
    let two = [
        ProfitableAccount {
            account_id: 1,
            profit_quanta: 500,
        },
        ProfitableAccount {
            account_id: 2,
            profit_quanta: 500,
        },
    ];
    let expected_intent_id = next_id;
    let s1 = plan_socialized_loss(
        1,
        &two,
        SocializedResidualPolicy::CcpAbsorbs,
        &mut next_id,
        &mut sort_buf,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s1.actual_collected, 0);
    assert_eq!(s1.rounding_residual, 1);
    assert_eq!(s1.ccp_absorbed, 1);
    assert_eq!(s1.remaining_uncovered, 0);
    assert_eq!(s1.intents_emitted, 1);
    assert_eq!(next_id, expected_intent_id + 1);
    assert_eq!(
        intents,
        vec![LiquidationIntent::CcpSocializedResidual {
            intent_id: expected_intent_id,
            amount: 1,
        }]
    );

    // Case 4: structural excess + non-zero rounding residual combined under both policies.
    intents.clear();
    let three = [
        ProfitableAccount {
            account_id: 10,
            profit_quanta: 3,
        },
        ProfitableAccount {
            account_id: 20,
            profit_quanta: 3,
        },
        ProfitableAccount {
            account_id: 30,
            profit_quanta: 3,
        },
    ];
    // total_profit = 9, y_deficit = 20 -> y_cap = 9, structural = 11.
    // All 9 collected cleanly; test with unequal profits: 1, 2, 2 (total = 5), y = 10 -> cap=5.
    // Instead: profits 2, 3 (total = 5) wait -> floor(5*2/5)=2, floor(5*3/5)=3.
    // Use y_deficit = 4, total_profit = 6 (profits 2, 2, 2 -> floor(8/6)=1 each = 3, residual = 1).
    let equal_three = [
        ProfitableAccount {
            account_id: 10,
            profit_quanta: 2,
        },
        ProfitableAccount {
            account_id: 20,
            profit_quanta: 2,
        },
        ProfitableAccount {
            account_id: 30,
            profit_quanta: 2,
        },
    ];
    let s_ccp = plan_socialized_loss(
        4,
        &equal_three,
        SocializedResidualPolicy::CcpAbsorbs,
        &mut next_id,
        &mut sort_buf,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s_ccp.actual_collected, 3);
    assert_eq!(s_ccp.rounding_residual, 1);
    assert_eq!(s_ccp.ccp_absorbed, 1);
    assert_eq!(s_ccp.remaining_uncovered, 0);
    assert_eq!(s_ccp.intents_emitted, 3);
    assert!(matches!(
        intents[0],
        LiquidationIntent::ApplySocializedHaircut {
            ccp_residual: 1,
            ..
        }
    ));
    assert!(matches!(
        intents[1],
        LiquidationIntent::ApplySocializedHaircut {
            ccp_residual: 0,
            ..
        }
    ));

    // When y_deficit = 10 > total_profit = 6, y_cap = 6 -> floor(6*2/6) = 2 each = 6, rounding=0, uncovered=4.
    // For non-zero rounding AND structural uncovered: winner with 0 profit ignored, or winner profits
    // cannot have rounding when y_cap == total_profit because total_profit/total_profit == 1.
    // Verify RemainUncovered on the same equal_three with y = 4:
    intents.clear();
    let s_rem = plan_socialized_loss(
        4,
        &three,
        SocializedResidualPolicy::RemainUncovered,
        &mut next_id,
        &mut sort_buf,
        &mut intents,
    )
    .unwrap();
    assert_eq!(s_rem.actual_collected, 3);
    assert_eq!(s_rem.rounding_residual, 1);
    assert_eq!(s_rem.ccp_absorbed, 0);
    assert_eq!(s_rem.remaining_uncovered, 1);
}

/// Issue #12 (`b8`): `GenericProRata + CcpAbsorbs` emits `CcpAdlTopUp` and sets
/// `record.ccp_top_up = ccp_absorb` when `ccp_absorb > 0`, maintaining zero-sum.
#[test]
fn issue_12_generic_prorata_ccp_absorbs_emits_top_up_intent() {
    let cp = [cand(2, -5, 500), cand(1, -5, 500)];
    let inputs = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: 10,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &cp,
    }];
    let mut scratch = LiquidationScratch::default();
    let plan = plan_adl_with_scratch(
        1,
        99,
        1,
        0,
        &[],
        1,
        &inputs,
        AdlPolicy::GenericProRata {
            max_shift_num: 1,
            max_shift_den: 2,
            leftover_policy: LeftoverQuantaPolicy::CcpAbsorbs,
        },
        &Adr0014Ranking,
        &mut scratch,
    )
    .unwrap();

    assert_eq!(plan.intents_count, 3);
    assert_eq!(plan.record.ccp_top_up, 1);
    assert_eq!(plan.record.ccp_rounding_residual, -1);
    assert_eq!(plan.record.actual_assigned, 0);
    assert_eq!(plan.record.remaining_uncovered, 0);
    assert_eq!(plan.record.expected_confirmed_residual, 0);

    let mut sum_own = 0_i128;
    let mut sum_other = 0_i128;
    let mut top_up = 0_i128;
    for intent in &scratch.intents_buf {
        match *intent {
            LiquidationIntent::ExecuteAdlClose {
                bankrupt_cash_quanta,
                counterparty_cash_quanta,
                ..
            } => {
                sum_own += bankrupt_cash_quanta;
                sum_other += counterparty_cash_quanta;
            }
            LiquidationIntent::CcpAdlTopUp {
                bankrupt_account,
                amount,
                ..
            } => {
                assert_eq!(bankrupt_account, 99);
                top_up += amount;
            }
            _ => panic!("unexpected intent {intent:?}"),
        }
    }
    assert_eq!(sum_own, 1_000);
    assert_eq!(sum_other, -1_000);
    assert_eq!(top_up, 1);
    assert_eq!(
        sum_own + sum_other + top_up + plan.record.ccp_rounding_residual,
        0
    );
}

/// Issue #186: pins what `actual_assigned`, `remaining_uncovered` and `ccp_top_up` report
/// together under `GenericProRata` for every leftover policy, against the emitted flows.
/// `actual_assigned` is the shift delivered by the flows and excludes the top-up.
#[test]
fn issue_186_generic_prorata_record_excludes_ccp_top_up() {
    use LeftoverQuantaPolicy::{CcpAbsorbs, LargestRemainderByAccountId, RemainUncovered};

    // Three counterparties with mark value 100 each: N = 300 and Y' = 100, so every floored share
    // is 33 and 1 quantum is left over.
    let cp = [cand(1, -1, 100), cand(2, -1, 100), cand(3, -1, 100)];
    let inputs = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: 3,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &cp,
    }];
    let mut scratch = LiquidationScratch::default();

    // (y, max_shift, leftover policy, actual_assigned, remaining_uncovered, ccp_top_up)
    let cases = [
        // Y' == Y.
        (100, (1, 2), RemainUncovered, 99, 1, 0),
        (100, (1, 2), CcpAbsorbs, 99, 0, 1),
        (100, (1, 2), LargestRemainderByAccountId, 100, 0, 0),
        // Y' < Y: the top-up is still paid, and the per-counterparty cap of 33 blocks the
        // largest-remainder quantum.
        (150, (1, 3), RemainUncovered, 99, 51, 0),
        (150, (1, 3), CcpAbsorbs, 99, 50, 1),
        (150, (1, 3), LargestRemainderByAccountId, 99, 51, 0),
    ];
    for (y, (num, den), leftover_policy, assigned, uncovered, top_up) in cases {
        let record = plan_adl_with_scratch(
            1,
            99,
            1,
            0,
            &[],
            y,
            &inputs,
            AdlPolicy::GenericProRata {
                max_shift_num: num,
                max_shift_den: den,
                leftover_policy,
            },
            &Adr0014Ranking,
            &mut scratch,
        )
        .unwrap()
        .record;
        let ctx = format!("y={y}, leftover_policy={leftover_policy:?}");

        let delivered: i128 = adl_flows(&scratch).iter().map(|f| f.1 - 100).sum();
        assert_eq!(record.y_prime, 100, "{ctx}");
        assert_eq!(delivered, assigned, "{ctx}");
        assert_eq!(record.actual_assigned, assigned, "{ctx}");
        assert_eq!(record.remaining_uncovered, uncovered, "{ctx}");
        assert_eq!(record.ccp_top_up, top_up, "{ctx}");

        assert_eq!(
            record.actual_assigned + record.ccp_top_up + record.remaining_uncovered,
            y,
            "{ctx}"
        );
        assert_eq!(record.expected_confirmed_residual, uncovered, "{ctx}");
    }
}

/// Issue #186: under `Adr0014`, `actual_assigned` is the counterparty-side shift alone and never
/// includes `ccp_top_up`, while `remaining_uncovered` follows the bankrupt-side cash.
#[test]
fn issue_186_adr0014_record_excludes_ccp_top_up() {
    // Each lot is worth 7 / 2 = 3.5, with a rounded mark value of 4.
    let cp = [cand(1, -1, 4), cand(2, -1, 4), cand(3, -1, 4)];
    let mut scratch = LiquidationScratch::default();

    // (lots, y, bankrupt-side gain, actual_assigned, remaining_uncovered, ccp_top_up)
    let cases = [
        // N = 8: both sides of each flow round 3.9375 to 4, so nobody pays the shift and the CCP
        // tops up the whole quantum.
        (2, 1, 0, 0, 0, 1),
        // N = 12: each flow is 4.0833, the bankrupt side rounds up to 5 and the counterparty side
        // to 4. `Y` is covered with `actual_assigned == 0` and no top-up.
        (3, 2, 3, 0, 0, 0),
    ];
    for (lots, y, gain, assigned, uncovered, top_up) in cases {
        let inputs = [AdlInstrumentInput {
            instrument_id: 1,
            bankrupt_qty_lots: lots,
            mark_price_ticks: 7,
            lot_size: 1,
            contract_num: 1,
            contract_den: 2,
            is_option: false,
            candidates: &cp,
        }];
        let record = plan_adl_with_scratch(
            1,
            99,
            1,
            0,
            &[],
            y,
            &inputs,
            AdlPolicy::Adr0014 {
                max_shift_num: 1,
                max_shift_den: 2,
            },
            &Adr0014Ranking,
            &mut scratch,
        )
        .unwrap()
        .record;

        let flows = adl_flows(&scratch);
        let bankrupt_gain: i128 = flows.iter().map(|f| f.1 - 4).sum();
        let counterparty_shift: i128 = flows.iter().map(|f| -4 - f.2).sum();
        assert_eq!(record.y_prime, y, "y={y}");
        assert_eq!(bankrupt_gain, gain, "y={y}");
        assert_eq!(record.actual_assigned, counterparty_shift, "y={y}");
        assert_eq!(record.actual_assigned, assigned, "y={y}");
        assert_eq!(record.remaining_uncovered, uncovered, "y={y}");
        assert_eq!(record.ccp_top_up, top_up, "y={y}");
        assert_eq!(record.expected_confirmed_residual, uncovered, "y={y}");
    }
}

/// Issue #13 (`b9`): `LargestRemainderByAccountId` ranks using exact remainder from
/// `U256::div_rem_u128(n_shifted)` even when `y_prime * mark_value_quanta > i128::MAX`.
#[test]
fn issue_13_generic_prorata_largest_remainder_exact_above_i128_max() {
    let p: u128 = 30_000_000_000_000_000; // 3e16 ticks
    let mv1: i128 = 300 * 30_000_000_000_000_000; // 9.00e18 (fits i64)
    let mv2: i128 = 301 * 30_000_000_000_000_000; // 9.03e18 (fits i64)
    let cp = [cand(1, -300, mv1), cand(2, -301, mv2)];
    let inputs = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: 601,
        mark_price_ticks: p,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &cp,
    }];
    let y: i128 = 50_000_000_000_000_000_000; // 5e19 (y * mv > i128::MAX)
    let mut scratch = LiquidationScratch::default();
    let plan = plan_adl_with_scratch(
        1,
        99,
        1,
        0,
        &[],
        y,
        &inputs,
        AdlPolicy::GenericProRata {
            max_shift_num: 4,
            max_shift_den: 1,
            leftover_policy: LeftoverQuantaPolicy::LargestRemainderByAccountId,
        },
        &Adr0014Ranking,
        &mut scratch,
    )
    .unwrap();

    assert_eq!(plan.record.y_prime, y);
    let f1 = (y * 300) / 601;
    let f2 = (y * 301) / 601;
    let r1 = (y * 300) % 601;
    let r2 = (y * 301) % 601;
    assert!(r2 > r1);
    assert_eq!(f1 + f2 + 1, y);

    let flows = adl_flows(&scratch);
    let shift1 = flows.iter().find(|f| f.0 == 1).unwrap().1 - mv1;
    let shift2 = flows.iter().find(|f| f.0 == 2).unwrap().1 - mv2;
    assert_eq!(shift1, f1);
    assert_eq!(shift2, f2 + 1);
    assert_eq!(plan.record.actual_assigned, y);
    assert_eq!(plan.record.remaining_uncovered, 0);
}

/// Issue #17 (`t1`): Geometric chunk selection + precomputed `AdlRankingKey` produces
/// identical ranking order to a full `Adr0014Ranking::cmp_priority` sort across chunk
/// boundaries and both `Adr0014Ranking` and custom `AdlRankingPolicy` implementations.
#[test]
fn issue_17_adl_geometric_selection_matches_full_sort_order() {
    let mut rng = Rng(0x5A17_C0DE_1234_5678);
    let mut scratch = LiquidationScratch::default();

    for &n in &[1_u64, 63, 64, 65, 129, 257, 1_000, 10_000] {
        let c: Vec<CounterpartyCandidate> = (1..=n)
            .map(|id| CounterpartyCandidate {
                account_id: id + 10,
                position_lots: -1,
                mark_value_quanta: 500 + i128::from(rng.range(0, 99_999)),
                basis_quanta: 450 + i128::from(rng.range(0, 99_999)),
                upnl_quanta: i128::from(rng.range(0, 200_000)) - 50_000,
                collateral_quanta: 1_000 + i128::from(rng.range(0, 999_999)),
                equity_quanta: 1_000,
                margin_quanta: 100,
                in_liquidation: id % 20 == 0,
                shortfall_x_quanta: 0,
            })
            .collect();

        let mut validated: Vec<ValidatedAdlCandidate> = c
            .iter()
            .map(|&cc| ValidatedAdlCandidate::try_from_candidate(cc).unwrap())
            .collect();
        validated.sort_unstable_by(|a, b| Adr0014Ranking.cmp_priority(a, b));

        for &needed in &[
            1_usize,
            64.min(n as usize),
            (n as usize / 2).max(1),
            n as usize,
        ] {
            let inputs = [AdlInstrumentInput {
                instrument_id: 1,
                bankrupt_qty_lots: needed as i64,
                mark_price_ticks: 100,
                lot_size: 1,
                contract_num: 1,
                contract_den: 1,
                is_option: false,
                candidates: &c,
            }];
            let plan = plan_adl_with_scratch(
                1,
                1,
                1,
                0,
                &[],
                5_000,
                &inputs,
                AdlPolicy::Adr0014 {
                    max_shift_num: 1,
                    max_shift_den: 2,
                },
                &Adr0014Ranking,
                &mut scratch,
            )
            .unwrap();
            assert_eq!(plan.intents_count, needed);
            let got: Vec<u64> = scratch
                .intents_buf
                .iter()
                .filter_map(|i| match *i {
                    LiquidationIntent::ExecuteAdlClose { counterparty, .. } => Some(counterparty),
                    _ => None,
                })
                .collect();
            let expected: Vec<u64> = validated
                .iter()
                .take(needed)
                .map(|v| v.raw.account_id)
                .collect();
            assert_eq!(got, expected, "order mismatch for n={n}, needed={needed}");
        }
    }

    // Verify fallback path with a custom AdlRankingPolicy (`uses_adr0014_keys() == false`)
    // also exercises geometric chunk doubling accurately.
    struct ReverseIdRanking;
    impl AdlRankingPolicy for ReverseIdRanking {
        fn cmp_priority(&self, a: &ValidatedAdlCandidate, b: &ValidatedAdlCandidate) -> Ordering {
            a.raw
                .in_liquidation
                .cmp(&b.raw.in_liquidation)
                .then_with(|| b.raw.account_id.cmp(&a.raw.account_id))
        }
    }
    let c: Vec<CounterpartyCandidate> = (1..=300_u64).map(|id| cand(id, -1, 100)).collect();
    let inputs = [AdlInstrumentInput {
        instrument_id: 1,
        bankrupt_qty_lots: 250,
        mark_price_ticks: 100,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        is_option: false,
        candidates: &c,
    }];
    let _ = plan_adl_with_scratch(
        1,
        999,
        1,
        0,
        &[],
        1_000,
        &inputs,
        AdlPolicy::Adr0014 {
            max_shift_num: 1,
            max_shift_den: 2,
        },
        &ReverseIdRanking,
        &mut scratch,
    )
    .unwrap();
    let got: Vec<u64> = adl_flows(&scratch).into_iter().map(|f| f.0).collect();
    let expected: Vec<u64> = (51..=300_u64).rev().collect();
    assert_eq!(got, expected);
}

/// Issue #9/#12/#13/#17 randomized ADL zero-sum & conservation check (`r2` style)
/// covering `Adr0014` and all `GenericProRata` leftover policies (including options).
#[test]
fn issue_9_12_13_adl_randomized_conservation_and_zero_sum() {
    let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
    let mut scratch = LiquidationScratch::default();

    for iter in 0..2_000_u64 {
        let n_instr = rng.range(1, 3) as usize;
        let mut cand_store: Vec<Vec<CounterpartyCandidate>> = Vec::new();
        let mut meta = Vec::new();
        for i in 0..n_instr {
            let long = rng.next().is_multiple_of(2);
            let qty = rng.range(1, 50) as i64;
            let n_c = rng.range(0, 6);
            let mut cs = Vec::new();
            for c in 0..n_c {
                let lots = rng.range(1, 30) as i64;
                cs.push(CounterpartyCandidate {
                    account_id: 100 + c,
                    position_lots: if long { -lots } else { lots },
                    mark_value_quanta: i128::from(rng.range(1, 1_000_000)),
                    basis_quanta: i128::from(rng.range(0, 1_000_000)) - 500_000,
                    upnl_quanta: i128::from(rng.range(0, 2_000)) - 1_000,
                    collateral_quanta: i128::from(rng.range(0, 100_000)),
                    equity_quanta: 0,
                    margin_quanta: 0,
                    in_liquidation: rng.next().is_multiple_of(4),
                    shortfall_x_quanta: if rng.next().is_multiple_of(4) { 5 } else { 0 },
                });
            }
            cand_store.push(cs);
            meta.push((
                i as u64 + 1,
                if long { qty } else { -qty },
                u128::from(rng.range(1, 100_000)),
                rng.range(1, 5),
                i128::from(rng.range(1, 9)),
                [1_i128, 10, 1_000, 7][rng.range(0, 3) as usize],
                rng.next().is_multiple_of(3),
            ));
        }
        let inputs: Vec<AdlInstrumentInput<'_>> = meta
            .iter()
            .zip(cand_store.iter())
            .map(|(m, cs)| AdlInstrumentInput {
                instrument_id: m.0,
                bankrupt_qty_lots: m.1,
                mark_price_ticks: m.2,
                lot_size: m.3,
                contract_num: m.4,
                contract_den: m.5,
                is_option: m.6,
                candidates: cs,
            })
            .collect();
        let y = i128::from(rng.range(0, 2_000_000));
        let ms_den = i128::from(rng.range(2, 100));
        let ms_num = i128::from(rng.range(0, (ms_den - 1) as u64));

        // Adr0014
        let adr = plan_adl_with_scratch(
            iter,
            99,
            1,
            0,
            &[],
            y,
            &inputs,
            AdlPolicy::Adr0014 {
                max_shift_num: ms_num,
                max_shift_den: ms_den,
            },
            &Adr0014Ranking,
            &mut scratch,
        )
        .unwrap();
        let (mut so, mut sc, mut top) = (0_i128, 0_i128, 0_i128);
        for it in &scratch.intents_buf {
            match *it {
                LiquidationIntent::ExecuteAdlClose {
                    bankrupt_cash_quanta,
                    counterparty_cash_quanta,
                    ..
                } => {
                    so += bankrupt_cash_quanta;
                    sc += counterparty_cash_quanta;
                }
                LiquidationIntent::CcpAdlTopUp { amount, .. } => top += amount,
                _ => unreachable!(),
            }
        }
        assert_eq!(so + sc + adr.record.ccp_rounding_residual + top, 0);
        assert_eq!(top, adr.record.ccp_top_up);

        // GenericProRata (all leftover policies, including option clamp and CcpAdlTopUp)
        for lp in [
            LeftoverQuantaPolicy::RemainUncovered,
            LeftoverQuantaPolicy::CcpAbsorbs,
            LeftoverQuantaPolicy::LargestRemainderByAccountId,
        ] {
            let g = plan_adl_with_scratch(
                iter,
                99,
                1,
                0,
                &[],
                y,
                &inputs,
                AdlPolicy::GenericProRata {
                    max_shift_num: ms_num * 2,
                    max_shift_den: ms_den,
                    leftover_policy: lp,
                },
                &Adr0014Ranking,
                &mut scratch,
            )
            .unwrap();
            let (mut g_so, mut g_sc, mut g_top) = (0_i128, 0_i128, 0_i128);
            for it in &scratch.intents_buf {
                match *it {
                    LiquidationIntent::ExecuteAdlClose {
                        bankrupt_cash_quanta,
                        counterparty_cash_quanta,
                        ..
                    } => {
                        g_so += bankrupt_cash_quanta;
                        g_sc += counterparty_cash_quanta;
                    }
                    LiquidationIntent::CcpAdlTopUp { amount, .. } => g_top += amount,
                    _ => unreachable!(),
                }
            }
            assert_eq!(g_so + g_sc + g.record.ccp_rounding_residual + g_top, 0);
            assert_eq!(g_top, g.record.ccp_top_up);
            assert_eq!(
                g.record.actual_assigned + g.record.ccp_top_up + g.record.remaining_uncovered,
                y
            );
            assert_eq!(
                g.record.expected_confirmed_residual,
                g.record.remaining_uncovered
            );
            assert!(g.record.actual_assigned <= g.record.y_prime);
        }
    }
}

/// Issue #19: `InsuranceFund::with_capacity`, `total_earmarked` running total (`O(1)`
/// balance calculation), and `BTreeMap` earmark operations across large account sets.
#[test]
fn issue_19_insurance_fund_with_capacity_and_running_total_earmarks() {
    assert!(matches!(
        InsuranceFund::with_capacity(-1, 16),
        Err(LiquidationError::InvalidParameters(_))
    ));

    let e = 10_000_u64;
    let mut fund = InsuranceFund::with_capacity(i128::from(e) * 1_000, e as usize).unwrap();
    assert_eq!(fund.balance(), i128::from(e) * 1_000);

    // Insert in descending account_id order.
    for a in (0..e).rev() {
        let intent = fund.set_earmark(a, 10, a).unwrap();
        assert_eq!(
            intent,
            LiquidationIntent::SetInsuranceEarmark {
                intent_id: a,
                account: a,
                amount: 10,
            }
        );
    }
    assert_eq!(fund.earmark_of(0), 10);
    assert_eq!(fund.earmark_of(e), 0);
    // All other e-1 accounts have 10 earmarked => free for account 0 = e*1000 - (e-1)*10.
    assert_eq!(
        fund.free_balance_for(0),
        i128::from(e) * 1_000 - i128::from(e - 1) * 10
    );

    // Update existing earmark in place (increase, then zero-out to remove).
    let upd = fund.set_earmark(5, 25, 99_999).unwrap();
    assert_eq!(
        upd,
        LiquidationIntent::SetInsuranceEarmark {
            intent_id: 99_999,
            account: 5,
            amount: 25,
        }
    );
    assert_eq!(fund.earmark_of(5), 25);
    assert_eq!(
        fund.free_balance_for(0),
        i128::from(e) * 1_000 - (i128::from(e - 2) * 10 + 25)
    );

    let zeroed = fund.set_earmark(5, 0, 100_000).unwrap();
    assert_eq!(
        zeroed,
        LiquidationIntent::SetInsuranceEarmark {
            intent_id: 100_000,
            account: 5,
            amount: 0,
        }
    );
    assert_eq!(fund.earmark_of(5), 0);

    // Release an active earmark and verify non-existent release returns None.
    assert!(fund.release_earmark(6, 100_001).is_some());
    assert!(fund.release_earmark(6, 100_002).is_none());

    // Draw all remaining accounts in ascending order.
    for a in 0..e {
        let (draw, intent) = fund.apply_draw(a, 7, a);
        assert_eq!(draw.drawn, 7);
        assert!(intent.is_some());
        assert_eq!(fund.earmark_of(a), 0);
    }
    assert_eq!(fund.balance(), i128::from(e) * 1_000 - i128::from(e) * 7);
    assert_eq!(fund.free_balance_for(0), fund.balance());

    // Verify new() and with_capacity() with same config & state are equal.
    let a = InsuranceFund::new(500, InsuranceFundConfig::default()).unwrap();
    let b = InsuranceFund::with_capacity(500, 128).unwrap();
    assert_eq!(a, b);
}
