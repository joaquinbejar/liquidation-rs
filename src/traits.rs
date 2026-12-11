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
    /// Single-leg discrete lot bisection across `0..=level_lots` at `price_ticks` for
    /// `PredicateContext::positions[position_index]` in `O(1)`.
    SingleLegCloseAtIndex {
        /// Target instrument identifier.
        instrument_id: u64,
        /// Zero-based index into `PredicateContext::positions`.
        position_index: usize,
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

/// Combined single-leg monotonicity and step-bound certificate returned by
/// [`MarginModel::single_leg_step_certificate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SingleLegStepCertificate {
    /// Entire target predicate is guaranteed monotone over `0..=level_lots` across the queried
    /// `[worst_price_ticks, best_price_ticks]` price range.
    PredicateMonotone,
    /// Margin-only predicate (`collateral_after >= target_margin_after`) is monotonically
    /// non-decreasing while per-lot cash delta is non-positive (`<= 0`).
    MarginOnlyMonotone,
    /// Per-lot upper bounds are known across the queried price range so stepped sweeps can skip
    /// linear scans whenever the remaining margin or cash gap cannot be closed within `level_lots`
    /// (including `max_net_margin_step <= 0` when margin fails, i.e. non-increasing).
    BoundedStep {
        /// Upper bound on `(collateral_delta - target_margin_delta)` per closed lot.
        max_net_margin_step: i128,
        /// Upper bound on `cash_delta` per closed lot.
        max_cash_delta_per_lot: i128,
    },
    /// Dual-slope exact rational per-lot net margin improvement (`margin_slope_num / margin_slope_den`)
    /// and cash improvement (`cash_slope_num / cash_slope_den`) with two-sided rounding-slack
    /// bounds across `[worst_price_ticks, best_price_ticks]`.
    AffineBand {
        /// Numerator of exact continuous per-lot net margin improvement (`margin_release + pnl - fee`).
        margin_slope_num: i128,
        /// Common positive denominator of `margin_slope_num / margin_slope_den` (`contract_den * rate_den * taker_fee_den`).
        margin_slope_den: u128,
        /// Conservative integer rounding slack in quote quanta between discrete step and `k * margin_slope`.
        margin_slack_quanta: i128,
        /// Numerator of exact continuous per-lot cash improvement (`estimated_cash_release_per_lot + pnl - fee`).
        cash_slope_num: i128,
        /// Common positive denominator of `cash_slope_num / cash_slope_den` (`contract_den * taker_fee_den`).
        cash_slope_den: u128,
        /// Conservative integer rounding slack in quote quanta between discrete cash change and `k * cash_slope`.
        cash_slack_quanta: i128,
    },
    /// Model certifies neither monotonicity nor step upper bounds over the queried domain.
    NotGuaranteed,
    /// Hook not overridden; caller falls back to [`MarginModel::single_leg_monotone_for_position`]
    /// and [`MarginModel::single_leg_margin_only_monotone`].
    Unknown,
}

