use super::config::{
    BUCKET_SLOTS, MIN_TABLE_CAPACITY, NULL_NODE, bucket_pair, hash_account, max_load, splitmix64,
};
use super::earmark::{AvlNode, EarmarkTable, OverflowTree};
use super::*;
use liquidation_core::types::LiquidationError;

#[test]
fn with_capacity_preallocates_without_reallocation_up_to_capacity() {
    let mut fund = InsuranceFund::with_capacity(10_000_000, 4096).unwrap();
    let initial_buckets = fund.earmarks.buckets.len();
    let initial_len = initial_buckets * BUCKET_SLOTS;
    let initial_ptr = fund.earmarks.buckets.as_ptr();
    let initial_ov_cap = fund.earmarks.overflow.nodes.capacity();
    let initial_ov_ptr = fund.earmarks.overflow.nodes.as_ptr();
    assert!(initial_len >= 4096 && initial_len.is_power_of_two());
    assert!(initial_buckets >= 2 && initial_buckets.is_power_of_two());
    assert!(max_load(initial_len) >= 4096);
    assert!(initial_ov_cap >= 4096 / 16);

    for a in 0..4096_u64 {
        fund.set_earmark(a, 10, a).unwrap();
    }
    assert_eq!(fund.earmarks.len(), 4096);
    assert_eq!(fund.earmarks.buckets.len(), initial_buckets);
    assert_eq!(fund.earmarks.buckets.as_ptr(), initial_ptr);
    assert_eq!(fund.earmarks.overflow.nodes.capacity(), initial_ov_cap);
    assert_eq!(fund.earmarks.overflow.nodes.as_ptr(), initial_ov_ptr);
}

#[test]
fn ten_wave_drain_and_refill_and_rolling_windows_never_reallocate() {
    let mut fund = InsuranceFund::new(100_000_000, InsuranceFundConfig::default()).unwrap();
    for a in 0..256_u64 {
        fund.set_earmark(a, 10, a).unwrap();
    }
    let warm_buckets = fund.earmarks.buckets.len();
    let warm_ptr = fund.earmarks.buckets.as_ptr();
    let warm_ov_cap = fund.earmarks.overflow.nodes.capacity();
    let warm_ov_ptr = fund.earmarks.overflow.nodes.as_ptr();

    // 10 waves of draining all 256 then refilling all 256.
    for wave in 0..10_u64 {
        for a in 0..256_u64 {
            let (draw, _) = fund.apply_draw(a, 7, wave * 1_000 + a);
            assert_eq!(draw.drawn, 7);
        }
        assert_eq!(fund.earmarks.len(), 0);
        for a in 0..256_u64 {
            fund.set_earmark(a, 10, wave * 1_000 + 500 + a).unwrap();
        }
        assert_eq!(fund.earmarks.len(), 256);
        assert_eq!(fund.earmarks.buckets.len(), warm_buckets);
        assert_eq!(fund.earmarks.buckets.as_ptr(), warm_ptr);
        assert_eq!(fund.earmarks.overflow.nodes.capacity(), warm_ov_cap);
        assert_eq!(fund.earmarks.overflow.nodes.as_ptr(), warm_ov_ptr);
    }

    // Rolling window of 64 live earmarks over 20,000 steps after warm-up.
    let mut rolling = InsuranceFund::with_capacity(100_000_000, 64).unwrap();
    for a in 0..64_u64 {
        rolling.set_earmark(a, 10, a).unwrap();
    }
    let r_buckets = rolling.earmarks.buckets.len();
    let r_ptr = rolling.earmarks.buckets.as_ptr();
    let r_ov_cap = rolling.earmarks.overflow.nodes.capacity();
    let r_ov_ptr = rolling.earmarks.overflow.nodes.as_ptr();
    for step in 0..20_000_u64 {
        assert!(rolling.release_earmark(step, step).is_some());
        rolling.set_earmark(step + 64, 10, step + 100_000).unwrap();
        assert_eq!(rolling.earmarks.len(), 64);
        assert_eq!(rolling.earmarks.buckets.len(), r_buckets);
        assert_eq!(rolling.earmarks.buckets.as_ptr(), r_ptr);
        assert_eq!(rolling.earmarks.overflow.nodes.capacity(), r_ov_cap);
        assert_eq!(rolling.earmarks.overflow.nodes.as_ptr(), r_ov_ptr);
    }
}

