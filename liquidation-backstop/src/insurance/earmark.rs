use std::collections::TryReserveError;

use liquidation_core::types::LiquidationError;

use super::config::{
    BUCKET_SLOTS, MAX_AVL_HEIGHT, MIN_TABLE_CAPACITY, NULL_NODE, bucket_pair, max_load,
    table_len_for_capacity,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct Bucket {
    pub(super) accounts: [u64; BUCKET_SLOTS],
    /// Active earmarks (`> 0`) packed in `0..(count as usize)`.
    pub(super) earmarks: [i128; BUCKET_SLOTS],
    pub(super) count: u8,
    /// Number of overflow keys whose canonical primary bucket `b1` is this bucket.
    pub(super) overflow_count: u32,
}

impl Bucket {
    pub(super) const EMPTY: Self = Self {
        accounts: [0; BUCKET_SLOTS],
        earmarks: [0; BUCKET_SLOTS],
        count: 0,
        overflow_count: 0,
    };

    #[inline]
    pub(super) fn find(&self, account: u64) -> Option<usize> {
        let len = (self.count as usize).min(BUCKET_SLOTS);
        let mut i = 0;
        while i < len {
            if self.accounts[i] == account {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    #[inline]
    pub(super) fn push(&mut self, account: u64, earmark: i128) {
        let idx = (self.count as usize).min(BUCKET_SLOTS - 1);
        self.accounts[idx] = account;
        self.earmarks[idx] = earmark;
        self.count += 1;
    }

    #[inline]
    pub(super) fn swap_remove(&mut self, idx: usize) -> i128 {
        let removed = self.earmarks[idx];
        let last = (self.count as usize)
            .saturating_sub(1)
            .min(BUCKET_SLOTS - 1);
        self.accounts[idx] = self.accounts[last];
        self.earmarks[idx] = self.earmarks[last];
        self.accounts[last] = 0;
        self.earmarks[last] = 0;
        self.count -= 1;
        removed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AvlNode {
    pub(super) account: u64,
    pub(super) earmark: i128,
    pub(super) left: usize,
    pub(super) right: usize,
    pub(super) height: u8,
}

/// Deterministic arena-backed AVL tree (`Vec<AvlNode>` + intrusive free list, zero `unsafe`)
/// storing keys whose two candidate buckets (`b1`, `b2`) were both full on insertion.
#[derive(Debug, Clone)]
pub(super) struct OverflowTree {
    pub(super) nodes: Vec<AvlNode>,
    pub(super) root: usize,
    pub(super) free_head: usize,
    len: usize,
}

impl OverflowTree {
    pub(super) const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            root: NULL_NODE,
            free_head: NULL_NODE,
            len: 0,
        }
    }

    fn try_with_capacity(capacity: usize) -> Result<Self, TryReserveError> {
        let mut tree = Self::new();
        tree.nodes.try_reserve_exact(capacity)?;
        Ok(tree)
    }

    fn clear_retaining_capacity(&mut self) {
        self.nodes.clear();
        self.root = NULL_NODE;
        self.free_head = NULL_NODE;
        self.len = 0;
    }

    #[inline]
    pub(super) const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(super) const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    fn height(&self, idx: usize) -> i8 {
        if idx == NULL_NODE {
            0
        } else {
            self.nodes[idx].height as i8
        }
    }

    #[inline]
    fn update_height(&mut self, idx: usize) {
        let lh = self.height(self.nodes[idx].left);
        let rh = self.height(self.nodes[idx].right);
        self.nodes[idx].height = (lh.max(rh) + 1) as u8;
    }

    #[inline]
    fn balance_factor(&self, idx: usize) -> i8 {
        self.height(self.nodes[idx].left) - self.height(self.nodes[idx].right)
    }

    fn rotate_right(&mut self, y: usize) -> usize {
        let x = self.nodes[y].left;
        let t2 = self.nodes[x].right;
        self.nodes[x].right = y;
        self.nodes[y].left = t2;
        self.update_height(y);
        self.update_height(x);
        x
    }

    fn rotate_left(&mut self, x: usize) -> usize {
        let y = self.nodes[x].right;
        let t2 = self.nodes[y].left;
        self.nodes[y].left = x;
        self.nodes[x].right = t2;
        self.update_height(x);
        self.update_height(y);
        y
    }

    fn rebalance(&mut self, mut node: usize) -> usize {
        self.update_height(node);
        let bf = self.balance_factor(node);
        if bf > 1 {
            let left = self.nodes[node].left;
            if self.balance_factor(left) < 0 {
                self.nodes[node].left = self.rotate_left(left);
            }
            node = self.rotate_right(node);
        } else if bf < -1 {
            let right = self.nodes[node].right;
            if self.balance_factor(right) > 0 {
                self.nodes[node].right = self.rotate_right(right);
            }
            node = self.rotate_left(node);
        }
        node
    }

    fn alloc_node(&mut self, account: u64, earmark: i128) -> usize {
        if self.free_head != NULL_NODE {
            let idx = self.free_head;
            self.free_head = self.nodes[idx].left;
            self.nodes[idx] = AvlNode {
                account,
                earmark,
                left: NULL_NODE,
                right: NULL_NODE,
                height: 1,
            };
            idx
        } else {
            let idx = self.nodes.len();
            self.nodes.push(AvlNode {
                account,
                earmark,
                left: NULL_NODE,
                right: NULL_NODE,
                height: 1,
            });
            idx
        }
    }

    fn free_node(&mut self, idx: usize) {
        self.nodes[idx] = AvlNode {
            account: 0,
            earmark: 0,
            left: self.free_head,
            right: NULL_NODE,
            height: 0,
        };
        self.free_head = idx;
    }

    #[inline]
    pub(super) fn find_index(&self, account: u64) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        let mut curr = self.root;
        while curr != NULL_NODE {
            let node = &self.nodes[curr];
            if account < node.account {
                curr = node.left;
            } else if account > node.account {
                curr = node.right;
            } else {
                return Some(curr);
            }
        }
        None
    }

    #[inline]
    pub(super) fn get(&self, account: u64) -> Option<i128> {
        self.find_index(account).map(|idx| self.nodes[idx].earmark)
    }

    pub(super) fn insert(&mut self, account: u64, earmark: i128) {
        if self.root == NULL_NODE {
            let idx = self.alloc_node(account, earmark);
            self.root = idx;
            self.len += 1;
            return;
        }
        let mut path = [(0_usize, false); MAX_AVL_HEIGHT];
        let mut depth = 0_usize;
        let mut curr = self.root;
        while curr != NULL_NODE {
            let node = &self.nodes[curr];
            if account < node.account {
                path[depth] = (curr, true);
                depth += 1;
                curr = node.left;
            } else if account > node.account {
                path[depth] = (curr, false);
                depth += 1;
                curr = node.right;
            } else {
                self.nodes[curr].earmark = earmark;
                return;
            }
        }
        let new_idx = self.alloc_node(account, earmark);
        self.len += 1;
        let (parent, went_left) = path[depth - 1];
        if went_left {
            self.nodes[parent].left = new_idx;
        } else {
            self.nodes[parent].right = new_idx;
        }
        for i in (0..depth).rev() {
            let (p, _) = path[i];
            let new_p = self.rebalance(p);
            if i == 0 {
                self.root = new_p;
            } else {
                let (gp, gp_went_left) = path[i - 1];
                if gp_went_left {
                    self.nodes[gp].left = new_p;
                } else {
                    self.nodes[gp].right = new_p;
                }
            }
        }
    }

    pub(super) fn remove(&mut self, account: u64) -> Option<i128> {
        if self.len == 0 {
            return None;
        }
        let mut path = [(0_usize, false); MAX_AVL_HEIGHT];
        let mut depth = 0_usize;
        let mut curr = self.root;
        while curr != NULL_NODE {
            let node = &self.nodes[curr];
            if account < node.account {
                path[depth] = (curr, true);
                depth += 1;
                curr = node.left;
            } else if account > node.account {
                path[depth] = (curr, false);
                depth += 1;
                curr = node.right;
            } else {
                break;
            }
        }
        if curr == NULL_NODE {
            return None;
        }
        let target = curr;
        let removed = self.nodes[target].earmark;
        let left = self.nodes[target].left;
        let right = self.nodes[target].right;
        if left == NULL_NODE || right == NULL_NODE {
            let replacement = if left != NULL_NODE { left } else { right };
            if depth == 0 {
                self.root = replacement;
            } else {
                let (parent, went_left) = path[depth - 1];
                if went_left {
                    self.nodes[parent].left = replacement;
                } else {
                    self.nodes[parent].right = replacement;
                }
            }
            self.free_node(target);
        } else {
            path[depth] = (target, false);
            depth += 1;
            let mut succ = right;
            while self.nodes[succ].left != NULL_NODE {
                path[depth] = (succ, true);
                depth += 1;
                succ = self.nodes[succ].left;
            }
            let succ_account = self.nodes[succ].account;
            let succ_earmark = self.nodes[succ].earmark;
            let succ_right = self.nodes[succ].right;
            self.nodes[target].account = succ_account;
            self.nodes[target].earmark = succ_earmark;
            let (succ_parent, succ_went_left) = path[depth - 1];
            if succ_went_left {
                self.nodes[succ_parent].left = succ_right;
            } else {
                self.nodes[succ_parent].right = succ_right;
            }
            self.free_node(succ);
        }
        self.len -= 1;
        for i in (0..depth).rev() {
            let (p, _) = path[i];
            let new_p = self.rebalance(p);
            if i == 0 {
                self.root = new_p;
            } else {
                let (gp, gp_went_left) = path[i - 1];
                if gp_went_left {
                    self.nodes[gp].left = new_p;
                } else {
                    self.nodes[gp].right = new_p;
                }
            }
        }
        Some(removed)
    }

    pub(super) fn for_each_while<F>(&self, mut f: F) -> bool
    where
        F: FnMut(u64, i128) -> bool,
    {
        if self.len == 0 {
            return true;
        }
        let mut stack = [0_usize; MAX_AVL_HEIGHT];
        let mut sp = 0_usize;
        let mut curr = self.root;
        while curr != NULL_NODE || sp > 0 {
            while curr != NULL_NODE {
                stack[sp] = curr;
                sp += 1;
                curr = self.nodes[curr].left;
            }
            sp -= 1;
            let idx = stack[sp];
            let node = &self.nodes[idx];
            if !f(node.account, node.earmark) {
                return false;
            }
            curr = node.right;
        }
        true
    }

    fn link_sorted_range(nodes: &mut [AvlNode], lo: usize, hi: usize) -> (usize, u8) {
        if lo >= hi {
            return (NULL_NODE, 0);
        }
        let mid = lo + (hi - lo) / 2;
        let (left, lh) = Self::link_sorted_range(nodes, lo, mid);
        let (right, rh) = Self::link_sorted_range(nodes, mid + 1, hi);
        let height = lh.max(rh) + 1;
        nodes[mid].left = left;
        nodes[mid].right = right;
        nodes[mid].height = height;
        (mid, height)
    }

    pub(super) fn rebuild_from_sorted_nodes(&mut self, mut nodes: Vec<AvlNode>) {
        if nodes.is_empty() {
            self.nodes = nodes;
            self.root = NULL_NODE;
            self.free_head = NULL_NODE;
            self.len = 0;
            return;
        }
        debug_assert!(nodes.windows(2).all(|w| w[0].account < w[1].account));
        let n = nodes.len();
        let (root, _) = Self::link_sorted_range(&mut nodes, 0, n);
        self.len = n;
        self.root = root;
        self.free_head = NULL_NODE;
        self.nodes = nodes;
    }
}

#[inline]
fn try_insert_primary(
    buckets: &mut [Bucket],
    primary_len: &mut usize,
    account: u64,
    earmark: i128,
    seed: u64,
) -> Option<usize> {
    let bucket_mask = buckets.len() - 1;
    let (b1, b2) = bucket_pair(account, seed, bucket_mask);
    let c1 = buckets[b1].count as usize;
    let c2 = buckets[b2].count as usize;
    if c1 < BUCKET_SLOTS || c2 < BUCKET_SLOTS {
        let target = if c1 <= c2 { b1 } else { b2 };
        buckets[target].push(account, earmark);
        *primary_len += 1;
        None
    } else {
        Some(b1)
    }
}

pub(super) fn insert_into_buckets_or_overflow(
    buckets: &mut [Bucket],
    overflow: &mut OverflowTree,
    primary_len: &mut usize,
    account: u64,
    earmark: i128,
    seed: u64,
) {
    if let Some(b1) = try_insert_primary(buckets, primary_len, account, earmark, seed) {
        overflow.insert(account, earmark);
        buckets[b1].overflow_count = buckets[b1]
            .overflow_count
            .checked_add(1)
            .expect("bucket overflow_count overflow");
    }
}

#[inline]
fn record_overflow_spill(
    buckets: &mut [Bucket],
    spills: &mut Vec<AvlNode>,
    b1: usize,
    account: u64,
    earmark: i128,
) {
    buckets[b1].overflow_count = buckets[b1]
        .overflow_count
        .checked_add(1)
        .expect("bucket overflow_count overflow");
    spills.push(AvlNode {
        account,
        earmark,
        left: NULL_NODE,
        right: NULL_NODE,
        height: 1,
    });
}

fn merge_sorted_avl_nodes(a: Vec<AvlNode>, b: Vec<AvlNode>) -> Vec<AvlNode> {
    let mut merged = Vec::with_capacity(a.len() + b.len());
    let mut i = 0_usize;
    let mut j = 0_usize;
    while i < a.len() && j < b.len() {
        if a[i].account <= b[j].account {
            merged.push(a[i]);
            i += 1;
        } else {
            merged.push(b[j]);
            j += 1;
        }
    }
    if i < a.len() {
        merged.extend_from_slice(&a[i..]);
    }
    if j < b.len() {
        merged.extend_from_slice(&b[j..]);
    }
    merged
}

/// Deterministic 2-choice fixed-size bucket hash table (`account -> earmark > 0`) with a keyed
/// 2-round SplitMix64 mixer, power-of-two bucket count (`>= 2`), `O(1)` in-bucket swap-remove
/// (zero inter-bucket displacement chains, zero `HashMap`), per-bucket canonical `overflow_count`
/// gating, and an arena-backed AVL overflow tree for keys whose two candidate buckets are full.
#[derive(Debug, Clone)]
pub(super) struct EarmarkTable {
    pub(super) buckets: Vec<Bucket>,
    pub(super) primary_len: usize,
    pub(super) overflow: OverflowTree,
}

impl EarmarkTable {
    pub(super) const fn new() -> Self {
        Self {
            buckets: Vec::new(),
            primary_len: 0,
            overflow: OverflowTree::new(),
        }
    }

    pub(super) fn with_capacity(capacity: usize) -> Result<Self, LiquidationError> {
        let table_len = table_len_for_capacity(capacity)?;
        if table_len == 0 {
            return Ok(Self::new());
        }
        let bucket_count = table_len / BUCKET_SLOTS;
        // `capacity` comes from the caller: a request that does not fit in memory must return an
        // error, because an infallible allocation would abort the process.
        let out_of_memory =
            |_| LiquidationError::InvalidParameters("failed to reserve insurance fund capacity");
        let overflow =
            OverflowTree::try_with_capacity((capacity / 16).max(64)).map_err(out_of_memory)?;
        let mut buckets = Vec::new();
        buckets
            .try_reserve_exact(bucket_count)
            .map_err(out_of_memory)?;
        buckets.resize(bucket_count, Bucket::EMPTY);
        Ok(Self {
            buckets,
            primary_len: 0,
            overflow,
        })
    }

    #[inline]
    pub(super) const fn len(&self) -> usize {
        self.primary_len + self.overflow.len()
    }

    pub(super) fn eq_with_seed(&self, other: &Self, seed: u64) -> bool {
        if self.len() != other.len() {
            return false;
        }
        if self.len() == 0 {
            return true;
        }
        for bucket in &self.buckets {
            let len = (bucket.count as usize).min(BUCKET_SLOTS);
            for i in 0..len {
                if other.get(bucket.accounts[i], seed) != Some(bucket.earmarks[i]) {
                    return false;
                }
            }
        }
        if !self.overflow.is_empty() {
            return self
                .overflow
                .for_each_while(|account, earmark| other.get(account, seed) == Some(earmark));
        }
        true
    }

    #[inline]
    pub(super) fn get(&self, account: u64, seed: u64) -> Option<i128> {
        if self.len() == 0 {
            return None;
        }
        let bucket_mask = self.buckets.len() - 1;
        let (b1, b2) = bucket_pair(account, seed, bucket_mask);
        let bucket1 = &self.buckets[b1];
        if let Some(idx) = bucket1.find(account) {
            return Some(bucket1.earmarks[idx]);
        }
        let bucket2 = &self.buckets[b2];
        if let Some(idx) = bucket2.find(account) {
            return Some(bucket2.earmarks[idx]);
        }
        if bucket1.overflow_count > 0 {
            return self.overflow.get(account);
        }
        None
    }

    #[cold]
    pub(super) fn grow(&mut self, seed: u64) {
        let new_bucket_count = if self.buckets.is_empty() {
            MIN_TABLE_CAPACITY / BUCKET_SLOTS
        } else {
            self.buckets
                .len()
                .checked_mul(2)
                .expect("earmark table capacity overflow")
        };
        let mut new_buckets = vec![Bucket::EMPTY; new_bucket_count];
        let mut new_primary_len = 0_usize;
        let mut primary_spills: Vec<AvlNode> = Vec::new();

        for bucket in &self.buckets {
            let len = (bucket.count as usize).min(BUCKET_SLOTS);
            for i in 0..len {
                let account = bucket.accounts[i];
                let earmark = bucket.earmarks[i];
                if let Some(b1) = try_insert_primary(
                    &mut new_buckets,
                    &mut new_primary_len,
                    account,
                    earmark,
                    seed,
                ) {
                    record_overflow_spill(
                        &mut new_buckets,
                        &mut primary_spills,
                        b1,
                        account,
                        earmark,
                    );
                }
            }
        }

        let retained_nodes = if self.overflow.is_empty() {
            Vec::new()
        } else {
            let mut retained = Vec::with_capacity(self.overflow.len());
            self.overflow.for_each_while(|account, earmark| {
                if let Some(b1) = try_insert_primary(
                    &mut new_buckets,
                    &mut new_primary_len,
                    account,
                    earmark,
                    seed,
                ) {
                    record_overflow_spill(&mut new_buckets, &mut retained, b1, account, earmark);
                }
                true
            });
            retained
        };

        if retained_nodes.is_empty() && primary_spills.is_empty() {
            self.overflow.clear_retaining_capacity();
        } else if primary_spills.is_empty() {
            self.overflow.rebuild_from_sorted_nodes(retained_nodes);
        } else {
            primary_spills.sort_unstable_by_key(|n| n.account);
            let rebuilt = if retained_nodes.is_empty() {
                primary_spills
            } else {
                merge_sorted_avl_nodes(retained_nodes, primary_spills)
            };
            self.overflow.rebuild_from_sorted_nodes(rebuilt);
        }

        self.buckets = new_buckets;
        self.primary_len = new_primary_len;
    }

    pub(super) fn insert_new_absent(&mut self, account: u64, earmark: i128, seed: u64) {
        if self.buckets.is_empty() || self.len() >= max_load(self.buckets.len() * BUCKET_SLOTS) {
            self.grow(seed);
        }
        insert_into_buckets_or_overflow(
            &mut self.buckets,
            &mut self.overflow,
            &mut self.primary_len,
            account,
            earmark,
            seed,
        );
    }

    pub(super) fn remove(&mut self, account: u64, seed: u64) -> Option<i128> {
        if self.len() == 0 {
            return None;
        }
        let bucket_mask = self.buckets.len() - 1;
        let (b1, b2) = bucket_pair(account, seed, bucket_mask);
        if let Some(idx) = self.buckets[b1].find(account) {
            self.primary_len -= 1;
            return Some(self.buckets[b1].swap_remove(idx));
        }
        if let Some(idx) = self.buckets[b2].find(account) {
            self.primary_len -= 1;
            return Some(self.buckets[b2].swap_remove(idx));
        }
        if self.buckets[b1].overflow_count > 0
            && let Some(removed) = self.overflow.remove(account)
        {
            self.buckets[b1].overflow_count -= 1;
            return Some(removed);
        }
        None
    }
}
