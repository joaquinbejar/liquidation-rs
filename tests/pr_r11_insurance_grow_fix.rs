//! Regression tests for Round 11 `InsuranceFund` `O(K)` bottom-up AVL rebuild in `grow()`:
//! - Issue #97 (`N7-3`): When `OverflowTree` holds `K` colliding keys (e.g., sharing `(b1, b2)`
//!   across bucket doublings up to `2^20` buckets), `EarmarkTable::grow()` previously drained the
//!   tree into a temporary `Vec<(u64, i128)>`, cleared the arena, and rebuilt the tree by `K`
//!   top-down `AVL::insert` calls (`O(K log K)` with rotations and pointer-chasing). Now `grow()`
//!   walks `OverflowTree` in sorted `account` order, directly places keys that fit in the grown
//!   primary buckets, collects still-spilling `AvlNode`s in sorted order (merging any rare primary
//!   spills in `O(K)`), and links the balanced AVL tree bottom-up in exact `O(K)` time with zero
//!   key comparisons and zero rotations.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[cfg(feature = "serde")]
use liquidation_rs::InsuranceFundConfig;
use liquidation_rs::{InsuranceDraw, InsuranceFund, LiquidationIntent};

const SPLITMIX_C0: u64 = 0x9e37_79b9_7f4a_7c15;
const SPLITMIX_M1: u64 = 0xbf58_476d_1ce4_e5b9;
const SPLITMIX_M2: u64 = 0x94d0_49bb_1331_11eb;
const SEED_MIX_C: u64 = 0x517c_c1b7_2722_0a95;

#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(SPLITMIX_C0);
    x = (x ^ (x >> 30)).wrapping_mul(SPLITMIX_M1);
    x = (x ^ (x >> 27)).wrapping_mul(SPLITMIX_M2);
    x ^ (x >> 31)
}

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

const fn invert_hash_account(target: u64, seed: u64) -> u64 {
    let h1 = inv_splitmix64(target) ^ seed.rotate_left(31) ^ SEED_MIX_C;
    inv_splitmix64(h1) ^ seed
}

/// Constructs an account ID at `seed = 0` whose `(b1, b2)` bucket pair is `(0, 1)` for EVERY
/// power-of-two bucket count up to `2^20` buckets (`8,388,608` slots).
///
/// Low 20 bits of `h` are 0 (`b1 = 0`), and bits `32..52` of `h` are 0 (`b2_raw = 0 == b1`, so
/// `b2 = 1`), leaving 24 free bits (`1..=16_777_215`) across bits `20..32` and `52..64`.
fn same_bucket_pair_0_1_id(index: usize) -> u64 {
    let i = index as u64;
    let lo12 = i & 0xfff;
    let hi12 = (i >> 12) & 0xfff;
    let target = (lo12 << 20) | (hi12 << 52);
    invert_hash_account(target, 0)
}