/// Pure, deterministic margin rule interface consumed by closeout and option liquidation price solvers.
///
/// Custom wrapper types that delegate to an inner `MarginModel` must forward all optional hooks
/// (`single_leg_monotone_for_position`, `single_leg_margin_only_monotone`,
/// `single_leg_step_certificate`, `is_additive_per_position`, `position_margin`, and
/// `position_maintenance_margin`) — or use `&M` / `Box<M>` directly — to preserve `O(1)`
/// additive and position-indexed fast paths.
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

    /// Declares whether the full target predicate is guaranteed monotone for the single-leg
    /// close at `ctx.positions[position_index]` across `0..=level_lots` at `price_ticks`.
    ///
    /// Default implementation delegates to [`Self::monotone_domain`]. Models supporting `O(1)`
    /// position-indexed lookups (such as [`PerPositionLinearModel`]) override this to avoid
    /// scanning `ctx.positions` by `instrument_id` and to disambiguate duplicate instrument rows.
    #[inline]
    fn single_leg_monotone_for_position(
        &self,
        ctx: &PredicateContext<'_>,
        _position_index: usize,
        _price_ticks: u128,
        _level_lots: u64,
    ) -> MonotonicityGuarantee {
        self.monotone_domain(ctx)
    }

    /// Declares whether the margin-only predicate (`collateral_after >= target_margin_after`) is
    /// monotonically non-decreasing in closed lots for `ctx.positions[position_index]` across
    /// `0..=level_lots` at `price_ticks` while per-lot cash delta is non-positive (`<= 0`).
    ///
    /// When `true` and [`Self::single_leg_monotone_for_position`] returns
    /// [`MonotonicityGuarantee::NotGuaranteed`], stepped closeouts can bisect in `O(log k)` for
    /// the minimal margin-curing lot count and check cash once at that point instead of running
    /// a linear lot-by-lot scan.
    #[inline]
    fn single_leg_margin_only_monotone(
        &self,
        _ctx: &PredicateContext<'_>,
        _position_index: usize,
        _price_ticks: u128,
        _level_lots: u64,
    ) -> bool {
        false
    }

    /// Computes a combined single-leg monotonicity and step-bound certificate for
    /// `ctx.positions[position_index]` across `0..=level_lots` over all execution prices between
    /// `worst_price_ticks` and `best_price_ticks` (inclusive).
    ///
    /// Default returns [`SingleLegStepCertificate::Unknown`], causing stepped sweeps to fall back
    /// to [`Self::single_leg_monotone_for_position`] and [`Self::single_leg_margin_only_monotone`].
    #[inline]
    fn single_leg_step_certificate(
        &self,
        _ctx: &PredicateContext<'_>,
        _position_index: usize,
        _worst_price_ticks: u128,
        _best_price_ticks: u128,
        _level_lots: u64,
    ) -> SingleLegStepCertificate {
        SingleLegStepCertificate::Unknown
    }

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

impl<M: MarginModel + ?Sized> MarginModel for &M {
    #[inline]
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        (*self).margin_for(positions)
    }

    #[inline]
    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        (*self).profile(instrument_id)
    }

    #[inline]
    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        (*self).monotone_domain(ctx)
    }

    #[inline]
    fn single_leg_monotone_for_position(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        price_ticks: u128,
        level_lots: u64,
    ) -> MonotonicityGuarantee {
        (*self).single_leg_monotone_for_position(ctx, position_index, price_ticks, level_lots)
    }

    #[inline]
    fn single_leg_margin_only_monotone(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        price_ticks: u128,
        level_lots: u64,
    ) -> bool {
        (*self).single_leg_margin_only_monotone(ctx, position_index, price_ticks, level_lots)
    }

    #[inline]
    fn single_leg_step_certificate(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        worst_price_ticks: u128,
        best_price_ticks: u128,
        level_lots: u64,
    ) -> SingleLegStepCertificate {
        (*self).single_leg_step_certificate(
            ctx,
            position_index,
            worst_price_ticks,
            best_price_ticks,
            level_lots,
        )
    }

    #[inline]
    fn is_additive_per_position(&self) -> bool {
        (*self).is_additive_per_position()
    }

    #[inline]
    fn position_margin(&self, pos: &PositionSnapshot) -> Result<(i128, i128), LiquidationError> {
        (*self).position_margin(pos)
    }

    #[inline]
    fn position_maintenance_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<i128, LiquidationError> {
        (*self).position_maintenance_margin(pos)
    }
}

impl<M: MarginModel + ?Sized> MarginModel for Box<M> {
    #[inline]
    fn margin_for(&self, positions: &[PositionSnapshot]) -> Result<(i128, i128), LiquidationError> {
        (**self).margin_for(positions)
    }

    #[inline]
    fn profile(&self, instrument_id: u64) -> InstrumentMarginProfile {
        (**self).profile(instrument_id)
    }

    #[inline]
    fn monotone_domain(&self, ctx: &PredicateContext<'_>) -> MonotonicityGuarantee {
        (**self).monotone_domain(ctx)
    }

    #[inline]
    fn single_leg_monotone_for_position(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        price_ticks: u128,
        level_lots: u64,
    ) -> MonotonicityGuarantee {
        (**self).single_leg_monotone_for_position(ctx, position_index, price_ticks, level_lots)
    }

    #[inline]
    fn single_leg_margin_only_monotone(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        price_ticks: u128,
        level_lots: u64,
    ) -> bool {
        (**self).single_leg_margin_only_monotone(ctx, position_index, price_ticks, level_lots)
    }

