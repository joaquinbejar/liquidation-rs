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

const MIN_TABLE_CAPACITY: usize = 16;
const DEFAULT_HASH_SEED: u64 = 0;
const PROBE_REHASH_THRESHOLD: usize = 64;
const MAX_REHASH_ROTATIONS: usize = 4;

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
const fn rotate_hash_seed(old_seed: u64, account: u64, len: usize, attempt: usize) -> u64 {
    let mixed = splitmix64(
        old_seed
            ^ splitmix64(account ^ (attempt as u64))
            ^ (len as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15),
    );
    if mixed == old_seed {
        old_seed.wrapping_add(0x9e37_79b9_7f4a_7c15 ^ ((attempt as u64) + 1))
    } else {
        mixed
    }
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
    let max_byte_slots = (isize::MAX as usize) / core::mem::size_of::<Slot>();
    if table_len > max_byte_slots {
        return Err(LiquidationError::InvalidParameters(
            "earmark capacity exceeds addressable memory",
        ));
    }
    Ok(table_len)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slot {
    account: u64,
    /// Active earmark (`> 0`). `0` denotes an empty slot.
    earmark: i128,
}

impl Slot {
    const EMPTY: Self = Self {
        account: 0,
        earmark: 0,
    };
}

/// Deterministic open-addressing hash table (`account -> earmark > 0`) with a keyed
/// 2-round SplitMix64 mixer, power-of-two capacity, and backward-shift deletion
/// (no tombstones, zero `HashMap`).
#[derive(Debug, Clone)]
struct EarmarkTable {
    slots: Vec<Slot>,
    len: usize,
}

impl EarmarkTable {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            len: 0,
        }
    }

    fn with_capacity(capacity: usize) -> Result<Self, LiquidationError> {
        let table_len = table_len_for_capacity(capacity)?;
        if table_len == 0 {
            return Ok(Self::new());
        }
        Ok(Self {
            slots: vec![Slot::EMPTY; table_len],
            len: 0,
        })
    }

    fn eq_with_seed(&self, other: &Self, seed: u64) -> bool {
        if self.len != other.len {
            return false;
        }
        if self.len == 0 {
            return true;
        }
        for slot in &self.slots {
            if slot.earmark > 0 && other.get(slot.account, seed) != Some(slot.earmark) {
                return false;
            }
        }
        true
    }

    #[inline]
    fn probe_with_steps(&self, account: u64, seed: u64) -> (usize, bool, usize) {
        let mask = self.slots.len() - 1;
        let mut idx = (hash_account(account, seed) as usize) & mask;
        let mut steps = 0usize;
        loop {
            let slot = self.slots[idx];
            if slot.earmark == 0 {
                return (idx, false, steps);
            }
            if slot.account == account {
                return (idx, true, steps);
            }
            idx = (idx + 1) & mask;
            steps += 1;
        }
    }

    #[inline]
    fn probe(&self, account: u64, seed: u64) -> (usize, bool) {
        let (idx, found, _) = self.probe_with_steps(account, seed);
        (idx, found)
    }

    #[inline]
    fn get(&self, account: u64, seed: u64) -> Option<i128> {
        if self.len == 0 {
            return None;
        }
        let (idx, found) = self.probe(account, seed);
        if found {
            Some(self.slots[idx].earmark)
        } else {
            None
        }
    }

    #[cold]
    fn rehash_to_len(&mut self, new_len: usize, seed: u64) {
        let mut new_slots = vec![Slot::EMPTY; new_len];
        let mask = new_len - 1;
        for slot in &self.slots {
            if slot.earmark > 0 {
                let mut idx = (hash_account(slot.account, seed) as usize) & mask;
                while new_slots[idx].earmark != 0 {
                    idx = (idx + 1) & mask;
                }
                new_slots[idx] = *slot;
            }
        }
        self.slots = new_slots;
    }

    #[cold]
    fn grow(&mut self, seed: u64) {
        let new_len = if self.slots.is_empty() {
            MIN_TABLE_CAPACITY
        } else {
            self.slots
                .len()
                .checked_mul(2)
                .expect("earmark table capacity overflow")
        };
        self.rehash_to_len(new_len, seed);
    }

    #[cold]
    fn rehash_with_seed(&mut self, seed: u64) {
        if !self.slots.is_empty() {
            self.rehash_to_len(self.slots.len(), seed);
        }
    }

    fn insert_new_absent(&mut self, account: u64, earmark: i128, seed: u64) {
        if self.slots.is_empty() || self.len >= max_load(self.slots.len()) {
            self.grow(seed);
        }
        let mask = self.slots.len() - 1;
        let mut idx = (hash_account(account, seed) as usize) & mask;
        while self.slots[idx].earmark != 0 {
            idx = (idx + 1) & mask;
        }
        self.slots[idx] = Slot { account, earmark };
        self.len += 1;
    }

    fn remove_at(&mut self, mut hole: usize, seed: u64) -> i128 {
        let removed = self.slots[hole].earmark;
        let mask = self.slots.len() - 1;
        let mut curr = (hole + 1) & mask;
        loop {
            let slot = self.slots[curr];
            if slot.earmark == 0 {
                self.slots[hole] = Slot::EMPTY;
                self.len -= 1;
                return removed;
            }
            let home = (hash_account(slot.account, seed) as usize) & mask;
            if (hole.wrapping_sub(home) & mask) < (curr.wrapping_sub(home) & mask) {
                self.slots[hole] = slot;
                hole = curr;
            }
            curr = (curr + 1) & mask;
        }
    }

    fn remove(&mut self, account: u64, seed: u64) -> Option<i128> {
        if self.len == 0 {
            return None;
        }
        let (idx, found) = self.probe(account, seed);
        if found {
            Some(self.remove_at(idx, seed))
        } else {
            None
        }
    }
}