#[test]
fn load_075_fill_and_rolling_window_zero_allocs() {
    for capacity in [6_144_usize, 49_152_usize] {
        for sequential in [true, false] {
            let mut fund = InsuranceFund::with_capacity(1_000_000_000, capacity).unwrap();
            let initial_buckets = fund.earmarks.buckets.len();
            let initial_len = initial_buckets * BUCKET_SLOTS;
            let initial_ptr = fund.earmarks.buckets.as_ptr();
            let initial_ov_cap = fund.earmarks.overflow.nodes.capacity();
            let initial_ov_ptr = fund.earmarks.overflow.nodes.as_ptr();
            assert_eq!(max_load(initial_len), capacity);
            assert!(initial_ov_cap >= (capacity / 16).max(64));

            let mut live = Vec::with_capacity(capacity);
            for i in 0..capacity {
                let id = if sequential {
                    i as u64
                } else {
                    splitmix64((i as u64).wrapping_add(1))
                };
                live.push(id);
                fund.set_earmark(id, 10, i as u64).unwrap();
            }
            assert_eq!(fund.hash_seed(), 0);
            assert_eq!(fund.earmarks.len(), capacity);
            assert_eq!(fund.earmarks.buckets.len(), initial_buckets);
            assert_eq!(fund.earmarks.buckets.as_ptr(), initial_ptr);
            assert_eq!(fund.earmarks.overflow.nodes.capacity(), initial_ov_cap);
            assert_eq!(fund.earmarks.overflow.nodes.as_ptr(), initial_ov_ptr);

            let steps = capacity * 4;
            for step in 0..steps {
                let slot = step % capacity;
                let old_id = live[slot];
                let (draw, _) = fund.apply_draw(old_id, 5, (step as u64) + 10_000_000);
                assert_eq!(draw.drawn, 5);
                let new_id = if sequential {
                    (capacity + step) as u64
                } else {
                    splitmix64(((capacity + step) as u64).wrapping_add(1))
                };
                live[slot] = new_id;
                fund.set_earmark(new_id, 10, (step as u64) + 20_000_000)
                    .unwrap();
            }
            assert_eq!(fund.hash_seed(), 0);
            assert_eq!(fund.earmarks.len(), capacity);
            assert_eq!(fund.earmarks.buckets.len(), initial_buckets);
            assert_eq!(fund.earmarks.buckets.as_ptr(), initial_ptr);
            assert_eq!(fund.earmarks.overflow.nodes.capacity(), initial_ov_cap);
            assert_eq!(fund.earmarks.overflow.nodes.as_ptr(), initial_ov_ptr);
        }
    }
}

#[test]
fn capacity_overflow_returns_invalid_parameters() {
    assert!(matches!(
        InsuranceFund::with_capacity(100, usize::MAX),
        Err(LiquidationError::InvalidParameters(_))
    ));
}

