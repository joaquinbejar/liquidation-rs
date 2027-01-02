//! Stage-2 multi-asset spot collateral waterfall (ADR 0004 §1 Stage 2).

use core::cmp::Ordering;

use crate::math::{RoundingMode, U256, ceil_to_tick, mul_div_i128};
use crate::traits::BookLiquidityView;
use crate::types::{LiquidationError, LiquidationIntent, ReferencePriceMode};

const MAX_EUCLID_STEPS: usize = 256;

/// Single collateral asset configuration in priority liquidation order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CollateralPriority {
    /// Spot asset / instrument identifier matching [`BookLiquidityView::opposite_levels`]
    /// (unique within a priority list).
    pub asset_id: u64,
    /// Available whole lots held in this collateral asset.
    pub available_lots: u64,
    /// Minimum tradable lot size (`>= 1`).
    pub min_lot: u64,
    /// Lot step increment (`>= 1`).
    pub lot_size: u64,
    /// Contract multiplier numerator converting lots * price_ticks -> quote quanta.
    pub contract_num: i128,
    /// Contract multiplier denominator (`>= 1`).
    pub contract_den: i128,
    /// Index price in ticks.
    pub index_price_ticks: u128,
    /// Mark price in ticks.
    pub mark_price_ticks: u128,
    /// Instrument tick size (`>= 1`).
    pub tick_size: u128,
    /// Existing collateral credit per lot before sale (`0` for non-credited spot like `XYZ`,
    /// positive when haircut-credited). Selling raises `net_cash` and releases `net_cash - credited`.
    pub credited_collateral_per_lot: i128,
    /// Maximum allowed downward slippage numerator (`max_slippage = num / den`).
    pub max_slippage_num: u128,
    /// Slippage denominator (`>= 1`, with `num < den`).
    pub max_slippage_den: u128,
    /// Reference price mode (`Index` default for Xynthex, or `Mark`).
    pub reference_mode: ReferencePriceMode,
}

/// Output summary of running Stage-2 [`plan_collateral_waterfall`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct WaterfallSummary {
    /// Net quote cash proceeds raised after taker fees across emitted sales.
    pub net_cash_proceeds: i128,
    /// Net collateral improvement across emitted sales (`net_cash - released_credited_collateral`).
    pub net_collateral_gain: i128,
    /// Number of [`LiquidationIntent::SubmitSpotCollateralSale`] intents appended.
    pub intents_emitted: usize,
}

/// Computes `(level_cash, level_col_gain)` for a whole execution of `q_lots` at `price_i`.
///
/// Uses quantity-level rounding:
/// - `level_gross = floor(q_lots * price_i * contract_num / contract_den)`
/// - `level_fee = ceil(level_gross * taker_fee_num / taker_fee_den)`
/// - `level_cash = level_gross - level_fee`
/// - `level_col_gain = level_cash - q_lots * credited_collateral_per_lot`
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] if contract/fee inputs are out of bounds
/// (`price_i < 0`, `contract_num <= 0`, `contract_den <= 0`, `taker_fee_den <= 0`, or
/// `taker_fee_num` outside `[0, taker_fee_den)`), or [`LiquidationError::ArithmeticOverflow`]
/// if any intermediate or result exceeds `i128`.
pub fn level_proceeds(
    q_lots: u64,
    price_i: i128,
    contract_num: i128,
    contract_den: i128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    credited_collateral_per_lot: i128,
) -> Result<(i128, i128), LiquidationError> {
    if price_i < 0
        || contract_num <= 0
        || contract_den <= 0
        || taker_fee_den <= 0
        || taker_fee_num < 0
        || taker_fee_num >= taker_fee_den
    {
        return Err(LiquidationError::InvalidParameters(
            "level_proceeds requires non-negative price, positive contract ratio, and fee in [0, 1)",
        ));
    }
    if q_lots == 0 {
        return Ok((0, 0));
    }
    let q_u128 = u128::from(q_lots);
    let q_i128 = i128::from(q_lots);
    let price_u128 = price_i as u128;
    let cnum_u128 = contract_num as u128;
    let cden_u128 = contract_den as u128;

    let level_gross_u128 = if let Some(pc) = price_u128.checked_mul(cnum_u128)
        && let Some(qpc) = pc.checked_mul(q_u128)
    {
        qpc / cden_u128
    } else {
        let wide_pc = U256::mul_u128(price_u128, cnum_u128);
        let wide_qpc = wide_pc
            .mul_u256_u128(q_u128)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        let (q_res, _) = wide_qpc.div_rem_u128(cden_u128)?;
        if q_res.hi != 0 {
            return Err(LiquidationError::ArithmeticOverflow);
        }
        q_res.lo
    };

    let level_gross =
        i128::try_from(level_gross_u128).map_err(|_| LiquidationError::ArithmeticOverflow)?;
    let level_fee = mul_div_i128(level_gross, taker_fee_num, taker_fee_den, RoundingMode::Up)?;
    let level_cash = level_gross
        .checked_sub(level_fee)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let level_credited = q_i128
        .checked_mul(credited_collateral_per_lot)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let level_col_gain = level_cash
        .checked_sub(level_credited)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    Ok((level_cash, level_col_gain))
}

