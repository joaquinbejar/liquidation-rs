//! Regression tests for Round 8 `InsuranceFund` Robin Hood + arena AVL overflow fixes:
//! - Issue #78 (R5-P1 / N5-3): Drop automatic `hash_seed` rotation; keep `hash_seed` immutable,
//!   maintain `O(1)` zero-allocation operation at load `0.75` (`E = 6,144` and `49,152`, sequential
//!   and random, plus steady-state rolling draws), and guarantee deterministic `PartialEq` and
//!   serialized output independent of table capacity or insertion order.
//! - Issue #44 (R5-P2): Bound worst-case operations under known-seed adversarial collisions
//!   (`2,000` colliding IDs into a `65,536`-slot honest table with `29,491` honest earmarks) to
//!   `O(log K)` via the deterministic arena AVL overflow tree with zero full-table rehashes and
//!   immutable `hash_seed`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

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

fn colliding_ids_for_seed_at_slot(count: usize, seed: u64, slot_offset: u64) -> Vec<u64> {
    (1..=count)
        .map(|i| invert_hash_account(((i as u64) << 24) | slot_offset, seed))
        .collect()
}

#[test]
fn issue_78_r5_p1_load_075_fill_and_rolling_draws_stay_fast_and_never_rotate_seed() {
    for capacity in [6_144_usize, 49_152_usize] {
        for sequential in [true, false] {
            let initial_balance = 10_000_000_000_i128;
            let mut fund = InsuranceFund::with_capacity(initial_balance, capacity).unwrap();
            let mut live = Vec::with_capacity(capacity);

            let t_fill = Instant::now();
            for i in 0..capacity {
                let acct = if sequential {
                    i as u64
                } else {
                    splitmix64((i as u64).wrapping_add(1))
                };
                live.push(acct);
                let intent = fund.set_earmark(acct, 100, i as u64).unwrap();
                assert_eq!(
                    intent,
                    LiquidationIntent::SetInsuranceEarmark {
                        intent_id: i as u64,
                        account: acct,
                        amount: 100,
                    }
                );
            }
            let fill_elapsed = t_fill.elapsed();
            assert_eq!(fund.hash_seed(), 0);
            assert_eq!(
                fund.free_balance_for(u64::MAX - 1),
                initial_balance - (capacity as i128) * 100
            );

            // Steady-state rolling draws + new inserts at load 0.75.
            let steps = capacity * 4;
            let t_roll = Instant::now();
            for step in 0..steps {
                let slot = step % capacity;
                let old_acct = live[slot];
                let (draw, _) = fund.apply_draw(old_acct, 50, (step as u64) + 1_000_000);
                assert_eq!(
                    draw,
                    InsuranceDraw {
                        drawn: 50,
                        remaining_shortfall: 0,
                    }
                );
                let new_acct = if sequential {
                    (capacity + step) as u64
                } else {
                    splitmix64(((capacity + step) as u64).wrapping_add(1))
                };
                live[slot] = new_acct;
                fund.set_earmark(new_acct, 100, (step as u64) + 2_000_000)
                    .unwrap();
            }
            let roll_elapsed = t_roll.elapsed();

            assert_eq!(fund.hash_seed(), 0);
            let expected_balance = initial_balance - (steps as i128) * 50;
            assert_eq!(fund.balance(), expected_balance);
            assert_eq!(
                fund.free_balance_for(u64::MAX - 1),
                expected_balance - (capacity as i128) * 100
            );

            // Even in unoptimized debug builds, 49k fills + 196k rolling steps take well under 1s
            // (previously with 13,677 rehashes at E=49,152, steady state took seconds).
            assert!(
                fill_elapsed < Duration::from_secs(2),
                "load 0.75 fill regressed for E={capacity}, seq={sequential}: {fill_elapsed:?}"
            );
            assert!(
                roll_elapsed < Duration::from_secs(2),
                "load 0.75 rolling draws regressed for E={capacity}, seq={sequential}: {roll_elapsed:?}"
            );
        }
    }
}