#[test]
fn full_bucket_pair_routes_collisions_to_overflow_with_immutable_seed_and_no_rehash() {
    const M1: u64 = 0xbf58_476d_1ce4_e5b9;
    const M2: u64 = 0x94d0_49bb_1331_11eb;
    const C0: u64 = 0x9e37_79b9_7f4a_7c15;
    const fn mod_inv_odd(a: u64) -> u64 {
        let mut x = a;
        let mut i = 0;
        while i < 6 {
            x = x.wrapping_mul(2_u64.wrapping_sub(a.wrapping_mul(x)));
            i += 1;
        }
        x
    }
    const fn inv_xr(mut y: u64, shift: u32) -> u64 {
        let mut s = shift;
        while s < 64 {
            y ^= y >> s;
            s <<= 1;
        }
        y
    }
    const fn inv_sm(z: u64) -> u64 {
        let x = inv_xr(z, 31).wrapping_mul(mod_inv_odd(M2));
        let x = inv_xr(x, 27).wrapping_mul(mod_inv_odd(M1));
        inv_xr(x, 30).wrapping_sub(C0)
    }
    fn invert_hash_account(target: u64, seed: u64) -> u64 {
        let h1 = inv_sm(target) ^ seed.rotate_left(31) ^ 0x517c_c1b7_2722_0a95;
        inv_sm(h1) ^ seed
    }

    let count = 20_000_usize;
    let mut fund = InsuranceFund::with_capacity((count as i128) * 100, count).unwrap();
    let initial_buckets = fund.earmarks.buckets.len();
    let initial_ptr = fund.earmarks.buckets.as_ptr();
    let mut ids = Vec::with_capacity(count);
    for i in 1..=count {
        let id = invert_hash_account((i as u64) << 24, 0);
        assert_eq!(hash_account(id, 0) & ((1_u64 << 24) - 1), 0);
        ids.push(id);
        fund.set_earmark(id, 50, i as u64).unwrap();
    }
    assert_eq!(fund.hash_seed(), 0);
    assert_eq!(fund.earmarks.buckets.len(), initial_buckets);
    assert_eq!(fund.earmarks.buckets.as_ptr(), initial_ptr);
    assert_eq!(fund.earmarks.len(), count);
    assert!(!fund.earmarks.overflow.is_empty());
    assert_eq!(
        fund.earmarks.buckets[0].overflow_count as usize,
        fund.earmarks.overflow.len()
    );
    verify_table_invariants(&fund.earmarks, fund.hash_seed());

    for &id in &ids {
        assert_eq!(fund.earmark_of(id), 50);
    }
}

fn verify_table_invariants(table: &EarmarkTable, seed: u64) {
    if table.buckets.is_empty() {
        assert_eq!(table.primary_len, 0);
        assert!(table.overflow.is_empty());
        return;
    }
    let bucket_count = table.buckets.len();
    assert!(bucket_count >= MIN_TABLE_CAPACITY / BUCKET_SLOTS);
    assert!(bucket_count.is_power_of_two());
    let bucket_mask = bucket_count - 1;

    let mut live_primary = 0_usize;
    let mut total_bucket_ov = 0_usize;
    let mut expected_ov_counts = vec![0_u32; bucket_count];

    for (b_idx, bucket) in table.buckets.iter().enumerate() {
        let len = bucket.count as usize;
        assert!(len <= BUCKET_SLOTS);
        live_primary += len;
        total_bucket_ov += bucket.overflow_count as usize;
        for i in 0..len {
            assert!(bucket.earmarks[i] > 0);
            let (b1, b2) = bucket_pair(bucket.accounts[i], seed, bucket_mask);
            assert!(b1 != b2);
            assert!(
                b_idx == b1 || b_idx == b2,
                "account {} placed in bucket {} instead of ({}, {})",
                bucket.accounts[i],
                b_idx,
                b1,
                b2
            );
        }
        for i in len..BUCKET_SLOTS {
            assert_eq!(bucket.accounts[i], 0);
            assert_eq!(bucket.earmarks[i], 0);
        }
    }
    assert_eq!(live_primary, table.primary_len);
    assert_eq!(total_bucket_ov, table.overflow.len());

    table.overflow.for_each_while(|account, earmark| {
        assert!(earmark > 0);
        let (b1, b2) = bucket_pair(account, seed, bucket_mask);
        assert!(table.buckets[b1].find(account).is_none());
        assert!(table.buckets[b2].find(account).is_none());
        expected_ov_counts[b1] += 1;
        true
    });
    for (b_idx, bucket) in table.buckets.iter().enumerate() {
        assert_eq!(bucket.overflow_count, expected_ov_counts[b_idx]);
    }

    assert_valid_avl(&table.overflow);
}

fn assert_valid_avl(tree: &OverflowTree) {
    fn check_avl(
        tree: &OverflowTree,
        idx: usize,
        min_key: Option<u64>,
        max_key: Option<u64>,
        visited: &mut usize,
    ) -> i8 {
        if idx == NULL_NODE {
            return 0;
        }
        let node = &tree.nodes[idx];
        assert!(node.earmark > 0);
        if let Some(lo) = min_key {
            assert!(node.account > lo);
        }
        if let Some(hi) = max_key {
            assert!(node.account < hi);
        }
        *visited += 1;
        let lh = check_avl(tree, node.left, min_key, Some(node.account), visited);
        let rh = check_avl(tree, node.right, Some(node.account), max_key, visited);
        assert_eq!(node.height as i8, lh.max(rh) + 1);
        assert!((lh - rh).abs() <= 1);
        node.height as i8
    }

    if tree.is_empty() {
        assert_eq!(tree.root, NULL_NODE);
    }
    let mut visited = 0_usize;
    check_avl(tree, tree.root, None, None, &mut visited);
    assert_eq!(visited, tree.len());

    let mut free_count = 0_usize;
    let mut f = tree.free_head;
    while f != NULL_NODE {
        assert_eq!(tree.nodes[f].earmark, 0);
        free_count += 1;
        f = tree.nodes[f].left;
        assert!(free_count <= tree.nodes.len());
    }
    assert_eq!(visited + free_count, tree.nodes.len());
}

