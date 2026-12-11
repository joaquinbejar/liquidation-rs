//! Insurance fund state, concurrent per-account earmarks, optional inflows, and
//! pure post-closeout residual decision logic (`ADR 0005` §1–§2).

use crate::health::compute_insurance_draw;
use crate::types::{
    AccountHealth, InsuranceDraw, InsuranceInflowSource, LiquidationError, LiquidationIntent,
};

/// Venue policy controlling whether the insurance fund waits until positions close (`XynthexAdr0014`)
/// or draws immediately on any shortfall (`DrawFirst`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DefaultWaterfallPolicy {
    /// Exact Xynthex ADR 0014 §4 step 5 policy (default):
    /// - With open positions and `X <= free_insurance`: `OpenNoDraw` (neither drawn nor ADL).
    /// - With open positions and `X > free_insurance`: ADL for `Y = X - free_insurance`, earmark if sellable
    ///   collateral exists, or draw after ADL when not sellable and `N_all > 0`.
    #[default]
    XynthexAdr0014,
    /// Generic CEX/DeFi waterfall: draws `min(shortfall_x, free_insurance)` immediately on any
    /// confirmed shortfall and routes the remaining `shortfall_x - d` directly to ADL/socialized loss.
    DrawFirst,
}

/// Pure output decision produced by [`decide_residual`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ResidualDecision {
    /// Account returned to [`AccountHealth::Healthy`]; release any earmark.
    Recovered,
    /// Leave open without drawing insurance or running ADL (either `X <= free_insurance` with open
    /// positions, or `!has_positions && has_sellable_collateral`).
    OpenNoDraw,
    /// Account is flat (no open positions and no sellable collateral under `XynthexAdr0014`,
    /// or residual under `DrawFirst` with no positions): draw `amount` directly from the fund.
    Draw {
        /// Quanta to draw from `free_insurance`.
        amount: i128,
    },
    /// Run ADL to shift deficit `y`, followed by insurance settlement for `insurance_draw_after_adl`
    /// (`SetInsuranceEarmark` if `postpone_draw_if_sellable`, or `DrawInsurance` if `N_all > 0`).
    RunAdl {
        /// Net deficit `Y` shifted onto ADL.
        y: i128,
        /// Whether sellable non-credited collateral (`XYZ`) requires earmarking instead of immediate draw.
        postpone_draw_if_sellable: bool,
        /// Confirmed draw amount budgeted after ADL closes.
        insurance_draw_after_adl: i128,
    },
}

/// Pure residual decision function evaluated strictly from confirmed post-closeout state (ADR 0005 §1).
#[must_use]
pub fn decide_residual(
    health: AccountHealth,
    shortfall_x: i128,
    free_insurance: i128,
    has_positions: bool,
    has_sellable_collateral: bool,
    policy: DefaultWaterfallPolicy,
) -> ResidualDecision {
    if health == AccountHealth::Healthy {
        return ResidualDecision::Recovered;
    }
    let shortfall = shortfall_x.max(0);
    let free = free_insurance.max(0);

    match policy {
        DefaultWaterfallPolicy::XynthexAdr0014 => {
            if has_positions {
                if shortfall > free {
                    ResidualDecision::RunAdl {
                        y: shortfall - free,
                        postpone_draw_if_sellable: has_sellable_collateral,
                        insurance_draw_after_adl: free,
                    }
                } else {
                    ResidualDecision::OpenNoDraw
                }
            } else if shortfall > 0 {
                if has_sellable_collateral {
                    ResidualDecision::OpenNoDraw
                } else {
                    ResidualDecision::Draw {
                        amount: shortfall.min(free),
                    }
                }
            } else {
                ResidualDecision::OpenNoDraw
            }
        }
        DefaultWaterfallPolicy::DrawFirst => {
            if shortfall == 0 {
                return ResidualDecision::OpenNoDraw;
            }
            let immediate_draw = shortfall.min(free);
            let remaining = shortfall - immediate_draw;
            if has_positions && remaining > 0 {
                ResidualDecision::RunAdl {
                    y: remaining,
                    postpone_draw_if_sellable: has_sellable_collateral,
                    insurance_draw_after_adl: immediate_draw,
                }
            } else {
                ResidualDecision::Draw {
                    amount: immediate_draw,
                }
            }
        }
    }
}