#[test]
fn issue_78_n5_3_equality_independent_of_capacity_and_primary_vs_overflow_placement() {
    // 1. Different capacities (4 vs 1024) with colliding + benign entries in different insertion orders.
    let balance = 1_000_000_i128;
    let colliding = colliding_ids_for_seed_at_slot(200, 0, 0);
    let benign: Vec<u64> = (0..50_u64).map(|i| splitmix64(i + 9_999)).collect();

    let mut f_small = InsuranceFund::with_capacity(balance, 4).unwrap();
    let mut f_large = InsuranceFund::with_capacity(balance, 1_024).unwrap();

    let all_entries: Vec<u64> = colliding.iter().chain(benign.iter()).copied().collect();
    for (i, &acct) in all_entries.iter().enumerate() {
        let amt = 10 + i128::from((i as u64) % 11);
        f_small.set_earmark(acct, amt, i as u64).unwrap();
    }
    for (i, &acct) in all_entries.iter().enumerate().rev() {
        let amt = 10 + i128::from((i as u64) % 11);
        f_large.set_earmark(acct, amt, i as u64).unwrap();
    }

    assert_eq!(f_small.hash_seed(), 0);
    assert_eq!(f_large.hash_seed(), 0);
    assert_eq!(f_small, f_large);

    // Mutate, update, zero-out, release, and draw across both primary & overflow entries.
    for (i, &acct) in colliding.iter().enumerate() {
        match i % 4 {
            0 => {
                f_small.release_earmark(acct, i as u64 + 10_000).unwrap();
                f_large.release_earmark(acct, i as u64 + 10_000).unwrap();
            }
            1 => {
                f_small.set_earmark(acct, 0, i as u64 + 10_000).unwrap();
                f_large.set_earmark(acct, 0, i as u64 + 10_000).unwrap();
            }
            2 => {
                f_small.set_earmark(acct, 77, i as u64 + 10_000).unwrap();
                f_large.set_earmark(acct, 77, i as u64 + 10_000).unwrap();
            }
            _ => {
                let (d_s, _) = f_small.apply_draw(acct, 5, i as u64 + 10_000);
                let (d_l, _) = f_large.apply_draw(acct, 5, i as u64 + 10_000);
                assert_eq!(d_s, d_l);
            }
        }
    }
    assert_eq!(f_small, f_large);
    assert_eq!(f_small.balance(), f_large.balance());

    // 2. N5-3 scenario: preallocated 1M-capacity fund vs tight 48,500-capacity fund under 200k ops.
    let live_count = 48_500_usize;
    let mut f_prealloc = InsuranceFund::with_capacity(1_000_000_000_000, 1_000_000).unwrap();
    let mut f_tight = InsuranceFund::with_capacity(1_000_000_000_000, live_count).unwrap();

    let mut live_ids = Vec::with_capacity(live_count);
    for i in 0..live_count {
        let acct = splitmix64((i as u64) + 1);
        live_ids.push(acct);
        f_prealloc.set_earmark(acct, 10, i as u64).unwrap();
        f_tight.set_earmark(acct, 10, i as u64).unwrap();
    }
    assert_eq!(f_prealloc, f_tight);

    for op in 0..200_000_u64 {
        if op % 2 == 0 {
            let acct = live_ids[(op as usize / 2) % live_count];
            let amt = 10 + i128::from(op % 7);
            let i_a = f_prealloc.set_earmark(acct, amt, op).unwrap();
            let i_b = f_tight.set_earmark(acct, amt, op).unwrap();
            assert_eq!(i_a, i_b);
        } else {
            let absent = splitmix64(op + 50_000_000);
            let i_a = f_prealloc.set_earmark(absent, 0, op).unwrap();
            let i_b = f_tight.set_earmark(absent, 0, op).unwrap();
            assert_eq!(i_a, i_b);
        }
    }
    assert_eq!(f_prealloc.hash_seed(), 0);
    assert_eq!(f_tight.hash_seed(), 0);
    assert_eq!(f_prealloc, f_tight);
}

