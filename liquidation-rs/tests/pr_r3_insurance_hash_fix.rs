//! Regression tests for issue #44:
//! `InsuranceFund` earmark table keyed 2-round mixer and deterministic `hash_seed`.

use std::time::Instant;

use liquidation_rs::{
    InsuranceDraw, InsuranceFund, InsuranceFundConfig, LiquidationError, LiquidationIntent,
};

const SPLITMIX_C0: u64 = 0x9e37_79b9_7f4a_7c15;
const SPLITMIX_M1: u64 = 0xbf58_476d_1ce4_e5b9;
const SPLITMIX_M2: u64 = 0x94d0_49bb_1331_11eb;

const fn mod_inv_odd_u64(a: u64) -> u64 {
    // Newton's method for modular inverse mod 2^64.
    let mut x = a;
    let mut i = 0;
    while i < 6 {
        x = x.wrapping_mul(2_u64.wrapping_sub(a.wrapping_mul(x)));
        i += 1;
    }
    x
}

const fn inv_xor_rshift(mut y: u64, shift: u32) -> u64 {
    let mut s = shift;
    while s < 64 {
        y ^= y >> s;
        s <<= 1;
    }
    y
}

const fn inv_splitmix64(z: u64) -> u64 {
    let m1_inv = mod_inv_odd_u64(SPLITMIX_M1);
    let m2_inv = mod_inv_odd_u64(SPLITMIX_M2);
    let x = inv_xor_rshift(z, 31).wrapping_mul(m2_inv);
    let x = inv_xor_rshift(x, 27).wrapping_mul(m1_inv);
    inv_xor_rshift(x, 30).wrapping_sub(SPLITMIX_C0)
}

const fn forward_splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(SPLITMIX_C0);
    x = (x ^ (x >> 30)).wrapping_mul(SPLITMIX_M1);
    x = (x ^ (x >> 27)).wrapping_mul(SPLITMIX_M2);
    x ^ (x >> 31)
}

fn adversarial_ids(count: usize) -> Vec<u64> {
    (1..=count)
        .map(|i| inv_splitmix64((i as u64) << 24))
        .collect()
}

#[test]
fn issue_44_adversarial_splitmix_inverse_ids_do_not_cluster() {
    let count = 20_000_usize;
    let adv_ids = adversarial_ids(count);

    // Sanity-check that every generated ID indeed maps to `(i << 24)` under raw unkeyed splitmix64,
    // which previously put every account into slot 0 for any table up to 2^24 slots.
    for (idx, &acct) in adv_ids.iter().enumerate() {
        let h = forward_splitmix64(acct);
        assert_eq!(h, ((idx + 1) as u64) << 24);
        assert_eq!(h & ((1_u64 << 24) - 1), 0);
    }

    let initial_balance = (count as i128) * 1_000;

    // 1. Sequential baseline.
    let mut seq_fund = InsuranceFund::with_capacity(initial_balance, count).unwrap();
    let t_seq = Instant::now();
    for a in 0..(count as u64) {
        seq_fund.set_earmark(a, 10, a).unwrap();
    }
    for a in 0..(count as u64) {
        assert_eq!(
            seq_fund.free_balance_for(a),
            initial_balance - ((count as i128) - 1) * 10
        );
    }
    for a in 0..(count as u64) {
        let (draw, _) = seq_fund.apply_draw(a, 7, a);
        assert_eq!(draw.drawn, 7);
    }
    let seq_elapsed = t_seq.elapsed();

    // 2. Adversarial `splitmix64^-1(i << 24)` with default seed.
    let mut default_adv_fund = InsuranceFund::with_capacity(initial_balance, count).unwrap();
    let t_def = Instant::now();
    for (i, &acct) in adv_ids.iter().enumerate() {
        default_adv_fund.set_earmark(acct, 10, i as u64).unwrap();
    }
    for &acct in &adv_ids {
        assert_eq!(
            default_adv_fund.free_balance_for(acct),
            initial_balance - ((count as i128) - 1) * 10
        );
    }
    for (i, &acct) in adv_ids.iter().enumerate() {
        let (draw, _) = default_adv_fund.apply_draw(acct, 7, i as u64);
        assert_eq!(draw.drawn, 7);
    }
    let def_elapsed = t_def.elapsed();

    // 3. Adversarial `splitmix64^-1(i << 24)` with explicit per-fund hash_seed.
    let seed = 0x5f37_59df_1234_5678_u64;
    let mut seeded_adv_fund = InsuranceFund::with_hash_seed(initial_balance, count, seed).unwrap();
    assert_eq!(seeded_adv_fund.hash_seed(), seed);
    let t_seed = Instant::now();
    for (i, &acct) in adv_ids.iter().enumerate() {
        seeded_adv_fund.set_earmark(acct, 10, i as u64).unwrap();
    }
    for &acct in &adv_ids {
        assert_eq!(
            seeded_adv_fund.free_balance_for(acct),
            initial_balance - ((count as i128) - 1) * 10
        );
    }
    for (i, &acct) in adv_ids.iter().enumerate() {
        let (draw, _) = seeded_adv_fund.apply_draw(acct, 7, i as u64);
        assert_eq!(draw.drawn, 7);
    }
    let seed_elapsed = t_seed.elapsed();

    // Previously O(E^2) clustering caused ~1,000x slowdown at 40k (~500x at 20k).
    // Allow generous CI jitter factor (10x) while catching any O(E^2) regression immediately.
    let max_allowed = seq_elapsed
        .saturating_mul(10)
        .max(std::time::Duration::from_millis(250));
    assert!(
        def_elapsed <= max_allowed,
        "default-seed adversarial probe regression: def={def_elapsed:?}, seq={seq_elapsed:?}"
    );
    assert!(
        seed_elapsed <= max_allowed,
        "explicit-seed adversarial probe regression: seeded={seed_elapsed:?}, seq={seq_elapsed:?}"
    );
}