#[test]
fn issue_97_50k_same_bucket_pair_multiple_doublings_preserves_exact_state_and_bounds_pause() {
    let total_keys = 50_000_usize;
    let initial_balance = 1_000_000_000_000_i128;

    // Start at capacity 6,144 (`max_load = 6,144`, 1,024 buckets).
    // Inserting 50,000 keys all sharing `(b1=0, b2=1)` triggers `grow()` at:
    // 6,144 -> 12,288 -> 24,576 -> 49,152 (with ~49,136 nodes sitting in OverflowTree!).
    let mut fund = InsuranceFund::with_capacity(initial_balance, 6_144).unwrap();
    let mut oracle: BTreeMap<u64, i128> = BTreeMap::new();
    let mut ids = Vec::with_capacity(total_keys);

    let mut slowest_set = Duration::ZERO;
    for i in 1..=total_keys {
        let id = same_bucket_pair_0_1_id(i);
        let amt = 100 + i128::from((i as u64) % 97);
        ids.push(id);
        oracle.insert(id, amt);

        let t0 = Instant::now();
        let intent = fund.set_earmark(id, amt, i as u64).unwrap();
        let dt = t0.elapsed();
        if dt > slowest_set {
            slowest_set = dt;
        }
        assert_eq!(
            intent,
            LiquidationIntent::SetInsuranceEarmark {
                intent_id: i as u64,
                account: id,
                amount: amt,
            }
        );
    }

    assert_eq!(fund.hash_seed(), 0);
    // Even in unoptimized debug builds, the slowest single `grow()` with ~49k overflow nodes
    // must complete well under 1 second.
    assert!(
        slowest_set < Duration::from_secs(1),
        "slowest set_earmark (grow pause at ~49k overflow nodes) took too long: {slowest_set:?}"
    );

    // Verify exact earmark preservation and total earmark conservation across all 50,000 accounts.
    let mut expected_total: i128 = oracle.values().sum();
    assert_eq!(
        fund.free_balance_for(u64::MAX - 7),
        initial_balance - expected_total
    );
    for (&acct, &amt) in &oracle {
        assert_eq!(fund.earmark_of(acct), amt);
        assert_eq!(
            fund.free_balance_for(acct),
            initial_balance - (expected_total - amt)
        );
    }

    // Exercise post-grow updates, removals, draws, and re-insertions on the rebuilt AVL tree.
    let mut expected_balance = initial_balance;
    for (idx, &acct) in ids.iter().enumerate().step_by(5) {
        let old_amt = oracle.remove(&acct).unwrap();
        expected_total -= old_amt;
        if idx % 10 == 0 {
            let rel = fund
                .release_earmark(acct, 1_000_000 + idx as u64)
                .expect("earmark existed");
            assert_eq!(
                rel,
                LiquidationIntent::ReleaseInsuranceEarmark {
                    intent_id: 1_000_000 + idx as u64,
                    account: acct,
                }
            );
        } else {
            let (draw, intent) = fund.apply_draw(acct, 25, 1_000_000 + idx as u64);
            assert_eq!(
                draw,
                InsuranceDraw {
                    drawn: 25,
                    remaining_shortfall: 0,
                }
            );
            assert_eq!(
                intent,
                Some(LiquidationIntent::DrawInsurance {
                    intent_id: 1_000_000 + idx as u64,
                    account: acct,
                    amount: 25,
                })
            );
            expected_balance -= 25;
        }
        assert_eq!(fund.earmark_of(acct), 0);
    }

    // Re-insert half of the removed keys with new amounts and verify against oracle.
    for (idx, &acct) in ids.iter().enumerate().step_by(10) {
        let new_amt = 333 + i128::from((idx as u64) % 19);
        fund.set_earmark(acct, new_amt, 2_000_000 + idx as u64)
            .unwrap();
        oracle.insert(acct, new_amt);
        expected_total += new_amt;
    }

    assert_eq!(fund.balance(), expected_balance);
    assert_eq!(
        fund.free_balance_for(u64::MAX - 7),
        expected_balance - expected_total
    );
    for (&acct, &amt) in &oracle {
        assert_eq!(fund.earmark_of(acct), amt);
    }
    for (idx, &acct) in ids.iter().enumerate().step_by(5) {
        if idx % 10 != 0 {
            assert_eq!(fund.earmark_of(acct), 0);
        }
    }

    // Compare PartialEq against an independently preallocated fund populated in reverse order.
    let mut f_prealloc = InsuranceFund::with_capacity(expected_balance, 98_304).unwrap();
    for (seq, (&acct, &amt)) in oracle.iter().rev().enumerate() {
        f_prealloc
            .set_earmark(acct, amt, 3_000_000 + seq as u64)
            .unwrap();
    }
    assert_eq!(fund, f_prealloc);
}