/// Sizes exact minimum whole spot lots across `priorities` so net proceeds cover `mm_shortfall`
/// (`max(0, mm - collateral)`) and `cash_shortfall` (`max(0, -cash)`) within closed tick-rounded
/// slippage bounds and `max_levels`.
///
/// Each level's gross proceeds and taker fee are computed on the executable level quantity `q`
/// using the whole-execution fee convention:
/// `gross(q) = floor(q * price * contract_num / contract_den)` and
/// `fee(q) = ceil(gross(q) * taker_fee_num / taker_fee_den)`.
/// Host venues that charge fees independently per fragmented fill (rather than once on the
/// level execution) should supply a conservative effective `(taker_fee_num, taker_fee_den)`
/// bound that accounts for per-fill ceiling rounding.
///
/// Each `asset_id` may appear only once in `priorities`: every entry reads the full visible depth of
/// its asset, so a repeated asset would count the same liquidity twice. Merge such holdings into a
/// single entry.
///
/// When there is a shortfall to cover and `max_levels > 0`, every entry of `priorities` is validated
/// before the first sale is planned, including entries that the sweep would not reach.
///
/// Intent identifiers are assigned sequentially from `*next_intent_id`, and `u64::MAX` is a usable
/// identifier. On success `*next_intent_id` advances by the number of emitted intents. After an
/// intent with identifier `u64::MAX` it wraps to `0`: the identifier space is exhausted, and the
/// caller must not start another plan from that value.
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] on invalid asset/fee/slippage config or a repeated
/// `asset_id` (even when there is no shortfall to cover),
/// [`LiquidationError::ArithmeticOverflow`] on integer overflow (including a plan that needs an
/// intent identifier above `u64::MAX`), or
/// [`LiquidationError::UnsupportedNonMonotone`] if the exact non-monotone crossing solver
/// exceeds its step budget. On any error the contents of `intents_out` and `*next_intent_id` are
/// left as they were before the call.
#[allow(clippy::too_many_arguments)]
pub fn plan_collateral_waterfall<B: BookLiquidityView + ?Sized>(
    account_id: u64,
    priorities: &[CollateralPriority],
    book: &B,
    initial_mm_shortfall: i128,
    initial_cash_shortfall: i128,
    max_levels: usize,
    taker_fee_num: i128,
    taker_fee_den: i128,
    next_intent_id: &mut u64,
    intents_out: &mut Vec<LiquidationIntent>,
) -> Result<WaterfallSummary, LiquidationError> {
    let initial_len = intents_out.len();
    let result = collateral_waterfall_inner(
        account_id,
        priorities,
        book,
        initial_mm_shortfall,
        initial_cash_shortfall,
        max_levels,
        taker_fee_num,
        taker_fee_den,
        *next_intent_id,
        intents_out,
    );
    match &result {
        // Wraps only to 0, when the last emitted intent used `u64::MAX`.
        Ok(summary) => {
            *next_intent_id = next_intent_id.wrapping_add(summary.intents_emitted as u64);
        }
        Err(_) => intents_out.truncate(initial_len),
    }
    result
}

