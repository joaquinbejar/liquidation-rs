//! Host-provided read-only views and pure margin/monotonicity abstractions.

use crate::math::RoundingMode;
use crate::math::mul_div_i128;
use crate::types::{AccountSnapshot, CloseoutTarget, LiquidationError, PositionSnapshot};

/// Single aggregate depth level on the opposite side of an instrument's order book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LiquidityLevel {
    /// Price level in integer ticks.
    pub price_ticks: u128,
    /// Available depth in whole lots.
    pub qty_lots: u64,
}

/// Read-only view of opposite-side book liquidity for collateral sales and forced closeouts.
pub trait BookLiquidityView {
    /// Returns levels on the opposite side in execution priority order (best price first).
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel];
}

/// Structural margin classification of an instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstrumentMarginProfile {
    /// Additive per-position linear / convex tiered margin schedule.
    LinearTiers {
        /// Initial margin rate numerator.
        im_rate_num: i128,
        /// Maintenance margin rate numerator.
        mm_rate_num: i128,
        /// Rate denominator (`>= 1`).
        rate_den: i128,
    },
    /// Single-leg option proven monotone along a known underlying direction.
    MonotoneOption,
    /// Correlated / portfolio-evaluated instrument.
    PortfolioEvaluated,
}

/// Per-leg execution & depth context supplied for multi-leg [`MonotonicityQuery::ProRataPortfolio`] queries.
#[derive(Debug, Clone, Copy)]
pub struct ProRataLegContext<'a> {
    /// Instrument identifier.
    pub instrument_id: u64,
    /// Close direction sign (`-1` sell close for long, `+1` buy close for short).
    pub side_sign: i8,
    /// Opposite-side book depth visible inside slippage and `max_levels` bounds.
    pub available_levels: &'a [LiquidityLevel],
    /// Discrete contract lot step (`>= 1`).
    pub lot_size: u64,
}

/// Specific search query whose full-predicate monotonicity is queried before bisecting.
#[derive(Debug, Clone, Copy)]
pub enum MonotonicityQuery<'a> {
    /// Single-leg discrete lot bisection across `0..=level_lots` at `price_ticks`.
    SingleLegClose {
        /// Target instrument identifier.
        instrument_id: u64,
        /// Execution limit price in ticks for this level.
        price_ticks: u128,
        /// Maximum lots available on this level.
        level_lots: u64,
    },
    /// Multi-leg fraction $\alpha \in (0, 1]$ bisection across `legs`.
    ProRataPortfolio {
        /// Context for every participating position leg.
        legs: &'a [ProRataLegContext<'a>],
    },
    /// Single-leg short option underlying index bisection across `[index_lo_ticks, index_hi_ticks]`.
    OptionLiquidationPrice {
        /// Target option instrument identifier.
        instrument_id: u64,
        /// Lower index bound in ticks.
        index_lo_ticks: u128,
        /// Upper index bound in ticks.
        index_hi_ticks: u128,
    },
}

/// Full predicate context required by [`MarginModel::monotone_domain`] (Codex R2 #3).
///
/// Monotonicity of `collateral_after - target_margin_after >= 0 && cash_after >= 0` depends on
/// cash, collateral, positions, fees, target margin mode, execution price(s), and book depth.
#[derive(Debug, Clone, Copy)]
pub struct PredicateContext<'a> {
    /// Current account snapshot (cash, equity, collateral, IM, MM, marks_known).
    pub snapshot: &'a AccountSnapshot,
    /// Current open positions slice.
    pub positions: &'a [PositionSnapshot],
    /// Closeout target condition (`Maintenance`, `Initial`, or `Flat`).
    pub target: CloseoutTarget,
    /// Taker fee numerator (`>= 0`).
    pub taker_fee_num: i128,
    /// Taker fee denominator (`>= 1`).
    pub taker_fee_den: i128,
    /// Query-specific closeout/option bounds.
    pub query: MonotonicityQuery<'a>,
}

/// Declared monotonicity guarantee over the queried [`PredicateContext`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MonotonicityGuarantee {
    /// Entire target predicate (`collateral - target_margin >= 0 && cash >= 0` when required)
    /// is guaranteed monotone over the queried domain (accounting for fees, prices, depth, and rounding).
    PredicateMonotone,
    /// Cannot guarantee predicate monotonicity (portfolio offsets, fees, or discrete leg jumps may invert it).
    NotGuaranteed,
}

/// Pure, deterministic margin rule interface consumed by closeout and option liquidation price solvers.
pub trait MarginModel {
    /// Computes `(initial_margin, maintenance_margin)` in quote quanta across `positions`.
    ///
    /// # Errors
    /// Propagates any validation or arithmetic error as [`LiquidationError`] (never masked as `BudgetExhausted`).
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError>;

