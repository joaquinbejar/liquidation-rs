//! Insurance fund state, concurrent per-account earmarks, optional inflows, and
//! pure post-closeout residual decision logic (`ADR 0005` §1–§2).

use std::collections::{BTreeMap, btree_map::Entry};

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

/// Deterministic insurance fund ledger supporting concurrent per-account earmarks (ADR 0005 §2).
///
/// Stores earmarks in a deterministic `BTreeMap<u64, i128>` with a running `total_earmarked`
/// balance (zero `HashMap`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InsuranceFund {
    balance: i128,
    config: InsuranceFundConfig,
    earmarks: BTreeMap<u64, i128>,
    total_earmarked: i128,
}

impl InsuranceFund {
    /// Initializes an insurance fund with `initial_balance >= 0`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if `initial_balance < 0`.
    pub fn new(
        initial_balance: i128,
        config: InsuranceFundConfig,
    ) -> Result<Self, LiquidationError> {
        if initial_balance < 0 {
            return Err(LiquidationError::InvalidParameters(
                "initial insurance balance must be non-negative",
            ));
        }
        Ok(Self {
            balance: initial_balance,
            config,
            earmarks: BTreeMap::new(),
            total_earmarked: 0,
        })
    }

    /// Initializes an insurance fund with `initial_balance >= 0` and default configuration,
    /// accepting a capacity hint for earmark storage.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if `initial_balance < 0`.
    pub fn with_capacity(
        initial_balance: i128,
        _capacity: usize,
    ) -> Result<Self, LiquidationError> {
        Self::new(initial_balance, InsuranceFundConfig::default())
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
        self.earmarks.get(&account).copied().unwrap_or(0)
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
    /// Updates for already-present accounts mutate in place with zero heap allocations.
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
        let capped = match self.earmarks.entry(account) {
            Entry::Occupied(mut occ) => {
                let prev = *occ.get();
                let other_earmarks = self.total_earmarked.saturating_sub(prev);
                let free = self.balance.saturating_sub(other_earmarks).max(0);
                let capped = amount.min(free);
                if capped == 0 {
                    occ.remove();
                    self.total_earmarked -= prev;
                } else {
                    *occ.get_mut() = capped;
                    self.total_earmarked = other_earmarks + capped;
                }
                capped
            }
            Entry::Vacant(vac) => {
                let free = self.balance.saturating_sub(self.total_earmarked).max(0);
                let capped = amount.min(free);
                if capped > 0 {
                    vac.insert(capped);
                    self.total_earmarked += capped;
                }
                capped
            }
        };
        Ok(LiquidationIntent::SetInsuranceEarmark {
            intent_id,
            account,
            amount: capped,
        })
    }

    /// Releases any active earmark belonging to `account`.
    pub fn release_earmark(&mut self, account: u64, intent_id: u64) -> Option<LiquidationIntent> {
        self.earmarks.remove(&account).map(|prev| {
            self.total_earmarked -= prev;
            LiquidationIntent::ReleaseInsuranceEarmark { intent_id, account }
        })
    }

    /// Executes a draw for `account` against `free_balance_for(account)`, releasing any prior
    /// earmark held for `account` and emitting `DrawInsurance` when `drawn > 0`.
    pub fn apply_draw(
        &mut self,
        account: u64,
        shortfall: i128,
        intent_id: u64,
    ) -> (InsuranceDraw, Option<LiquidationIntent>) {
        if let Some(prev) = self.earmarks.remove(&account) {
            self.total_earmarked -= prev;
        }
        let free = self.balance.saturating_sub(self.total_earmarked).max(0);
        let draw = compute_insurance_draw(shortfall, free);
        self.balance -= draw.drawn;
        let intent = if draw.drawn > 0 {
            Some(LiquidationIntent::DrawInsurance {
                intent_id,
                account,
                amount: draw.drawn,
            })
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
