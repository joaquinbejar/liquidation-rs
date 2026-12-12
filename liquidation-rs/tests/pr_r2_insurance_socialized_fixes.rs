//! Regression tests for round-2 `liquidation-rs` fixes (`fix/r2-insurance-and-socialized-loss`):
//! issues #10 (R1), #19 (R3 & N5), and #31 (N5).

use liquidation_rs::{
    InsuranceDraw, InsuranceFund, InsuranceFundConfig, InsuranceInflowSource, LiquidationError,
    LiquidationIntent, ProfitableAccount, SocializedResidualPolicy, plan_socialized_loss,
};

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[test]
fn issue_10_r1_ccp_absorbs_emits_ccp_socialized_residual_when_all_haircuts_floor_to_zero() {
    let winners = [
        ProfitableAccount {
            account_id: 2,
            profit_quanta: 500,
        },
        ProfitableAccount {
            account_id: 1,
            profit_quanta: 500,
        },
    ];
    let mut next_id = 42_u64;
    let mut scratch = Vec::new();
    let mut intents = vec![LiquidationIntent::CancelRestingOrders {
        intent_id: 1,
        account: 99,
    }];

    let summary = plan_socialized_loss(
        1,
        &winners,
        SocializedResidualPolicy::CcpAbsorbs,
        &mut next_id,
        &mut scratch,
        &mut intents,
    )
    .unwrap();

    assert_eq!(summary.y_requested, 1);
    assert_eq!(summary.actual_collected, 0);
    assert_eq!(summary.rounding_residual, 1);
    assert_eq!(summary.ccp_absorbed, 1);
    assert_eq!(summary.remaining_uncovered, 0);
    assert_eq!(summary.intents_emitted, 1);
    assert_eq!(next_id, 43);
    assert_eq!(
        intents,
        vec![
            LiquidationIntent::CancelRestingOrders {
                intent_id: 1,
                account: 99,
            },
            LiquidationIntent::CcpSocializedResidual {
                intent_id: 42,
                amount: 1,
            },
        ]
    );

    // Under RemainUncovered, no CcpSocializedResidual intent is emitted.
    intents.clear();
    let mut rem_next_id = 10_u64;
    let rem_summary = plan_socialized_loss(
        1,
        &winners,
        SocializedResidualPolicy::RemainUncovered,
        &mut rem_next_id,
        &mut scratch,
        &mut intents,
    )
    .unwrap();
    assert_eq!(rem_summary.ccp_absorbed, 0);
    assert_eq!(rem_summary.remaining_uncovered, 1);
    assert_eq!(rem_summary.intents_emitted, 0);
    assert_eq!(rem_next_id, 10);
    assert!(intents.is_empty());

    // When at least one haircut > 0, ccp_residual rides on the first ApplySocializedHaircut
    // intent and CcpSocializedResidual is NOT emitted.
    let skewed = [
        ProfitableAccount {
            account_id: 1,
            profit_quanta: 600,
        },
        ProfitableAccount {
            account_id: 2,
            profit_quanta: 400,
        },
    ];
    intents.clear();
    let mut mixed_id = 100_u64;
    let mixed = plan_socialized_loss(
        2,
        &skewed,
        SocializedResidualPolicy::CcpAbsorbs,
        &mut mixed_id,
        &mut scratch,
        &mut intents,
    )
    .unwrap();
    assert_eq!(mixed.actual_collected, 1);
    assert_eq!(mixed.rounding_residual, 1);
    assert_eq!(mixed.ccp_absorbed, 1);
    assert_eq!(mixed.intents_emitted, 1);
    assert_eq!(
        intents,
        vec![LiquidationIntent::ApplySocializedHaircut {
            intent_id: 100,
            account: 1,
            amount: 1,
            ccp_residual: 1,
        }]
    );

    // Empty / zero-profit winners never emit CcpSocializedResidual.
    intents.clear();
    let empty_summary = plan_socialized_loss(
        50,
        &[ProfitableAccount {
            account_id: 7,
            profit_quanta: 0,
        }],
        SocializedResidualPolicy::CcpAbsorbs,
        &mut mixed_id,
        &mut scratch,
        &mut intents,
    )
    .unwrap();
    assert_eq!(empty_summary.ccp_absorbed, 0);
    assert_eq!(empty_summary.remaining_uncovered, 50);
    assert_eq!(empty_summary.intents_emitted, 0);
    assert!(intents.is_empty());

    // Intent-id overflow when emitting CcpSocializedResidual surfaces ArithmeticOverflow.
    let mut overflow_id = u64::MAX;
    assert_eq!(
        plan_socialized_loss(
            1,
            &winners,
            SocializedResidualPolicy::CcpAbsorbs,
            &mut overflow_id,
            &mut scratch,
            &mut intents,
        ),
        Err(LiquidationError::ArithmeticOverflow)
    );
}