    #[inline]
    fn single_leg_step_certificate(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        worst_price_ticks: u128,
        best_price_ticks: u128,
        level_lots: u64,
    ) -> SingleLegStepCertificate {
        (**self).single_leg_step_certificate(
            ctx,
            position_index,
            worst_price_ticks,
            best_price_ticks,
            level_lots,
        )
    }

    #[inline]
    fn is_additive_per_position(&self) -> bool {
        (**self).is_additive_per_position()
    }

    #[inline]
    fn position_margin(&self, pos: &PositionSnapshot) -> Result<(i128, i128), LiquidationError> {
        (**self).position_margin(pos)
    }

    #[inline]
    fn position_maintenance_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<i128, LiquidationError> {
        (**self).position_maintenance_margin(pos)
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

enum StepRangeEval {
    Monotone {
        min_cash_delta_per_lot: i128,
        max_cash_delta_per_lot: i128,
        cash_delta_k1: i128,
        max_col_delta_per_lot: i128,
    },
    NonMonotoneMargin {
        max_cash_delta_per_lot: i128,
        max_col_delta_per_lot: i128,
    },
}

fn single_leg_step_bounds_range(
    ctx: &PredicateContext<'_>,
    pos: &PositionSnapshot,
    worst_price_ticks: u128,
    best_price_ticks: u128,
    target_rate_num: i128,
    rate_den: i128,
) -> Option<StepRangeEval> {
    let is_sell = pos.quantity_lots > 0;
    if is_sell {
        if worst_price_ticks > best_price_ticks {
            return None;
        }
    } else if best_price_ticks > worst_price_ticks {
        return None;
    }

    let mark_i = i128::try_from(pos.mark_price_ticks).ok()?;
    let worst_i = i128::try_from(worst_price_ticks).ok()?;
    let best_i = i128::try_from(best_price_ticks).ok()?;
    let units_contract = i128::from(pos.lot_size).checked_mul(pos.contract_num)?;
    let (price_diff_worst, price_diff_best) = if is_sell {
        (worst_i.checked_sub(mark_i)?, best_i.checked_sub(mark_i)?)
    } else {
        (mark_i.checked_sub(worst_i)?, mark_i.checked_sub(best_i)?)
    };

    // Upper bounds on per-lot PnL and cash delta across [worst_price_ticks, best_price_ticks].
    let max_pnl_per_lot = mul_div_i128(
        units_contract,
        price_diff_best,
        pos.contract_den,
        RoundingMode::Up,
    )
    .ok()?;
    let min_exec_ticks = worst_i.min(best_i);
    let min_gross_per_lot = mul_div_i128(
        units_contract,
        min_exec_ticks,
        pos.contract_den,
        RoundingMode::Floor,
    )
    .ok()?;
    let min_fee_per_lot = mul_div_i128(
        min_gross_per_lot,
        ctx.taker_fee_num,
        ctx.taker_fee_den,
        RoundingMode::Floor,
    )
    .ok()?;
    let max_col_delta_per_lot = max_pnl_per_lot.checked_sub(min_fee_per_lot)?;
    let max_cash_delta_per_lot = pos
        .estimated_cash_release_per_lot
        .checked_add(max_col_delta_per_lot)?;

    // 1. Strict continuous inequality at worst_price_ticks: margin release + favorable PnL > fee + slippage.
    let fee_den_u = ctx.taker_fee_den as u128;
    let rate_den_u = rate_den as u128;
    let mut gain_scaled =
        crate::math::U256::mul_u128(pos.mark_price_ticks, target_rate_num as u128);
    let slip = if price_diff_worst < 0 {
        price_diff_worst.unsigned_abs()
    } else {
        if price_diff_worst > 0 {
            let pnl_gain = crate::math::U256::mul_u128(price_diff_worst.unsigned_abs(), rate_den_u);
            gain_scaled = gain_scaled.checked_add(pnl_gain)?;
        }
        0_u128
    };
    let gain_scaled = gain_scaled.mul_u256_u128(fee_den_u)?;
    let rhs_fee = crate::math::U256::mul_u128(worst_price_ticks, ctx.taker_fee_num as u128);
    let fee_scaled = rhs_fee.mul_u256_u128(rate_den_u)?;
    let den_prod = rate_den_u.checked_mul(fee_den_u)?;
    let slip_scaled = crate::math::U256::mul_u128(slip, den_prod);
    let cost_scaled = fee_scaled.checked_add(slip_scaled)?;
    if gain_scaled <= cost_scaled {
        return Some(StepRangeEval::NonMonotoneMargin {
            max_cash_delta_per_lot,
            max_col_delta_per_lot,
        });
    }

    // 2. Exact discrete 1-lot step lower bound accounting for floor/ceil rounding.
    let min_notional_per_lot = mul_div_i128(
        units_contract,
        mark_i,
        pos.contract_den,
        RoundingMode::Floor,
    )
    .ok()?;
    let min_margin_release_per_lot = mul_div_i128(
        min_notional_per_lot,
        target_rate_num,
        rate_den,
        RoundingMode::Floor,
    )
    .ok()?;
    let (min_col_delta_per_lot, min_cash_delta_per_lot, cash_delta_k1) =
        single_leg_cash_step_bounds(
            ctx,
            pos,
            units_contract,
            worst_i,
            best_i,
            price_diff_worst,
            price_diff_best,
            min_gross_per_lot,
        )?;
    let min_net_margin_step = min_margin_release_per_lot.checked_add(min_col_delta_per_lot)?;
    if min_net_margin_step < 0 {
        return Some(StepRangeEval::NonMonotoneMargin {
            max_cash_delta_per_lot,
            max_col_delta_per_lot,
        });
    }

    Some(StepRangeEval::Monotone {
        min_cash_delta_per_lot,
        max_cash_delta_per_lot,
        cash_delta_k1,
        max_col_delta_per_lot,
    })
}

#[allow(clippy::too_many_arguments)]
fn single_leg_cash_step_bounds(
    ctx: &PredicateContext<'_>,
    pos: &PositionSnapshot,
    units_contract: i128,
    worst_i: i128,
    best_i: i128,
    price_diff_worst: i128,
    price_diff_best: i128,
    min_gross_per_lot: i128,
) -> Option<(i128, i128, i128)> {
    let min_pnl_per_lot = mul_div_i128(
        units_contract,
        price_diff_worst,
        pos.contract_den,
        RoundingMode::Floor,
    )
    .ok()?;
    let max_exec_ticks = worst_i.max(best_i);
    let max_gross_per_lot = mul_div_i128(
        units_contract,
        max_exec_ticks,
        pos.contract_den,
        RoundingMode::Up,
    )
    .ok()?;
    let max_fee_per_lot = mul_div_i128(
        max_gross_per_lot,
        ctx.taker_fee_num,
        ctx.taker_fee_den,
        RoundingMode::Up,
    )
    .ok()?;
    let min_col_delta_per_lot = min_pnl_per_lot.checked_sub(max_fee_per_lot)?;
    let min_cash_delta_per_lot = pos
        .estimated_cash_release_per_lot
        .checked_add(min_col_delta_per_lot)?;
    let pnl_k1 = mul_div_i128(
        units_contract,
        price_diff_best,
        pos.contract_den,
        RoundingMode::Floor,
    )
    .ok()?;
    let fee_k1 = mul_div_i128(
        min_gross_per_lot,
        ctx.taker_fee_num,
        ctx.taker_fee_den,
        RoundingMode::Up,
    )
    .ok()?;
    let col_delta_k1 = pnl_k1.checked_sub(fee_k1)?;
    let cash_delta_k1 = pos
        .estimated_cash_release_per_lot
        .checked_add(col_delta_k1)?;
    Some((min_col_delta_per_lot, min_cash_delta_per_lot, cash_delta_k1))
}

fn exact_net_margin_slope(
    ctx: &PredicateContext<'_>,
    pos: &PositionSnapshot,
    exec_price_ticks: u128,
    target_rate_num: i128,
    rate_den: i128,
) -> Option<(i128, u128)> {
    let mark_i = i128::try_from(pos.mark_price_ticks).ok()?;
    let exec_i = i128::try_from(exec_price_ticks).ok()?;
    let units_contract = i128::from(pos.lot_size).checked_mul(pos.contract_num)?;
    let price_diff = if pos.quantity_lots > 0 {
        exec_i.checked_sub(mark_i)?
    } else {
        mark_i.checked_sub(exec_i)?
    };
    let denom_rf = rate_den.checked_mul(ctx.taker_fee_den)?;
    let slope_den_i = pos.contract_den.checked_mul(denom_rf)?;
    let slope_den = u128::try_from(slope_den_i).ok()?;
    let rel_i = mark_i
        .checked_mul(target_rate_num)?
        .checked_mul(ctx.taker_fee_den)?;
    let pnl_i = price_diff.checked_mul(denom_rf)?;
    let fee_i = exec_i
        .checked_mul(ctx.taker_fee_num)?
        .checked_mul(rate_den)?;
    let per_unit_slope = rel_i.checked_add(pnl_i)?.checked_sub(fee_i)?;
    let slope_num = units_contract.checked_mul(per_unit_slope)?;
    Some((slope_num, slope_den))
}

fn exact_cash_slope(
    ctx: &PredicateContext<'_>,
    pos: &PositionSnapshot,
    exec_price_ticks: u128,
) -> Option<(i128, u128)> {
    let mark_i = i128::try_from(pos.mark_price_ticks).ok()?;
    let exec_i = i128::try_from(exec_price_ticks).ok()?;
    let units_contract = i128::from(pos.lot_size).checked_mul(pos.contract_num)?;
    let price_diff = if pos.quantity_lots > 0 {
        exec_i.checked_sub(mark_i)?
    } else {
        mark_i.checked_sub(exec_i)?
    };
    let slope_den_i = pos.contract_den.checked_mul(ctx.taker_fee_den)?;
    let slope_den = u128::try_from(slope_den_i).ok()?;
    let rel_term = pos
        .estimated_cash_release_per_lot
        .checked_mul(slope_den_i)?;
    let pnl_term = units_contract
        .checked_mul(price_diff)?
        .checked_mul(ctx.taker_fee_den)?;
    let fee_term = units_contract
        .checked_mul(exec_i)?
        .checked_mul(ctx.taker_fee_num)?;
    let slope_num = rel_term.checked_add(pnl_term)?.checked_sub(fee_term)?;
    Some((slope_num, slope_den))
}

const AFFINE_BAND_CASH_SLACK_QUANTA: i128 = 2;

#[inline]
const fn affine_band_margin_slack_quanta(target_rate_num: i128, rate_den: i128) -> i128 {
    if target_rate_num <= 0 {
        2
    } else {
        let rate_slack = ((target_rate_num - 1) / rate_den) + 1;
        3 + rate_slack
    }
}

fn max_margin_release_per_lot(
    pos: &PositionSnapshot,
    target_rate_num: i128,
    rate_den: i128,
) -> Option<i128> {
    let mark_i = i128::try_from(pos.mark_price_ticks).ok()?;
    let units_contract = i128::from(pos.lot_size).checked_mul(pos.contract_num)?;
    let max_notional_per_lot =
        mul_div_i128(units_contract, mark_i, pos.contract_den, RoundingMode::Up).ok()?;
    mul_div_i128(
        max_notional_per_lot,
        target_rate_num,
        rate_den,
        RoundingMode::Up,
    )
    .ok()
}

fn single_leg_is_monotone_from_eval(
    ctx: &PredicateContext<'_>,
    pos: &PositionSnapshot,
    level_lots: u64,
    min_cash_delta_per_lot: i128,
    max_cash_delta_per_lot: i128,
    cash_delta_k1: i128,
) -> bool {
    // Cash leg is non-decreasing per lot: cash >= 0 stays >= 0, cash < 0 can only improve.
    if min_cash_delta_per_lot >= 0 {
        return true;
    }
    // Cash leg is strictly negative across the entire level 1..=k_max (constantly false -> trivially monotone).
    if max_cash_delta_per_lot <= 0
        && ctx
            .snapshot
            .cash
            .checked_add(cash_delta_k1)
            .is_some_and(|c| c < 0)
    {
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

fn single_leg_valid_ctx_and_pos(
    ctx: &PredicateContext<'_>,
    pos: &PositionSnapshot,
    level_lots: u64,
) -> bool {
    level_lots > 0
        && pos.quantity_lots != 0
        && pos.mark_price_ticks > 0
        && pos.lot_size > 0
        && pos.contract_num > 0
        && pos.contract_den > 0
        && ctx.snapshot.marks_known
        && ctx.taker_fee_den > 0
        && ctx.taker_fee_num >= 0
        && ctx.taker_fee_num < ctx.taker_fee_den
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
        match ctx.query {
            MonotonicityQuery::SingleLegClose {
                instrument_id,
                price_ticks,
                level_lots,
            } => {
                let Some(pos) = ctx
                    .positions
                    .iter()
                    .find(|p| p.instrument_id == instrument_id)
                else {
                    return MonotonicityGuarantee::NotGuaranteed;
                };
                self.single_leg_monotone_for_pos(ctx, pos, price_ticks, level_lots)
            }
            MonotonicityQuery::SingleLegCloseAtIndex {
                position_index,
                price_ticks,
                level_lots,
                ..
            } => {
                let Some(pos) = ctx.positions.get(position_index) else {
                    return MonotonicityGuarantee::NotGuaranteed;
                };
                self.single_leg_monotone_for_pos(ctx, pos, price_ticks, level_lots)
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

    #[inline]
    fn single_leg_monotone_for_position(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        price_ticks: u128,
        level_lots: u64,
    ) -> MonotonicityGuarantee {
        let Some(pos) = ctx.positions.get(position_index) else {
            return MonotonicityGuarantee::NotGuaranteed;
        };
        self.single_leg_monotone_for_pos(ctx, pos, price_ticks, level_lots)
    }

    #[inline]
    fn single_leg_margin_only_monotone(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        price_ticks: u128,
        level_lots: u64,
    ) -> bool {
        let Some(pos) = ctx.positions.get(position_index) else {
            return false;
        };
        if !single_leg_valid_ctx_and_pos(ctx, pos, level_lots) {
            return false;
        }
        let r = self.rates_for(pos.instrument_id);
        let target_rate_num = match ctx.target {
            CloseoutTarget::Maintenance => r.mm_rate_num,
            CloseoutTarget::Initial => r.im_rate_num,
            CloseoutTarget::Flat => return false,
        };
        matches!(
            single_leg_step_bounds_range(
                ctx,
                pos,
                price_ticks,
                price_ticks,
                target_rate_num,
                r.rate_den,
            ),
            Some(StepRangeEval::Monotone {
                max_cash_delta_per_lot,
                ..
            }) if max_cash_delta_per_lot <= 0
        )
    }

    #[inline]
    fn single_leg_step_certificate(
        &self,
        ctx: &PredicateContext<'_>,
        position_index: usize,
        worst_price_ticks: u128,
        best_price_ticks: u128,
        level_lots: u64,
    ) -> SingleLegStepCertificate {
        let Some(pos) = ctx.positions.get(position_index) else {
            return SingleLegStepCertificate::NotGuaranteed;
        };
        if !single_leg_valid_ctx_and_pos(ctx, pos, level_lots) {
            return SingleLegStepCertificate::NotGuaranteed;
        }
        let r = self.rates_for(pos.instrument_id);
        let target_rate_num = match ctx.target {
            CloseoutTarget::Maintenance => r.mm_rate_num,
            CloseoutTarget::Initial => r.im_rate_num,
            CloseoutTarget::Flat => return SingleLegStepCertificate::PredicateMonotone,
        };
        let Some(eval) = single_leg_step_bounds_range(
            ctx,
            pos,
            worst_price_ticks,
            best_price_ticks,
            target_rate_num,
            r.rate_den,
        ) else {
            return SingleLegStepCertificate::NotGuaranteed;
        };
        match eval {
            StepRangeEval::Monotone {
                min_cash_delta_per_lot,
                max_cash_delta_per_lot,
                cash_delta_k1,
                max_col_delta_per_lot,
            } => {
                if single_leg_is_monotone_from_eval(
                    ctx,
                    pos,
                    level_lots,
                    min_cash_delta_per_lot,
                    max_cash_delta_per_lot,
                    cash_delta_k1,
                ) {
                    SingleLegStepCertificate::PredicateMonotone
                } else if max_cash_delta_per_lot <= 0 {
                    SingleLegStepCertificate::MarginOnlyMonotone
                } else {
                    if worst_price_ticks == best_price_ticks
                        && let Some((margin_slope_num, margin_slope_den)) = exact_net_margin_slope(
                            ctx,
                            pos,
                            best_price_ticks,
                            target_rate_num,
                            r.rate_den,
                        )
                        && let Some((cash_slope_num, cash_slope_den)) =
                            exact_cash_slope(ctx, pos, best_price_ticks)
                    {
                        return SingleLegStepCertificate::AffineBand {
                            margin_slope_num,
                            margin_slope_den,
                            margin_slack_quanta: affine_band_margin_slack_quanta(
                                target_rate_num,
                                r.rate_den,
                            ),
                            cash_slope_num,
                            cash_slope_den,
                            cash_slack_quanta: AFFINE_BAND_CASH_SLACK_QUANTA,
                        };
                    }
                    let Some(max_rel) =
                        max_margin_release_per_lot(pos, target_rate_num, r.rate_den)
                    else {
                        return SingleLegStepCertificate::NotGuaranteed;
                    };
                    let Some(max_net_margin_step) = max_rel.checked_add(max_col_delta_per_lot)
                    else {
                        return SingleLegStepCertificate::NotGuaranteed;
                    };
                    SingleLegStepCertificate::BoundedStep {
                        max_net_margin_step,
                        max_cash_delta_per_lot,
                    }
                }
            }
            StepRangeEval::NonMonotoneMargin {
                max_cash_delta_per_lot,
                max_col_delta_per_lot,
            } => {
                let Some(max_rel) = max_margin_release_per_lot(pos, target_rate_num, r.rate_den)
                else {
                    return SingleLegStepCertificate::NotGuaranteed;
                };
                let Some(max_net_margin_step) = max_rel.checked_add(max_col_delta_per_lot) else {
                    return SingleLegStepCertificate::NotGuaranteed;
                };
                if let Some((margin_slope_num, margin_slope_den)) =
                    exact_net_margin_slope(ctx, pos, best_price_ticks, target_rate_num, r.rate_den)
                    && let Some((cash_slope_num, cash_slope_den)) =
                        exact_cash_slope(ctx, pos, best_price_ticks)
                    && (worst_price_ticks == best_price_ticks
                        || (max_net_margin_step > 0 && margin_slope_num <= 0))
                {
                    return SingleLegStepCertificate::AffineBand {
                        margin_slope_num,
                        margin_slope_den,
                        margin_slack_quanta: affine_band_margin_slack_quanta(
                            target_rate_num,
                            r.rate_den,
                        ),
                        cash_slope_num,
                        cash_slope_den,
                        cash_slack_quanta: AFFINE_BAND_CASH_SLACK_QUANTA,
                    };
                }
                SingleLegStepCertificate::BoundedStep {
                    max_net_margin_step,
                    max_cash_delta_per_lot,
                }
            }
        }
    }
}

impl PerPositionLinearModel {
    #[inline]
    fn single_leg_monotone_for_pos(
        &self,
        ctx: &PredicateContext<'_>,
        pos: &PositionSnapshot,
        price_ticks: u128,
        level_lots: u64,
    ) -> MonotonicityGuarantee {
        if !single_leg_valid_ctx_and_pos(ctx, pos, level_lots) {
            return MonotonicityGuarantee::NotGuaranteed;
        }
        let r = self.rates_for(pos.instrument_id);
        let target_rate_num = match ctx.target {
            CloseoutTarget::Maintenance => r.mm_rate_num,
            CloseoutTarget::Initial => r.im_rate_num,
            CloseoutTarget::Flat => {
                return MonotonicityGuarantee::PredicateMonotone;
            }
        };
        match single_leg_step_bounds_range(
            ctx,
            pos,
            price_ticks,
            price_ticks,
            target_rate_num,
            r.rate_den,
        ) {
            Some(StepRangeEval::Monotone {
                min_cash_delta_per_lot,
                max_cash_delta_per_lot,
                cash_delta_k1,
                ..
            }) if single_leg_is_monotone_from_eval(
                ctx,
                pos,
                level_lots,
                min_cash_delta_per_lot,
                max_cash_delta_per_lot,
                cash_delta_k1,
            ) =>
            {
                MonotonicityGuarantee::PredicateMonotone
            }
            _ => MonotonicityGuarantee::NotGuaranteed,
        }
    }
}
