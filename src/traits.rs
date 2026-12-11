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

    /// Computes conservative `(im, mm)` for a single [`PositionSnapshot`].
    ///
    /// # Errors
    /// Returns [`LiquidationError`] on invalid contract denominator or `i128` overflow.
    pub fn position_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<(i128, i128), LiquidationError> {
        if pos.contract_den <= 0 {
            return Err(LiquidationError::InvalidParameters(
                "contract_den must be positive",
            ));
        }
        let abs_qty = i128::from(pos.quantity_lots.unsigned_abs());
        if abs_qty == 0 {
            return Ok((0, 0));
        }
        let r = self.rates_for(pos.instrument_id);
        let mark = i128::try_from(pos.mark_price_ticks)
            .map_err(|_| LiquidationError::ArithmeticOverflow)?;
        let lot_step = i128::from(pos.lot_size);
        let qty_units = abs_qty
            .checked_mul(lot_step)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        let qty_mark = mul_div_i128(qty_units, mark, 1, RoundingMode::Up)?;
        let notional = mul_div_i128(
            qty_mark,
            pos.contract_num,
            pos.contract_den,
            RoundingMode::Up,
        )?;
        let im = mul_div_i128(notional, r.im_rate_num, r.rate_den, RoundingMode::Up)?;
        let mm = mul_div_i128(notional, r.mm_rate_num, r.rate_den, RoundingMode::Up)?;
        Ok((im, mm))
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
    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        let r = self.rates_for(instrument_id);
        InstrumentMarginProfile::LinearTiers {
            im_rate_num: r.im_rate_num,
            mm_rate_num: r.mm_rate_num,
            rate_den: r.rate_den,
        }
    }

    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        if !ctx.snapshot.marks_known || ctx.taker_fee_den <= 0 || ctx.taker_fee_num < 0 {
            return MonotonicityGuarantee::NotGuaranteed;
        }
        match ctx.query {
            MonotonicityQuery::SingleLegClose {
                instrument_id,
                price_ticks,
                ..
            } => {
                let Some(pos) = ctx
                    .positions
                    .iter()
                    .find(|p| p.instrument_id == instrument_id)
                else {
                    return MonotonicityGuarantee::NotGuaranteed;
                };
                if pos.quantity_lots == 0 || pos.mark_price_ticks == 0 {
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
                // Closing k lots improves `(collateral - target_margin)` iff per-lot margin release
                // >= per-lot execution slippage + taker fee:
                //   mark * (target_rate) - fee_ratio * price - slippage_against_mark >= 0.
                let slip = if pos.quantity_lots > 0 {
                    pos.mark_price_ticks.saturating_sub(price_ticks)
                } else {
                    price_ticks.saturating_sub(pos.mark_price_ticks)
                };
                let lhs_release =
                    crate::math::U256::mul_u128(pos.mark_price_ticks, target_rate_num as u128);
                let rhs_fee = crate::math::U256::mul_u128(price_ticks, ctx.taker_fee_num as u128);
                let Some(release_scaled) = lhs_release.mul_u256_u128(ctx.taker_fee_den as u128)
                else {
                    return MonotonicityGuarantee::NotGuaranteed;
                };
                let Some(fee_scaled) = rhs_fee.mul_u256_u128(r.rate_den as u128) else {
                    return MonotonicityGuarantee::NotGuaranteed;
                };
                let slip_scaled = crate::math::U256::mul_u128(
                    slip,
                    (r.rate_den as u128).saturating_mul(ctx.taker_fee_den as u128),
                );
                let Some(cost_scaled) = fee_scaled.checked_add(slip_scaled) else {
                    return MonotonicityGuarantee::NotGuaranteed;
                };
                if release_scaled >= cost_scaled {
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