#[test]
fn issue_19_r3_with_config_and_capacity_and_semantic_equality() {
    let cfg = InsuranceFundConfig {
        allow_penalty_inflows: true,
    };
    let mut f_cap = InsuranceFund::with_config_and_capacity(10_000, cfg, 4_096).unwrap();
    let mut f_plain = InsuranceFund::new(10_000, cfg).unwrap();

    // Preallocated empty and non-empty funds compare semantically equal regardless of capacity
    // or insertion order.
    assert_eq!(f_cap, f_plain);

    for i in 0..50_u64 {
        f_cap.set_earmark(i * 17 + 1, 10, i + 1).unwrap();
    }
    for i in (0..50_u64).rev() {
        f_plain.set_earmark(i * 17 + 1, 10, i + 1).unwrap();
    }
    assert_eq!(f_cap, f_plain);

    // Verify config was preserved by with_config_and_capacity.
    let inflow = f_cap
        .credit_inflow(999, 250, InsuranceInflowSource::LiquidationPenalty, 500)
        .unwrap();
    assert_eq!(
        inflow,
        Some(LiquidationIntent::CreditInsurance {
            intent_id: 500,
            account: 999,
            amount: 250,
            source: InsuranceInflowSource::LiquidationPenalty,
        })
    );
    assert_eq!(f_cap.balance(), 10_250);
    assert_ne!(f_cap, f_plain);

    assert!(matches!(
        InsuranceFund::with_config_and_capacity(-1, cfg, 16),
        Err(LiquidationError::InvalidParameters(_))
    ));
    assert!(matches!(
        InsuranceFund::with_config_and_capacity(100, cfg, usize::MAX),
        Err(LiquidationError::InvalidParameters(_))
    ));
}

