//! Regression tests for Round 10 `InsuranceFund` 2-choice bucket + `overflow_count` fixes:
//! - Issue #44 (`R6-P1` / `R6-2`): Replace Robin Hood displacement and backward-shift deletion
//!   with 2-choice fixed-size 8-slot buckets and `O(1)` in-bucket swap-remove so consecutive-home
//!   runs (`40,000` IDs in a `65,536`-slot table at `seed = 0`) never trigger `O(run)` cascading
//!   displacements or backward shifts on head `set_earmark` / `release_earmark`.
//! - Issue #88 (`N6-2`): Gate `OverflowTree` descent on canonical per-bucket `overflow_count > 0`
//!   so absent lookups on non-colliding buckets skip the tree completely (`O(1)`), and drain both
//!   primary buckets and `OverflowTree` inside `grow()` so spilled keys migrate back into primary
//!   buckets when the table grows.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use liquidation_rs::{InsuranceDraw, InsuranceFund, InsuranceFundConfig, LiquidationIntent};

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

#[inline]
const fn hash_account(account: u64, seed: u64) -> u64 {
    let h1 = splitmix64(account ^ seed);
    splitmix64(h1 ^ seed.rotate_left(31) ^ SEED_MIX_C)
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

#[test]
fn issue_44_r6_p1_r6_2_consecutive_home_run_40k_head_churn_stays_o1() {
    let table_slots = 65_536_usize;
    let capacity = 49_152_usize; // load 0.75 in 65,536-slot table
    let run_len = 40_000_usize;
    let initial_balance = 100_000_000_000_i128;

    let mut fund = InsuranceFund::with_capacity(initial_balance, capacity).unwrap();
    let mut oracle: BTreeMap<u64, i128> = BTreeMap::new();

    // Populate 40,000 IDs whose `hash_account(id, 0)` values are consecutive integers `0..40_000`,
    // creating a single 40,000-slot contiguous home run `[0..40_000)` at `seed = 0`.
    let mut run_ids = Vec::with_capacity(run_len);
    for i in 0..run_len {
        let id = invert_hash_account(i as u64, 0);
        debug_assert_eq!(hash_account(id, 0) & ((table_slots as u64) - 1), i as u64);
        run_ids.push(id);
        let amt = 100 + i128::from((i as u64) % 17);
        fund.set_earmark(id, amt, i as u64).unwrap();
        oracle.insert(id, amt);
    }
    assert_eq!(fund.hash_seed(), 0);

    // Repeatedly insert and release keys at the head of the consecutive run (`home = 0`) while
    // keeping all 40,000 run keys live. Under Robin Hood + backward shift, each head insert
    // and release shifted O(40,000) slots; with 2-choice 8-slot buckets + swap-remove, each
    // operation touches only 2 buckets (<= 16 slots).
    let head_ops = 4_000_usize;
    let head_ids: Vec<u64> = (1..=head_ops)
        .map(|k| invert_hash_account((k as u64) << 16, 0))
        .collect();

    let t_head = Instant::now();
    for (step, &head_id) in head_ids.iter().enumerate() {
        let amt = 250 + i128::from((step as u64) % 11);
        let set_intent = fund
            .set_earmark(head_id, amt, 100_000 + step as u64)
            .unwrap();
        assert_eq!(
            set_intent,
            LiquidationIntent::SetInsuranceEarmark {
                intent_id: 100_000 + step as u64,
                account: head_id,
                amount: amt,
            }
        );
        assert_eq!(fund.earmark_of(head_id), amt);

        let rel_intent = fund
            .release_earmark(head_id, 200_000 + step as u64)
            .unwrap();
        assert_eq!(
            rel_intent,
            LiquidationIntent::ReleaseInsuranceEarmark {
                intent_id: 200_000 + step as u64,
                account: head_id,
            }
        );
        assert_eq!(fund.earmark_of(head_id), 0);
    }
    // Also churn the actual slot-0 run head (`run_ids[0]`) repeatedly.
    let head0 = run_ids[0];
    let head0_orig = oracle[&head0];
    for step in 0..head_ops {
        fund.release_earmark(head0, 300_000 + step as u64).unwrap();
        assert_eq!(fund.earmark_of(head0), 0);
        fund.set_earmark(head0, head0_orig, 400_000 + step as u64)
            .unwrap();
        assert_eq!(fund.earmark_of(head0), head0_orig);
    }
    let elapsed = t_head.elapsed();
    assert_eq!(fund.hash_seed(), 0);
    assert!(
        elapsed < Duration::from_secs(2),
        "head set/release along 40k consecutive-home run regressed to O(run): {elapsed:?}"
    );

    // Verify exact agreement with oracle across all 40,000 keys and total free balance.
    let expected_total: i128 = oracle.values().sum();
    assert_eq!(
        fund.free_balance_for(u64::MAX - 9),
        initial_balance - expected_total
    );
    for (&acct, &amt) in &oracle {
        assert_eq!(fund.earmark_of(acct), amt);
    }
}

#[test]
fn issue_88_n6_2_absent_non_colliding_lookups_skip_overflow_tree() {
    let capacity = 49_152_usize; // 65,536 slots = 8,192 buckets (bucket_mask = 8,191)
    let initial_balance = 100_000_000_000_i128;
    let overflow_keys_count = 10_000_usize;

    // Baseline fund with 0 keys in overflow.
    let clean_fund = InsuranceFund::with_capacity(initial_balance, capacity).unwrap();
    // Flooded fund with 10,000 keys all mapping to (b1=0, b2=1), forcing ~9,984 into OverflowTree.
    let mut flooded_fund = InsuranceFund::with_capacity(initial_balance, capacity).unwrap();

    // Insert 10,000 keys with h = (i as u64) << 45:
    // low 45 bits == 0 => b1 == 0, (h >> 32) = (i << 13) => low 13 bits (mask 8191) == 0 => b2 == 1.
    let mut flooded_ids = Vec::with_capacity(overflow_keys_count);
    for i in 1..=overflow_keys_count {
        let id = invert_hash_account((i as u64) << 45, 0);
        flooded_ids.push(id);
        flooded_fund.set_earmark(id, 42, i as u64).unwrap();
    }

    // Prepare 50,000 absent probe keys whose b1 != 0 (e.g., h = ((k << 1) | 1), so b1 is odd != 0).
    let absent_count = 50_000_usize;
    let absent_non_colliding: Vec<u64> = (1..=absent_count)
        .map(|k| invert_hash_account(((k as u64) << 1) | 1, 0))
        .collect();

    // Measure absent lookups on clean vs flooded fund.
    let t_clean = Instant::now();
    let mut clean_sum = 0_i128;
    for &acct in &absent_non_colliding {
        clean_sum += clean_fund.earmark_of(std::hint::black_box(acct));
    }
    let clean_elapsed = t_clean.elapsed();
    assert_eq!(std::hint::black_box(clean_sum), 0);

    let t_flooded = Instant::now();
    let mut flooded_sum = 0_i128;
    for &acct in &absent_non_colliding {
        flooded_sum += flooded_fund.earmark_of(std::hint::black_box(acct));
    }
    let flooded_elapsed = t_flooded.elapsed();
    assert_eq!(std::hint::black_box(flooded_sum), 0);

    // Non-colliding absent lookups on flooded_fund must stay O(1) (never descending the 10k-node AVL tree).
    let max_allowed = clean_elapsed
        .saturating_mul(6)
        .max(Duration::from_millis(50));
    assert!(
        flooded_elapsed <= max_allowed,
        "absent non-colliding lookups touched OverflowTree: flooded={flooded_elapsed:?} vs clean={clean_elapsed:?}"
    );

    // Meanwhile, colliding lookups on b1 == 0 still find every spilled key accurately, and
    // absent colliding lookups on b1 == 0 still return 0 accurately.
    for &id in &flooded_ids {
        assert_eq!(flooded_fund.earmark_of(id), 42);
    }
    for k in (overflow_keys_count + 1)..=(overflow_keys_count + 500) {
        let absent_b1_zero = invert_hash_account((k as u64) << 45, 0);
        assert_eq!(flooded_fund.earmark_of(absent_b1_zero), 0);
    }

    // Remove all flooded keys and verify lookups & draws match exact empty state.
    for (i, &id) in flooded_ids.iter().enumerate() {
        let (draw, _) = flooded_fund.apply_draw(id, 10, 50_000 + i as u64);
        assert_eq!(
            draw,
            InsuranceDraw {
                drawn: 10,
                remaining_shortfall: 0,
            }
        );
        assert_eq!(flooded_fund.earmark_of(id), 0);
    }
    assert_eq!(
        flooded_fund.balance(),
        initial_balance - (overflow_keys_count as i128) * 10
    );
    assert_eq!(flooded_fund.free_balance_for(0), flooded_fund.balance());
}

#[test]
fn issue_88_n6_2_grow_migrates_overflow_keys_and_preserves_determinism() {
    let initial_balance = 100_000_000_i128;

    // Start from capacity=0 (dynamic growth) and insert keys with h = (i as u64) << 3.
    // While bucket_count <= 8 (mask <= 7), all keys map to b1=0, b2=1, spilling into overflow.
    // Once benign keys force grow() past 64+ buckets, (i << 3) spreads across buckets so spilled
    // keys migrate back into primary buckets.
    let mut f_dyn = InsuranceFund::new(initial_balance, InsuranceFundConfig::default()).unwrap();
    let mut f_prealloc = InsuranceFund::with_capacity(initial_balance, 512).unwrap();
    let mut oracle: BTreeMap<u64, i128> = BTreeMap::new();

    let cluster: Vec<u64> = (1..=48_u64)
        .map(|i| invert_hash_account(i << 3, 0))
        .collect();
    for (i, &acct) in cluster.iter().enumerate() {
        let amt = 50 + i128::from((i as u64) % 7);
        f_dyn.set_earmark(acct, amt, i as u64).unwrap();
        oracle.insert(acct, amt);
    }
    let benign: Vec<u64> = (1..=400_u64).map(|i| splitmix64(i + 77_000)).collect();
    for (i, &acct) in benign.iter().enumerate() {
        let amt = 20 + i128::from((i as u64) % 5);
        f_dyn.set_earmark(acct, amt, 1_000 + i as u64).unwrap();
        oracle.insert(acct, amt);
    }

    // Populate preallocated fund in reverse order.
    for (acct, amt) in oracle.iter().rev() {
        f_prealloc.set_earmark(*acct, *amt, 1).unwrap();
    }

    assert_eq!(f_dyn, f_prealloc);
    for (&acct, &amt) in &oracle {
        assert_eq!(f_dyn.earmark_of(acct), amt);
        assert_eq!(f_prealloc.earmark_of(acct), amt);
    }

    // Update, zero-out, release, and draw across both migrated cluster and benign keys.
    for (i, &acct) in cluster.iter().enumerate() {
        match i % 4 {
            0 => {
                f_dyn.release_earmark(acct, 10_000 + i as u64).unwrap();
                f_prealloc.release_earmark(acct, 10_000 + i as u64).unwrap();
                oracle.remove(&acct);
            }
            1 => {
                f_dyn.set_earmark(acct, 0, 10_000 + i as u64).unwrap();
                f_prealloc.set_earmark(acct, 0, 10_000 + i as u64).unwrap();
                oracle.remove(&acct);
            }
            2 => {
                f_dyn.set_earmark(acct, 99, 10_000 + i as u64).unwrap();
                f_prealloc.set_earmark(acct, 99, 10_000 + i as u64).unwrap();
                oracle.insert(acct, 99);
            }
            _ => {
                let (d1, _) = f_dyn.apply_draw(acct, 12, 10_000 + i as u64);
                let (d2, _) = f_prealloc.apply_draw(acct, 12, 10_000 + i as u64);
                assert_eq!(d1, d2);
                oracle.remove(&acct);
            }
        }
    }

    assert_eq!(f_dyn, f_prealloc);
    assert_eq!(f_dyn.balance(), f_prealloc.balance());
    let expected_total: i128 = oracle.values().sum();
    assert_eq!(
        f_dyn.free_balance_for(u64::MAX - 1),
        f_dyn.balance() - expected_total
    );
    for (&acct, &amt) in &oracle {
        assert_eq!(f_dyn.earmark_of(acct), amt);
    }
}

#[cfg(feature = "serde")]
#[test]
fn issue_44_and_88_serde_bytes_identical_across_bucket_growth_and_overflow() {
    let initial_balance = 100_000_000_i128;
    let mut f_dyn = InsuranceFund::new(initial_balance, InsuranceFundConfig::default()).unwrap();
    let mut f_prealloc = InsuranceFund::with_capacity(initial_balance, 2_048).unwrap();

    let cluster: Vec<u64> = (1..=80_u64)
        .map(|i| invert_hash_account(i << 45, 0))
        .collect();
    let benign: Vec<u64> = (1..=300_u64).map(|i| splitmix64(i + 12_345)).collect();

    for (i, &acct) in cluster.iter().chain(benign.iter()).enumerate() {
        let amt = 10 + i128::from((i as u64) % 9);
        f_dyn.set_earmark(acct, amt, i as u64).unwrap();
    }
    for (i, &acct) in benign.iter().rev().chain(cluster.iter().rev()).enumerate() {
        let orig_idx = if i < benign.len() {
            cluster.len() + (benign.len() - 1 - i)
        } else {
            cluster.len() - 1 - (i - benign.len())
        };
        let amt = 10 + i128::from((orig_idx as u64) % 9);
        f_prealloc.set_earmark(acct, amt, i as u64).unwrap();
    }

    assert_eq!(f_dyn, f_prealloc);

    // Use serde_json (dev-dependency is not in Cargo.toml, so test deterministic Serialize via a simple field recorder).
    // Note: Cargo.toml doesn't depend on serde_json in liquidation-rs, so we check serde::Serialize directly.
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
            _: u32,
            _: &'static str,
        ) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            value: &T,
        ) -> Result<(), SerErr> {
            value.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &T,
        ) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_seq(self, len: Option<usize>) -> Result<Self, SerErr> {
            let len = len.ok_or_else(|| SerErr("unknown len".into()))?;
            self.serialize_u64(len as u64)?;
            Ok(self)
        }
        fn serialize_tuple(self, _: usize) -> Result<Self, SerErr> {
            Ok(self)
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Self, SerErr> {
            Ok(self)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self, SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self, SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self, SerErr> {
            Ok(self)
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self, SerErr> {
            Err(SerErr("unsupported".into()))
        }
    }
    impl SerializeSeq for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerErr> {
            value.serialize(&mut **self)
        }
        fn end(self) -> Result<(), SerErr> {
            Ok(())
        }
    }
    impl SerializeTuple for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerErr> {
            value.serialize(&mut **self)
        }
        fn end(self) -> Result<(), SerErr> {
            Ok(())
        }
    }
    impl SerializeTupleStruct for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), SerErr> {
            value.serialize(&mut **self)
        }
        fn end(self) -> Result<(), SerErr> {
            Ok(())
        }
    }
    impl SerializeTupleVariant for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn end(self) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
    }
    impl SerializeMap for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_key<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn serialize_value<T: ?Sized + Serialize>(&mut self, _: &T) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn end(self) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
    }
    impl SerializeStruct for &mut BytesSer {
        type Ok = ();
        type Error = SerErr;
        fn serialize_field<T: ?Sized + Serialize>(
            &mut self,
            _: &'static str,
            value: &T,
        ) -> Result<(), SerErr> {
            value.serialize(&mut **self)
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
            _: &'static str,
            _: &T,
        ) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
        fn end(self) -> Result<(), SerErr> {
            Err(SerErr("unsupported".into()))
        }
    }

    assert_eq!(
        BytesSer::encode(&f_dyn).unwrap(),
        BytesSer::encode(&f_prealloc).unwrap()
    );
}
