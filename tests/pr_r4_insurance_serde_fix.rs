//! Regression tests for issue #52:
//! `InsuranceFund` deserialization must reject earmarks whose sum exceeds `balance`.

#[cfg(feature = "serde")]
mod serde_tests {
    use core::fmt;
    use liquidation_rs::{InsuranceDraw, InsuranceFund, InsuranceFundConfig, LiquidationIntent};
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
        Struct { fields: Vec<(&'static str, Val)> },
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
        fn serialize_struct(self, _: &'static str, len: usize) -> Result<StructSer, SerdeErr> {
            Ok(StructSer {
                fields: Vec::with_capacity(len),
            })
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            len: usize,
        ) -> Result<StructSer, SerdeErr> {
            Ok(StructSer {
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
                Val::Struct { fields } => visitor.visit_map(ValStructMap {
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
                Val::Struct { fields } => visitor.visit_map(ValStructMap {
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
            fields: vec![("allow_penalty_inflows", Val::Bool(allow_penalty_inflows))],
        }
    }

    fn earmarks_val(entries: &[(u64, i128)]) -> Val {
        Val::Seq(
            entries
                .iter()
                .map(|&(acct, amt)| Val::Seq(vec![Val::U64(acct), Val::I128(amt)]))
                .collect(),
        )
    }

    fn deserialize_fund(val: Val) -> Result<InsuranceFund, SerdeErr> {
        <InsuranceFund as de::Deserialize>::deserialize(ValDeserializer(val))
    }

    #[test]
    fn issue_52_rejects_overcommitted_earmarks_in_map_and_seq() {
        // Reproduce exact issue #52 scenario: serialize valid fund with balance 1000 and
        // earmarks [(7, 600), (8, 400)], tamper balance -> 100, and deserialize.
        let mut orig = InsuranceFund::new(
            1_000,
            InsuranceFundConfig {
                allow_penalty_inflows: true,
            },
        )
        .unwrap();
        orig.set_earmark(7, 600, 1).unwrap();
        orig.set_earmark(8, 400, 2).unwrap();

        let mut tampered = orig.serialize(ValSerializer).unwrap();
        if let Val::Struct { ref mut fields } = tampered {
            for (k, v) in fields.iter_mut() {
                if *k == "balance" {
                    *v = Val::I128(100);
                }
            }
        } else {
            panic!("expected struct serialization");
        }
        let err = deserialize_fund(tampered).unwrap_err();
        assert!(
            err.to_string().contains("earmarks exceed balance"),
            "unexpected error: {err}"
        );

        // Explicit map payload with balance = 100 and earmarks = [(7, 600), (8, 400)].
        let map_overcommitted = Val::Struct {
            fields: vec![
                ("balance", Val::I128(100)),
                ("config", cfg_val(false)),
                ("earmarks", earmarks_val(&[(7, 600), (8, 400)])),
            ],
        };
        let err = deserialize_fund(map_overcommitted).unwrap_err();
        assert!(
            err.to_string().contains("earmarks exceed balance"),
            "unexpected error: {err}"
        );

        // Map payload that also includes matching total_earmarked = 1000 must still be rejected.
        let map_with_matching_total = Val::Struct {
            fields: vec![
                ("balance", Val::I128(100)),
                ("config", cfg_val(true)),
                ("earmarks", earmarks_val(&[(7, 600), (8, 400)])),
                ("total_earmarked", Val::I128(1_000)),
                ("hash_seed", Val::U64(42)),
            ],
        };
        let err = deserialize_fund(map_with_matching_total).unwrap_err();
        assert!(
            err.to_string().contains("earmarks exceed balance"),
            "unexpected error: {err}"
        );

        // 3-element seq deserialization with balance = 100 and earmarks = [(7, 600), (8, 400)].
        let seq3_overcommitted = Val::Seq(vec![
            Val::I128(100),
            cfg_val(true),
            earmarks_val(&[(7, 600), (8, 400)]),
        ]);
        let err = deserialize_fund(seq3_overcommitted).unwrap_err();
        assert!(
            err.to_string().contains("earmarks exceed balance"),
            "unexpected error: {err}"
        );

        // 4-element seq deserialization (including hash_seed) with balance = 100 and earmarks = [(7, 600), (8, 400)].
        let seq4_overcommitted = Val::Seq(vec![
            Val::I128(100),
            cfg_val(false),
            earmarks_val(&[(7, 600), (8, 400)]),
            Val::U64(0xdead_beef),
        ]);
        let err = deserialize_fund(seq4_overcommitted).unwrap_err();
        assert!(
            err.to_string().contains("earmarks exceed balance"),
            "unexpected error: {err}"
        );

        // Single earmark exceeding balance is also rejected.
        let single_overcommitted = Val::Struct {
            fields: vec![
                ("balance", Val::I128(100)),
                ("config", cfg_val(false)),
                ("earmarks", earmarks_val(&[(7, 101)])),
            ],
        };
        let err = deserialize_fund(single_overcommitted).unwrap_err();
        assert!(
            err.to_string().contains("earmarks exceed balance"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn issue_52_accepts_earmarks_within_or_equal_to_balance() {
        // Exact equality: balance = 1000, earmarks = [(7, 600), (8, 400)].
        let map_exact = Val::Struct {
            fields: vec![
                ("balance", Val::I128(1_000)),
                ("config", cfg_val(true)),
                ("earmarks", earmarks_val(&[(7, 600), (8, 400)])),
                ("total_earmarked", Val::I128(1_000)),
            ],
        };
        let mut from_map = deserialize_fund(map_exact).unwrap();
        assert_eq!(from_map.balance(), 1_000);
        assert_eq!(from_map.earmark_of(7), 600);
        assert_eq!(from_map.earmark_of(8), 400);
        assert_eq!(from_map.free_balance_for(7), 600);
        assert_eq!(from_map.free_balance_for(8), 400);
        assert_eq!(from_map.free_balance_for(9), 0);
        let (draw, intent) = from_map.apply_draw(7, 600, 3);
        assert_eq!(
            draw,
            InsuranceDraw {
                drawn: 600,
                remaining_shortfall: 0,
            }
        );
        assert_eq!(
            intent,
            Some(LiquidationIntent::DrawInsurance {
                intent_id: 3,
                account: 7,
                amount: 600,
            })
        );
        assert_eq!(from_map.balance(), 400);

        // Seq exact equality: balance = 1000, earmarks = [(7, 600), (8, 400)].
        let seq_exact = Val::Seq(vec![
            Val::I128(1_000),
            cfg_val(false),
            earmarks_val(&[(7, 600), (8, 400)]),
        ]);
        let from_seq = deserialize_fund(seq_exact).unwrap();
        assert_eq!(from_seq.balance(), 1_000);
        assert_eq!(from_seq.earmark_of(7), 600);
        assert_eq!(from_seq.earmark_of(8), 400);
        assert_eq!(from_seq.free_balance_for(9), 0);

        // Strictly less than balance: balance = 1000, earmarks = [(7, 300), (8, 400)].
        let map_partial = Val::Struct {
            fields: vec![
                ("balance", Val::I128(1_000)),
                ("config", cfg_val(false)),
                ("earmarks", earmarks_val(&[(7, 300), (8, 400)])),
            ],
        };
        let partial_map = deserialize_fund(map_partial).unwrap();
        assert_eq!(partial_map.free_balance_for(9), 300);

        let seq_partial = Val::Seq(vec![
            Val::I128(1_000),
            cfg_val(true),
            earmarks_val(&[(7, 300), (8, 400)]),
            Val::U64(99),
        ]);
        let partial_seq = deserialize_fund(seq_partial).unwrap();
        assert_eq!(partial_seq.hash_seed(), 99);
        assert_eq!(partial_seq.free_balance_for(9), 300);

        // Zero balance with zero-amount or empty earmarks succeeds.
        let zero_fund = Val::Struct {
            fields: vec![
                ("balance", Val::I128(0)),
                ("config", cfg_val(false)),
                ("earmarks", earmarks_val(&[(7, 0)])),
            ],
        };
        let zero = deserialize_fund(zero_fund).unwrap();
        assert_eq!(zero.balance(), 0);
        assert_eq!(zero.earmark_of(7), 0);
    }
}