#[test]
fn avl_overflow_and_two_choice_bucket_invariants_hold_through_heavy_delete_and_reuse() {
    let mut fund = InsuranceFund::with_capacity(10_000_000, 128).unwrap();
    let mut rng = 0xfeed_face_cafe_beef_u64;
    // Generate 500 keys colliding at home bucket 0 + 200 benign keys.
    const M1: u64 = 0xbf58_476d_1ce4_e5b9;
    const M2: u64 = 0x94d0_49bb_1331_11eb;
    const C0: u64 = 0x9e37_79b9_7f4a_7c15;
    const fn mod_inv_odd(a: u64) -> u64 {
        let mut x = a;
        let mut i = 0;
        while i < 6 {
            x = x.wrapping_mul(2_u64.wrapping_sub(a.wrapping_mul(x)));
            i += 1;
        }
        x
    }
    const fn inv_xr(mut y: u64, shift: u32) -> u64 {
        let mut s = shift;
        while s < 64 {
            y ^= y >> s;
            s <<= 1;
        }
        y
    }
    const fn inv_sm(z: u64) -> u64 {
        let x = inv_xr(z, 31).wrapping_mul(mod_inv_odd(M2));
        let x = inv_xr(x, 27).wrapping_mul(mod_inv_odd(M1));
        inv_xr(x, 30).wrapping_sub(C0)
    }
    let mut keys = Vec::with_capacity(700);
    for i in 1..=500_u64 {
        let h1 = inv_sm(i << 24) ^ 0x517c_c1b7_2722_0a95;
        keys.push(inv_sm(h1));
    }
    for i in 1..=200_u64 {
        keys.push(splitmix64(i + 9_000));
    }

    for step in 0..5_000_u64 {
        rng = splitmix64(rng.wrapping_add(step));
        let k = keys[(rng as usize) % keys.len()];
        match (rng >> 8) % 3 {
            0 => {
                fund.set_earmark(k, 10 + i128::from(step % 50), step)
                    .unwrap();
            }
            1 => {
                let _ = fund.release_earmark(k, step);
            }
            _ => {
                let _ = fund.apply_draw(k, 5, step);
            }
        }
        if step % 100 == 0 || step == 4_999 {
            verify_table_invariants(&fund.earmarks, fund.hash_seed());
        }
    }
    for (i, &k) in keys.iter().enumerate() {
        let _ = fund.release_earmark(k, 100_000 + i as u64);
    }
    verify_table_invariants(&fund.earmarks, fund.hash_seed());
    assert_eq!(fund.earmarks.len(), 0);
    for (i, &k) in keys.iter().enumerate() {
        fund.set_earmark(k, 25, 200_000 + i as u64).unwrap();
    }
    verify_table_invariants(&fund.earmarks, fund.hash_seed());
    let peak_arena_len = fund.earmarks.overflow.nodes.len();
    assert!(peak_arena_len > 0);
    // Delete all colliding entries and re-insert in reverse order; free list reuses arena nodes without growth.
    for (i, &k) in keys[..500].iter().enumerate() {
        let _ = fund.release_earmark(k, 300_000 + i as u64);
    }
    verify_table_invariants(&fund.earmarks, fund.hash_seed());
    assert_eq!(fund.earmarks.overflow.len(), 0);
    for (i, &k) in keys[..500].iter().rev().enumerate() {
        fund.set_earmark(k, 25, 400_000 + i as u64).unwrap();
    }
    verify_table_invariants(&fund.earmarks, fund.hash_seed());
    assert_eq!(fund.earmarks.overflow.nodes.len(), peak_arena_len);
}