/// Body of [`plan_collateral_waterfall`]. May leave partial intents in `intents_out` on error.
#[allow(clippy::too_many_arguments)]
fn collateral_waterfall_inner<B: BookLiquidityView + ?Sized>(
    account_id: u64,
    priorities: &[CollateralPriority],
    book: &B,
    initial_mm_shortfall: i128,
    initial_cash_shortfall: i128,
    max_levels: usize,
    taker_fee_num: i128,
    taker_fee_den: i128,
    first_intent_id: u64,
    intents_out: &mut Vec<LiquidationIntent>,
) -> Result<WaterfallSummary, LiquidationError> {
    if taker_fee_den <= 0 || taker_fee_num < 0 || taker_fee_num >= taker_fee_den {
        return Err(LiquidationError::InvalidParameters(
            "taker fee rate must lie in [0, 1)",
        ));
    }
    reject_duplicate_assets(priorities)?;
    // Signed maintenance balance: > 0 means remaining deficit, <= 0 means carried collateral surplus.
    let mut mm_balance = initial_mm_shortfall.max(0);
    let mut rem_cash = initial_cash_shortfall.max(0);
    let mut summary = WaterfallSummary::default();

    if (mm_balance <= 0 && rem_cash == 0) || max_levels == 0 {
        return Ok(summary);
    }

    for entry in priorities {
        validate_priority(entry)?;
    }

    for entry in priorities {
        if mm_balance <= 0 && rem_cash == 0 {
            break;
        }
        if entry.available_lots < entry.min_lot {
            continue;
        }
        let ref_price = match entry.reference_mode {
            ReferencePriceMode::Index => entry.index_price_ticks,
            ReferencePriceMode::Mark => entry.mark_price_ticks,
        };
        if ref_price == 0 {
            continue;
        }
        // Closed inward sell slippage lower bound: ceil_to_tick(ref_p * (1 - max_slippage))
        let sell_limit_num =
            U256::mul_u128(ref_price, entry.max_slippage_den - entry.max_slippage_num);
        let sell_limit = ceil_to_tick(
            sell_limit_num,
            U256::from_u128(entry.max_slippage_den),
            entry.tick_size,
        )?;

        let mut remaining_asset_lots = entry.available_lots;
        let levels = book.opposite_levels(entry.asset_id, true);
        let k_min = entry.min_lot.div_ceil(entry.lot_size);
        let mut repeat_price_cache: Option<RepeatPriceCache> = None;

        for level in levels.iter().take(max_levels) {
            let rem_mm = mm_balance.max(0);
            if rem_mm == 0 && rem_cash == 0 {
                break;
            }
            if (remaining_asset_lots / entry.lot_size) * entry.lot_size < entry.min_lot
                || level.price_ticks < sell_limit
            {
                break;
            }
            if level.qty_lots == 0 {
                continue;
            }
            let max_step_lots = remaining_asset_lots.min(level.qty_lots);
            // Enforce lot_size grid multiples and min_lot floor; continue past undersized in-band levels.
            let grid_max = (max_step_lots / entry.lot_size) * entry.lot_size;
            if grid_max < entry.min_lot {
                continue;
            }

            let k_max = grid_max / entry.lot_size;
            let price_i = i128::try_from(level.price_ticks)
                .map_err(|_| LiquidationError::ArithmeticOverflow)?;

            // O(1) fast-skip for consecutive same-price thin levels or lower-or-equal-priced
            // levels within the proven infeasible `k_max` bound when cash is already covered
            // and no `k in 1..=k_max` can yield `net_collateral_gain > 0`.
            if rem_cash == 0
                && entry.credited_collateral_per_lot > 0
                && let Some(ref cache) = repeat_price_cache
                && ((cache.price_ticks == level.price_ticks && k_max <= cache.max_infeasible_k)
                    || (level.price_ticks <= cache.best_no_pos_col_price_ticks
                        && k_max <= cache.no_pos_col_max_k))
            {
                continue;
            }

            let ctx = LevelCtx {
                lot_size: entry.lot_size,
                price_i,
                contract_num: entry.contract_num,
                contract_den: entry.contract_den,
                taker_fee_num,
                taker_fee_den,
                credited_collateral_per_lot: entry.credited_collateral_per_lot,
            };

            let (max_cash, max_col_gain) = ctx.proceeds(k_max)?;
            let helps_cash = rem_cash > 0 && max_cash > 0;

            let mut slope: Option<ColSlope> = None;
            let mut k_pos: Option<u64> = None;
            let helps_mm = if rem_mm == 0 {
                false
            } else if entry.credited_collateral_per_lot <= 0 {
                max_col_gain > 0
            } else if let Some(ref cache) = repeat_price_cache
                && level.price_ticks <= cache.best_no_pos_col_price_ticks
                && k_max <= cache.no_pos_col_max_k
            {
                false
            } else {
                let cache = match repeat_price_cache {
                    Some(ref mut cache) if cache.price_ticks == level.price_ticks => cache,
                    _ => {
                        let s = compute_col_slope(
                            price_i,
                            entry.contract_num,
                            entry.contract_den,
                            taker_fee_num,
                            taker_fee_den,
                            entry.credited_collateral_per_lot,
                        );
                        let (best_no_pos_col_price_ticks, no_pos_col_max_k) =
                            match repeat_price_cache {
                                Some(ref prev) => {
                                    (prev.best_no_pos_col_price_ticks, prev.no_pos_col_max_k)
                                }
                                None => (0, 0),
                            };
                        let init_infeasible = if level.price_ticks <= best_no_pos_col_price_ticks {
                            k_min.saturating_sub(1).max(no_pos_col_max_k)
                        } else {
                            k_min.saturating_sub(1)
                        };
                        repeat_price_cache.insert(RepeatPriceCache {
                            price_ticks: level.price_ticks,
                            max_infeasible_k: init_infeasible,
                            slope: s,
                            first_pos_k: None,
                            best_no_pos_col_price_ticks,
                            no_pos_col_max_k,
                        })
                    }
                };

                if !cache.slope.positive {
                    cache.max_infeasible_k = cache.max_infeasible_k.max(k_max);
                    cache.record_no_pos_col(level.price_ticks, cache.max_infeasible_k);
                    false
                } else if k_max <= cache.max_infeasible_k {
                    cache.record_no_pos_col(level.price_ticks, cache.max_infeasible_k);
                    false
                } else if max_col_gain > 0 {
                    slope = Some(cache.slope);
                    true
                } else if let Some(kp) = cache.first_pos_k {
                    k_pos = Some(kp);
                    slope = Some(cache.slope);
                    true
                } else {
                    let search_min = k_min.max(cache.max_infeasible_k.saturating_add(1));
                    k_pos =
                        match cache
                            .slope
                            .first_k_at_least(1, search_min, k_max, entry.lot_size)?
                        {
                            Some(k_pos_lo) => find_k_col_gain_at_least(&ctx, 1, k_pos_lo, k_max)?,
                            None => None,
                        };
                    if let Some(kp) = k_pos {
                        cache.first_pos_k = Some(kp);
                        cache.max_infeasible_k = kp.saturating_sub(1);
                        if kp > k_min {
                            cache.record_no_pos_col(level.price_ticks, kp - 1);
                        }
                        slope = Some(cache.slope);
                        true
                    } else {
                        cache.max_infeasible_k = k_max;
                        cache.record_no_pos_col(level.price_ticks, k_max);
                        false
                    }
                }
            };

            if !helps_cash && !helps_mm {
                continue;
            }

            let k_cash = if helps_cash {
                if max_cash < rem_cash {
                    k_max
                } else {
                    binary_search_cash(&ctx, rem_cash, k_min, k_max)?
                }
            } else {
                0
            };

            let (k_mm, mm_reached) = if helps_mm {
                if entry.credited_collateral_per_lot <= 0 {
                    if max_col_gain < rem_mm {
                        (k_max, false)
                    } else {
                        (binary_search_col_gain(&ctx, rem_mm, k_min, k_max)?, true)
                    }
                } else if max_col_gain <= 0 {
                    // Since max_col_gain <= 0 with positive slope, exact gain < 2 across k_min..=k_max,
                    // so integer col_gain is at most 1 everywhere.
                    let kp = k_pos.unwrap_or(k_max);
                    (kp, rem_mm == 1)
                } else if let Some(ref s) = slope {
                    match s.first_k_at_least(rem_mm as u128, k_min, k_max, entry.lot_size)? {
                        None => (k_max, false),
                        Some(k_lo) => match find_k_col_gain_at_least(&ctx, rem_mm, k_lo, k_max)? {
                            Some(k) => (k, true),
                            None => (k_max, false),
                        },
                    }
                } else {
                    (k_max, false)
                }
            } else {
                (0, false)
            };

            let mut k_chosen = k_cash.max(k_mm);
            if mm_reached
                && k_cash > k_mm
                && entry.credited_collateral_per_lot > 0
                && k_chosen < k_max
            {
                let (_, gain_at_cash) = ctx.proceeds(k_chosen)?;
                if gain_at_cash < rem_mm
                    && let Some(k_step) =
                        find_k_col_gain_at_least(&ctx, rem_mm, k_chosen + 1, k_max)?
                {
                    k_chosen = k_step;
                }
            }

            let close_lots = k_chosen * entry.lot_size;
            let (level_cash, level_col_gain) = ctx.proceeds(k_chosen)?;

            let intent_id = first_intent_id
                .checked_add(summary.intents_emitted as u64)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            intents_out.push(LiquidationIntent::SubmitSpotCollateralSale {
                intent_id,
                account: account_id,
                asset: entry.asset_id,
                qty_lots: close_lots,
                limit_ticks: level.price_ticks,
            });

            remaining_asset_lots -= close_lots;
            rem_cash = rem_cash.saturating_sub(level_cash).max(0);
            mm_balance = mm_balance
                .checked_sub(level_col_gain)
                .ok_or(LiquidationError::ArithmeticOverflow)?;

            summary.net_cash_proceeds = summary
                .net_cash_proceeds
                .checked_add(level_cash)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            summary.net_collateral_gain = summary
                .net_collateral_gain
                .checked_add(level_col_gain)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            summary.intents_emitted += 1;
        }
    }

    Ok(summary)
}