    /// Returns the structural margin profile of `instrument_id`.
    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile;

    /// Declares whether the full target predicate is guaranteed monotone over `ctx`.
    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee;

    /// Returns `true` when [`Self::margin_for`] equals the exact sum of [`Self::position_margin`]
    /// across all positions, enabling `O(1)` incremental updates during stepped sweeps.
    #[inline]
    fn is_additive_per_position(&self) -> bool {
        false
    }

    /// Computes `(initial_margin, maintenance_margin)` for a single [`PositionSnapshot`].
    ///
    /// Default implementation delegates to [`Self::margin_for`] on a single-element slice.
    ///
    /// # Errors
    /// Propagates any validation or arithmetic error from the underlying margin model.
    #[inline]
    fn position_margin(&self, pos: &PositionSnapshot) -> Result<(i128, i128), LiquidationError> {
        self.margin_for(core::slice::from_ref(pos))
    }

    /// Computes maintenance margin for a single [`PositionSnapshot`].
    ///
    /// Default implementation delegates to [`Self::position_margin`].
    ///
    /// # Errors
    /// Propagates any validation or arithmetic error from the underlying margin model.
    #[inline]
    fn position_maintenance_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<i128, LiquidationError> {
        let (_, mm) = self.position_margin(pos)?;
        Ok(mm)
    }
}

/// Fixed-point linear IM/MM rate schedule for a single instrument in [`PerPositionLinearModel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LinearInstrumentRates {
    /// Initial margin rate numerator (`im_rate_num / rate_den`).
    pub im_rate_num: i128,
    /// Maintenance margin rate numerator (`mm_rate_num / rate_den`).
    pub mm_rate_num: i128,
    /// Shared denominator (`>= 1`).
    pub rate_den: i128,
}

/// Reference zero-allocation native [`MarginModel`] computing additive per-position linear IM and MM.
///
/// Stores instrument schedules in a `Vec` sorted ascending by `instrument_id` so lookups use binary
/// search with zero heap allocations after construction (zero `HashMap`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerPositionLinearModel {
    rates: Vec<(u64, LinearInstrumentRates)>,
    default_rates: LinearInstrumentRates,
}

impl PerPositionLinearModel {
    /// Constructs a linear model from `entries` and fallback `default_rates`.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if any rate has `rate_den <= 0` or negative numerator.
    pub fn new(
        entries: impl IntoIterator<Item = (u64, LinearInstrumentRates)>,
        default_rates: LinearInstrumentRates,
    ) -> Result<Self, LiquidationError> {
        validate_rates(default_rates)?;
        let mut rates: Vec<(u64, LinearInstrumentRates)> = entries.into_iter().collect();
        for &(_, r) in &rates {
            validate_rates(r)?;
        }
        rates.sort_by_key(|&(id, _)| id);
        rates.dedup_by_key(|pair| pair.0);
        Ok(Self {
            rates,
            default_rates,
        })
    }

    /// Looks up the exact rates configured for `instrument_id` (falling back to defaults).
    #[inline]
    #[must_use]
    pub fn rates_for(&self, instrument_id: u64) -> LinearInstrumentRates {
        match self
            .rates
            .binary_search_by_key(&instrument_id, |&(id, _)| id)
        {
            Ok(idx) => self.rates[idx].1,
            Err(_) => self.default_rates,
        }
    }

    #[inline]
    fn position_notional(&self, pos: &PositionSnapshot) -> Result<i128, LiquidationError> {
        if pos.contract_den <= 0 {
            return Err(LiquidationError::InvalidParameters(
                "contract_den must be positive",
            ));
        }
        let abs_qty = i128::from(pos.quantity_lots.unsigned_abs());
        if abs_qty == 0 {
            return Ok(0);
        }
        let mark = i128::try_from(pos.mark_price_ticks)
            .map_err(|_| LiquidationError::ArithmeticOverflow)?;
        let lot_step = i128::from(pos.lot_size);
        let qty_units = abs_qty
            .checked_mul(lot_step)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        let qty_mark = mul_div_i128(qty_units, mark, 1, RoundingMode::Up)?;
        mul_div_i128(
            qty_mark,
            pos.contract_num,
            pos.contract_den,
            RoundingMode::Up,
        )
    }