#[test]
fn grow_migrates_overflow_keys_back_to_primary_and_resets_overflow_counts() {
    const M1: u64 = 0xbf58_476d_1ce4_e5b9;
    const M2: u64 = 0x94d0_49bb_1331_11eb;
    const C0: u64 = 0x9e37_79b9_7f4a_7c15;
    const fn mod_inv_odd(a: u64) -> u64 {
        let mut x = a;
        let mut i = 0;
        while i < 6 {
            x = x.wrapping_mul(2_u64.wrapping_sub(a.wrapping_mul(x)));
            i += 1;
        }
        x
    }
    const fn inv_xr(mut y: u64, shift: u32) -> u64 {
        let mut s = shift;
        while s < 64 {
            y ^= y >> s;
            s <<= 1;
        }
        y
    }
    const fn inv_sm(z: u64) -> u64 {
        let x = inv_xr(z, 31).wrapping_mul(mod_inv_odd(M2));
        let x = inv_xr(x, 27).wrapping_mul(mod_inv_odd(M1));
        inv_xr(x, 30).wrapping_sub(C0)
    }
    fn invert_hash(target: u64) -> u64 {
        let h1 = inv_sm(target) ^ 0x517c_c1b7_2722_0a95;
        inv_sm(h1)
    }

    // With capacity 24 (table_len=32, 4 buckets, mask=3), keys with h = (i << 2) have
    // b1 = 0 and b2 = 1 for i = 1..=47. Inserting 40 puts 16 in buckets 0..=1 and 24 in
    // overflow. Growing past 48 -> 96 -> 192 buckets spreads (i << 2) across 32+ buckets so
    // every overflow key migrates back into primary buckets.
    let mut fund = InsuranceFund::with_capacity(10_000_000, 48).unwrap();
    assert_eq!(fund.earmarks.buckets.len(), 8); // 64 slots -> max_load = 48
    let mut cluster = Vec::with_capacity(40);
    for i in 1..=40_u64 {
        let id = invert_hash(i << 3);
        cluster.push(id);
        fund.set_earmark(id, 10, i).unwrap();
    }
    assert_eq!(fund.earmarks.primary_len, 16);
    assert_eq!(fund.earmarks.overflow.len(), 24);
    assert_eq!(fund.earmarks.buckets[0].overflow_count, 24);
    verify_table_invariants(&fund.earmarks, 0);

    // Insert benign keys until grow() triggers repeatedly (up to 64+ buckets).
    for j in 1..=300_u64 {
        fund.set_earmark(splitmix64(j + 50_000), 10, 1000 + j)
            .unwrap();
    }
    assert!(fund.earmarks.buckets.len() >= 64);
    assert_eq!(fund.earmarks.overflow.len(), 0);
    assert!(fund.earmarks.buckets.iter().all(|b| b.overflow_count == 0));
    verify_table_invariants(&fund.earmarks, 0);
    for &id in &cluster {
        assert_eq!(fund.earmark_of(id), 10);
    }
}

fn invert_hash_zero_seed(target: u64) -> u64 {
    const M1: u64 = 0xbf58_476d_1ce4_e5b9;
    const M2: u64 = 0x94d0_49bb_1331_11eb;
    const C0: u64 = 0x9e37_79b9_7f4a_7c15;
    const fn mod_inv_odd(a: u64) -> u64 {
        let mut x = a;
        let mut i = 0;
        while i < 6 {
            x = x.wrapping_mul(2_u64.wrapping_sub(a.wrapping_mul(x)));
            i += 1;
        }
        x
    }
    const fn inv_xr(mut y: u64, shift: u32) -> u64 {
        let mut s = shift;
        while s < 64 {
            y ^= y >> s;
            s <<= 1;
        }
        y
    }
    const fn inv_sm(z: u64) -> u64 {
        let x = inv_xr(z, 31).wrapping_mul(mod_inv_odd(M2));
        let x = inv_xr(x, 27).wrapping_mul(mod_inv_odd(M1));
        inv_xr(x, 30).wrapping_sub(C0)
    }
    let h1 = inv_sm(target) ^ 0x517c_c1b7_2722_0a95;
    inv_sm(h1)
}