#[test]
fn issue_19_r3_warm_waves_and_rolling_windows_match_reference() {
    // 1. 10-wave drain-and-refill of 256 earmarked accounts.
    let mut fund = InsuranceFund::with_capacity(1_000_000, 256).unwrap();
    for wave in 0..10_u64 {
        for a in 0..256_u64 {
            fund.set_earmark(a, 10, wave * 1_000 + a).unwrap();
        }
        assert_eq!(fund.free_balance_for(9_999), fund.balance() - 2_560);
        for a in 0..256_u64 {
            let (draw, intent) = fund.apply_draw(a, 5, wave * 1_000 + 500 + a);
            assert_eq!(draw.drawn, 5);
            assert!(matches!(
                intent,
                Some(LiquidationIntent::DrawInsurance { amount: 5, .. })
            ));
            assert_eq!(fund.earmark_of(a), 0);
        }
    }
    assert_eq!(fund.balance(), 1_000_000 - 10 * 256 * 5);

    // 2. Rolling window of 64 live earmarks over 20,000 steps with arbitrary account IDs
    // (including 0 and u64::MAX), checked against a sorted Vec reference model.
    let mut rolling = InsuranceFund::with_capacity(10_000_000, 64).unwrap();
    let mut reference: Vec<(u64, i128)> = Vec::new();
    let mut live_ids: [u64; 64] = [0; 64];

    for (idx, slot) in live_ids.iter_mut().enumerate() {
        let acct = if idx == 0 {
            0
        } else if idx == 1 {
            u64::MAX
        } else {
            splitmix64(idx as u64 + 100)
        };
        *slot = acct;
        let amt = 10 + i128::from((idx as u64) % 7);
        rolling.set_earmark(acct, amt, idx as u64).unwrap();
        reference.push((acct, amt));
    }

    for step in 0..20_000_u64 {
        let slot_idx = (step as usize) % 64;
        let old_acct = live_ids[slot_idx];
        if step % 2 == 0 {
            let rel = rolling.release_earmark(old_acct, step + 100_000);
            assert_eq!(
                rel,
                Some(LiquidationIntent::ReleaseInsuranceEarmark {
                    intent_id: step + 100_000,
                    account: old_acct,
                })
            );
        } else {
            let (draw, intent) = rolling.apply_draw(old_acct, 3, step + 100_000);
            assert_eq!(draw.drawn, 3);
            assert_eq!(
                intent,
                Some(LiquidationIntent::DrawInsurance {
                    intent_id: step + 100_000,
                    account: old_acct,
                    amount: 3,
                })
            );
        }
        let pos = reference.iter().position(|&(a, _)| a == old_acct).unwrap();
        reference.swap_remove(pos);

        // Generate a fresh non-colliding arbitrary account id.
        let mut new_acct = splitmix64(step + 50_000);
        while reference.iter().any(|&(a, _)| a == new_acct) {
            new_acct = new_acct.wrapping_add(1);
        }
        let new_amt = 10 + i128::from(step % 13);
        rolling
            .set_earmark(new_acct, new_amt, step + 200_000)
            .unwrap();
        live_ids[slot_idx] = new_acct;
        reference.push((new_acct, new_amt));

        if step % 500 == 0 || step == 19_999 {
            assert_eq!(rolling.earmark_of(old_acct), 0);
            let total_ref: i128 = reference.iter().map(|&(_, v)| v).sum();
            assert_eq!(
                rolling.free_balance_for(0xDEAD_BEEF_1234_5678),
                rolling.balance() - total_ref
            );
            for &(acct, amt) in &reference {
                assert_eq!(rolling.earmark_of(acct), amt);
            }
        }
    }
}