    /// Computes conservative `(im, mm)` for a single [`PositionSnapshot`].
    ///
    /// # Errors
    /// Returns [`LiquidationError`] on invalid contract denominator or `i128` overflow.
    pub fn position_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<(i128, i128), LiquidationError> {
        if pos.quantity_lots == 0 {
            if pos.contract_den <= 0 {
                return Err(LiquidationError::InvalidParameters(
                    "contract_den must be positive",
                ));
            }
            return Ok((0, 0));
        }
        let notional = self.position_notional(pos)?;
        let r = self.rates_for(pos.instrument_id);
        let im = mul_div_i128(notional, r.im_rate_num, r.rate_den, RoundingMode::Up)?;
        let mm = mul_div_i128(notional, r.mm_rate_num, r.rate_den, RoundingMode::Up)?;
        Ok((im, mm))
    }

    /// Computes conservative maintenance margin for a single [`PositionSnapshot`] without
    /// computing initial margin.
    ///
    /// # Errors
    /// Returns [`LiquidationError`] on invalid contract denominator or `i128` overflow.
    pub fn position_maintenance_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<i128, LiquidationError> {
        if pos.quantity_lots == 0 {
            if pos.contract_den <= 0 {
                return Err(LiquidationError::InvalidParameters(
                    "contract_den must be positive",
                ));
            }
            return Ok(0);
        }
        let notional = self.position_notional(pos)?;
        let r = self.rates_for(pos.instrument_id);
        mul_div_i128(notional, r.mm_rate_num, r.rate_den, RoundingMode::Up)
    }
}

const fn validate_rates(r: LinearInstrumentRates) -> Result<(), LiquidationError> {
    if r.rate_den <= 0 || r.im_rate_num < 0 || r.mm_rate_num < 0 || r.mm_rate_num > r.im_rate_num {
        return Err(LiquidationError::InvalidParameters(
            "rates must satisfy 0 <= mm_rate <= im_rate and rate_den > 0",
        ));
    }
    Ok(())
}

fn single_leg_is_monotone(
    ctx: &PredicateContext<'_>,
    pos: &PositionSnapshot,
    price_ticks: u128,
    level_lots: u64,
    target_rate_num: i128,
    rate_den: i128,
) -> bool {
    let Ok(mark_i) = i128::try_from(pos.mark_price_ticks) else {
        return false;
    };
    let Ok(exec_i) = i128::try_from(price_ticks) else {
        return false;
    };
    let Some(units_contract) = i128::from(pos.lot_size).checked_mul(pos.contract_num) else {
        return false;
    };
    let Some(price_diff) = (if pos.quantity_lots > 0 {
        exec_i.checked_sub(mark_i)
    } else {
        mark_i.checked_sub(exec_i)
    }) else {
        return false;
    };

    // 1. Strict continuous inequality: margin release + favorable PnL strictly exceeds fee + slippage.
    let fee_den_u = ctx.taker_fee_den as u128;
    let rate_den_u = rate_den as u128;
    let mut gain_scaled =
        crate::math::U256::mul_u128(pos.mark_price_ticks, target_rate_num as u128);
    let slip = if price_diff < 0 {
        price_diff.unsigned_abs()
    } else {
        if price_diff > 0 {
            let pnl_gain = crate::math::U256::mul_u128(price_diff.unsigned_abs(), rate_den_u);
            let Some(sum) = gain_scaled.checked_add(pnl_gain) else {
                return false;
            };
            gain_scaled = sum;
        }
        0_u128
    };
    let Some(gain_scaled) = gain_scaled.mul_u256_u128(fee_den_u) else {
        return false;
    };
    let rhs_fee = crate::math::U256::mul_u128(price_ticks, ctx.taker_fee_num as u128);
    let Some(fee_scaled) = rhs_fee.mul_u256_u128(rate_den_u) else {
        return false;
    };
    let Some(den_prod) = rate_den_u.checked_mul(fee_den_u) else {
        return false;
    };
    let slip_scaled = crate::math::U256::mul_u128(slip, den_prod);
    let Some(cost_scaled) = fee_scaled.checked_add(slip_scaled) else {
        return false;
    };
    if gain_scaled <= cost_scaled {
        return false;
    }

    // 2. Exact discrete 1-lot step lower bound accounting for floor/ceil rounding.
    let Ok(min_notional_per_lot) = mul_div_i128(
        units_contract,
        mark_i,
        pos.contract_den,
        RoundingMode::Floor,
    ) else {
        return false;
    };
    let Ok(min_margin_release_per_lot) = mul_div_i128(
        min_notional_per_lot,
        target_rate_num,
        rate_den,
        RoundingMode::Floor,
    ) else {
        return false;
    };
    let Ok(min_pnl_per_lot) = mul_div_i128(
        units_contract,
        price_diff,
        pos.contract_den,
        RoundingMode::Floor,
    ) else {
        return false;
    };
    let Ok(max_gross_per_lot) =
        mul_div_i128(units_contract, exec_i, pos.contract_den, RoundingMode::Up)
    else {
        return false;
    };
    let Ok(max_fee_per_lot) = mul_div_i128(
        max_gross_per_lot,
        ctx.taker_fee_num,
        ctx.taker_fee_den,
        RoundingMode::Up,
    ) else {
        return false;
    };
    let Some(min_col_delta_per_lot) = min_pnl_per_lot.checked_sub(max_fee_per_lot) else {
        return false;
    };
    let Some(min_net_margin_step) = min_margin_release_per_lot.checked_add(min_col_delta_per_lot)
    else {
        return false;
    };
    if min_net_margin_step < 0 {
        return false;
    }

    // 3. Cash leg check: cash cannot decrease per lot, or stays >= 0 across 1..=k_max.
    let Some(min_cash_delta_per_lot) = pos
        .estimated_cash_release_per_lot
        .checked_add(min_col_delta_per_lot)
    else {
        return false;
    };
    if min_cash_delta_per_lot >= 0 {
        return true;
    }
    let k_max = level_lots.min(pos.quantity_lots.unsigned_abs());
    let k_max_i = i128::from(k_max);
    let Some(worst_cash_delta) = k_max_i.checked_mul(min_cash_delta_per_lot) else {
        return false;
    };
    ctx.snapshot
        .cash
        .checked_add(worst_cash_delta)
        .is_some_and(|c| c >= 0)
}