/// Configuration for [`InsuranceFund`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InsuranceFundConfig {
    /// Whether liquidation penalties or positive residuals flow into the fund.
    /// Defaults to `false` (Xynthex v1 has no inflows after initial endowment).
    pub allow_penalty_inflows: bool,
}

const BUCKET_SLOTS: usize = 8;
const MIN_TABLE_CAPACITY: usize = 16;
const DEFAULT_HASH_SEED: u64 = 0;
const NULL_NODE: usize = usize::MAX;
const MAX_AVL_HEIGHT: usize = 96;

#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
const fn hash_account(account: u64, seed: u64) -> u64 {
    let h1 = splitmix64(account ^ seed);
    splitmix64(h1 ^ seed.rotate_left(31) ^ 0x517c_c1b7_2722_0a95)
}

#[inline]
const fn bucket_pair(account: u64, seed: u64, bucket_mask: usize) -> (usize, usize) {
    let h = hash_account(account, seed);
    let b1 = (h as usize) & bucket_mask;
    let b2_raw = ((h >> 32) as usize) & bucket_mask;
    let b2 = if b2_raw == b1 && bucket_mask != 0 {
        (b1 + 1) & bucket_mask
    } else {
        b2_raw
    };
    (b1, b2)
}

#[inline]
const fn max_load(table_len: usize) -> usize {
    table_len - (table_len >> 2)
}

fn table_len_for_capacity(capacity: usize) -> Result<usize, LiquidationError> {
    if capacity == 0 {
        return Ok(0);
    }
    let min_slots_u128 = u128::try_from(capacity)
        .map_or(u128::MAX, |c| c.saturating_mul(4))
        .div_ceil(3);
    let min_slots = usize::try_from(min_slots_u128)
        .map_err(|_| LiquidationError::InvalidParameters("earmark capacity overflow"))?;
    let table_len = min_slots
        .max(MIN_TABLE_CAPACITY)
        .checked_next_power_of_two()
        .ok_or(LiquidationError::InvalidParameters(
            "earmark capacity overflow",
        ))?;
    let bucket_count = table_len / BUCKET_SLOTS;
    let max_byte_buckets = (isize::MAX as usize) / core::mem::size_of::<Bucket>();
    if bucket_count > max_byte_buckets {
        return Err(LiquidationError::InvalidParameters(
            "earmark capacity exceeds addressable memory",
        ));
    }
    Ok(table_len)
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    accounts: [u64; BUCKET_SLOTS],
    /// Active earmarks (`> 0`) packed in `0..(count as usize)`.
    earmarks: [i128; BUCKET_SLOTS],
    count: u8,
    /// Number of overflow keys whose canonical primary bucket `b1` is this bucket.
    overflow_count: u32,
}

impl Bucket {
    const EMPTY: Self = Self {
        accounts: [0; BUCKET_SLOTS],
        earmarks: [0; BUCKET_SLOTS],
        count: 0,
        overflow_count: 0,
    };

    #[inline]
    fn find(&self, account: u64) -> Option<usize> {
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
    fn push(&mut self, account: u64, earmark: i128) {
        let idx = (self.count as usize).min(BUCKET_SLOTS - 1);
        self.accounts[idx] = account;
        self.earmarks[idx] = earmark;
        self.count += 1;
    }

    #[inline]
    fn swap_remove(&mut self, idx: usize) -> i128 {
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
struct AvlNode {
    account: u64,
    earmark: i128,
    left: usize,
    right: usize,
    height: u8,
}

/// Deterministic arena-backed AVL tree (`Vec<AvlNode>` + intrusive free list, zero `unsafe`)
/// storing keys whose two candidate buckets (`b1`, `b2`) were both full on insertion.
#[derive(Debug, Clone)]
struct OverflowTree {
    nodes: Vec<AvlNode>,
    root: usize,
    free_head: usize,
    len: usize,
}

impl OverflowTree {
    const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            root: NULL_NODE,
            free_head: NULL_NODE,
            len: 0,
        }
    }

    fn with_capacity(capacity: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(capacity),
            root: NULL_NODE,
            free_head: NULL_NODE,
            len: 0,
        }
    }