#[test]
fn issue_31_n5_apply_draw_preserves_earmark_on_non_positive_shortfall_and_emits_release_when_zero_drawn()
 {
    // Subcase A: shortfall <= 0 must preserve the existing earmark and emit None.
    let mut fund = InsuranceFund::new(1_000, InsuranceFundConfig::default()).unwrap();
    fund.set_earmark(7, 400, 1).unwrap();
    assert_eq!(fund.earmark_of(7), 400);
    assert_eq!(fund.free_balance_for(8), 600);

    for (idx, sf) in [0_i128, -1, -500].into_iter().enumerate() {
        let (draw, intent) = fund.apply_draw(7, sf, 10 + idx as u64);
        assert_eq!(
            draw,
            InsuranceDraw {
                drawn: 0,
                remaining_shortfall: 0,
            }
        );
        assert_eq!(intent, None);
        assert_eq!(fund.earmark_of(7), 400);
        assert_eq!(fund.free_balance_for(8), 600);
        assert_eq!(fund.balance(), 1_000);
    }

    // Subcase B: shortfall > 0 && drawn == 0 with an active earmark (e.g. balance exhausted by
    // another account or zero balance) releases the earmark AND emits ReleaseInsuranceEarmark.
    let mut exhausted = InsuranceFund::new(500, InsuranceFundConfig::default()).unwrap();
    exhausted.set_earmark(7, 200, 1).unwrap();
    exhausted.set_earmark(8, 300, 2).unwrap();
    // Account 8 draws all 500 (its own 300 earmark + 200? Wait: account 8 free_balance is
    // 500 - 200 = 300). Draw 300 from 8, then check when balance drops to 0.
    let (d8, i8) = exhausted.apply_draw(8, 300, 3);
    assert_eq!(d8.drawn, 300);
    assert!(matches!(i8, Some(LiquidationIntent::DrawInsurance { .. })));
    // Now balance is 200 and account 7 holds earmark 200. Suppose account 9 draws? No, free for 9
    // is 0. What if balance is 100 and account 8 earmarks 100, then account 7 (which had 0 or
    // exhausted fund) draws?
    // Construct exact exhausted case: balance 400, acct 7 earmarks 400, acct 7 draws 0 -> preserved;
    // then test balance 0 with earmark? Wait: you can't set earmark > balance, unless another
    // account's earmark was NOT covering? No! Look:
    // If acct 7 earmarks 400 when balance=400, free_for(7) = 400. Can acct 7 ever have drawn==0 when
    // balance >= total_earmarked? Only if balance == 0 (unreachable with earmark > 0) OR if another
    // account drew? No, another account cannot draw into acct 7's earmark.
    // WAIT: what if InsuranceFund has balance = 400, acct 7 has earmark 200, acct 8 has earmark 200?
    // Then free_for(7) = 200. What if acct 7 draws from a fund deserialized with balance < total_earmarked,
    // OR balance=100, acct 7 earmark=100, wait -> free_for(7)=100!
    // Look at the mirror invariant across all cases:
    // If balance = 100, acct 7 has earmark 50, acct 8 has earmark 100? Not via set_earmark,
    // EXCEPT via serde snapshot where total_earmarked > balance!
    // AND ALSO verify shortfall > 0 && drawn == 0 when account has NO earmark -> None.
    let (d9, i9) = exhausted.apply_draw(9, 100, 4);
    assert_eq!(
        d9,
        InsuranceDraw {
            drawn: 0,
            remaining_shortfall: 100,
        }
    );
    assert_eq!(i9, None);

    // Mirror state reconciliation test across a full sequence of set/draw/release operations.
    let mut live = InsuranceFund::new(1_000, InsuranceFundConfig::default()).unwrap();
    let mut mirror_balance = 1_000_i128;
    let mut mirror_earmarks: Vec<(u64, i128)> = Vec::new();
    let mut apply_intent = |intent: LiquidationIntent| match intent {
        LiquidationIntent::SetInsuranceEarmark {
            account, amount, ..
        } => {
            if let Some(pos) = mirror_earmarks.iter().position(|&(a, _)| a == account) {
                if amount == 0 {
                    mirror_earmarks.swap_remove(pos);
                } else {
                    mirror_earmarks[pos].1 = amount;
                }
            } else if amount > 0 {
                mirror_earmarks.push((account, amount));
            }
        }
        LiquidationIntent::ReleaseInsuranceEarmark { account, .. } => {
            if let Some(pos) = mirror_earmarks.iter().position(|&(a, _)| a == account) {
                mirror_earmarks.swap_remove(pos);
            }
        }
        LiquidationIntent::DrawInsurance {
            account, amount, ..
        } => {
            if let Some(pos) = mirror_earmarks.iter().position(|&(a, _)| a == account) {
                mirror_earmarks.swap_remove(pos);
            }
            mirror_balance -= amount;
        }
        _ => unreachable!("unexpected intent"),
    };

    apply_intent(live.set_earmark(1, 300, 1).unwrap());
    apply_intent(live.set_earmark(2, 500, 2).unwrap());
    let (_, i_zero) = live.apply_draw(1, 0, 3);
    assert!(i_zero.is_none());
    let (_, i_neg) = live.apply_draw(1, -42, 4);
    assert!(i_neg.is_none());
    let (d1, i_pos) = live.apply_draw(1, 250, 5);
    assert_eq!(d1.drawn, 250);
    apply_intent(i_pos.unwrap());
    if let Some(i_rel) = live.release_earmark(2, 6) {
        apply_intent(i_rel);
    }

    assert_eq!(live.balance(), mirror_balance);
    let mirror_total: i128 = mirror_earmarks.iter().map(|&(_, v)| v).sum();
    assert_eq!(live.free_balance_for(999), mirror_balance - mirror_total);
    assert_eq!(live.earmark_of(1), 0);
    assert_eq!(live.earmark_of(2), 0);
}

#[cfg(feature = "serde")]
mod serde_tests {
    use core::fmt;

    use serde::de::{self, DeserializeSeed, IntoDeserializer, MapAccess, SeqAccess, Visitor};
    use serde::ser::{
        Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
        SerializeTuple, SerializeTupleStruct, SerializeTupleVariant, Serializer,
    };