struct LevelCtx {
    lot_size: u64,
    price_i: i128,
    contract_num: i128,
    contract_den: i128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    credited_collateral_per_lot: i128,
}

impl LevelCtx {
    #[inline]
    fn proceeds(&self, k: u64) -> Result<(i128, i128), LiquidationError> {
        level_proceeds(
            k * self.lot_size,
            self.price_i,
            self.contract_num,
            self.contract_den,
            self.taker_fee_num,
            self.taker_fee_den,
            self.credited_collateral_per_lot,
        )
    }
}

fn binary_search_cash(
    ctx: &LevelCtx,
    target_cash: i128,
    k_min: u64,
    k_max: u64,
) -> Result<u64, LiquidationError> {
    let mut lo = k_min;
    let mut hi = k_max;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if ctx.proceeds(mid)?.0 >= target_cash {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Ok(lo)
}

fn binary_search_col_gain(
    ctx: &LevelCtx,
    target_gain: i128,
    k_min: u64,
    k_max: u64,
) -> Result<u64, LiquidationError> {
    let mut lo = k_min;
    let mut hi = k_max;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if ctx.proceeds(mid)?.1 >= target_gain {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Ok(lo)
}

#[derive(Clone, Copy)]
enum EuclidFrame {
    None,
    Add(u64),
    Invert { d2: u128, q2: u128, p2: u128 },
}

fn find_k_col_gain_at_least(
    ctx: &LevelCtx,
    min_gain: i128,
    k_lo: u64,
    k_max: u64,
) -> Result<Option<u64>, LiquidationError> {
    find_k_col_gain_at_least_with_budget(ctx, min_gain, k_lo, k_max, MAX_EUCLID_STEPS)
}

/// Exact `O(log D)` first-crossing solver for positive-credit rounded collateral gains
/// with an explicit Euclidean step budget.
///
/// Exposed for deterministic budget-exhaustion and differential testing.
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] on invalid inputs,
/// [`LiquidationError::ArithmeticOverflow`] on valuation overflow, or
/// [`LiquidationError::UnsupportedNonMonotone`] if `max_steps` is exceeded.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn first_collateral_crossing_with_budget(
    lot_size: u64,
    price_i: i128,
    contract_num: i128,
    contract_den: i128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    credited_collateral_per_lot: i128,
    min_gain: i128,
    k_lo: u64,
    k_max: u64,
    max_steps: usize,
) -> Result<Option<u64>, LiquidationError> {
    if lot_size == 0
        || price_i < 0
        || contract_num <= 0
        || contract_den <= 0
        || taker_fee_den <= 0
        || taker_fee_num < 0
        || taker_fee_num >= taker_fee_den
        || credited_collateral_per_lot <= 0
        || min_gain <= 0
    {
        return Err(LiquidationError::InvalidParameters(
            "first_collateral_crossing_with_budget requires positive parameters",
        ));
    }
    let ctx = LevelCtx {
        lot_size,
        price_i,
        contract_num,
        contract_den,
        taker_fee_num,
        taker_fee_den,
        credited_collateral_per_lot,
    };
    find_k_col_gain_at_least_with_budget(&ctx, min_gain, k_lo, k_max, max_steps)
}