/// Generates `id` such that `b1 == 0` and `b2 == 1` for all bucket counts `<= 2^20`.
fn same_pair_0_1_id(index: usize) -> u64 {
    let i = index as u64;
    let lo12 = i & 0xfff;
    let hi12 = (i >> 12) & 0xfff;
    let target = (lo12 << 20) | (hi12 << 52);
    invert_hash_zero_seed(target)
}

#[test]
fn rebuild_from_sorted_nodes_builds_optimal_valid_avl_across_sizes() {
    let mut sizes: Vec<usize> = (0..=130).collect();
    sizes.extend([511, 512, 513, 1023, 1024, 1025, 4095, 4096, 4097]);
    for n in sizes {
        let mut tree = OverflowTree::new();
        // Seed with stale nodes + free-list entries first to verify complete replacement.
        for k in [50_u64, 10, 90, 30, 70] {
            tree.insert(k, 999);
        }
        let _ = tree.remove(10);
        let _ = tree.remove(90);

        // Include spare capacity on `nodes` when `n > 0` to verify `len` vs `capacity`.
        let mut nodes = Vec::with_capacity(if n == 0 { 0 } else { n + 17 });
        for i in 0..n {
            nodes.push(AvlNode {
                account: (i as u64) * 3 + 7,
                earmark: i128::from((i as u64) + 1),
                left: NULL_NODE,
                right: NULL_NODE,
                height: 1,
            });
        }
        tree.rebuild_from_sorted_nodes(nodes);
        assert_eq!(tree.len(), n);
        assert_eq!(tree.free_head, NULL_NODE);
        assert_eq!(tree.nodes.len(), n);
        assert_valid_avl(&tree);

        if n > 0 {
            let expected_height = (usize::BITS - n.leading_zeros()) as u8;
            assert_eq!(tree.nodes[tree.root].height, expected_height);
        }

        for i in 0..n {
            let k = (i as u64) * 3 + 7;
            assert_eq!(tree.get(k), Some(i128::from((i as u64) + 1)));
        }
        // Verify subsequent inserts and deletes keep AVL invariants valid.
        tree.insert(u64::MAX - 5, 777);
        tree.insert(1, 888);
        assert_valid_avl(&tree);
        if n > 0 {
            assert!(tree.remove(7).is_some());
            assert_valid_avl(&tree);
        }
    }
}

#[test]
fn grow_with_populated_overflow_and_free_list_holes_rebuilds_bottom_up_avl() {
    // Capacity 384 => 64 buckets (512 slots, max_load = 384).
    let mut fund = InsuranceFund::with_capacity(100_000_000, 384).unwrap();
    assert_eq!(fund.earmarks.buckets.len(), 64);

    let mut live = Vec::new();
    // Insert 500 keys all sharing (b1=0, b2=1) up to 2^20 buckets:
    // 16 sit in buckets 0..=1, 484 sit in OverflowTree.
    for i in 1..=500_usize {
        let id = same_pair_0_1_id(i);
        let amt = 10 + i128::from((i as u64) % 13);
        fund.set_earmark(id, amt, i as u64).unwrap();
        live.push((id, amt));
    }
    assert_eq!(fund.earmarks.buckets.len(), 128); // grew from 64 -> 128 on entry 385
    assert_eq!(fund.earmarks.overflow.free_head, NULL_NODE);
    assert_eq!(
        fund.earmarks.overflow.nodes.len(),
        fund.earmarks.overflow.len()
    );
    verify_table_invariants(&fund.earmarks, 0);

    // Create free-list holes in OverflowTree by deleting every even-indexed entry.
    let mut kept = Vec::new();
    for (idx, &(id, amt)) in live.iter().enumerate() {
        if idx % 2 == 0 {
            assert!(fund.release_earmark(id, 10_000 + idx as u64).is_some());
        } else {
            kept.push((id, amt));
        }
    }
    assert!(fund.earmarks.overflow.free_head != NULL_NODE);
    verify_table_invariants(&fund.earmarks, 0);

    // Add enough keys to force multiple grow() doublings (128 -> 256 -> 512 buckets).
    for j in 501..=2_200_usize {
        let id = same_pair_0_1_id(j);
        let amt = 20 + i128::from((j as u64) % 7);
        fund.set_earmark(id, amt, j as u64).unwrap();
        kept.push((id, amt));
    }
    assert!(fund.earmarks.buckets.len() >= 512);
    // Trigger one direct grow() call and assert clean compaction + exact invariants immediately after.
    let prev_buckets = fund.earmarks.buckets.len();
    fund.earmarks.grow(0);
    assert_eq!(fund.earmarks.buckets.len(), prev_buckets * 2);
    assert_eq!(fund.earmarks.overflow.free_head, NULL_NODE);
    assert_eq!(
        fund.earmarks.overflow.nodes.len(),
        fund.earmarks.overflow.len()
    );
    let ov_sum: usize = fund
        .earmarks
        .buckets
        .iter()
        .map(|b| b.overflow_count as usize)
        .sum();
    assert_eq!(ov_sum, fund.earmarks.overflow.len());
    verify_table_invariants(&fund.earmarks, 0);

    for (id, amt) in kept {
        assert_eq!(fund.earmark_of(id), amt);
    }
}

