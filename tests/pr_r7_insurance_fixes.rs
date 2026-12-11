//! Regression tests for Round 7 insurance fixes (updated for Round 8 Robin Hood + AVL overflow):
//! - Issue #44 (R4-P2 / R5-P2): Adversarial `hash_account` collisions (for seed 0 or a leaked
//!   custom seed) are bounded without `hash_seed` rotation or full-table rehashes via Robin Hood
//!   probing + deterministic arena AVL overflow tree.
//! - Issue #67 (N4-1): Fixed 4-field `InsuranceFund` serialization so non-self-describing
//!   sequential binary formats (bincode/postcard-style) round-trip for `hash_seed == 0`
//!   standalone and embedded in structs/tuples without trailing-field misalignment.

use std::time::{Duration, Instant};

use liquidation_rs::{InsuranceDraw, InsuranceFund, InsuranceFundConfig};

const SPLITMIX_C0: u64 = 0x9e37_79b9_7f4a_7c15;
const SPLITMIX_M1: u64 = 0xbf58_476d_1ce4_e5b9;
const SPLITMIX_M2: u64 = 0x94d0_49bb_1331_11eb;
const SEED_MIX_C: u64 = 0x517c_c1b7_2722_0a95;

const fn mod_inv_odd_u64(a: u64) -> u64 {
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

const fn forward_hash_account(account: u64, seed: u64) -> u64 {
    let h1 = forward_splitmix64(account ^ seed);
    forward_splitmix64(h1 ^ seed.rotate_left(31) ^ SEED_MIX_C)
}

const fn invert_hash_account(target: u64, seed: u64) -> u64 {
    let h1 = inv_splitmix64(target) ^ seed.rotate_left(31) ^ SEED_MIX_C;
    inv_splitmix64(h1) ^ seed
}

fn colliding_ids_for_seed(count: usize, seed: u64) -> Vec<u64> {
    (1..=count)
        .map(|i| invert_hash_account((i as u64) << 24, seed))
        .collect()
}

fn exercise_fund_ops(fund: &mut InsuranceFund, ids: &[u64], initial_balance: i128) -> Duration {
    let count = ids.len() as i128;
    let t0 = Instant::now();
    for (i, &acct) in ids.iter().enumerate() {
        fund.set_earmark(acct, 10, i as u64).unwrap();
    }
    for &acct in ids {
        assert_eq!(fund.earmark_of(acct), 10);
        assert_eq!(
            fund.free_balance_for(acct),
            initial_balance - (count - 1) * 10
        );
    }
    for (i, &acct) in ids.iter().enumerate() {
        let (draw, _) = fund.apply_draw(acct, 7, i as u64);
        assert_eq!(
            draw,
            InsuranceDraw {
                drawn: 7,
                remaining_shortfall: 0,
            }
        );
        assert_eq!(fund.earmark_of(acct), 0);
    }
    assert_eq!(fund.balance(), initial_balance - count * 7);
    t0.elapsed()
}

#[test]
fn issue_44_r4_p2_colliding_ids_for_seed_zero_and_known_seed_stay_o1() {
    let count = 20_000_usize;
    let initial_balance = (count as i128) * 1_000;

    let ids_seed_0 = colliding_ids_for_seed(count, 0);
    for (idx, &acct) in ids_seed_0.iter().enumerate() {
        let h = forward_hash_account(acct, 0);
        assert_eq!(h, ((idx + 1) as u64) << 24);
        assert_eq!(h & ((1_u64 << 24) - 1), 0);
    }

    let custom_seed = 0x5f37_59df_1234_5678_u64;
    let ids_custom = colliding_ids_for_seed(count, custom_seed);
    for (idx, &acct) in ids_custom.iter().enumerate() {
        let h = forward_hash_account(acct, custom_seed);
        assert_eq!(h, ((idx + 1) as u64) << 24);
        assert_eq!(h & ((1_u64 << 24) - 1), 0);
    }

    // 1. Sequential baseline (seed stays 0).
    let seq_ids: Vec<u64> = (0..(count as u64)).collect();
    let mut seq_fund = InsuranceFund::with_capacity(initial_balance, count).unwrap();
    let seq_elapsed = exercise_fund_ops(&mut seq_fund, &seq_ids, initial_balance);
    assert_eq!(seq_fund.hash_seed(), 0);

    // 2. Preallocated default-seed fund attacked with 2-round inverse IDs for seed 0.
    let mut cap_zero_fund = InsuranceFund::with_capacity(initial_balance, count).unwrap();
    let cap_zero_elapsed = exercise_fund_ops(&mut cap_zero_fund, &ids_seed_0, initial_balance);
    assert_eq!(
        cap_zero_fund.hash_seed(),
        0,
        "hash_seed must remain immutable under collision overflow"
    );

    // 3. Zero-capacity dynamic-growth default-seed fund attacked with 2-round inverse IDs for seed 0.
    let mut dyn_zero_fund =
        InsuranceFund::new(initial_balance, InsuranceFundConfig::default()).unwrap();
    let dyn_zero_elapsed = exercise_fund_ops(&mut dyn_zero_fund, &ids_seed_0, initial_balance);
    assert_eq!(dyn_zero_fund.hash_seed(), 0);

    // 4. Custom-seeded fund attacked with IDs crafted for that leaked custom_seed.
    let mut leaked_seed_fund =
        InsuranceFund::with_hash_seed(initial_balance, count, custom_seed).unwrap();
    let leaked_elapsed = exercise_fund_ops(&mut leaked_seed_fund, &ids_custom, initial_balance);
    assert_eq!(
        leaked_seed_fund.hash_seed(),
        custom_seed,
        "custom hash_seed must remain immutable under collision overflow"
    );

    // O(E^2) clustering took >250ms-1.3s at 20k-40k; O(1) with bounded probes runs in a few ms.
    let max_allowed = seq_elapsed
        .saturating_mul(10)
        .max(Duration::from_millis(250));
    assert!(
        cap_zero_elapsed <= max_allowed,
        "default-seed preallocated collision regression: {cap_zero_elapsed:?} vs seq {seq_elapsed:?}"
    );
    assert!(
        dyn_zero_elapsed <= max_allowed,
        "default-seed dynamic-growth collision regression: {dyn_zero_elapsed:?} vs seq {seq_elapsed:?}"
    );
    assert!(
        leaked_elapsed <= max_allowed,
        "leaked-seed collision regression: {leaked_elapsed:?} vs seq {seq_elapsed:?}"
    );
}

#[test]
fn issue_44_r4_p2_normal_traffic_does_not_rotate_seed() {
    let mut default_fund = InsuranceFund::with_capacity(10_000_000, 4_096).unwrap();
    for a in 0..4_096_u64 {
        default_fund.set_earmark(a, 10, a).unwrap();
    }
    assert_eq!(default_fund.hash_seed(), 0);

    let custom_seed = 0x1234_5678_9abc_def0_u64;
    let mut seeded_fund = InsuranceFund::with_hash_seed(10_000_000, 4_096, custom_seed).unwrap();
    for a in 0..4_096_u64 {
        seeded_fund.set_earmark(a, 10, a).unwrap();
    }
    assert_eq!(seeded_fund.hash_seed(), custom_seed);
}

#[cfg(feature = "serde")]
mod binary_serde_tests {
    use core::fmt;
    use liquidation_rs::{InsuranceFund, InsuranceFundConfig};
    use serde::de::{self, DeserializeSeed, SeqAccess, Visitor};
    use serde::ser::{
        self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
        SerializeTuple, SerializeTupleStruct, SerializeTupleVariant,
    };

    #[derive(Debug)]
    struct BinErr(String);
    impl fmt::Display for BinErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }
    impl std::error::Error for BinErr {}
    impl ser::Error for BinErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }
    impl de::Error for BinErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    /// Minimal non-self-describing binary serializer mimicking bincode 1.x / postcard:
    /// structs and tuples write fields strictly sequentially without field names or counts;
    /// variable-length seqs write a `u64` length prefix followed by elements.
    struct BinSerializer {
        out: Vec<u8>,
    }

    impl BinSerializer {
        fn to_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, BinErr> {
            let mut ser = Self { out: Vec::new() };
            value.serialize(&mut ser)?;
            Ok(ser.out)
        }
    }

    impl ser::Serializer for &mut BinSerializer {
        type Ok = ();
        type Error = BinErr;
        type SerializeSeq = Self;
        type SerializeTuple = Self;
        type SerializeTupleStruct = Self;
        type SerializeTupleVariant = Self;
        type SerializeMap = Self;
        type SerializeStruct = Self;
        type SerializeStructVariant = Self;

        fn serialize_bool(self, v: bool) -> Result<(), BinErr> {
            self.out.push(u8::from(v));
            Ok(())
        }
        fn serialize_i8(self, v: i8) -> Result<(), BinErr> {
            self.out.push(v as u8);
            Ok(())
        }
        fn serialize_i16(self, v: i16) -> Result<(), BinErr> {
            self.out.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_i32(self, v: i32) -> Result<(), BinErr> {
            self.out.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_i64(self, v: i64) -> Result<(), BinErr> {
            self.out.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_i128(self, v: i128) -> Result<(), BinErr> {
            self.out.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_u8(self, v: u8) -> Result<(), BinErr> {
            self.out.push(v);
            Ok(())
        }
        fn serialize_u16(self, v: u16) -> Result<(), BinErr> {
            self.out.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_u32(self, v: u32) -> Result<(), BinErr> {
            self.out.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_u64(self, v: u64) -> Result<(), BinErr> {
            self.out.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_f32(self, _: f32) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_f64(self, _: f64) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_char(self, _: char) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_str(self, _: &str) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_none(self) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_unit(self) -> Result<(), BinErr> {
            Ok(())
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<(), BinErr> {
            Ok(())
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            value: &T,
        ) -> Result<(), BinErr> {
            value.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_seq(self, len: Option<usize>) -> Result<Self, BinErr> {
            let len = len.ok_or_else(|| BinErr("unknown seq len".into()))?;
            self.serialize_u64(len as u64)?;
            Ok(self)
        }
        fn serialize_tuple(self, _len: usize) -> Result<Self, BinErr> {
            Ok(self)
        }
        fn serialize_tuple_struct(self, _: &'static str, _len: usize) -> Result<Self, BinErr> {
            Ok(self)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _len: usize,
        ) -> Result<Self, BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self, BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_struct(self, _: &'static str, _len: usize) -> Result<Self, BinErr> {
            Ok(self)
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self, BinErr> {
            Err(BinErr("unsupported".into()))
        }
    }

    impl SerializeSeq for &mut BinSerializer {
        type Ok = ();
        type Error = BinErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BinErr> {
            value.serialize(&mut **self)
        }
        fn end(self) -> Result<(), BinErr> {
            Ok(())
        }
    }

    impl SerializeTuple for &mut BinSerializer {
        type Ok = ();
        type Error = BinErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BinErr> {
            value.serialize(&mut **self)
        }
        fn end(self) -> Result<(), BinErr> {
            Ok(())
        }
    }

    impl SerializeTupleStruct for &mut BinSerializer {
        type Ok = ();
        type Error = BinErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BinErr> {
            value.serialize(&mut **self)
        }
        fn end(self) -> Result<(), BinErr> {
            Ok(())
        }
    }

    impl SerializeTupleVariant for &mut BinSerializer {
        type Ok = ();
        type Error = BinErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn end(self) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
    }

    impl SerializeMap for &mut BinSerializer {
        type Ok = ();
        type Error = BinErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn end(self) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
    }

    impl SerializeStruct for &mut BinSerializer {
        type Ok = ();
        type Error = BinErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            value: &T,
        ) -> Result<(), BinErr> {
            value.serialize(&mut **self)
        }
        fn end(self) -> Result<(), BinErr> {
            Ok(())
        }
    }

    impl SerializeStructVariant for &mut BinSerializer {
        type Ok = ();
        type Error = BinErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            _: &T,
        ) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn end(self) -> Result<(), BinErr> {
            Err(BinErr("unsupported".into()))
        }
    }

    struct BinDeserializer<'de> {
        bytes: &'de [u8],
        pos: usize,
    }

    impl<'de> BinDeserializer<'de> {
        fn from_bytes<T: de::Deserialize<'de>>(bytes: &'de [u8]) -> Result<T, BinErr> {
            let mut de = Self { bytes, pos: 0 };
            let val = T::deserialize(&mut de)?;
            if de.pos != de.bytes.len() {
                return Err(BinErr(format!(
                    "trailing unconsumed bytes: {} of {}",
                    de.bytes.len() - de.pos,
                    de.bytes.len()
                )));
            }
            Ok(val)
        }

        fn read_exact<const N: usize>(&mut self) -> Result<[u8; N], BinErr> {
            if self.bytes.len() - self.pos < N {
                return Err(BinErr("unexpected end of file".into()));
            }
            let mut arr = [0_u8; N];
            arr.copy_from_slice(&self.bytes[self.pos..self.pos + N]);
            self.pos += N;
            Ok(arr)
        }
    }

    struct FixedSeq<'a, 'de> {
        de: &'a mut BinDeserializer<'de>,
        remaining: usize,
    }

    impl<'a, 'de> SeqAccess<'de> for FixedSeq<'a, 'de> {
        type Error = BinErr;

        fn next_element_seed<T: DeserializeSeed<'de>>(
            &mut self,
            seed: T,
        ) -> Result<Option<T::Value>, BinErr> {
            if self.remaining == 0 {
                return Ok(None);
            }
            self.remaining -= 1;
            seed.deserialize(&mut *self.de).map(Some)
        }
    }

    impl<'de> de::Deserializer<'de> for &mut BinDeserializer<'de> {
        type Error = BinErr;

        fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, BinErr> {
            Err(BinErr(
                "non-self-describing binary format does not support deserialize_any".into(),
            ))
        }

        fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BinErr> {
            let [b] = self.read_exact::<1>()?;
            match b {
                0 => visitor.visit_bool(false),
                1 => visitor.visit_bool(true),
                _ => Err(BinErr(format!("invalid bool byte: {b}"))),
            }
        }

        fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BinErr> {
            let [b] = self.read_exact::<1>()?;
            visitor.visit_u8(b)
        }

        fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BinErr> {
            let bytes = self.read_exact::<8>()?;
            visitor.visit_u64(u64::from_le_bytes(bytes))
        }

        fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BinErr> {
            let bytes = self.read_exact::<16>()?;
            visitor.visit_i128(i128::from_le_bytes(bytes))
        }

        fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BinErr> {
            let len_bytes = self.read_exact::<8>()?;
            let len = usize::try_from(u64::from_le_bytes(len_bytes))
                .map_err(|_| BinErr("seq length overflow".into()))?;
            visitor.visit_seq(FixedSeq {
                de: self,
                remaining: len,
            })
        }

        fn deserialize_tuple<V: Visitor<'de>>(
            self,
            len: usize,
            visitor: V,
        ) -> Result<V::Value, BinErr> {
            visitor.visit_seq(FixedSeq {
                de: self,
                remaining: len,
            })
        }

        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            fields: &'static [&'static str],
            visitor: V,
        ) -> Result<V::Value, BinErr> {
            self.deserialize_tuple(fields.len(), visitor)
        }

        serde::forward_to_deserialize_any! {
            i8 i16 i32 i64 u16 u32 f32 f64 char str string bytes byte_buf
            option unit unit_struct newtype_struct tuple_struct map enum
            identifier ignored_any
        }
    }

    #[test]
    fn issue_67_binary_roundtrip_default_seed_and_custom_seed_standalone_and_embedded() {
        for seed in [0_u64, 7_u64] {
            let mut fund = InsuranceFund::with_hash_seed(1_000, 4, seed).unwrap();
            fund.set_earmark(7, 600, 1).unwrap();

            // 1. Standalone round-trip.
            let bytes = BinSerializer::to_bytes(&fund).unwrap();
            let decoded: InsuranceFund = BinDeserializer::from_bytes(&bytes).unwrap();
            assert_eq!(decoded, fund);
            assert_eq!(decoded.hash_seed(), seed);
            assert_eq!(decoded.balance(), 1_000);
            assert_eq!(decoded.earmark_of(7), 600);
            assert_eq!(decoded.free_balance_for(99), 400);

            // 2. Embedded tuple (fund, 0xDEADBEEF_u64, 5_u8) verifying trailing-field alignment.
            let embedded_u8 = (fund.clone(), 0xDEAD_BEEF_u64, 5_u8);
            let embedded_u8_bytes = BinSerializer::to_bytes(&embedded_u8).unwrap();
            let (dec_fund, dec_second, dec_third): (InsuranceFund, u64, u8) =
                BinDeserializer::from_bytes(&embedded_u8_bytes).unwrap();
            assert_eq!(dec_fund, fund);
            assert_eq!(dec_fund.hash_seed(), seed);
            assert_eq!(dec_second, 0xDEAD_BEEF_u64);
            assert_eq!(dec_third, 5_u8);

            // 3. Embedded tuple (fund, 0xDEADBEEF_u64, 0x0102030405060708_u64).
            let embedded_u64 = (fund.clone(), 0xDEAD_BEEF_u64, 0x0102_0304_0506_0708_u64);
            let embedded_u64_bytes = BinSerializer::to_bytes(&embedded_u64).unwrap();
            let (dec_fund_2, dec_second_2, dec_third_2): (InsuranceFund, u64, u64) =
                BinDeserializer::from_bytes(&embedded_u64_bytes).unwrap();
            assert_eq!(dec_fund_2, fund);
            assert_eq!(dec_second_2, 0xDEAD_BEEF_u64);
            assert_eq!(dec_third_2, 0x0102_0304_0506_0708_u64);
        }

        // Default-constructed fund (`InsuranceFund::new`) and `seed = 7` produce identical serialized lengths.
        let mut f0 = InsuranceFund::new(1_000, InsuranceFundConfig::default()).unwrap();
        f0.set_earmark(7, 600, 1).unwrap();
        let mut f7 = InsuranceFund::with_hash_seed(1_000, 4, 7).unwrap();
        f7.set_earmark(7, 600, 1).unwrap();
        assert_eq!(
            BinSerializer::to_bytes(&f0).unwrap().len(),
            BinSerializer::to_bytes(&f7).unwrap().len()
        );

        // Stream / Vec<InsuranceFund> mixing seed = 0 and seed = 7 preserves every element.
        let stream = vec![f0.clone(), f7.clone(), f0.clone()];
        let stream_bytes = BinSerializer::to_bytes(&stream).unwrap();
        let decoded_stream: Vec<InsuranceFund> =
            BinDeserializer::from_bytes(&stream_bytes).unwrap();
        assert_eq!(decoded_stream, stream);
    }

    #[test]
    fn issue_44_and_67_overflow_entries_roundtrip_through_binary_serde_with_immutable_seed() {
        let count = 200_usize;
        let ids = super::colliding_ids_for_seed(count, 0);
        let mut fund = InsuranceFund::with_capacity(100_000, count).unwrap();
        for (i, &id) in ids.iter().enumerate() {
            fund.set_earmark(id, 100, i as u64).unwrap();
        }
        assert_eq!(fund.hash_seed(), 0);

        let bytes = BinSerializer::to_bytes(&fund).unwrap();
        let roundtrip: InsuranceFund = BinDeserializer::from_bytes(&bytes).unwrap();
        assert_eq!(roundtrip, fund);
        assert_eq!(roundtrip.hash_seed(), 0);
        for &id in &ids {
            assert_eq!(roundtrip.earmark_of(id), 100);
        }
    }
}