fn find_k_col_gain_at_least_with_budget(
    ctx: &LevelCtx,
    min_gain: i128,
    k_start: u64,
    k_max: u64,
    max_steps: usize,
) -> Result<Option<u64>, LiquidationError> {
    if k_start > k_max {
        return Ok(None);
    }
    if min_gain <= 0 || ctx.credited_collateral_per_lot <= 0 {
        return Err(LiquidationError::InvalidParameters(
            "exact lattice crossing requires positive credit and target gain",
        ));
    }
    if ctx.price_i == 0 {
        return Ok(None);
    }

    let lot = u128::from(ctx.lot_size);
    let c_u256 = U256::mul_u128(lot, ctx.credited_collateral_per_lot as u128);
    let f_den = ctx.taker_fee_den as u128;
    let f_num = ctx.taker_fee_num as u128;
    let g_num = f_den - f_num;

    let mut p1 = u512_checked_mul_u128(u512_from_u256(c_u256), f_den)
        .ok_or(LiquidationError::UnsupportedNonMonotone)?;
    let c_k = u512_checked_mul_u128(u512_from_u256(c_u256), u128::from(k_start))
        .ok_or(LiquidationError::UnsupportedNonMonotone)?;
    let c_k_plus_g = u512_checked_add(c_k, u512_from_u128(min_gain as u128))
        .ok_or(LiquidationError::UnsupportedNonMonotone)?;
    let mut q1 =
        u512_checked_mul_u128(c_k_plus_g, f_den).ok_or(LiquidationError::UnsupportedNonMonotone)?;
    let mut d1 = g_num;

    let a_u256 = U256::mul_u128(lot, ctx.price_i as u128);
    let mut p2 = u512_checked_mul_u128(u512_from_u256(a_u256), ctx.contract_num as u128)
        .ok_or(LiquidationError::UnsupportedNonMonotone)?;
    let mut q2 = u512_checked_mul_u128(p2, u128::from(k_start))
        .ok_or(LiquidationError::UnsupportedNonMonotone)?;
    let mut d2 = ctx.contract_den as u128;

    let p1_d2_init =
        u512_checked_mul_u128(p1, d2).ok_or(LiquidationError::UnsupportedNonMonotone)?;
    let p2_d1_init =
        u512_checked_mul_u128(p2, d1).ok_or(LiquidationError::UnsupportedNonMonotone)?;
    if u512_cmp(p1_d2_init, p2_d1_init) != Ordering::Less {
        return Ok(None);
    }

    let limit = k_max - k_start;
    let mut frames = [EuclidFrame::None; MAX_EUCLID_STEPS * 2];
    let mut frame_len = 0_usize;
    let mut base_res: Option<u64> = None;

    for _step in 0..max_steps {
        let q1_d2 =
            u512_checked_mul_u128(q1, d2).ok_or(LiquidationError::UnsupportedNonMonotone)?;
        let q2_d1 =
            u512_checked_mul_u128(q2, d1).ok_or(LiquidationError::UnsupportedNonMonotone)?;
        if u512_cmp(q1_d2, q2_d1) == Ordering::Greater {
            let p2_d1 =
                u512_checked_mul_u128(p2, d1).ok_or(LiquidationError::UnsupportedNonMonotone)?;
            let p1_d2 =
                u512_checked_mul_u128(p1, d2).ok_or(LiquidationError::UnsupportedNonMonotone)?;
            let den = u512_sub(p2_d1, p1_d2);
            let num = u512_sub(q1_d2, q2_d1);
            let Some(x0) = u512_div_ceil_bounded(num, den, limit)? else {
                return Ok(None);
            };
            if frame_len >= frames.len() {
                return Err(LiquidationError::UnsupportedNonMonotone);
            }
            frames[frame_len] = EuclidFrame::Add(x0);
            frame_len += 1;

            let p1_x0 = u512_checked_mul_u128(p1, u128::from(x0))
                .ok_or(LiquidationError::UnsupportedNonMonotone)?;
            let p2_x0 = u512_checked_mul_u128(p2, u128::from(x0))
                .ok_or(LiquidationError::UnsupportedNonMonotone)?;
            q1 = u512_checked_add(q1, p1_x0).ok_or(LiquidationError::UnsupportedNonMonotone)?;
            q2 = u512_checked_add(q2, p2_x0).ok_or(LiquidationError::UnsupportedNonMonotone)?;
        }

        let (q1_q, q1_r) = u512_div_rem_u128(q1, d1)?;
        let ceil_q1 = if q1_r == 0 {
            q1_q
        } else {
            u512_checked_add(q1_q, [1, 0, 0, 0]).ok_or(LiquidationError::UnsupportedNonMonotone)?
        };
        let (floor_q2, _) = u512_div_rem_u128(q2, d2)?;
        if u512_cmp(ceil_q1, floor_q2) != Ordering::Greater {
            base_res = Some(0);
            break;
        }

        let (s, p1_rem) = u512_div_rem_u128(p1, d1)?;
        let (c, q1_rem) = u512_div_rem_u128(q1, d1)?;
        let s_d2 = u512_checked_mul_u128(s, d2).ok_or(LiquidationError::UnsupportedNonMonotone)?;
        let c_d2 = u512_checked_mul_u128(c, d2).ok_or(LiquidationError::UnsupportedNonMonotone)?;
        p2 = u512_sub(p2, s_d2);
        q2 = u512_sub(q2, c_d2);

        if p1_rem == 0 {
            let num = d2 - q2[0];
            let Some(r) = u512_div_ceil_bounded(u512_from_u128(num), p2, limit)? else {
                return Ok(None);
            };
            base_res = Some(r);
            break;
        }

        if u512_cmp(p2, u512_from_u128(d2)) != Ordering::Less {
            let x_low = q1_rem.div_ceil(d1 - p1_rem);
            let r_opt = if p2[1] == 0 && p2[2] == 0 && p2[3] == 0 && p2[0] == d2 {
                (x_low <= u128::from(limit)).then_some(x_low as u64)
            } else {
                let p2_minus_d2 = u512_sub(p2, u512_from_u128(d2));
                match u512_div_ceil_bounded(u512_from_u128(d2 - q2[0]), p2_minus_d2, limit)? {
                    Some(x_high) => {
                        let m = x_low.min(u128::from(x_high));
                        (m <= u128::from(limit)).then_some(m as u64)
                    }
                    None => (x_low <= u128::from(limit)).then_some(x_low as u64),
                }
            };
            let Some(r) = r_opt else {
                return Ok(None);
            };
            base_res = Some(r);
            break;
        }

        if frame_len >= frames.len() {
            return Err(LiquidationError::UnsupportedNonMonotone);
        }
        frames[frame_len] = EuclidFrame::Invert {
            d2,
            q2: q2[0],
            p2: p2[0],
        };
        frame_len += 1;

        let new_p1 = u512_from_u128(d2);
        let new_q1 = u512_from_u128(d2 - q2[0]);
        let new_d1 = p2[0];
        let new_p2 = u512_from_u128(d1);
        let new_q2 = u512_from_u128(d1 - q1_rem);
        let new_d2 = p1_rem;

        p1 = new_p1;
        q1 = new_q1;
        d1 = new_d1;
        p2 = new_p2;
        q2 = new_q2;
        d2 = new_d2;
    }

    let Some(mut ans) = base_res else {
        return Err(LiquidationError::UnsupportedNonMonotone);
    };

    for frame in frames[..frame_len].iter().rev() {
        match *frame {
            EuclidFrame::None => {}
            EuclidFrame::Add(x0) => {
                let Some(sum) = ans.checked_add(x0) else {
                    return Ok(None);
                };
                if sum > limit {
                    return Ok(None);
                }
                ans = sum;
            }
            EuclidFrame::Invert { d2, q2, p2 } => {
                let prod = U256::mul_u128(d2, u128::from(ans) + 1);
                let num = prod
                    .checked_sub(U256::from_u128(q2))
                    .ok_or(LiquidationError::UnsupportedNonMonotone)?;
                let (q_res, rem) = num.div_rem_u128(p2)?;
                let next = if rem == 0 {
                    q_res
                } else {
                    q_res
                        .checked_add(U256::ONE)
                        .ok_or(LiquidationError::UnsupportedNonMonotone)?
                };
                if next.hi != 0 || next.lo > u128::from(limit) {
                    return Ok(None);
                }
                ans = next.lo as u64;
            }
        }
    }

    let k_ans = k_start + ans;
    if ctx.proceeds(k_ans)?.1 >= min_gain {
        Ok(Some(k_ans))
    } else {
        Err(LiquidationError::UnsupportedNonMonotone)
    }
}