#[test]
fn grow_with_both_primary_spills_and_retained_overflow_merges_and_rebuilds_valid_avl() {
    // Construct a 4-bucket (mask = 3) EarmarkTable whose greedy Pass 1 reinsertion during
    // grow() to 8 buckets (mask = 7) spills keys from primary bucket 2 AND retains existing
    // overflow keys, exercising `merge_sorted_avl_nodes` + `rebuild_from_sorted_nodes`.
    let id_0_2 = |k: u64| invert_hash_zero_seed((k << 35) | (2_u64 << 32));
    let id_0_1 = |k: u64| invert_hash_zero_seed((k << 35) | (1_u64 << 32));

    let mut table = EarmarkTable::with_capacity(24).unwrap();
    assert_eq!(table.buckets.len(), 4);

    let mut expected = Vec::new();
    // Bucket 0: 8 keys with (0, 2) in both mask=3 and mask=7.
    for k in 1..=8_u64 {
        let id = id_0_2(k);
        assert_eq!(bucket_pair(id, 0, 3), (0, 2));
        assert_eq!(bucket_pair(id, 0, 7), (0, 2));
        table.buckets[0].push(id, i128::from(k));
        table.primary_len += 1;
        expected.push((id, i128::from(k)));
    }
    // Bucket 1: 8 keys with (0, 1) in both mask=3 and mask=7.
    for k in 100..=107_u64 {
        let id = id_0_1(k);
        assert_eq!(bucket_pair(id, 0, 3), (0, 1));
        assert_eq!(bucket_pair(id, 0, 7), (0, 1));
        table.buckets[1].push(id, i128::from(k));
        table.primary_len += 1;
        expected.push((id, i128::from(k)));
    }
    // Bucket 2: 8 keys with (0, 2) in both mask=3 and mask=7 (last 2 will spill on grow()).
    for k in 200..=207_u64 {
        let id = id_0_2(k);
        assert_eq!(bucket_pair(id, 0, 3), (0, 2));
        assert_eq!(bucket_pair(id, 0, 7), (0, 2));
        table.buckets[2].push(id, i128::from(k));
        table.primary_len += 1;
        expected.push((id, i128::from(k)));
    }
    // Overflow: 5 keys with (0, 2) in both mask=3 and mask=7.
    for k in 300..=304_u64 {
        let id = id_0_2(k);
        assert_eq!(bucket_pair(id, 0, 3), (0, 2));
        assert_eq!(bucket_pair(id, 0, 7), (0, 2));
        table.overflow.insert(id, i128::from(k));
        table.buckets[0].overflow_count += 1;
        expected.push((id, i128::from(k)));
    }
    verify_table_invariants(&table, 0);

    table.grow(0);
    assert_eq!(table.buckets.len(), 8);
    assert_eq!(table.overflow.len(), 7); // 2 primary_spills + 5 retained_nodes
    assert_eq!(table.overflow.free_head, NULL_NODE);
    assert_eq!(table.overflow.nodes.len(), 7);
    let ov_sum: usize = table
        .buckets
        .iter()
        .map(|b| b.overflow_count as usize)
        .sum();
    assert_eq!(ov_sum, 7);
    verify_table_invariants(&table, 0);

    for (id, amt) in expected {
        assert_eq!(table.get(id, 0), Some(amt));
    }
}