#[test]
fn issue_44_r5_p2_known_seed_colliding_ids_in_65536_slot_honest_table() {
    let honest_count = 29_491_usize; // load ~0.45 in 65,536-slot table
    let attacker_count = 2_000_usize;
    let initial_balance = 10_000_000_000_i128;

    for seed in [0_u64, 0x5f37_59df_cafe_babe_u64] {
        let mut fund = InsuranceFund::with_hash_seed(initial_balance, 49_152, seed).unwrap();
        let mut reference: BTreeMap<u64, i128> = BTreeMap::new();

        // Populate 29,491 honest random earmarks.
        for i in 0..honest_count {
            let acct = splitmix64((i as u64).wrapping_add(100));
            let amt = 100 + i128::from((i as u64) % 19);
            fund.set_earmark(acct, amt, i as u64).unwrap();
            reference.insert(acct, amt);
        }
        assert_eq!(fund.hash_seed(), seed);

        // Attacker reads `fund.hash_seed()`, crafts 2,000 IDs mapping to the same home slot.
        let observed_seed = fund.hash_seed();
        let attacker_ids = colliding_ids_for_seed_at_slot(attacker_count, observed_seed, 0);

        let t_atk = Instant::now();
        for (i, &acct) in attacker_ids.iter().enumerate() {
            let amt = 50 + i128::from((i as u64) % 13);
            fund.set_earmark(acct, amt, 100_000 + (i as u64)).unwrap();
            reference.insert(acct, amt);
        }
        for &acct in &attacker_ids {
            assert_eq!(fund.earmark_of(acct), *reference.get(&acct).unwrap());
        }
        // Update & draw half the attacker entries, keeping honest entries untouched.
        for (i, &acct) in attacker_ids.iter().enumerate() {
            if i % 3 == 0 {
                let new_amt = 88 + i128::from((i as u64) % 5);
                fund.set_earmark(acct, new_amt, 200_000 + (i as u64))
                    .unwrap();
                reference.insert(acct, new_amt);
            } else if i % 3 == 1 {
                let (draw, _) = fund.apply_draw(acct, 20, 200_000 + (i as u64));
                assert_eq!(draw.drawn, 20);
                reference.remove(&acct);
            } else {
                assert!(fund.release_earmark(acct, 200_000 + (i as u64)).is_some());
                reference.remove(&acct);
            }
        }
        let atk_elapsed = t_atk.elapsed();

        assert_eq!(fund.hash_seed(), seed);
        assert!(
            atk_elapsed < Duration::from_millis(500),
            "known-seed attacker collision workload regressed (seed={seed:#x}): {atk_elapsed:?}"
        );

        // Verify every honest AND remaining attacker entry matches the reference model.
        let total_ref: i128 = reference.values().sum();
        assert_eq!(
            fund.free_balance_for(u64::MAX - 7),
            fund.balance() - total_ref
        );
        for (&acct, &amt) in &reference {
            assert_eq!(fund.earmark_of(acct), amt);
        }
        for (i, &acct) in attacker_ids.iter().enumerate() {
            if i % 3 != 0 {
                assert_eq!(fund.earmark_of(acct), 0);
            }
        }
    }
}