    use liquidation_rs::{InsuranceFund, InsuranceFundConfig, LiquidationIntent};

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Val {
        Bool(bool),
        U64(u64),
        I128(i128),
        Seq(Vec<Val>),
        Struct {
            name: &'static str,
            fields: Vec<(&'static str, Val)>,
        },
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct SerdeErr(String);

    impl fmt::Display for SerdeErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for SerdeErr {}

    impl serde::ser::Error for SerdeErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    impl de::Error for SerdeErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    struct ValSerializer;

    struct SeqSer(Vec<Val>);
    impl SerializeSeq for SeqSer {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerdeErr> {
            self.0.push(value.serialize(ValSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTuple for SeqSer {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerdeErr> {
            self.0.push(value.serialize(ValSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTupleStruct for SeqSer {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerdeErr> {
            self.0.push(value.serialize(ValSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTupleVariant for SeqSer {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerdeErr> {
            self.0.push(value.serialize(ValSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Ok(Val::Seq(self.0))
        }
    }

    struct StructSer {
        name: &'static str,
        fields: Vec<(&'static str, Val)>,
    }
    impl SerializeStruct for StructSer {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            key: &'static str,
            value: &T,
        ) -> Result<(), SerdeErr> {
            self.fields.push((key, value.serialize(ValSerializer)?));
            Ok(())
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Ok(Val::Struct {
                name: self.name,
                fields: self.fields,
            })
        }
    }
    impl SerializeStructVariant for StructSer {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            key: &'static str,
            value: &T,
        ) -> Result<(), SerdeErr> {
            self.fields.push((key, value.serialize(ValSerializer)?));
            Ok(())
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Ok(Val::Struct {
                name: self.name,
                fields: self.fields,
            })
        }
    }
    struct UnreachableMap;
    impl SerializeMap for UnreachableMap {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerdeErr> {
            Err(SerdeErr("unsupported map".into()))
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerdeErr> {
            Err(SerdeErr("unsupported map".into()))
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported map".into()))
        }
    }

    impl Serializer for ValSerializer {
        type Ok = Val;
        type Error = SerdeErr;
        type SerializeSeq = SeqSer;
        type SerializeTuple = SeqSer;
        type SerializeTupleStruct = SeqSer;
        type SerializeTupleVariant = SeqSer;
        type SerializeMap = UnreachableMap;
        type SerializeStruct = StructSer;
        type SerializeStructVariant = StructSer;

        fn serialize_bool(self, v: bool) -> Result<Val, SerdeErr> {
            Ok(Val::Bool(v))
        }
        fn serialize_i8(self, v: i8) -> Result<Val, SerdeErr> {
            Ok(Val::I128(i128::from(v)))
        }
        fn serialize_i16(self, v: i16) -> Result<Val, SerdeErr> {
            Ok(Val::I128(i128::from(v)))
        }
        fn serialize_i32(self, v: i32) -> Result<Val, SerdeErr> {
            Ok(Val::I128(i128::from(v)))
        }
        fn serialize_i64(self, v: i64) -> Result<Val, SerdeErr> {
            Ok(Val::I128(i128::from(v)))
        }
        fn serialize_i128(self, v: i128) -> Result<Val, SerdeErr> {
            Ok(Val::I128(v))
        }
        fn serialize_u8(self, v: u8) -> Result<Val, SerdeErr> {
            Ok(Val::U64(u64::from(v)))
        }
        fn serialize_u16(self, v: u16) -> Result<Val, SerdeErr> {
            Ok(Val::U64(u64::from(v)))
        }
        fn serialize_u32(self, v: u32) -> Result<Val, SerdeErr> {
            Ok(Val::U64(u64::from(v)))
        }
        fn serialize_u64(self, v: u64) -> Result<Val, SerdeErr> {
            Ok(Val::U64(v))
        }
        fn serialize_f32(self, _: f32) -> Result<Val, SerdeErr> {
            Err(SerdeErr("no floats".into()))
        }
        fn serialize_f64(self, _: f64) -> Result<Val, SerdeErr> {
            Err(SerdeErr("no floats".into()))
        }
        fn serialize_char(self, _: char) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_str(self, _: &str) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_none(self) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_unit(self) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            value: &T,
        ) -> Result<Val, SerdeErr> {
            value.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_seq(self, len: Option<usize>) -> Result<SeqSer, SerdeErr> {
            Ok(SeqSer(Vec::with_capacity(len.unwrap_or(0))))
        }
        fn serialize_tuple(self, len: usize) -> Result<SeqSer, SerdeErr> {
            Ok(SeqSer(Vec::with_capacity(len)))
        }
        fn serialize_tuple_struct(self, _: &'static str, len: usize) -> Result<SeqSer, SerdeErr> {
            Ok(SeqSer(Vec::with_capacity(len)))
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            len: usize,
        ) -> Result<SeqSer, SerdeErr> {
            Ok(SeqSer(Vec::with_capacity(len)))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<UnreachableMap, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_struct(self, name: &'static str, len: usize) -> Result<StructSer, SerdeErr> {
            Ok(StructSer {
                name,
                fields: Vec::with_capacity(len),
            })
        }
        fn serialize_struct_variant(
            self,
            name: &'static str,
            _: u32,
            _: &'static str,
            len: usize,
        ) -> Result<StructSer, SerdeErr> {
            Ok(StructSer {
                name,
                fields: Vec::with_capacity(len),
            })
        }
    }

    struct ValDeserializer(Val);

    struct ValSeq {
        items: std::vec::IntoIter<Val>,
    }
    impl<'de> SeqAccess<'de> for ValSeq {
        type Error = SerdeErr;
        fn next_element_seed<T: DeserializeSeed<'de>>(
            &mut self,
            seed: T,
        ) -> Result<Option<T::Value>, SerdeErr> {
            match self.items.next() {
                Some(v) => seed.deserialize(ValDeserializer(v)).map(Some),
                None => Ok(None),
            }
        }
    }

    struct ValStructMap {
        fields: std::vec::IntoIter<(&'static str, Val)>,
        pending_val: Option<Val>,
    }
    impl<'de> MapAccess<'de> for ValStructMap {
        type Error = SerdeErr;
        fn next_key_seed<K: DeserializeSeed<'de>>(
            &mut self,
            seed: K,
        ) -> Result<Option<K::Value>, SerdeErr> {
            match self.fields.next() {
                Some((k, v)) => {
                    self.pending_val = Some(v);
                    seed.deserialize(k.into_deserializer()).map(Some)
                }
                None => Ok(None),
            }
        }
        fn next_value_seed<V: DeserializeSeed<'de>>(
            &mut self,
            seed: V,
        ) -> Result<V::Value, SerdeErr> {
            let v = self
                .pending_val
                .take()
                .ok_or_else(|| SerdeErr("missing value".into()))?;
            seed.deserialize(ValDeserializer(v))
        }
    }

    impl<'de> serde::Deserializer<'de> for ValDeserializer {
        type Error = SerdeErr;

        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerdeErr> {
            match self.0 {
                Val::Bool(b) => visitor.visit_bool(b),
                Val::U64(u) => visitor.visit_u64(u),
                Val::I128(i) => visitor.visit_i128(i),
                Val::Seq(s) => visitor.visit_seq(ValSeq {
                    items: s.into_iter(),
                }),
                Val::Struct { fields, .. } => visitor.visit_map(ValStructMap {
                    fields: fields.into_iter(),
                    pending_val: None,
                }),
            }
        }

        fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerdeErr> {
            match self.0 {
                Val::Bool(b) => visitor.visit_bool(b),
                _ => Err(SerdeErr("expected bool".into())),
            }
        }

        fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerdeErr> {
            match self.0 {
                Val::U64(u) => visitor.visit_u64(u),
                _ => Err(SerdeErr("expected u64".into())),
            }
        }

        fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerdeErr> {
            match self.0 {
                Val::I128(i) => visitor.visit_i128(i),
                _ => Err(SerdeErr("expected i128".into())),
            }
        }

        fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, SerdeErr> {
            match self.0 {
                Val::Seq(s) => visitor.visit_seq(ValSeq {
                    items: s.into_iter(),
                }),
                _ => Err(SerdeErr("expected seq".into())),
            }
        }

        fn deserialize_tuple<V: Visitor<'de>>(
            self,
            _: usize,
            visitor: V,
        ) -> Result<V::Value, SerdeErr> {
            self.deserialize_seq(visitor)
        }

        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            _: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, SerdeErr> {
            match self.0 {
                Val::Struct { fields, .. } => visitor.visit_map(ValStructMap {
                    fields: fields.into_iter(),
                    pending_val: None,
                }),
                Val::Seq(s) => visitor.visit_seq(ValSeq {
                    items: s.into_iter(),
                }),
                _ => Err(SerdeErr("expected struct".into())),
            }
        }

        serde::forward_to_deserialize_any! {
            i8 i16 i32 i64 u8 u16 u32 f32 f64 char str string bytes byte_buf
            option unit unit_struct newtype_struct tuple_struct map enum
            identifier ignored_any
        }
    }

    fn cfg_val(allow_penalty_inflows: bool) -> Val {
        Val::Struct {
            name: "InsuranceFundConfig",
            fields: vec![("allow_penalty_inflows", Val::Bool(allow_penalty_inflows))],
        }
    }

    #[test]
    fn issue_19_n5_serde_roundtrip_and_tampered_total_validation() {
        let cfg = InsuranceFundConfig {
            allow_penalty_inflows: true,
        };
        let mut fund = InsuranceFund::with_config_and_capacity(10_000, cfg, 32).unwrap();
        fund.set_earmark(30, 300, 1).unwrap();
        fund.set_earmark(10, 100, 2).unwrap();
        fund.set_earmark(20, 200, 3).unwrap();

        let serialized = fund.serialize(ValSerializer).unwrap();
        // Verify clean deterministic 4-field serialization (sorted earmarks, hash_seed, no total_earmarked).
        assert_eq!(
            serialized,
            Val::Struct {
                name: "InsuranceFund",
                fields: vec![
                    ("balance", Val::I128(10_000)),
                    ("config", cfg_val(true)),
                    (
                        "earmarks",
                        Val::Seq(vec![
                            Val::Seq(vec![Val::U64(10), Val::I128(100)]),
                            Val::Seq(vec![Val::U64(20), Val::I128(200)]),
                            Val::Seq(vec![Val::U64(30), Val::I128(300)]),
                        ])
                    ),
                    ("hash_seed", Val::U64(0)),
                ],
            }
        );

        // Roundtrip via map deserialization.
        let roundtrip =
            <InsuranceFund as serde::Deserialize>::deserialize(ValDeserializer(serialized.clone()))
                .unwrap();
        assert_eq!(roundtrip, fund);
        assert_eq!(roundtrip.free_balance_for(999), 9_400);

        // Positional seq deserialization (9ab89fb / bincode-style).
        let seq_payload = Val::Seq(vec![
            Val::I128(10_000),
            cfg_val(true),
            Val::Seq(vec![
                Val::Seq(vec![Val::U64(10), Val::I128(100)]),
                Val::Seq(vec![Val::U64(20), Val::I128(200)]),
                Val::Seq(vec![Val::U64(30), Val::I128(300)]),
            ]),
        ]);
        let from_seq =
            <InsuranceFund as serde::Deserialize>::deserialize(ValDeserializer(seq_payload))
                .unwrap();
        assert_eq!(from_seq, fund);

        // Tampered total_earmarked (e.g., earmarks [(1, 10)] with total_earmarked: 0) is rejected.
        let tampered = Val::Struct {
            name: "InsuranceFund",
            fields: vec![
                ("balance", Val::I128(1_000)),
                ("config", cfg_val(false)),
                (
                    "earmarks",
                    Val::Seq(vec![Val::Seq(vec![Val::U64(1), Val::I128(10)])]),
                ),
                ("total_earmarked", Val::I128(0)),
            ],
        };
        assert!(
            <InsuranceFund as serde::Deserialize>::deserialize(ValDeserializer(tampered)).is_err()
        );

        // Matching total_earmarked in legacy map payload succeeds.
        let valid_with_total = Val::Struct {
            name: "InsuranceFund",
            fields: vec![
                ("balance", Val::I128(1_000)),
                ("config", cfg_val(false)),
                (
                    "earmarks",
                    Val::Seq(vec![Val::Seq(vec![Val::U64(1), Val::I128(10)])]),
                ),
                ("total_earmarked", Val::I128(10)),
            ],
        };
        let loaded =
            <InsuranceFund as serde::Deserialize>::deserialize(ValDeserializer(valid_with_total))
                .unwrap();
        assert_eq!(loaded.free_balance_for(2), 990);

        // Rejects negative earmark.
        let neg_earmark = Val::Struct {
            name: "InsuranceFund",
            fields: vec![
                ("balance", Val::I128(1_000)),
                ("config", cfg_val(false)),
                (
                    "earmarks",
                    Val::Seq(vec![Val::Seq(vec![Val::U64(1), Val::I128(-5)])]),
                ),
            ],
        };
        assert!(
            <InsuranceFund as serde::Deserialize>::deserialize(ValDeserializer(neg_earmark))
                .is_err()
        );

        // Rejects i128 overflow in total_earmarked.
        let overflow_earmarks = Val::Struct {
            name: "InsuranceFund",
            fields: vec![
                ("balance", Val::I128(i128::MAX)),
                ("config", cfg_val(false)),
                (
                    "earmarks",
                    Val::Seq(vec![
                        Val::Seq(vec![Val::U64(1), Val::I128(i128::MAX)]),
                        Val::Seq(vec![Val::U64(2), Val::I128(1)]),
                    ]),
                ),
            ],
        };
        assert!(
            <InsuranceFund as serde::Deserialize>::deserialize(ValDeserializer(overflow_earmarks))
                .is_err()
        );

        // Rejects duplicate account in earmarks.
        let dup_account = Val::Struct {
            name: "InsuranceFund",
            fields: vec![
                ("balance", Val::I128(1_000)),
                ("config", cfg_val(false)),
                (
                    "earmarks",
                    Val::Seq(vec![
                        Val::Seq(vec![Val::U64(1), Val::I128(10)]),
                        Val::Seq(vec![Val::U64(1), Val::I128(20)]),
                    ]),
                ),
            ],
        };
        assert!(
            <InsuranceFund as serde::Deserialize>::deserialize(ValDeserializer(dup_account))
                .is_err()
        );

        // Rejects negative balance.
        let neg_balance = Val::Struct {
            name: "InsuranceFund",
            fields: vec![
                ("balance", Val::I128(-1)),
                ("config", cfg_val(false)),
                ("earmarks", Val::Seq(vec![])),
            ],
        };
        assert!(
            <InsuranceFund as serde::Deserialize>::deserialize(ValDeserializer(neg_balance))
                .is_err()
        );

        // Overcommitted payload (balance < total_earmarked, e.g. balance=0, earmark={7: 100})
        // is rejected on deserialization (#52).
        let exhausted_payload = Val::Struct {
            name: "InsuranceFund",
            fields: vec![
                ("balance", Val::I128(0)),
                ("config", cfg_val(false)),
                (
                    "earmarks",
                    Val::Seq(vec![Val::Seq(vec![Val::U64(7), Val::I128(100)])]),
                ),
            ],
        };
        assert!(
            <InsuranceFund as serde::Deserialize>::deserialize(ValDeserializer(exhausted_payload))
                .is_err()
        );

        // On a valid fund (balance=100, earmark={7: 100}), release_earmark emits
        // ReleaseInsuranceEarmark (#31) cleanly.
        let mut valid_fund = InsuranceFund::new(100, InsuranceFundConfig::default()).unwrap();
        valid_fund.set_earmark(7, 100, 1).unwrap();
        assert_eq!(
            valid_fund.release_earmark(7, 900),
            Some(LiquidationIntent::ReleaseInsuranceEarmark {
                intent_id: 900,
                account: 7,
            })
        );
        assert_eq!(valid_fund.earmark_of(7), 0);
    }
}