#[test]
fn issue_97_mixed_honest_primary_and_40k_overflow_grow_pause_is_linear_and_exact() {
    // Mirrors the issue #97 failing scenario (I8): preallocate 98,304 capacity (16,384 buckets),
    // insert 58,304 random honest IDs + 40,000 same-(b1, b2) IDs (= 98,304 = max_load), then
    // insert one more key to trigger grow() (16,384 -> 32,768 buckets) while ~39,984 keys sit in
    // OverflowTree.
    let capacity = 98_304_usize;
    let honest_count = 58_304_usize;
    let collide_count = 40_000_usize;
    let initial_balance = 10_000_000_000_000_i128;

    let mut fund = InsuranceFund::with_capacity(initial_balance, capacity).unwrap();
    let mut oracle: BTreeMap<u64, i128> = BTreeMap::new();

    for i in 0..honest_count {
        let id = splitmix64((i as u64).wrapping_add(1));
        let amt = 50 + i128::from((i as u64) % 23);
        fund.set_earmark(id, amt, i as u64).unwrap();
        oracle.insert(id, amt);
    }
    for i in 1..=collide_count {
        let id = same_bucket_pair_0_1_id(i);
        let amt = 80 + i128::from((i as u64) % 29);
        fund.set_earmark(id, amt, (honest_count + i) as u64)
            .unwrap();
        oracle.insert(id, amt);
    }
    assert_eq!(oracle.len(), capacity);

    // Measure the growing call (98,305th distinct account).
    let trigger_id = same_bucket_pair_0_1_id(collide_count + 1);
    let t_grow = Instant::now();
    fund.set_earmark(trigger_id, 777, 999_999).unwrap();
    let grow_elapsed = t_grow.elapsed();
    oracle.insert(trigger_id, 777);

    assert!(
        grow_elapsed < Duration::from_secs(1),
        "single growing set_earmark with ~40k overflow + ~58k primary took {grow_elapsed:?}"
    );

    // Also measure a 10x smaller overflow grow (4k overflow + 8k total) to sanity-check scaling.
    let small_cap = 12_288_usize;
    let mut small_fund = InsuranceFund::with_capacity(initial_balance, small_cap).unwrap();
    for i in 0..8_288_usize {
        small_fund
            .set_earmark(splitmix64((i as u64).wrapping_add(1)), 50, i as u64)
            .unwrap();
    }
    for i in 1..=4_000_usize {
        small_fund
            .set_earmark(same_bucket_pair_0_1_id(i), 80, (10_000 + i) as u64)
            .unwrap();
    }
    let t_small_grow = Instant::now();
    small_fund
        .set_earmark(same_bucket_pair_0_1_id(4_001), 777, 999_998)
        .unwrap();
    let small_grow_elapsed = t_small_grow.elapsed();
    assert!(
        small_grow_elapsed < Duration::from_millis(500),
        "small grow unexpectedly slow: {small_grow_elapsed:?}"
    );

    // Verify all 98,305 accounts + total balance after grow().
    let expected_total: i128 = oracle.values().sum();
    assert_eq!(
        fund.free_balance_for(u64::MAX - 3),
        initial_balance - expected_total
    );
    for (&acct, &amt) in &oracle {
        assert_eq!(fund.earmark_of(acct), amt);
    }

    // Remove 10,000 colliding keys and 10,000 honest keys, then trigger a second grow via additional
    // inserts and verify everything stays exact.
    for i in (1..=20_000_usize).step_by(2) {
        let id = same_bucket_pair_0_1_id(i);
        oracle.remove(&id).unwrap();
        assert!(fund.release_earmark(id, 2_000_000 + i as u64).is_some());
        assert_eq!(fund.earmark_of(id), 0);
    }
    for i in (0..20_000_usize).step_by(2) {
        let id = splitmix64((i as u64).wrapping_add(1));
        oracle.remove(&id).unwrap();
        assert!(fund.release_earmark(id, 3_000_000 + i as u64).is_some());
        assert_eq!(fund.earmark_of(id), 0);
    }
    let remaining_total: i128 = oracle.values().sum();
    assert_eq!(
        fund.free_balance_for(u64::MAX - 3),
        initial_balance - remaining_total
    );
    for (&acct, &amt) in &oracle {
        assert_eq!(fund.earmark_of(acct), amt);
    }
}

