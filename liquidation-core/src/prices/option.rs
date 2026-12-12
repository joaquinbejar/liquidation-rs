use crate::traits::{MarginModel, MonotonicityGuarantee, MonotonicityQuery, PredicateContext};
use crate::types::{AccountSnapshot, CloseoutTarget, LiquidationError, PositionSnapshot};

use super::LiquidationPriceResult;

/// Parameters for restricted single-leg short option liquidation price bisection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OptionLiqParams {
    /// Option instrument identifier.
    pub instrument_id: u64,
    /// True for a short call (monotonically worse upward), false for a short put (worse downward).
    pub is_call: bool,
    /// Lower search index bound in ticks.
    pub index_lo_ticks: u128,
    /// Upper search index bound in ticks.
    pub index_hi_ticks: u128,
    /// Underlying index tick step (`>= 1`).
    pub tick_size: u128,
    /// Taker fee numerator (`>= 0`).
    pub taker_fee_num: i128,
    /// Taker fee denominator (`>= 1`).
    pub taker_fee_den: i128,
    /// Maximum bisection evaluations before returning [`LiquidationPriceResult::BudgetExhausted`].
    pub max_search_evals: u32,
}

/// Restricted bounded monotone bisection for a **single short option leg** (ADR 0003 §3.D).
///
/// Multi-leg Cross or Portfolio option books, long options, or domains where
/// [`MarginModel::monotone_domain`] returns [`MonotonicityGuarantee::NotGuaranteed`] return
/// [`LiquidationPriceResult::UnsupportedNonMonotone`] immediately without bisecting.
///
/// Aligns `[index_lo_ticks, index_hi_ticks]` **inward** to multiples of `tick_size` so only
/// executable grid points within the caller's interval are queried. If no multiple of
/// `tick_size` lies within `[index_lo_ticks, index_hi_ticks]`, returns
/// [`LiquidationPriceResult::NoCrossingProven`] immediately without invoking
/// `is_underwater_at_index`.
///
/// # Errors
/// Propagates typed [`LiquidationError`] from `is_underwater_at_index` (never masked as `BudgetExhausted`).
pub fn option_liquidation_price<M, F>(
    model: &M,
    snapshot: &AccountSnapshot,
    positions: &[PositionSnapshot],
    params: &OptionLiqParams,
    mut is_underwater_at_index: F,
) -> Result<LiquidationPriceResult, LiquidationError>
where
    M: MarginModel + ?Sized,
    F: FnMut(u128) -> Result<bool, LiquidationError>,
{
    if params.tick_size == 0 || params.max_search_evals == 0 || params.taker_fee_den <= 0 {
        return Ok(LiquidationPriceResult::InvalidParameters(
            "tick_size, max_search_evals, and taker_fee_den must be positive",
        ));
    }
    if params.taker_fee_num < 0 {
        return Ok(LiquidationPriceResult::InvalidParameters(
            "taker_fee_num must be non-negative",
        ));
    }
    if params.index_lo_ticks > params.index_hi_ticks {
        return Ok(LiquidationPriceResult::InvalidParameters(
            "index_lo_ticks must be <= index_hi_ticks",
        ));
    }
    if positions.len() != 1
        || positions[0].instrument_id != params.instrument_id
        || positions[0].quantity_lots >= 0
    {
        return Ok(LiquidationPriceResult::UnsupportedNonMonotone);
    }

    let ctx = PredicateContext {
        snapshot,
        positions,
        target: CloseoutTarget::Maintenance,
        taker_fee_num: params.taker_fee_num,
        taker_fee_den: params.taker_fee_den,
        query: MonotonicityQuery::OptionLiquidationPrice {
            instrument_id: params.instrument_id,
            index_lo_ticks: params.index_lo_ticks,
            index_hi_ticks: params.index_hi_ticks,
        },
    };
    if model.monotone_domain(&ctx) != MonotonicityGuarantee::PredicateMonotone {
        return Ok(LiquidationPriceResult::UnsupportedNonMonotone);
    }

    let tick = params.tick_size;
    let rem_lo = params.index_lo_ticks % tick;
    let aligned_lo = if rem_lo == 0 {
        params.index_lo_ticks
    } else {
        let Some(v) = params.index_lo_ticks.checked_add(tick - rem_lo) else {
            return Ok(LiquidationPriceResult::NoCrossingProven);
        };
        v
    };
    let aligned_hi = params.index_hi_ticks - (params.index_hi_ticks % tick);
    if aligned_lo > aligned_hi {
        return Ok(LiquidationPriceResult::NoCrossingProven);
    }
    let lo = aligned_lo;
    let steps = (aligned_hi - aligned_lo) / tick;

    let mut evals = 0_u32;
    let mut eval = |tick_idx: u128| -> Result<Option<bool>, LiquidationError> {
        if evals >= params.max_search_evals {
            return Ok(None);
        }
        evals += 1;
        let price = lo
            .checked_add(tick_idx.saturating_mul(params.tick_size))
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        Ok(Some(is_underwater_at_index(price)?))
    };

    if params.is_call {
        // Call worsens as underlying rises: worst endpoint is upper bound `steps`.
        let Some(worst_breach) = eval(steps)? else {
            return Ok(LiquidationPriceResult::BudgetExhausted);
        };
        if !worst_breach {
            return Ok(LiquidationPriceResult::NoCrossingProven);
        }
        let mut left = 0_u128;
        let mut right = steps;
        while left < right {
            let mid = left + (right - left) / 2;
            let Some(breach) = eval(mid)? else {
                return Ok(LiquidationPriceResult::BudgetExhausted);
            };
            if breach {
                right = mid;
            } else {
                left = mid + 1;
            }
        }
        let ans = lo
            .checked_add(left.saturating_mul(params.tick_size))
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        Ok(LiquidationPriceResult::Found(ans))
    } else {
        // Put worsens as underlying falls: worst endpoint is lower bound `0`.
        let Some(worst_breach) = eval(0)? else {
            return Ok(LiquidationPriceResult::BudgetExhausted);
        };
        if !worst_breach {
            return Ok(LiquidationPriceResult::NoCrossingProven);
        }
        let mut left = 0_u128;
        let mut right = steps;
        while left < right {
            let mid = left + (right - left).div_ceil(2);
            let Some(breach) = eval(mid)? else {
                return Ok(LiquidationPriceResult::BudgetExhausted);
            };
            if breach {
                left = mid;
            } else {
                right = mid - 1;
            }
        }
        let ans = lo
            .checked_add(left.saturating_mul(params.tick_size))
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        Ok(LiquidationPriceResult::Found(ans))
    }
}
