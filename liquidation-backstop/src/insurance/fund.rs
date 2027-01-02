use liquidation_core::health::compute_insurance_draw;
use liquidation_core::types::{
    InsuranceDraw, InsuranceInflowSource, LiquidationError, LiquidationIntent,
};

use super::InsuranceFundConfig;
use super::config::{BUCKET_SLOTS, DEFAULT_HASH_SEED, bucket_pair, max_load};
use super::earmark::{EarmarkTable, insert_into_buckets_or_overflow};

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
    pub(super) earmarks: EarmarkTable,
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
    /// overflows addressable table sizing or does not fit in memory.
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
    /// overflows addressable table sizing or does not fit in memory.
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
    /// overflows addressable table sizing or does not fit in memory.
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
    /// overflows addressable table sizing or does not fit in memory.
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