#[cfg(feature = "serde")]
#[test]
fn issue_97_grown_overflow_fund_matches_preallocated_partial_eq_and_serde_bytes() {
    let initial_balance = 10_000_000_000_i128;
    // Small dynamic fund starting at 0 capacity, growing across multiple doublings while holding
    // a 2,500-key same-(b1, b2) cluster + 2,500 honest keys + deletes + updates.
    let mut f_dyn = InsuranceFund::new(initial_balance, InsuranceFundConfig::default()).unwrap();
    let mut f_prealloc = InsuranceFund::with_capacity(initial_balance, 16_384).unwrap();

    let cluster: Vec<u64> = (1..=2_500_usize).map(same_bucket_pair_0_1_id).collect();
    let honest: Vec<u64> = (1..=2_500_u64).map(|i| splitmix64(i + 888_888)).collect();

    for (i, &acct) in cluster.iter().chain(honest.iter()).enumerate() {
        let amt = 25 + i128::from((i as u64) % 17);
        f_dyn.set_earmark(acct, amt, i as u64).unwrap();
    }
    // Also populate in interleaved reverse order on f_prealloc.
    for (i, &acct) in honest.iter().rev().chain(cluster.iter().rev()).enumerate() {
        let orig_idx = if i < honest.len() {
            cluster.len() + (honest.len() - 1 - i)
        } else {
            cluster.len() - 1 - (i - honest.len())
        };
        let amt = 25 + i128::from((orig_idx as u64) % 17);
        f_prealloc.set_earmark(acct, amt, i as u64).unwrap();
    }

    // Mutate both identically after `f_dyn` has grown repeatedly with overflow active.
    for (step, &acct) in cluster.iter().enumerate().step_by(7) {
        let _ = f_dyn.release_earmark(acct, 100_000 + step as u64);
        let _ = f_prealloc.release_earmark(acct, 100_000 + step as u64);
    }
    for (step, &acct) in honest.iter().enumerate().step_by(9) {
        let _ = f_dyn.apply_draw(acct, 11, 200_000 + step as u64);
        let _ = f_prealloc.apply_draw(acct, 11, 200_000 + step as u64);
    }

    assert_eq!(f_dyn, f_prealloc);

    use core::fmt;
    use serde::ser::{
        self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
        SerializeTuple, SerializeTupleStruct, SerializeTupleVariant,
    };

    #[derive(Debug)]
    struct SerErr(String);
    impl fmt::Display for SerErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }
    impl std::error::Error for SerErr {}
    impl ser::Error for SerErr {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }
    struct BytesSer(Vec<u8>);
    impl BytesSer {
        fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>, SerErr> {
            let mut s = Self(Vec::new());
            v.serialize(&mut s)?;
            Ok(s.0)
        }
    }
    impl ser::Serializer for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        type SerializeSeq = Self;
        type SerializeTuple = Self;
        type SerializeTupleStruct = Self;
        type SerializeTupleVariant = Self;
        type SerializeMap = Self;
        type SerializeStruct = Self;
        type SerializeStructVariant = Self;

        fn serialize_bool(self, v: bool) -> Result<(), SerErr> {
            self.0.push(u8::from(v));
            Ok(())
        }
        fn serialize_i8(self, v: i8) -> Result<(), SerErr> {
            self.0.push(v as u8);
            Ok(())
        }
        fn serialize_i16(self, v: i16) -> Result<(), SerErr> {
            self.0.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_i32(self, v: i32) -> Result<(), SerErr> {
            self.0.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_i64(self, v: i64) -> Result<(), SerErr> {
            self.0.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_i128(self, v: i128) -> Result<(), SerErr> {
            self.0.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_u8(self, v: u8) -> Result<(), SerErr> {
            self.0.push(v);
            Ok(())
        }
        fn serialize_u16(self, v: u16) -> Result<(), SerErr> {
            self.0.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_u32(self, v: u32) -> Result<(), SerErr> {
            self.0.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_u64(self, v: u64) -> Result<(), SerErr> {
            self.0.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        fn serialize_f32(self, _: f32) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_f64(self, _: f64) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_char(self, _: char) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_str(self, _: &str) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_none(self) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_unit(self) -> Result<(), SerErr> {
            Ok(())
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<(), SerErr> {
            Ok(())
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            idx: u32,
            _: &'static str,
        ) -> Result<(), SerErr> {
            self.serialize_u32(idx)
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            v: &T,
        ) -> Result<(), SerErr> {
            v.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            idx: u32,
            _: &'static str,
            v: &T,
        ) -> Result<(), SerErr> {
            self.serialize_u32(idx)?;
            v.serialize(self)
        }
        fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, SerErr> {
            self.serialize_u64(len.unwrap_or(0) as u64)?;
            Ok(self)
        }
        fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, SerErr> {
            self.serialize_u64(len as u64)?;
            Ok(self)
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            len: usize,
        ) -> Result<Self::SerializeTupleStruct, SerErr> {
            self.serialize_u64(len as u64)?;
            Ok(self)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            idx: u32,
            _: &'static str,
            len: usize,
        ) -> Result<Self::SerializeTupleVariant, SerErr> {
            self.serialize_u32(idx)?;
            self.serialize_u64(len as u64)?;
            Ok(self)
        }
        fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, SerErr> {
            self.serialize_u64(len.unwrap_or(0) as u64)?;
            Ok(self)
        }
        fn serialize_struct(
            self,
            _: &'static str,
            len: usize,
        ) -> Result<Self::SerializeStruct, SerErr> {
            self.serialize_u64(len as u64)?;
            Ok(self)
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            idx: u32,
            _: &'static str,
            len: usize,
        ) -> Result<Self::SerializeStructVariant, SerErr> {
            self.serialize_u32(idx)?;
            self.serialize_u64(len as u64)?;
            Ok(self)
        }
    }
    impl SerializeSeq for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            v.serialize(&mut **self)
        }
        fn end(self) -> Result<(), SerErr> {
            Ok(())
        }
    }
    impl SerializeTuple for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            v.serialize(&mut **self)
        }
        fn end(self) -> Result<(), SerErr> {
            Ok(())
        }
    }
    impl SerializeTupleStruct for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            v.serialize(&mut **self)
        }
        fn end(self) -> Result<(), SerErr> {
            Ok(())
        }
    }
    impl SerializeTupleVariant for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            v.serialize(&mut **self)
        }
        fn end(self) -> Result<(), SerErr> {
            Ok(())
        }
    }
    impl SerializeMap for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, k: &T) -> Result<(), SerErr> {
            k.serialize(&mut **self)
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), SerErr> {
            v.serialize(&mut **self)
        }
        fn end(self) -> Result<(), SerErr> {
            Ok(())
        }
    }
    impl SerializeStruct for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            k: &'static str,
            v: &T,
        ) -> Result<(), SerErr> {
            self.0.extend_from_slice(k.as_bytes());
            v.serialize(&mut **self)
        }
        fn end(self) -> Result<(), SerErr> {
            Ok(())
        }
    }
    impl SerializeStructVariant for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            k: &'static str,
            v: &T,
        ) -> Result<(), SerErr> {
            self.0.extend_from_slice(k.as_bytes());
            v.serialize(&mut **self)
        }
        fn end(self) -> Result<(), SerErr> {
            Ok(())
        }
    }

    let bytes_dyn = BytesSer::encode(&f_dyn).unwrap();
    let bytes_prealloc = BytesSer::encode(&f_prealloc).unwrap();
    assert_eq!(bytes_dyn, bytes_prealloc);
}