#[derive(Clone, Copy)]
struct ColSlope {
    positive: bool,
    num: [u128; 4],
    den: [u128; 4],
}

#[derive(Clone, Copy)]
struct RepeatPriceCache {
    price_ticks: u128,
    max_infeasible_k: u64,
    slope: ColSlope,
    first_pos_k: Option<u64>,
    best_no_pos_col_price_ticks: u128,
    no_pos_col_max_k: u64,
}

impl RepeatPriceCache {
    #[inline]
    fn record_no_pos_col(&mut self, price_ticks: u128, max_k: u64) {
        if self.no_pos_col_max_k == 0
            || price_ticks > self.best_no_pos_col_price_ticks
            || max_k > self.no_pos_col_max_k
        {
            self.best_no_pos_col_price_ticks = price_ticks;
            self.no_pos_col_max_k = max_k;
        }
    }
}

fn compute_col_slope(
    price_i: i128,
    contract_num: i128,
    contract_den: i128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    credited_collateral_per_lot: i128,
) -> ColSlope {
    let lhs = u512_mul_u128(
        u512_mul_u128(u512_from_u128(price_i as u128), contract_num as u128),
        (taker_fee_den - taker_fee_num) as u128,
    );
    let cd_fd = U256::mul_u128(contract_den as u128, taker_fee_den as u128);
    let den = [cd_fd.lo, cd_fd.hi, 0, 0];
    let rhs_mag = u512_mul_u128(den, credited_collateral_per_lot.unsigned_abs());

    if credited_collateral_per_lot < 0 {
        ColSlope {
            positive: true,
            num: u512_add(lhs, rhs_mag),
            den,
        }
    } else if u512_cmp(lhs, rhs_mag) == Ordering::Greater {
        ColSlope {
            positive: true,
            num: u512_sub(lhs, rhs_mag),
            den,
        }
    } else {
        ColSlope {
            positive: false,
            num: [0; 4],
            den,
        }
    }
}