    fn clear_retaining_capacity(&mut self) {
        self.nodes.clear();
        self.root = NULL_NODE;
        self.free_head = NULL_NODE;
        self.len = 0;
    }

    #[inline]
    const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    const fn is_empty(&self) -> bool {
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
    fn find_index(&self, account: u64) -> Option<usize> {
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
    fn get(&self, account: u64) -> Option<i128> {
        self.find_index(account).map(|idx| self.nodes[idx].earmark)
    }

    fn insert(&mut self, account: u64, earmark: i128) {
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

    fn remove(&mut self, account: u64) -> Option<i128> {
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

    fn for_each_while<F>(&self, mut f: F) -> bool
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

    fn rebuild_from_sorted_nodes(&mut self, mut nodes: Vec<AvlNode>) {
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

fn insert_into_buckets_or_overflow(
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
struct EarmarkTable {
    buckets: Vec<Bucket>,
    primary_len: usize,
    overflow: OverflowTree,
}

impl EarmarkTable {
    const fn new() -> Self {
        Self {
            buckets: Vec::new(),
            primary_len: 0,
            overflow: OverflowTree::new(),
        }
    }

    fn with_capacity(capacity: usize) -> Result<Self, LiquidationError> {
        let table_len = table_len_for_capacity(capacity)?;
        if table_len == 0 {
            return Ok(Self::new());
        }
        let bucket_count = table_len / BUCKET_SLOTS;
        Ok(Self {
            buckets: vec![Bucket::EMPTY; bucket_count],
            primary_len: 0,
            overflow: OverflowTree::with_capacity((capacity / 16).max(64)),
        })
    }

    #[inline]
    const fn len(&self) -> usize {
        self.primary_len + self.overflow.len()
    }

    fn eq_with_seed(&self, other: &Self, seed: u64) -> bool {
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
    fn get(&self, account: u64, seed: u64) -> Option<i128> {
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
    fn grow(&mut self, seed: u64) {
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

    fn insert_new_absent(&mut self, account: u64, earmark: i128, seed: u64) {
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

    fn remove(&mut self, account: u64, seed: u64) -> Option<i128> {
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

/// Deterministic insurance fund ledger supporting concurrent per-account earmarks (ADR 0005 §2).
///
/// Stores earmarks in a deterministic preallocated 2-choice fixed-size bucket hash table
/// (`BUCKET_SLOTS = 8`) using a keyed 2-round `SplitMix64` mixer (immutable `hash_seed`),
/// power-of-two bucket count, `O(1)` in-bucket swap-remove (zero inter-bucket displacement
/// chains), per-bucket canonical `overflow_count` gating, and a deterministic arena-backed AVL
/// overflow tree for keys whose two candidate buckets are both full, with a running
/// `total_earmarked` balance (zero `HashMap`).
#[derive(Debug, Clone)]
pub struct InsuranceFund {
    balance: i128,
    config: InsuranceFundConfig,
    earmarks: EarmarkTable,
    total_earmarked: i128,
    hash_seed: u64,
}

impl PartialEq for InsuranceFund {
    fn eq(&self, other: &Self) -> bool {
        self.balance == other.balance
            && self.config == other.config
            && self.total_earmarked == other.total_earmarked
            && self.hash_seed == other.hash_seed
            && self.earmarks.eq_with_seed(&other.earmarks, self.hash_seed)
    }
}

impl Eq for InsuranceFund {}

#[cfg(feature = "serde")]
impl serde::Serialize for InsuranceFund {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut earmarks: Vec<(u64, i128)> = Vec::with_capacity(self.earmarks.len());
        for bucket in &self.earmarks.buckets {
            let len = (bucket.count as usize).min(BUCKET_SLOTS);
            for i in 0..len {
                earmarks.push((bucket.accounts[i], bucket.earmarks[i]));
            }
        }
        if !self.earmarks.overflow.is_empty() {
            self.earmarks.overflow.for_each_while(|account, earmark| {
                earmarks.push((account, earmark));
                true
            });
        }
        earmarks.sort_unstable_by_key(|&(account, _)| account);
        let mut state = serializer.serialize_struct("InsuranceFund", 4)?;
        state.serialize_field("balance", &self.balance)?;
        state.serialize_field("config", &self.config)?;
        state.serialize_field("earmarks", &earmarks)?;
        state.serialize_field("hash_seed", &self.hash_seed)?;
        state.end()
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for InsuranceFund {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use core::fmt;
        use serde::de::{self, MapAccess, SeqAccess, Visitor};

        enum Field {
            Balance,
            Config,
            Earmarks,
            HashSeed,
            TotalEarmarked,
            Ignore,
        }

        impl<'de> serde::Deserialize<'de> for Field {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct FieldVisitor;

                impl Visitor<'_> for FieldVisitor {
                    type Value = Field;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str(
                            "`balance`, `config`, `earmarks`, `hash_seed`, or `total_earmarked`",
                        )
                    }

                    fn visit_str<E: de::Error>(self, value: &str) -> Result<Field, E> {
                        match value {
                            "balance" => Ok(Field::Balance),
                            "config" => Ok(Field::Config),
                            "earmarks" => Ok(Field::Earmarks),
                            "hash_seed" => Ok(Field::HashSeed),
                            "total_earmarked" => Ok(Field::TotalEarmarked),
                            _ => Ok(Field::Ignore),
                        }
                    }
                }

                deserializer.deserialize_identifier(FieldVisitor)
            }
        }

        fn build_fund<E: de::Error>(
            balance: i128,
            config: InsuranceFundConfig,
            earmarks: Vec<(u64, i128)>,
            hash_seed: u64,
            claimed_total: Option<i128>,
        ) -> Result<InsuranceFund, E> {
            if balance < 0 {
                return Err(E::custom("initial insurance balance must be non-negative"));
            }
            let non_zero_count = earmarks.iter().filter(|&&(_, amt)| amt > 0).count();
            let mut table = EarmarkTable::with_capacity(non_zero_count).map_err(E::custom)?;
            let mut total_earmarked = 0_i128;
            for (account, amount) in earmarks {
                if amount < 0 {
                    return Err(E::custom("earmark amount must be non-negative"));
                }
                if amount == 0 {
                    continue;
                }
                if table.get(account, hash_seed).is_some() {
                    return Err(E::custom("duplicate earmark account"));
                }
                total_earmarked = total_earmarked
                    .checked_add(amount)
                    .ok_or_else(|| E::custom("total_earmarked arithmetic overflow"))?;
                table.insert_new_absent(account, amount, hash_seed);
            }
            if let Some(claimed) = claimed_total
                && claimed != total_earmarked
            {
                return Err(E::custom("total_earmarked does not match sum of earmarks"));
            }
            if total_earmarked > balance {
                return Err(E::custom("earmarks exceed balance"));
            }
            Ok(InsuranceFund {
                balance,
                config,
                earmarks: table,
                total_earmarked,
                hash_seed,
            })
        }

        struct InsuranceFundVisitor;

        impl<'de> Visitor<'de> for InsuranceFundVisitor {
            type Value = InsuranceFund;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("struct InsuranceFund")
            }

            fn visit_seq<V: SeqAccess<'de>>(self, mut seq: V) -> Result<InsuranceFund, V::Error> {
                let balance = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(0, &self))?;
                let config = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(1, &self))?;
                let earmarks = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(2, &self))?;
                let hash_seed = seq.next_element()?.unwrap_or(DEFAULT_HASH_SEED);
                build_fund(balance, config, earmarks, hash_seed, None)
            }

            fn visit_map<V: MapAccess<'de>>(self, mut map: V) -> Result<InsuranceFund, V::Error> {
                let mut balance: Option<i128> = None;
                let mut config: Option<InsuranceFundConfig> = None;
                let mut earmarks: Option<Vec<(u64, i128)>> = None;
                let mut hash_seed: Option<u64> = None;
                let mut total_earmarked: Option<i128> = None;

                while let Some(key) = map.next_key()? {
                    match key {
                        Field::Balance => {
                            if balance.is_some() {
                                return Err(de::Error::duplicate_field("balance"));
                            }
                            balance = Some(map.next_value()?);
                        }
                        Field::Config => {
                            if config.is_some() {
                                return Err(de::Error::duplicate_field("config"));
                            }
                            config = Some(map.next_value()?);
                        }
                        Field::Earmarks => {
                            if earmarks.is_some() {
                                return Err(de::Error::duplicate_field("earmarks"));
                            }
                            earmarks = Some(map.next_value()?);
                        }
                        Field::HashSeed => {
                            if hash_seed.is_some() {
                                return Err(de::Error::duplicate_field("hash_seed"));
                            }
                            hash_seed = Some(map.next_value()?);
                        }
                        Field::TotalEarmarked => {
                            if total_earmarked.is_some() {
                                return Err(de::Error::duplicate_field("total_earmarked"));
                            }
                            total_earmarked = Some(map.next_value()?);
                        }
                        Field::Ignore => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }

                let balance = balance.ok_or_else(|| de::Error::missing_field("balance"))?;
                let config = config.ok_or_else(|| de::Error::missing_field("config"))?;
                let earmarks = earmarks.ok_or_else(|| de::Error::missing_field("earmarks"))?;
                let hash_seed = hash_seed.unwrap_or(DEFAULT_HASH_SEED);
                build_fund(balance, config, earmarks, hash_seed, total_earmarked)
            }
        }

        const FIELDS: &[&str] = &["balance", "config", "earmarks", "hash_seed"];
        deserializer.deserialize_struct("InsuranceFund", FIELDS, InsuranceFundVisitor)
    }
}

impl InsuranceFund {
    /// Initializes an insurance fund with `initial_balance >= 0`.
    ///
    /// Uses the immutable deterministic default `hash_seed` (`0`). Primary storage uses a
    /// 2-choice fixed-size bucket hash table (`BUCKET_SLOTS = 8`) with `O(1)` in-bucket
    /// swap-remove and zero inter-bucket displacement chains; any key whose two candidate buckets
    /// are both full (including adversarial collisions when `hash_seed` is known) is routed to a
    /// deterministic arena AVL overflow tree in `O(log K)` time, tracked via per-bucket
    /// `overflow_count` so non-colliding lookups skip the tree completely. Use
    /// [`Self::with_hash_seed`] or [`Self::with_config_capacity_and_seed`] with a secret seed to
    /// also avoid collisions entering the overflow tree.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if `initial_balance < 0`.
    pub fn new(
        initial_balance: i128,
        config: InsuranceFundConfig,
    ) -> Result<Self, LiquidationError> {
        Self::with_config_and_capacity(initial_balance, config, 0)
    }

    /// Initializes an insurance fund with `initial_balance >= 0` and default configuration,
    /// preallocating 2-choice bucket earmark storage for at least `capacity` concurrent accounts.
    ///
    /// Uses the immutable deterministic default `hash_seed` (`0`). Primary storage uses a
    /// 2-choice fixed-size bucket hash table (`BUCKET_SLOTS = 8`) with `O(1)` in-bucket
    /// swap-remove; any key whose two candidate buckets are both full is routed to a deterministic
    /// arena AVL overflow tree in `O(log K)` time, tracked via per-bucket `overflow_count`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if `initial_balance < 0` or `capacity`
    /// overflows addressable table sizing.
    pub fn with_capacity(initial_balance: i128, capacity: usize) -> Result<Self, LiquidationError> {
        Self::with_config_and_capacity(initial_balance, InsuranceFundConfig::default(), capacity)
    }

    /// Initializes an insurance fund with `initial_balance >= 0`, explicit `config`, and
    /// preallocated 2-choice bucket earmark storage for at least `capacity` concurrent accounts.
    ///
    /// Uses the immutable deterministic default `hash_seed` (`0`). Primary storage uses a
    /// 2-choice fixed-size bucket hash table (`BUCKET_SLOTS = 8`) with `O(1)` in-bucket
    /// swap-remove; any key whose two candidate buckets are both full is routed to a deterministic
    /// arena AVL overflow tree in `O(log K)` time, tracked via per-bucket `overflow_count`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if `initial_balance < 0` or `capacity`
    /// overflows addressable table sizing.
    pub fn with_config_and_capacity(
        initial_balance: i128,
        config: InsuranceFundConfig,
        capacity: usize,
    ) -> Result<Self, LiquidationError> {
        Self::with_config_capacity_and_seed(initial_balance, config, capacity, DEFAULT_HASH_SEED)
    }

    /// Initializes an insurance fund with `initial_balance >= 0`, default configuration,
    /// preallocated 2-choice bucket earmark storage for at least `capacity` concurrent accounts,
    /// and an immutable deterministic per-fund `hash_seed` for the earmark hash table.
    ///
    /// Primary storage uses a 2-choice fixed-size bucket hash table (`BUCKET_SLOTS = 8`) with
    /// `O(1)` in-bucket swap-remove; any key whose two candidate buckets are both full (e.g., if
    /// `hash_seed` is exposed) is routed to a deterministic arena AVL overflow tree in `O(log K)`
    /// time, tracked via per-bucket `overflow_count`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if `initial_balance < 0` or `capacity`
    /// overflows addressable table sizing.
    pub fn with_hash_seed(
        initial_balance: i128,
        capacity: usize,
        hash_seed: u64,
    ) -> Result<Self, LiquidationError> {
        Self::with_config_capacity_and_seed(
            initial_balance,
            InsuranceFundConfig::default(),
            capacity,
            hash_seed,
        )
    }

    /// Initializes an insurance fund with `initial_balance >= 0`, explicit `config`,
    /// preallocated 2-choice bucket earmark storage for at least `capacity` concurrent accounts,
    /// and an immutable deterministic per-fund `hash_seed` for the earmark hash table.
    ///
    /// Primary storage uses a 2-choice fixed-size bucket hash table (`BUCKET_SLOTS = 8`) with
    /// `O(1)` in-bucket swap-remove; any key whose two candidate buckets are both full (e.g., if
    /// `hash_seed` is exposed) is routed to a deterministic arena AVL overflow tree in `O(log K)`
    /// time, tracked via per-bucket `overflow_count`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if `initial_balance < 0` or `capacity`
    /// overflows addressable table sizing.
    pub fn with_config_capacity_and_seed(
        initial_balance: i128,
        config: InsuranceFundConfig,
        capacity: usize,
        hash_seed: u64,
    ) -> Result<Self, LiquidationError> {
        if initial_balance < 0 {
            return Err(LiquidationError::InvalidParameters(
                "initial insurance balance must be non-negative",
            ));
        }
        Ok(Self {
            balance: initial_balance,
            config,
            earmarks: EarmarkTable::with_capacity(capacity)?,
            total_earmarked: 0,
            hash_seed,
        })
    }

    /// Deterministic per-fund hash seed used by the earmark hash table.
    #[inline]
    #[must_use]
    pub const fn hash_seed(&self) -> u64 {
        self.hash_seed
    }

    /// Total settled insurance fund balance in quote quanta.
    #[inline]
    #[must_use]
    pub const fn balance(&self) -> i128 {
        self.balance
    }

    /// Active earmark held for `account` in quote quanta (`0` if none).
    #[inline]
    #[must_use]
    pub fn earmark_of(&self, account: u64) -> i128 {
        self.earmarks.get(account, self.hash_seed).unwrap_or(0)
    }

    /// Free balance available to `account`: `max(0, balance - sum_{a != account} earmark(a))`.
    #[inline]
    #[must_use]
    pub fn free_balance_for(&self, account: u64) -> i128 {
        let own = self.earmark_of(account);
        let other_earmarks = self.total_earmarked.saturating_sub(own);
        self.balance.saturating_sub(other_earmarks).max(0)
    }

    /// Sets or updates `account`'s earmark (capped by `free_balance_for(account)`), returning
    /// [`LiquidationIntent::SetInsuranceEarmark`].
    ///
    /// Updates and non-growing insertions within preallocated capacity mutate in place with zero
    /// heap allocations (`O(1)` worst-case primary probe across two 8-slot buckets, and bounded
    /// `O(log K)` in the deterministic AVL overflow tree only when the canonical home bucket `b1`
    /// has overflowed keys, with `hash_seed` remaining immutable).
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if `amount < 0`.
    pub fn set_earmark(
        &mut self,
        account: u64,
        amount: i128,
        intent_id: u64,
    ) -> Result<LiquidationIntent, LiquidationError> {
        if amount < 0 {
            return Err(LiquidationError::InvalidParameters(
                "earmark amount must be non-negative",
            ));
        }
        let seed = self.hash_seed;
        let capped = if !self.earmarks.buckets.is_empty() {
            let bucket_mask = self.earmarks.buckets.len() - 1;
            let (b1, b2) = bucket_pair(account, seed, bucket_mask);
            let primary_hit = if let Some(idx) = self.earmarks.buckets[b1].find(account) {
                Some((b1, idx))
            } else {
                self.earmarks.buckets[b2].find(account).map(|idx| (b2, idx))
            };
            if let Some((bucket_idx, slot_idx)) = primary_hit {
                let prev = self.earmarks.buckets[bucket_idx].earmarks[slot_idx];
                let other_earmarks = self.total_earmarked.saturating_sub(prev);
                let free = self.balance.saturating_sub(other_earmarks).max(0);
                let capped = amount.min(free);
                if capped == 0 {
                    let _ = self.earmarks.buckets[bucket_idx].swap_remove(slot_idx);
                    self.earmarks.primary_len -= 1;
                    self.total_earmarked -= prev;
                } else {
                    self.earmarks.buckets[bucket_idx].earmarks[slot_idx] = capped;
                    self.total_earmarked = other_earmarks + capped;
                }
                capped
            } else if self.earmarks.buckets[b1].overflow_count > 0
                && let Some(node_idx) = self.earmarks.overflow.find_index(account)
            {
                let prev = self.earmarks.overflow.nodes[node_idx].earmark;
                let other_earmarks = self.total_earmarked.saturating_sub(prev);
                let free = self.balance.saturating_sub(other_earmarks).max(0);
                let capped = amount.min(free);
                if capped == 0 {
                    let _ = self.earmarks.overflow.remove(account);
                    self.earmarks.buckets[b1].overflow_count -= 1;
                    self.total_earmarked -= prev;
                } else {
                    self.earmarks.overflow.nodes[node_idx].earmark = capped;
                    self.total_earmarked = other_earmarks + capped;
                }
                capped
            } else {
                let free = self.balance.saturating_sub(self.total_earmarked).max(0);
                let capped = amount.min(free);
                if capped > 0 {
                    let total_slots = self.earmarks.buckets.len() * BUCKET_SLOTS;
                    if self.earmarks.len() >= max_load(total_slots) {
                        self.earmarks.grow(seed);
                        insert_into_buckets_or_overflow(
                            &mut self.earmarks.buckets,
                            &mut self.earmarks.overflow,
                            &mut self.earmarks.primary_len,
                            account,
                            capped,
                            seed,
                        );
                    } else {
                        let c1 = self.earmarks.buckets[b1].count as usize;
                        let c2 = self.earmarks.buckets[b2].count as usize;
                        if c1 < BUCKET_SLOTS || c2 < BUCKET_SLOTS {
                            let target = if c1 <= c2 { b1 } else { b2 };
                            self.earmarks.buckets[target].push(account, capped);
                            self.earmarks.primary_len += 1;
                        } else {
                            self.earmarks.overflow.insert(account, capped);
                            self.earmarks.buckets[b1].overflow_count = self.earmarks.buckets[b1]
                                .overflow_count
                                .checked_add(1)
                                .expect("bucket overflow_count overflow");
                        }
                    }
                    self.total_earmarked += capped;
                }
                capped
            }
        } else {
            let free = self.balance.saturating_sub(self.total_earmarked).max(0);
            let capped = amount.min(free);
            if capped > 0 {
                self.earmarks.insert_new_absent(account, capped, seed);
                self.total_earmarked += capped;
            }
            capped
        };
        Ok(LiquidationIntent::SetInsuranceEarmark {
            intent_id,
            account,
            amount: capped,
        })
    }

    /// Releases any active earmark belonging to `account`.
    pub fn release_earmark(&mut self, account: u64, intent_id: u64) -> Option<LiquidationIntent> {
        self.earmarks.remove(account, self.hash_seed).map(|prev| {
            self.total_earmarked -= prev;
            LiquidationIntent::ReleaseInsuranceEarmark { intent_id, account }
        })
    }

    /// Executes a draw for `account` against `free_balance_for(account)`.
    ///
    /// When `shortfall <= 0`, any existing earmark for `account` is preserved and `(0, None)` is
    /// returned. When `shortfall > 0`, any prior earmark for `account` is released, returning
    /// `DrawInsurance` if `drawn > 0` or `ReleaseInsuranceEarmark` if `drawn == 0` and an earmark
    /// was released.
    pub fn apply_draw(
        &mut self,
        account: u64,
        shortfall: i128,
        intent_id: u64,
    ) -> (InsuranceDraw, Option<LiquidationIntent>) {
        if shortfall <= 0 {
            return (
                InsuranceDraw {
                    drawn: 0,
                    remaining_shortfall: 0,
                },
                None,
            );
        }
        let had_earmark = if let Some(prev) = self.earmarks.remove(account, self.hash_seed) {
            self.total_earmarked -= prev;
            true
        } else {
            false
        };
        let free = self.balance.saturating_sub(self.total_earmarked).max(0);
        let draw = compute_insurance_draw(shortfall, free);
        self.balance -= draw.drawn;
        let intent = if draw.drawn > 0 {
            Some(LiquidationIntent::DrawInsurance {
                intent_id,
                account,
                amount: draw.drawn,
            })
        } else if had_earmark {
            Some(LiquidationIntent::ReleaseInsuranceEarmark { intent_id, account })
        } else {
            None
        };
        (draw, intent)
    }

    /// Applies an optional inflow into the insurance fund if `config.allow_penalty_inflows` is enabled.
    ///
    /// Returns `Ok(None)` without mutating balance when inflows are disabled (Xynthex v1 default).
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if `amount < 0`, or
    /// [`LiquidationError::ArithmeticOverflow`] if balance overflows `i128`.
    pub fn credit_inflow(
        &mut self,
        account: u64,
        amount: i128,
        source: InsuranceInflowSource,
        intent_id: u64,
    ) -> Result<Option<LiquidationIntent>, LiquidationError> {
        if amount < 0 {
            return Err(LiquidationError::InvalidParameters(
                "inflow amount must be non-negative",
            ));
        }
        if !self.config.allow_penalty_inflows || amount == 0 {
            return Ok(None);
        }
        self.balance = self
            .balance
            .checked_add(amount)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        Ok(Some(LiquidationIntent::CreditInsurance {
            intent_id,
            account,
            amount,
            source,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