#[test]
fn issue_44_constructors_config_compat_grow_and_backward_shift_delete() {
    // External struct literal construction of InsuranceFundConfig remains intact.
    let cfg = InsuranceFundConfig {
        allow_penalty_inflows: true,
    };

    assert!(matches!(
        InsuranceFund::with_hash_seed(-1, 16, 42),
        Err(LiquidationError::InvalidParameters(_))
    ));
    assert!(matches!(
        InsuranceFund::with_config_capacity_and_seed(100, cfg, usize::MAX, 42),
        Err(LiquidationError::InvalidParameters(_))
    ));

    // Grow from 0 capacity with non-zero seed and verify all entries survive multiple rehashes.
    let seed = 0xdead_beef_cafe_babe_u64;
    let mut growing =
        InsuranceFund::with_config_capacity_and_seed(10_000_000, cfg, 0, seed).unwrap();
    assert_eq!(growing.hash_seed(), seed);

    let keys = adversarial_ids(1_500);
    for (i, &k) in keys.iter().enumerate() {
        growing.set_earmark(k, (i as i128) + 1, i as u64).unwrap();
    }
    for (i, &k) in keys.iter().enumerate() {
        assert_eq!(growing.earmark_of(k), (i as i128) + 1);
    }

    // Delete half via release_earmark, zeroing via set_earmark(0), and apply_draw,
    // exercising backward-shift deletion under the keyed 2-round mixer.
    for (i, &k) in keys.iter().enumerate() {
        match i % 4 {
            0 => {
                assert!(growing.release_earmark(k, i as u64).is_some());
                assert_eq!(growing.earmark_of(k), 0);
            }
            1 => {
                let intent = growing.set_earmark(k, 0, i as u64).unwrap();
                assert_eq!(
                    intent,
                    LiquidationIntent::SetInsuranceEarmark {
                        intent_id: i as u64,
                        account: k,
                        amount: 0,
                    }
                );
                assert_eq!(growing.earmark_of(k), 0);
            }
            _ => {}
        }
    }

    for (i, &k) in keys.iter().enumerate() {
        if i % 4 >= 2 {
            assert_eq!(growing.earmark_of(k), (i as i128) + 1);
        } else {
            assert_eq!(growing.earmark_of(k), 0);
        }
    }

    // Draw remaining entries and verify balance & empty earmark state.
    let mut expected_drawn = 0_i128;
    for (i, &k) in keys.iter().enumerate() {
        if i % 4 >= 2 {
            let (draw, intent) = growing.apply_draw(k, 5, i as u64);
            assert_eq!(
                draw,
                InsuranceDraw {
                    drawn: 5,
                    remaining_shortfall: 0,
                }
            );
            assert!(matches!(
                intent,
                Some(LiquidationIntent::DrawInsurance { .. })
            ));
            expected_drawn += 5;
        }
    }
    assert_eq!(growing.balance(), 10_000_000 - expected_drawn);
    assert_eq!(growing.free_balance_for(keys[0]), growing.balance());

    // Funds with different seeds are distinct even when balance/config/earmarks match.
    let fund_seed_1 = InsuranceFund::with_hash_seed(500, 16, 1).unwrap();
    let fund_seed_2 = InsuranceFund::with_hash_seed(500, 16, 2).unwrap();
    assert_ne!(fund_seed_1, fund_seed_2);

    let fund_default_a = InsuranceFund::new(500, InsuranceFundConfig::default()).unwrap();
    let fund_default_b = InsuranceFund::with_hash_seed(500, 16, 0).unwrap();
    assert_eq!(fund_default_a, fund_default_b);
}

#[cfg(feature = "serde")]
mod serde_tests {
    use core::fmt;
    use liquidation_rs::{InsuranceFund, InsuranceFundConfig};
    use serde::de::{self, DeserializeSeed, IntoDeserializer, MapAccess, SeqAccess, Visitor};
    use serde::ser::{
        Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
        SerializeTuple, SerializeTupleStruct, SerializeTupleVariant,
    };

    #[derive(Debug, Clone, PartialEq)]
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