impl ColSlope {
    fn first_k_at_least(
        &self,
        target: u128,
        k_min: u64,
        k_max: u64,
        lot_size: u64,
    ) -> Result<Option<u64>, LiquidationError> {
        if !self.positive {
            return Ok(None);
        }
        let unit_num = u512_mul_u128(self.num, u128::from(lot_size));
        let rhs = u512_mul_u128(self.den, target);

        if unit_num[2] == 0 && unit_num[3] == 0 && rhs[2] == 0 && rhs[3] == 0 {
            let rhs_u256 = U256 {
                lo: rhs[0],
                hi: rhs[1],
            };
            let unit_u256 = U256 {
                lo: unit_num[0],
                hi: unit_num[1],
            };
            let (q, r) = rhs_u256.div_rem_u256(unit_u256)?;
            let k_ceil = if r.is_zero() {
                q
            } else {
                q.checked_add(U256::ONE)
                    .ok_or(LiquidationError::ArithmeticOverflow)?
            };
            if k_ceil.hi != 0 || k_ceil.lo > u128::from(k_max) {
                return Ok(None);
            }
            return Ok(Some((k_ceil.lo as u64).max(k_min)));
        }

        if u512_cmp(u512_mul_u128(unit_num, u128::from(k_max)), rhs) == Ordering::Less {
            return Ok(None);
        }
        if u512_cmp(u512_mul_u128(unit_num, u128::from(k_min)), rhs) != Ordering::Less {
            return Ok(Some(k_min));
        }
        let mut lo = k_min + 1;
        let mut hi = k_max;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if u512_cmp(u512_mul_u128(unit_num, u128::from(mid)), rhs) != Ordering::Less {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        Ok(Some(lo))
    }
}

#[inline]
const fn u512_from_u128(v: u128) -> [u128; 4] {
    [v, 0, 0, 0]
}

#[inline]
const fn u512_from_u256(v: U256) -> [u128; 4] {
    [v.lo, v.hi, 0, 0]
}

#[inline]
const fn u512_is_zero(a: [u128; 4]) -> bool {
    a[0] == 0 && a[1] == 0 && a[2] == 0 && a[3] == 0
}

#[inline]
const fn u512_mul_u128(a: [u128; 4], b: u128) -> [u128; 4] {
    let mut out = [0_u128; 4];
    let mut carry = 0_u128;
    let mut i = 0;
    while i < 4 {
        let prod = U256::mul_u128(a[i], b);
        let (lo, c1) = prod.lo.overflowing_add(carry);
        out[i] = lo;
        carry = prod.hi + (c1 as u128);
        i += 1;
    }
    out
}

#[inline]
const fn u512_checked_mul_u128(a: [u128; 4], b: u128) -> Option<[u128; 4]> {
    let mut out = [0_u128; 4];
    let mut carry = 0_u128;
    let mut i = 0;
    while i < 4 {
        let prod = U256::mul_u128(a[i], b);
        let (lo, c1) = prod.lo.overflowing_add(carry);
        out[i] = lo;
        carry = prod.hi + (c1 as u128);
        i += 1;
    }
    if carry != 0 { None } else { Some(out) }
}

#[inline]
const fn u512_add(a: [u128; 4], b: [u128; 4]) -> [u128; 4] {
    let mut out = [0_u128; 4];
    let mut carry = 0_u128;
    let mut i = 0;
    while i < 4 {
        let (s1, c1) = a[i].overflowing_add(b[i]);
        let (s2, c2) = s1.overflowing_add(carry);
        out[i] = s2;
        carry = (c1 as u128) + (c2 as u128);
        i += 1;
    }
    out
}

#[inline]
const fn u512_checked_add(a: [u128; 4], b: [u128; 4]) -> Option<[u128; 4]> {
    let mut out = [0_u128; 4];
    let mut carry = 0_u128;
    let mut i = 0;
    while i < 4 {
        let (s1, c1) = a[i].overflowing_add(b[i]);
        let (s2, c2) = s1.overflowing_add(carry);
        out[i] = s2;
        carry = (c1 as u128) + (c2 as u128);
        i += 1;
    }
    if carry != 0 { None } else { Some(out) }
}

#[inline]
const fn u512_sub(a: [u128; 4], b: [u128; 4]) -> [u128; 4] {
    let mut out = [0_u128; 4];
    let mut borrow = 0_u128;
    let mut i = 0;
    while i < 4 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        out[i] = d2;
        borrow = (b1 as u128) + (b2 as u128);
        i += 1;
    }
    out
}

