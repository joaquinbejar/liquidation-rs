use crate::types::{AccountSnapshot, CloseoutTarget, LiquidationError, PositionSnapshot};

use super::LiquidityLevel;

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
/// `single_leg_step_certificate`, `is_additive_per_position`, `position_margin`,
/// `position_maintenance_margin`, `exact_single_leg_cure_bounds`, `supports_next_margin_drop`,
/// `next_margin_drop_k`, and `single_leg_linear_margin_rate`) — or use `&M` / `Box<M>` directly —
/// to preserve `O(1)` additive, exact-bounds, and position-indexed fast paths.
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
    /// position-indexed lookups (such as [`super::PerPositionLinearModel`]) override this to avoid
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

    /// Computes exact one-sided rounding cure bounds `(lo, upper, k_cert)` for closing
    /// `1..=close_cap` lots on `ctx.positions[pos_index]` at `price_ticks` under an additive
    /// margin model where `base_other_req` is the constant margin requirement of all other
    /// positions.
    ///
    /// Returns:
    /// - `None` when this model cannot compute exact single-leg cure bounds (e.g. `Flat` target,
    ///   `!ctx.snapshot.marks_known`, invalid parameters, or non-linear model).
    /// - `Some(None)` when it is mathematically proven that no `k` in `1..=close_cap` can
    ///   simultaneously satisfy both margin and cash legs.
    /// - `Some(Some((lo, upper, k_cert)))` when any curing `k` must lie in `lo..=upper`, with
    ///   optional `k_cert` in `lo..=upper` guaranteed to satisfy both legs.
    #[inline]
    fn exact_single_leg_cure_bounds(
        &self,
        _ctx: &PredicateContext<'_>,
        _pos_index: usize,
        _price_ticks: u128,
        _close_cap: u64,
        _base_other_req: i128,
    ) -> Option<Option<(u64, u64, Option<u64>)>> {
        None
    }

    /// Returns `true` when [`Self::next_margin_drop_k`] is genuinely implemented and returning
    /// `None` mathematically proves no strict target-margin drop exists within `(k, close_cap]`.
    #[inline]
    fn supports_next_margin_drop(&self) -> bool {
        false
    }

    /// Given current close lot count `k < close_cap` for `pos`, returns the smallest
    /// `k_next` in `(k + 1)..=close_cap` at which the position's target margin requirement
    /// (`Initial` or `Maintenance`) strictly drops by at least 1 quote quantum relative to
    /// `Q - k`, or `None` if no such drop exists within `close_cap`.
    #[inline]
    fn next_margin_drop_k(
        &self,
        _pos: &PositionSnapshot,
        _target: CloseoutTarget,
        _k: u64,
        _close_cap: u64,
    ) -> Option<u64> {
        None
    }

    /// Returns `Some((rate_num, rate_den))` when this model uses a fixed positive linear target
    /// margin rate `ceil(notional * rate_num / rate_den)` (`rate_num > 0 && rate_den > 0`) for
    /// `instrument_id` under `target`, or `None` otherwise.
    #[inline]
    fn single_leg_linear_margin_rate(
        &self,
        _instrument_id: u64,
        _target: CloseoutTarget,
    ) -> Option<(u128, u128)> {
        None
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

    #[inline]
    fn exact_single_leg_cure_bounds(
        &self,
        ctx: &PredicateContext<'_>,
        pos_index: usize,
        price_ticks: u128,
        close_cap: u64,
        base_other_req: i128,
    ) -> Option<Option<(u64, u64, Option<u64>)>> {
        (*self).exact_single_leg_cure_bounds(ctx, pos_index, price_ticks, close_cap, base_other_req)
    }

    #[inline]
    fn supports_next_margin_drop(&self) -> bool {
        (*self).supports_next_margin_drop()
    }

    #[inline]
    fn next_margin_drop_k(
        &self,
        pos: &PositionSnapshot,
        target: CloseoutTarget,
        k: u64,
        close_cap: u64,
    ) -> Option<u64> {
        (*self).next_margin_drop_k(pos, target, k, close_cap)
    }

    #[inline]
    fn single_leg_linear_margin_rate(
        &self,
        instrument_id: u64,
        target: CloseoutTarget,
    ) -> Option<(u128, u128)> {
        (*self).single_leg_linear_margin_rate(instrument_id, target)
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

    #[inline]
    fn exact_single_leg_cure_bounds(
        &self,
        ctx: &PredicateContext<'_>,
        pos_index: usize,
        price_ticks: u128,
        close_cap: u64,
        base_other_req: i128,
    ) -> Option<Option<(u64, u64, Option<u64>)>> {
        (**self).exact_single_leg_cure_bounds(
            ctx,
            pos_index,
            price_ticks,
            close_cap,
            base_other_req,
        )
    }

    #[inline]
    fn supports_next_margin_drop(&self) -> bool {
        (**self).supports_next_margin_drop()
    }

    #[inline]
    fn next_margin_drop_k(
        &self,
        pos: &PositionSnapshot,
        target: CloseoutTarget,
        k: u64,
        close_cap: u64,
    ) -> Option<u64> {
        (**self).next_margin_drop_k(pos, target, k, close_cap)
    }

    #[inline]
    fn single_leg_linear_margin_rate(
        &self,
        instrument_id: u64,
        target: CloseoutTarget,
    ) -> Option<(u128, u128)> {
        (**self).single_leg_linear_margin_rate(instrument_id, target)
    }
}