impl MarginModel for PerPositionLinearModel {
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        let mut total_im = 0_i128;
        let mut total_mm = 0_i128;
        for pos in positions {
            let (im, mm) = self.position_margin(pos)?;
            total_im = total_im
                .checked_add(im)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            total_mm = total_mm
                .checked_add(mm)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
        }
        Ok((total_im, total_mm))
    }

    #[inline]
    fn is_additive_per_position(&self) -> bool {
        true
    }

    #[inline]
    fn position_margin(&self, pos: &PositionSnapshot) -> Result<(i128, i128), LiquidationError> {
        Self::position_margin(self, pos)
    }

    #[inline]
    fn position_maintenance_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<i128, LiquidationError> {
        Self::position_maintenance_margin(self, pos)
    }

    #[inline]
    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        let r = self.rates_for(instrument_id);
        InstrumentMarginProfile::LinearTiers {
            im_rate_num: r.im_rate_num,
            mm_rate_num: r.mm_rate_num,
            rate_den: r.rate_den,
        }
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        if !ctx.snapshot.marks_known
            || ctx.taker_fee_den <= 0
            || ctx.taker_fee_num < 0
            || ctx.taker_fee_num >= ctx.taker_fee_den
        {
            return MonotonicityGuarantee::NotGuaranteed;
        }
        match ctx.query {
            MonotonicityQuery::SingleLegClose {
                instrument_id,
                price_ticks,
                level_lots,
            } => {
                if level_lots == 0 {
                    return MonotonicityGuarantee::NotGuaranteed;
                }
                let Some(pos) = ctx
                    .positions
                    .iter()
                    .find(|p| p.instrument_id == instrument_id)
                else {
                    return MonotonicityGuarantee::NotGuaranteed;
                };
                if pos.quantity_lots == 0
                    || pos.mark_price_ticks == 0
                    || pos.lot_size == 0
                    || pos.contract_num <= 0
                    || pos.contract_den <= 0
                {
                    return MonotonicityGuarantee::NotGuaranteed;
                }
                let r = self.rates_for(instrument_id);
                let target_rate_num = match ctx.target {
                    CloseoutTarget::Maintenance => r.mm_rate_num,
                    CloseoutTarget::Initial => r.im_rate_num,
                    CloseoutTarget::Flat => {
                        return MonotonicityGuarantee::PredicateMonotone;
                    }
                };
                if single_leg_is_monotone(
                    ctx,
                    pos,
                    price_ticks,
                    level_lots,
                    target_rate_num,
                    r.rate_den,
                ) {
                    MonotonicityGuarantee::PredicateMonotone
                } else {
                    MonotonicityGuarantee::NotGuaranteed
                }
            }
            MonotonicityQuery::ProRataPortfolio { .. } => {
                // Under additive linear margin with Flat target or per-leg monotone release >= cost,
                // discrete lot jumps can still induce non-monotonicity unless verified per leg.
                MonotonicityGuarantee::NotGuaranteed
            }
            MonotonicityQuery::OptionLiquidationPrice { .. } => {
                // Pure linear model cannot price or certify non-linear option scenario shocks.
                MonotonicityGuarantee::NotGuaranteed
            }
        }
    }
}