/// Deterministic insurance fund ledger supporting concurrent per-account earmarks (ADR 0005 §2).
///
/// Stores earmarks in a deterministic preallocated open-addressing hash table using a keyed
/// 2-round `SplitMix64` mixer (seeded by `hash_seed`), power-of-two capacity, and backward-shift
/// deletion with a running `total_earmarked` balance (zero `HashMap`).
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
        let mut earmarks: Vec<(u64, i128)> = Vec::with_capacity(self.earmarks.len);
        for slot in &self.earmarks.slots {
            if slot.earmark > 0 {
                earmarks.push((slot.account, slot.earmark));
            }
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
    /// Uses the deterministic default `hash_seed` (`0`), which does not defend against
    /// precomputed hash collisions from attacker-chosen account IDs; use [`Self::with_hash_seed`]
    /// or [`Self::with_config_capacity_and_seed`] with a secret seed when account IDs are untrusted.
    /// Note that serialized state exposes `hash_seed`. If an insertion probe chain exceeds 64
    /// steps, [`Self::set_earmark`] automatically rotates `hash_seed` deterministically and rehashes
    /// to preserve `O(1)` lookup bounds.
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
    /// preallocating open-addressing earmark storage for at least `capacity` concurrent accounts.
    ///
    /// Uses the deterministic default `hash_seed` (`0`), which does not defend against
    /// precomputed hash collisions from attacker-chosen account IDs; use [`Self::with_hash_seed`]
    /// or [`Self::with_config_capacity_and_seed`] with a secret seed when account IDs are untrusted.
    /// Note that serialized state exposes `hash_seed`. If an insertion probe chain exceeds 64
    /// steps, [`Self::set_earmark`] automatically rotates `hash_seed` deterministically and rehashes
    /// to preserve `O(1)` lookup bounds.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if `initial_balance < 0` or `capacity`
    /// overflows addressable table sizing.
    pub fn with_capacity(initial_balance: i128, capacity: usize) -> Result<Self, LiquidationError> {
        Self::with_config_and_capacity(initial_balance, InsuranceFundConfig::default(), capacity)
    }

    /// Initializes an insurance fund with `initial_balance >= 0`, explicit `config`, and
    /// preallocated open-addressing earmark storage for at least `capacity` concurrent accounts.
    ///
    /// Uses the deterministic default `hash_seed` (`0`), which does not defend against
    /// precomputed hash collisions from attacker-chosen account IDs; use [`Self::with_hash_seed`]
    /// or [`Self::with_config_capacity_and_seed`] with a secret seed when account IDs are untrusted.
    /// Note that serialized state exposes `hash_seed`. If an insertion probe chain exceeds 64
    /// steps, [`Self::set_earmark`] automatically rotates `hash_seed` deterministically and rehashes
    /// to preserve `O(1)` lookup bounds.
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
    /// preallocated open-addressing earmark storage for at least `capacity` concurrent accounts,
    /// and a deterministic per-fund `hash_seed` for the earmark hash table.
    ///
    /// Note that serialized state exposes `hash_seed`. If an insertion probe chain exceeds 64
    /// steps (e.g., if `hash_seed` was exposed), [`Self::set_earmark`] automatically rotates
    /// `hash_seed` deterministically and rehashes to preserve `O(1)` lookup bounds.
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
    /// preallocated open-addressing earmark storage for at least `capacity` concurrent accounts,
    /// and a deterministic per-fund `hash_seed` for the earmark hash table.
    ///
    /// Note that serialized state exposes `hash_seed`. If an insertion probe chain exceeds 64
    /// steps (e.g., if `hash_seed` was exposed), [`Self::set_earmark`] automatically rotates
    /// `hash_seed` deterministically and rehashes to preserve `O(1)` lookup bounds.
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
    /// Updates and insertions within preallocated capacity mutate in place with zero heap allocations.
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
        let capped = if !self.earmarks.slots.is_empty() {
            let (mut idx, mut found, steps) =
                self.earmarks.probe_with_steps(account, self.hash_seed);
            if steps > PROBE_REHASH_THRESHOLD {
                for attempt in 0..MAX_REHASH_ROTATIONS {
                    let new_seed =
                        rotate_hash_seed(self.hash_seed, account, self.earmarks.len, attempt);
                    self.hash_seed = new_seed;
                    if !found
                        && amount > 0
                        && self.earmarks.len >= max_load(self.earmarks.slots.len())
                        && self.balance.saturating_sub(self.total_earmarked) > 0
                    {
                        self.earmarks.grow(new_seed);
                    } else {
                        self.earmarks.rehash_with_seed(new_seed);
                    }
                    let next_probe = self.earmarks.probe_with_steps(account, new_seed);
                    idx = next_probe.0;
                    found = next_probe.1;
                    if next_probe.2 <= PROBE_REHASH_THRESHOLD {
                        break;
                    }
                }
            }
            let seed = self.hash_seed;
            if found {
                let prev = self.earmarks.slots[idx].earmark;
                let other_earmarks = self.total_earmarked.saturating_sub(prev);
                let free = self.balance.saturating_sub(other_earmarks).max(0);
                let capped = amount.min(free);
                if capped == 0 {
                    self.earmarks.remove_at(idx, seed);
                    self.total_earmarked -= prev;
                } else {
                    self.earmarks.slots[idx].earmark = capped;
                    self.total_earmarked = other_earmarks + capped;
                }
                capped
            } else {
                let free = self.balance.saturating_sub(self.total_earmarked).max(0);
                let capped = amount.min(free);
                if capped > 0 {
                    if self.earmarks.len >= max_load(self.earmarks.slots.len()) {
                        self.earmarks.grow(seed);
                        self.earmarks.insert_new_absent(account, capped, seed);
                    } else {
                        self.earmarks.slots[idx] = Slot {
                            account,
                            earmark: capped,
                        };
                        self.earmarks.len += 1;
                    }
                    self.total_earmarked += capped;
                }
                capped
            }
        } else {
            let free = self.balance.saturating_sub(self.total_earmarked).max(0);
            let capped = amount.min(free);
            if capped > 0 {
                self.earmarks
                    .insert_new_absent(account, capped, self.hash_seed);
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
        let initial_len = fund.earmarks.slots.len();
        let initial_ptr = fund.earmarks.slots.as_ptr();
        assert!(initial_len >= 4096 && initial_len.is_power_of_two());
        assert!(max_load(initial_len) >= 4096);

        for a in 0..4096_u64 {
            fund.set_earmark(a, 10, a).unwrap();
        }
        assert_eq!(fund.earmarks.len, 4096);
        assert_eq!(fund.earmarks.slots.len(), initial_len);
        assert_eq!(fund.earmarks.slots.as_ptr(), initial_ptr);
    }

    #[test]
    fn ten_wave_drain_and_refill_and_rolling_windows_never_reallocate() {
        let mut fund = InsuranceFund::new(100_000_000, InsuranceFundConfig::default()).unwrap();
        for a in 0..256_u64 {
            fund.set_earmark(a, 10, a).unwrap();
        }
        let warm_len = fund.earmarks.slots.len();
        let warm_ptr = fund.earmarks.slots.as_ptr();

        // 10 waves of draining all 256 then refilling all 256.
        for wave in 0..10_u64 {
            for a in 0..256_u64 {
                let (draw, _) = fund.apply_draw(a, 7, wave * 1_000 + a);
                assert_eq!(draw.drawn, 7);
            }
            assert_eq!(fund.earmarks.len, 0);
            for a in 0..256_u64 {
                fund.set_earmark(a, 10, wave * 1_000 + 500 + a).unwrap();
            }
            assert_eq!(fund.earmarks.len, 256);
            assert_eq!(fund.earmarks.slots.len(), warm_len);
            assert_eq!(fund.earmarks.slots.as_ptr(), warm_ptr);
        }

        // Rolling window of 64 live earmarks over 10,000 steps after warm-up.
        let mut rolling = InsuranceFund::with_capacity(100_000_000, 64).unwrap();
        for a in 0..64_u64 {
            rolling.set_earmark(a, 10, a).unwrap();
        }
        let r_len = rolling.earmarks.slots.len();
        let r_ptr = rolling.earmarks.slots.as_ptr();
        for step in 0..20_000_u64 {
            assert!(rolling.release_earmark(step, step).is_some());
            rolling.set_earmark(step + 64, 10, step + 100_000).unwrap();
            assert_eq!(rolling.earmarks.len, 64);
            assert_eq!(rolling.earmarks.slots.len(), r_len);
            assert_eq!(rolling.earmarks.slots.as_ptr(), r_ptr);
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
    fn probe_bound_rotates_seed_and_keeps_max_probe_length_bounded() {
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
        let mut ids = Vec::with_capacity(count);
        for i in 1..=count {
            let id = invert_hash_account((i as u64) << 24, 0);
            assert_eq!(hash_account(id, 0) & ((1_u64 << 24) - 1), 0);
            ids.push(id);
            fund.set_earmark(id, 50, i as u64).unwrap();
        }
        assert_ne!(fund.hash_seed(), 0);
        let mut max_steps = 0_usize;
        for &id in &ids {
            let (_, found, steps) = fund.earmarks.probe_with_steps(id, fund.hash_seed());
            assert!(found);
            max_steps = max_steps.max(steps);
        }
        assert!(
            max_steps <= PROBE_REHASH_THRESHOLD,
            "expected max probe steps <= {PROBE_REHASH_THRESHOLD}, got {max_steps}"
        );
    }
}