#[test]
fn issue_44_randomized_differential_churn_across_primary_and_avl_overflow() {
    // Mix two dense collision clusters (slot 0 and slot 100) + benign keys so entries
    // constantly insert, update, Robin-Hood displace, overflow, release, and draw.
    let mut keys = colliding_ids_for_seed_at_slot(500, 0, 0);
    keys.extend(colliding_ids_for_seed_at_slot(250, 0, 100));
    keys.push(0);
    keys.push(u64::MAX);
    for i in 1..=250_u64 {
        keys.push(splitmix64(i + 42_000));
    }

    let initial_balance = 50_000_i128;
    let mut fund = InsuranceFund::with_capacity(initial_balance, 256).unwrap();
    let mut ref_balance = initial_balance;
    let mut ref_map: BTreeMap<u64, i128> = BTreeMap::new();

    let mut rng = 0x1234_5678_9abc_def0_u64;
    for step in 0..10_000_u64 {
        rng = splitmix64(rng.wrapping_add(step));
        let acct = keys[(rng as usize) % keys.len()];
        let op = (rng >> 16) % 5;

        match op {
            0..=2 => {
                // set_earmark (including 0, small, and balance-capping amounts)
                let raw_amt = match (rng >> 24) % 4 {
                    0 => 0,
                    1 => 1 + i128::from((rng >> 32) % 200),
                    2 => 5_000,
                    _ => 100_000,
                };
                let own = ref_map.get(&acct).copied().unwrap_or(0);
                let total_all: i128 = ref_map.values().sum();
                let other = total_all - own;
                let free = (ref_balance - other).max(0);
                let expected_capped = raw_amt.min(free);
                if expected_capped == 0 {
                    ref_map.remove(&acct);
                } else {
                    ref_map.insert(acct, expected_capped);
                }
                let intent = fund.set_earmark(acct, raw_amt, step).unwrap();
                assert_eq!(
                    intent,
                    LiquidationIntent::SetInsuranceEarmark {
                        intent_id: step,
                        account: acct,
                        amount: expected_capped,
                    }
                );
            }
            3 => {
                // release_earmark
                let expected =
                    ref_map
                        .remove(&acct)
                        .map(|_| LiquidationIntent::ReleaseInsuranceEarmark {
                            intent_id: step,
                            account: acct,
                        });
                let actual = fund.release_earmark(acct, step);
                assert_eq!(actual, expected);
            }
            _ => {
                // apply_draw (including shortfall <= 0 and > free)
                let shortfall = match (rng >> 24) % 4 {
                    0 => 0,
                    1 => -10,
                    2 => 1 + i128::from((rng >> 32) % 300),
                    _ => 100_000,
                };
                if shortfall <= 0 {
                    let (draw, intent) = fund.apply_draw(acct, shortfall, step);
                    assert_eq!(
                        draw,
                        InsuranceDraw {
                            drawn: 0,
                            remaining_shortfall: 0,
                        }
                    );
                    assert_eq!(intent, None);
                } else {
                    let had = ref_map.remove(&acct).is_some();
                    let total_all: i128 = ref_map.values().sum();
                    let free = (ref_balance - total_all).max(0);
                    let drawn = shortfall.min(free);
                    ref_balance -= drawn;
                    let expected_intent = if drawn > 0 {
                        Some(LiquidationIntent::DrawInsurance {
                            intent_id: step,
                            account: acct,
                            amount: drawn,
                        })
                    } else if had {
                        Some(LiquidationIntent::ReleaseInsuranceEarmark {
                            intent_id: step,
                            account: acct,
                        })
                    } else {
                        None
                    };
                    let (draw, intent) = fund.apply_draw(acct, shortfall, step);
                    assert_eq!(
                        draw,
                        InsuranceDraw {
                            drawn,
                            remaining_shortfall: shortfall - drawn,
                        }
                    );
                    assert_eq!(intent, expected_intent);
                }
            }
        }

        assert_eq!(fund.balance(), ref_balance);
        assert_eq!(fund.hash_seed(), 0);
        if step % 250 == 0 || step == 9_999 {
            let total_all: i128 = ref_map.values().sum();
            for &k in &keys {
                let expected_own = ref_map.get(&k).copied().unwrap_or(0);
                assert_eq!(fund.earmark_of(k), expected_own);
                let expected_free = (ref_balance - (total_all - expected_own)).max(0);
                assert_eq!(fund.free_balance_for(k), expected_free);
            }
        }
    }
}

#[cfg(feature = "serde")]
mod serde_determinism_tests {
    use core::fmt;

