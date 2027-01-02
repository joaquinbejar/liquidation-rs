use crate::math::{I256, RoundingMode, U256, mul_div_i128};
use crate::types::{CloseoutTarget, LiquidationError, PositionSnapshot};

use super::{
    InstrumentMarginProfile, MarginModel, MonotonicityGuarantee, MonotonicityQuery,
    PredicateContext, SingleLegStepCertificate,
};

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
    /// Returns [`LiquidationError::InvalidParameters`] if any rate has `rate_den <= 0`, a negative numerator
    /// or `mm_rate > im_rate`, or if an `instrument_id` appears more than once in `entries`, even with
    /// identical rates.
    pub fn new(
        entries: impl IntoIterator<Item = (u64, LinearInstrumentRates)>,
        default_rates: LinearInstrumentRates,
    ) -> Result<Self, LiquidationError> {
        validate_rates(default_rates)?;
        let mut rates: Vec<(u64, LinearInstrumentRates)> = entries.into_iter().collect();
        for &(_, r) in &rates {
            validate_rates(r)?;
        }
        // Unstable on purpose: a stable sort allocates a temporary buffer and aborts if it does not fit.
        rates.sort_unstable_by_key(|&(id, _)| id);
        if rates.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err(LiquidationError::InvalidParameters(
                "instrument_id must be unique across linear model entries",
            ));
        }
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

    /// Computes the absolute notional of `pos`, which must already satisfy [`validate_contract`].
    #[inline]
    fn position_notional(&self, pos: &PositionSnapshot) -> Result<i128, LiquidationError> {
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
    /// Returns [`LiquidationError::InvalidParameters`] if `contract_num`, `contract_den` or `lot_size` is
    /// not positive, also for a flat position, or [`LiquidationError::ArithmeticOverflow`] on `i128` overflow.
    pub fn position_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<(i128, i128), LiquidationError> {
        validate_contract(pos)?;
        if pos.quantity_lots == 0 {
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
    /// Returns [`LiquidationError::InvalidParameters`] if `contract_num`, `contract_den` or `lot_size` is
    /// not positive, also for a flat position, or [`LiquidationError::ArithmeticOverflow`] on `i128` overflow.
    pub fn position_maintenance_margin(
        &self,
        pos: &PositionSnapshot,
    ) -> Result<i128, LiquidationError> {
        validate_contract(pos)?;
        if pos.quantity_lots == 0 {
            return Ok(0);
        }
        let notional = self.position_notional(pos)?;
        let r = self.rates_for(pos.instrument_id);
        mul_div_i128(notional, r.mm_rate_num, r.rate_den, RoundingMode::Up)
    }
}

/// Rejects non-positive contract terms, also for flat positions, so the result never depends on quantity.
#[inline]
const fn validate_contract(pos: &PositionSnapshot) -> Result<(), LiquidationError> {
    if pos.contract_num <= 0 || pos.contract_den <= 0 || pos.lot_size == 0 {
        return Err(LiquidationError::InvalidParameters(
            "position lot_size, contract_num and contract_den must be positive",
        ));
    }
    Ok(())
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
    let mut gain_scaled = U256::mul_u128(pos.mark_price_ticks, target_rate_num as u128);
    let slip = if price_diff_worst < 0 {
        price_diff_worst.unsigned_abs()
    } else {
        if price_diff_worst > 0 {
            let pnl_gain = U256::mul_u128(price_diff_worst.unsigned_abs(), rate_den_u);
            gain_scaled = gain_scaled.checked_add(pnl_gain)?;
        }
        0_u128
    };
    let gain_scaled = gain_scaled.mul_u256_u128(fee_den_u)?;
    let rhs_fee = U256::mul_u128(worst_price_ticks, ctx.taker_fee_num as u128);
    let fee_scaled = rhs_fee.mul_u256_u128(rate_den_u)?;
    let den_prod = rate_den_u.checked_mul(fee_den_u)?;
    let slip_scaled = U256::mul_u128(slip, den_prod);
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

    fn exact_single_leg_cure_bounds(
        &self,
        ctx: &PredicateContext<'_>,
        pos_index: usize,
        price_ticks: u128,
        close_cap: u64,
        base_other_req: i128,
    ) -> Option<Option<(u64, u64, Option<u64>)>> {
        let pos = ctx.positions.get(pos_index)?;
        if !single_leg_valid_ctx_and_pos(ctx, pos, close_cap) {
            return None;
        }
        let q_u64 = pos.quantity_lots.unsigned_abs();
        if close_cap > q_u64 {
            return None;
        }
        let r = self.rates_for(pos.instrument_id);
        let target_rate_num = match ctx.target {
            CloseoutTarget::Maintenance => r.mm_rate_num,
            CloseoutTarget::Initial => r.im_rate_num,
            CloseoutTarget::Flat => return None,
        };
        if target_rate_num < 0 || r.rate_den <= 0 {
            return None;
        }

        let c_n = u128::try_from(pos.contract_num).ok()?;
        let c_d = u128::try_from(pos.contract_den).ok()?;
        let l_u = u128::from(pos.lot_size);
        let f_n = u128::try_from(ctx.taker_fee_num).ok()?;
        let f_d = u128::try_from(ctx.taker_fee_den).ok()?;
        let r_n = u128::try_from(target_rate_num).ok()?;
        let r_d = u128::try_from(r.rate_den).ok()?;
        let q_u = u128::from(q_u64);

        let mark_i = i128::try_from(pos.mark_price_ticks).ok()?;
        let exec_i = i128::try_from(price_ticks).ok()?;
        let price_diff = if pos.quantity_lots > 0 {
            exec_i.checked_sub(mark_i)?
        } else {
            mark_i.checked_sub(exec_i)?
        };

        let d_cf = U256::mul_u128(c_d, f_d);
        let d_m = d_cf.mul_u256_u128(r_d)?;
        let lc_u256 = U256::mul_u128(l_u, c_n);
        let e_u256 = lc_u256.mul_u256_u128(pos.mark_price_ticks)?;

        // Margin leg: discrete_margin_lhs(k) * D_m = M_0 + k * S_m + D_m * Delta_m(k).
        let col_minus_other = I256::from_i128(ctx.snapshot.collateral)
            .checked_sub(I256::from_i128(base_other_req))?;
        let term1 = i256_mul_u256(col_minus_other, d_m)?;
        let q_rn_fd = U256::mul_u128(q_u, r_n).mul_u256_u128(f_d)?;
        let term2_mag = u256_mul_u256(q_rn_fd, e_u256)?;
        let m0 = term1.checked_sub(I256::from_parts(false, term2_mag))?;

        let per_unit_rel = I256::from_parts(
            false,
            U256::mul_u128(pos.mark_price_ticks, r_n).mul_u256_u128(f_d)?,
        );
        let rd_fd = U256::mul_u128(r_d, f_d);
        let per_unit_pnl = i256_mul_u256(I256::from_i128(price_diff), rd_fd)?;
        let per_unit_fee =
            I256::from_parts(false, U256::mul_u128(price_ticks, f_n).mul_u256_u128(r_d)?);
        let per_unit_slope = per_unit_rel
            .checked_add(per_unit_pnl)?
            .checked_sub(per_unit_fee)?;
        let s_m = i256_mul_u256(per_unit_slope, lc_u256)?;

        let exec_gross_unit = lc_u256.mul_u256_u128(price_ticks)?;
        let g_x = gcd_u256_u128(exec_gross_unit, c_d);
        let pnl_unit = lc_u256.mul_u256_u128(price_diff.unsigned_abs())?;
        let g_p = gcd_u256_u128(pnl_unit, c_d);
        let g_f = if f_n == 0 { f_d } else { gcd_u128(f_n, f_d) };

        let e_m_up = if f_n == 0 {
            U256::ZERO
        } else {
            U256::mul_u128(c_d - g_x, f_n).mul_u256_u128(r_d)?
        };
        let e_m_pnl_down = U256::mul_u128(c_d - g_p, r_d).mul_u256_u128(f_d)?;
        let e_m_fee_down = if f_n == 0 {
            U256::ZERO
        } else {
            U256::mul_u128(c_d, r_d).mul_u256_u128(f_d - g_f)?
        };
        let e_m_tm_down = if r_n == 0 {
            U256::ZERO
        } else {
            let g_e = gcd_u256_u128(e_u256, c_d);
            let g_r = gcd_u128(r_n, r_d);
            let part1 = U256::mul_u128(c_d - g_e, r_n);
            let part2 = U256::mul_u128(c_d, r_d - g_r);
            part1.checked_add(part2)?.mul_u256_u128(f_d)?
        };
        let e_m_down = e_m_pnl_down
            .checked_add(e_m_fee_down)?
            .checked_add(e_m_tm_down)?;

        let Some(m_int) = exact_affine_leg_interval(m0, s_m, e_m_up, e_m_down, close_cap)? else {
            return Some(None);
        };

        // Cash leg: discrete_cash_lhs(k) * D_c = C_0 + k * S_c + D_c * Delta_c(k).
        let c0 = i256_mul_u256(I256::from_i128(ctx.snapshot.cash), d_cf)?;
        let rel_term = i256_mul_u256(I256::from_i128(pos.estimated_cash_release_per_lot), d_cf)?;
        let cash_pnl_unit = i256_mul_u256(I256::from_i128(price_diff), U256::from_u128(f_d))?;
        let cash_fee_unit = I256::from_parts(false, U256::mul_u128(price_ticks, f_n));
        let cash_col_unit = i256_mul_u256(cash_pnl_unit.checked_sub(cash_fee_unit)?, lc_u256)?;
        let s_c = rel_term.checked_add(cash_col_unit)?;

        let e_c_up = if f_n == 0 {
            U256::ZERO
        } else {
            U256::mul_u128(c_d - g_x, f_n)
        };
        let e_c_pnl_down = U256::mul_u128(c_d - g_p, f_d);
        let e_c_fee_down = if f_n == 0 {
            U256::ZERO
        } else {
            U256::mul_u128(c_d, f_d - g_f)
        };
        let e_c_down = e_c_pnl_down.checked_add(e_c_fee_down)?;

        let Some(c_int) = exact_affine_leg_interval(c0, s_c, e_c_up, e_c_down, close_cap)? else {
            return Some(None);
        };

        let lo = m_int.lo.max(c_int.lo);
        let upper = m_int.upper.min(c_int.upper).min(close_cap);
        if lo > upper {
            return Some(None);
        }
        let k_cert = match (m_int.guar, c_int.guar) {
            (Some((mg_lo, mg_hi)), Some((cg_lo, cg_hi))) => {
                let cert_lo = lo.max(mg_lo).max(cg_lo);
                let cert_hi = upper.min(mg_hi).min(cg_hi);
                (cert_lo <= cert_hi).then_some(cert_lo)
            }
            _ => None,
        };
        Some(Some((lo, upper, k_cert)))
    }

    #[inline]
    fn supports_next_margin_drop(&self) -> bool {
        true
    }

    fn next_margin_drop_k(
        &self,
        pos: &PositionSnapshot,
        target: CloseoutTarget,
        k: u64,
        close_cap: u64,
    ) -> Option<u64> {
        let q = pos.quantity_lots.unsigned_abs();
        if q == 0
            || k >= close_cap
            || close_cap > q
            || pos.lot_size == 0
            || pos.contract_num <= 0
            || pos.contract_den <= 0
            || pos.mark_price_ticks == 0
        {
            return None;
        }
        let r = self.rates_for(pos.instrument_id);
        let target_rate_num = match target {
            CloseoutTarget::Maintenance => r.mm_rate_num,
            CloseoutTarget::Initial => r.im_rate_num,
            CloseoutTarget::Flat => return None,
        };
        if target_rate_num <= 0 || r.rate_den <= 0 {
            return None;
        }
        let rem_k = q - k;
        let mut pos_rem = *pos;
        if let Ok(rem_i64) = i64::try_from(rem_k) {
            pos_rem.quantity_lots = if pos.quantity_lots < 0 {
                -rem_i64
            } else {
                rem_i64
            };
        } else {
            pos_rem.quantity_lots = pos.quantity_lots;
        }
        let m = match target {
            CloseoutTarget::Maintenance => self.position_maintenance_margin(&pos_rem).ok()?,
            CloseoutTarget::Initial => self.position_margin(&pos_rem).ok()?.0,
            CloseoutTarget::Flat => return None,
        };
        if m <= 0 {
            return None;
        }
        let m_next = u128::try_from(m - 1).ok()?;
        let r_n = u128::try_from(target_rate_num).ok()?;
        let r_d = u128::try_from(r.rate_den).ok()?;
        let c_n = u128::try_from(pos.contract_num).ok()?;
        let c_d = u128::try_from(pos.contract_den).ok()?;
        let l = u128::from(pos.lot_size);

        // Two-step exact ceil inversion:
        // ceil(ceil(rem * E / c_d) * r_n / r_d) <= m - 1
        // <=> notional <= floor((m - 1) * r_d / r_n)
        // <=> rem <= floor(notional_max * c_d / E).
        let (notional_max, _) = U256::mul_u128(m_next, r_d).div_rem_u128(r_n).ok()?;
        let e_u256 = U256::mul_u128(l, c_n).mul_u256_u128(pos.mark_price_ticks)?;
        if e_u256.is_zero() {
            return None;
        }
        let num_u256 = notional_max.mul_u256_u128(c_d)?;
        let (rem_max_u256, _) = num_u256.div_rem_u256(e_u256).ok()?;
        let rem_max = if rem_max_u256.hi != 0 {
            q
        } else {
            u64::try_from(rem_max_u256.lo).unwrap_or(q).min(q)
        };
        let k_next = q.saturating_sub(rem_max).max(k + 1);
        (k_next <= close_cap).then_some(k_next)
    }

    #[inline]
    fn single_leg_linear_margin_rate(
        &self,
        instrument_id: u64,
        target: CloseoutTarget,
    ) -> Option<(u128, u128)> {
        let r = self.rates_for(instrument_id);
        let num = match target {
            CloseoutTarget::Maintenance => r.mm_rate_num,
            CloseoutTarget::Initial => r.im_rate_num,
            CloseoutTarget::Flat => return None,
        };
        if num <= 0 || r.rate_den <= 0 {
            return None;
        }
        let r_n = u128::try_from(num).ok()?;
        let r_d = u128::try_from(r.rate_den).ok()?;
        Some((r_n, r_d))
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

#[inline]
const fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

#[inline]
fn gcd_u256_u128(a: U256, b: u128) -> u128 {
    let Ok((_, rem)) = a.div_rem_u128(b) else {
        return 1;
    };
    gcd_u128(rem, b)
}

#[inline]
const fn u256_mul_u256(a: U256, b: U256) -> Option<U256> {
    if b.hi == 0 {
        return a.mul_u256_u128(b.lo);
    }
    if a.hi == 0 {
        return b.mul_u256_u128(a.lo);
    }
    None
}

#[inline]
const fn i256_mul_u256(a: I256, b: U256) -> Option<I256> {
    if a.mag.is_zero() || b.is_zero() {
        return Some(I256::ZERO);
    }
    let Some(mag) = u256_mul_u256(a.mag, b) else {
        return None;
    };
    Some(I256::from_parts(a.neg, mag))
}

#[inline]
fn u256_ceil_div_u64_opt(num: U256, den: U256, cap: u64) -> Option<u64> {
    if den.is_zero() {
        return None;
    }
    if num.is_zero() {
        return Some(0);
    }
    let (q, r) = num.div_rem_u256(den).ok()?;
    let q_ceil = if !r.is_zero() {
        q.checked_add(U256::ONE)?
    } else {
        q
    };
    if q_ceil.hi != 0 {
        return None;
    }
    let k = u64::try_from(q_ceil.lo).ok()?;
    (k <= cap).then_some(k)
}

#[inline]
fn u256_floor_div_u64_cap(num: U256, den: U256, cap: u64) -> u64 {
    if num.is_zero() || den.is_zero() {
        return 0;
    }
    let Ok((q, _)) = num.div_rem_u256(den) else {
        return 0;
    };
    if q.hi != 0 {
        cap
    } else {
        u64::try_from(q.lo).map_or(cap, |v| v.min(cap))
    }
}

struct ExactLegInterval {
    lo: u64,
    upper: u64,
    guar: Option<(u64, u64)>,
}

/// Computes `(lo, upper, guar)` for `val0_scaled + k * slope_num + Delta(k) >= 0`
/// where `-err_down_scaled <= Delta(k) <= err_up_scaled` across `1..=close_cap`.
///
/// Returns `None` on overflow, `Some(None)` if empty, `Some(Some(interval))` otherwise.
fn exact_affine_leg_interval(
    val0_scaled: I256,
    slope_num: I256,
    err_up_scaled: U256,
    err_down_scaled: U256,
    close_cap: u64,
) -> Option<Option<ExactLegInterval>> {
    if close_cap == 0 {
        return Some(None);
    }
    let max_offset = val0_scaled.checked_add(I256::from_parts(false, err_up_scaled))?;
    let min_offset = val0_scaled.checked_sub(I256::from_parts(false, err_down_scaled))?;

    if !slope_num.neg && !slope_num.mag.is_zero() {
        let lo = if !max_offset.neg {
            1_u64
        } else {
            let Some(k) = u256_ceil_div_u64_opt(max_offset.mag, slope_num.mag, close_cap) else {
                return Some(None);
            };
            k.max(1)
        };
        let guar = if !min_offset.neg {
            Some((1_u64, close_cap))
        } else {
            u256_ceil_div_u64_opt(min_offset.mag, slope_num.mag, close_cap)
                .map(|k| (k.max(1), close_cap))
        };
        Some(Some(ExactLegInterval {
            lo,
            upper: close_cap,
            guar,
        }))
    } else if slope_num.mag.is_zero() {
        if max_offset.neg {
            return Some(None);
        }
        let guar = (!min_offset.neg).then_some((1_u64, close_cap));
        Some(Some(ExactLegInterval {
            lo: 1_u64,
            upper: close_cap,
            guar,
        }))
    } else {
        if max_offset.neg || max_offset.mag.is_zero() {
            return Some(None);
        }
        let upper = u256_floor_div_u64_cap(max_offset.mag, slope_num.mag, close_cap);
        if upper == 0 {
            return Some(None);
        }
        let guar = if !min_offset.neg && !min_offset.mag.is_zero() {
            let g_hi = u256_floor_div_u64_cap(min_offset.mag, slope_num.mag, close_cap);
            (g_hi >= 1).then_some((1_u64, g_hi))
        } else {
            None
        };
        Some(Some(ExactLegInterval {
            lo: 1_u64,
            upper,
            guar,
        }))
    }
}