#[inline]
const fn u512_checked_shl_lt64(a: [u128; 4], shift: u32) -> Option<[u128; 4]> {
    if shift == 0 {
        return Some(a);
    }
    if (a[3] >> (128 - shift)) != 0 {
        return None;
    }
    let rs = 128 - shift;
    Some([
        a[0] << shift,
        (a[1] << shift) | (a[0] >> rs),
        (a[2] << shift) | (a[1] >> rs),
        (a[3] << shift) | (a[2] >> rs),
    ])
}

#[inline]
fn u512_div_rem_u128(n: [u128; 4], d: u128) -> Result<([u128; 4], u128), LiquidationError> {
    if n[2] == 0 && n[3] == 0 {
        let (q, r) = U256 { lo: n[0], hi: n[1] }.div_rem_u128(d)?;
        return Ok(([q.lo, q.hi, 0, 0], r));
    }
    let (q_hi, r1) = U256 { lo: n[2], hi: n[3] }.div_rem_u128(d)?;
    let (q_mid, r2) = U256 { lo: n[1], hi: r1 }.div_rem_u128(d)?;
    let (q_lo, r3) = U256 { lo: n[0], hi: r2 }.div_rem_u128(d)?;
    Ok(([q_lo.lo, q_mid.lo, q_hi.lo, q_hi.hi], r3))
}

fn u512_div_ceil_bounded(
    num: [u128; 4],
    den: [u128; 4],
    limit: u64,
) -> Result<Option<u64>, LiquidationError> {
    if u512_is_zero(num) {
        return Ok(Some(0));
    }
    if u512_is_zero(den) {
        return Err(LiquidationError::DivisionByZero);
    }
    if limit == 0 {
        return Ok(None);
    }
    if den[1] == 0 && den[2] == 0 && den[3] == 0 {
        let (q, r) = u512_div_rem_u128(num, den[0])?;
        let ceil_q = if r == 0 {
            q
        } else {
            let Some(c) = u512_checked_add(q, [1, 0, 0, 0]) else {
                return Ok(None);
            };
            c
        };
        if ceil_q[1] == 0 && ceil_q[2] == 0 && ceil_q[3] == 0 && ceil_q[0] <= u128::from(limit) {
            return Ok(Some(ceil_q[0] as u64));
        }
        return Ok(None);
    }

    if let Some(max_num) = u512_checked_mul_u128(den, u128::from(limit)) {
        if u512_cmp(num, max_num) == Ordering::Greater {
            return Ok(None);
        }
    } else {
        return Err(LiquidationError::UnsupportedNonMonotone);
    }

    let bits = 64 - limit.leading_zeros();
    let mut rem = num;
    let mut q = 0_u64;
    let mut bit = bits;
    while bit > 0 {
        bit -= 1;
        if let Some(shifted) = u512_checked_shl_lt64(den, bit)
            && u512_cmp(rem, shifted) != Ordering::Less
        {
            rem = u512_sub(rem, shifted);
            q |= 1_u64 << bit;
        }
    }
    let ans = if u512_is_zero(rem) { q } else { q + 1 };
    Ok(Some(ans))
}

#[inline]
const fn u512_cmp(a: [u128; 4], b: [u128; 4]) -> Ordering {
    let mut i = 4;
    while i > 0 {
        i -= 1;
        if a[i] < b[i] {
            return Ordering::Less;
        }
        if a[i] > b[i] {
            return Ordering::Greater;
        }
    }
    Ordering::Equal
}

/// Pairwise scan: priority lists hold a handful of assets and the planner must not allocate.
fn reject_duplicate_assets(priorities: &[CollateralPriority]) -> Result<(), LiquidationError> {
    for (i, entry) in priorities.iter().enumerate() {
        if priorities[..i].iter().any(|p| p.asset_id == entry.asset_id) {
            return Err(LiquidationError::InvalidParameters(
                "collateral priorities must not repeat an asset_id",
            ));
        }
    }
    Ok(())
}

const fn validate_priority(entry: &CollateralPriority) -> Result<(), LiquidationError> {
    if entry.lot_size == 0
        || entry.min_lot == 0
        || entry.tick_size == 0
        || entry.contract_num <= 0
        || entry.contract_den <= 0
        || entry.max_slippage_den == 0
        || entry.max_slippage_num >= entry.max_slippage_den
    {
        return Err(LiquidationError::InvalidParameters(
            "collateral priority has invalid lot, tick, contract, or slippage bounds",
        ));
    }
    Ok(())
}