    use liquidation_rs::InsuranceFund;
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
        fn serialize_tuple(self, _: usize) -> Result<Self, BinErr> {
            Ok(self)
        }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Self, BinErr> {
            Ok(self)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self, BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self, BinErr> {
            Err(BinErr("unsupported".into()))
        }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self, BinErr> {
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
                return Err(BinErr("trailing unconsumed bytes".into()));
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
            Err(BinErr("unsupported".into()))
        }
        fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BinErr> {
            let [b] = self.read_exact::<1>()?;
            visitor.visit_bool(b != 0)
        }
        fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BinErr> {
            visitor.visit_u64(u64::from_le_bytes(self.read_exact::<8>()?))
        }
        fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BinErr> {
            visitor.visit_i128(i128::from_le_bytes(self.read_exact::<16>()?))
        }
        fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BinErr> {
            let len = usize::try_from(u64::from_le_bytes(self.read_exact::<8>()?))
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
            i8 i16 i32 i64 u8 u16 u32 f32 f64 char str string bytes byte_buf
            option unit unit_struct newtype_struct tuple_struct map enum
            identifier ignored_any
        }
    }

    #[test]
    fn issue_78_serialized_bytes_identical_across_capacities_and_overflow_roundtrip() {
        let balance = 1_000_000_000_i128;
        let colliding = super::colliding_ids_for_seed_at_slot(300, 0, 0);
        let benign: Vec<u64> = (0..100_u64).map(|i| super::splitmix64(i + 777)).collect();

        let mut f_cap4 = InsuranceFund::with_capacity(balance, 4).unwrap();
        let mut f_cap1024 = InsuranceFund::with_capacity(balance, 1_024).unwrap();

        for (i, &acct) in colliding.iter().chain(benign.iter()).enumerate() {
            let amt = 25 + i128::from((i as u64) % 9);
            f_cap4.set_earmark(acct, amt, i as u64).unwrap();
        }
        for (i, &acct) in benign
            .iter()
            .rev()
            .chain(colliding.iter().rev())
            .enumerate()
        {
            // Match exact amounts from above:
            let orig_idx = if i < benign.len() {
                colliding.len() + (benign.len() - 1 - i)
            } else {
                colliding.len() - 1 - (i - benign.len())
            };
            let amt = 25 + i128::from((orig_idx as u64) % 9);
            f_cap1024.set_earmark(acct, amt, i as u64).unwrap();
        }

        assert_eq!(f_cap4, f_cap1024);
        let bytes_4 = BinSerializer::to_bytes(&f_cap4).unwrap();
        let bytes_1024 = BinSerializer::to_bytes(&f_cap1024).unwrap();
        assert_eq!(bytes_4, bytes_1024);

        let decoded: InsuranceFund = BinDeserializer::from_bytes(&bytes_4).unwrap();
        assert_eq!(decoded, f_cap4);
        assert_eq!(decoded, f_cap1024);

        // N5-3 snapshot replay determinism under 0.74 load of restored table.
        let mut live_a = InsuranceFund::with_capacity(1_000_000_000_000, 1_000_000).unwrap();
        let mut live_ids = Vec::with_capacity(48_500);
        for i in 0..48_500_usize {
            let acct = super::splitmix64((i as u64) + 1);
            live_ids.push(acct);
            live_a.set_earmark(acct, 10, i as u64).unwrap();
        }
        let snap_bytes = BinSerializer::to_bytes(&live_a).unwrap();
        let mut live_b: InsuranceFund = BinDeserializer::from_bytes(&snap_bytes).unwrap();
        assert_eq!(live_a, live_b);

        for op in 0..50_000_u64 {
            if op % 2 == 0 {
                let acct = live_ids[(op as usize / 2) % live_ids.len()];
                let amt = 10 + i128::from(op % 7);
                assert_eq!(
                    live_a.set_earmark(acct, amt, op).unwrap(),
                    live_b.set_earmark(acct, amt, op).unwrap()
                );
            } else {
                let absent = super::splitmix64(op + 90_000_000);
                assert_eq!(
                    live_a.set_earmark(absent, 0, op).unwrap(),
                    live_b.set_earmark(absent, 0, op).unwrap()
                );
            }
        }
        assert_eq!(live_a.hash_seed(), 0);
        assert_eq!(live_b.hash_seed(), 0);
        assert_eq!(live_a, live_b);
        assert_eq!(
            BinSerializer::to_bytes(&live_a).unwrap(),
            BinSerializer::to_bytes(&live_b).unwrap()
        );
    }
}
