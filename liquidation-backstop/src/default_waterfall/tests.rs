use super::*;

#[test]
fn socialized_loss_and_ccp_waterfall_basics() {
    let winners = [
        ProfitableAccount {
            account_id: 2,
            profit_quanta: 50,
        },
        ProfitableAccount {
            account_id: 1,
            profit_quanta: 50,
        },
    ];
    let mut scratch = Vec::new();
    let mut intents = Vec::new();
    let mut next_id = 1;
    let summary = plan_socialized_loss(
        51,
        &winners,
        SocializedResidualPolicy::CcpAbsorbs,
        &mut next_id,
        &mut scratch,
        &mut intents,
    )
    .unwrap();
    assert_eq!(summary.actual_collected, 50);
    assert_eq!(summary.ccp_absorbed, 1);
    assert_eq!(summary.remaining_uncovered, 0);

    let survivors = [
        SurvivorDfMember {
            account_id: 20,
            contribution_quanta: 100,
        },
        SurvivorDfMember {
            account_id: 10,
            contribution_quanta: 100,
        },
    ];
    let mut s_scratch = Vec::new();
    let mut debits = Vec::new();
    let wf = evaluate_ccp_waterfall(450, 100, 100, 100, &survivors, &mut s_scratch, &mut debits)
        .unwrap();
    assert_eq!(wf.defaulter_im_drawn, 100);
    assert_eq!(wf.defaulter_df_drawn, 100);
    assert_eq!(wf.ccp_sitg_drawn, 100);
    assert_eq!(wf.survivors_df_drawn, 150);
    assert_eq!(wf.remaining_uncovered, 0);
}