    #[derive(Debug)]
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
    impl serde::de::Error for SerdeErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    struct ValSerializer;
    struct SeqSer(Vec<Val>);
    struct StructSer {
        name: &'static str,
        fields: Vec<(&'static str, Val)>,
    }
    struct UnreachableMap;

    impl SerializeSeq for SeqSer {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerdeErr> {
            self.0.push(v.serialize(ValSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTuple for SeqSer {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerdeErr> {
            self.0.push(v.serialize(ValSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTupleStruct for SeqSer {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerdeErr> {
            self.0.push(v.serialize(ValSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Ok(Val::Seq(self.0))
        }
    }
    impl SerializeTupleVariant for SeqSer {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerdeErr> {
            self.0.push(v.serialize(ValSerializer)?);
            Ok(())
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Ok(Val::Seq(self.0))
        }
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
    impl SerializeMap for UnreachableMap {
        type Ok = Val;
        type Error = SerdeErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn end(self) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
    }

    impl serde::Serializer for ValSerializer {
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
        fn serialize_i8(self, _: i8) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_i16(self, _: i16) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_i32(self, _: i32) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_i64(self, _: i64) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_i128(self, v: i128) -> Result<Val, SerdeErr> {
            Ok(Val::I128(v))
        }
        fn serialize_u8(self, _: u8) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_u16(self, _: u16) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_u32(self, _: u32) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_u64(self, v: u64) -> Result<Val, SerdeErr> {
            Ok(Val::U64(v))
        }
        fn serialize_f32(self, _: f32) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
        }
        fn serialize_f64(self, _: f64) -> Result<Val, SerdeErr> {
            Err(SerdeErr("unsupported".into()))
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
    fn issue_44_serde_hash_seed_roundtrip_and_defaulting() {
        let cfg = InsuranceFundConfig {
            allow_penalty_inflows: true,
        };
        let seed = 0x1234_5678_9abc_def0_u64;
        let mut fund = InsuranceFund::with_config_capacity_and_seed(50_000, cfg, 32, seed).unwrap();
        fund.set_earmark(200, 1_000, 1).unwrap();
        fund.set_earmark(100, 500, 2).unwrap();

        let serialized = fund.serialize(ValSerializer).unwrap();
        assert_eq!(
            serialized,
            Val::Struct {
                name: "InsuranceFund",
                fields: vec![
                    ("balance", Val::I128(50_000)),
                    ("config", cfg_val(true)),
                    (
                        "earmarks",
                        Val::Seq(vec![
                            Val::Seq(vec![Val::U64(100), Val::I128(500)]),
                            Val::Seq(vec![Val::U64(200), Val::I128(1_000)]),
                        ])
                    ),
                    ("hash_seed", Val::U64(seed)),
                ],
            }
        );

        let roundtrip =
            <InsuranceFund as de::Deserialize>::deserialize(ValDeserializer(serialized)).unwrap();
        assert_eq!(roundtrip, fund);
        assert_eq!(roundtrip.hash_seed(), seed);
        assert_eq!(roundtrip.earmark_of(100), 500);
        assert_eq!(roundtrip.earmark_of(200), 1_000);
        assert_eq!(roundtrip.free_balance_for(300), 48_500);

        // 4-element positional seq deserialization preserves custom hash_seed.
        let seq_with_seed = Val::Seq(vec![
            Val::I128(50_000),
            cfg_val(true),
            Val::Seq(vec![
                Val::Seq(vec![Val::U64(100), Val::I128(500)]),
                Val::Seq(vec![Val::U64(200), Val::I128(1_000)]),
            ]),
            Val::U64(seed),
        ]);
        let from_seq =
            <InsuranceFund as de::Deserialize>::deserialize(ValDeserializer(seq_with_seed))
                .unwrap();
        assert_eq!(from_seq, fund);
        assert_eq!(from_seq.hash_seed(), seed);

        // Omitted `hash_seed` defaults to 0.
        let map_without_seed = Val::Struct {
            name: "InsuranceFund",
            fields: vec![
                ("balance", Val::I128(1_000)),
                ("config", cfg_val(false)),
                (
                    "earmarks",
                    Val::Seq(vec![Val::Seq(vec![Val::U64(7), Val::I128(42)])]),
                ),
            ],
        };
        let defaulted =
            <InsuranceFund as de::Deserialize>::deserialize(ValDeserializer(map_without_seed))
                .unwrap();
        assert_eq!(defaulted.hash_seed(), 0);
        assert_eq!(defaulted.earmark_of(7), 42);

        // Duplicate `hash_seed` is rejected.
        let dup_seed = Val::Struct {
            name: "InsuranceFund",
            fields: vec![
                ("balance", Val::I128(1_000)),
                ("config", cfg_val(false)),
                ("earmarks", Val::Seq(vec![])),
                ("hash_seed", Val::U64(1)),
                ("hash_seed", Val::U64(2)),
            ],
        };
        assert!(
            <InsuranceFund as de::Deserialize>::deserialize(ValDeserializer(dup_seed)).is_err()
        );
    }
}
