//! Stage-2 multi-asset spot collateral waterfall (ADR 0004 §1 Stage 2).

use core::cmp::Ordering;

use crate::math::{RoundingMode, U256, ceil_to_tick, mul_div_i128};
use crate::traits::BookLiquidityView;
use crate::types::{LiquidationError, LiquidationIntent, ReferencePriceMode};

const MAX_COLLATERAL_GAIN_SCAN: u64 = 4096;

/// Single collateral asset configuration in priority liquidation order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CollateralPriority {
    /// Spot asset / instrument identifier matching [`BookLiquidityView::opposite_levels`].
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
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] on invalid asset/fee/slippage config,
/// or [`LiquidationError::ArithmeticOverflow`] on integer overflow.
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
    if taker_fee_den <= 0 || taker_fee_num < 0 || taker_fee_num >= taker_fee_den {
        return Err(LiquidationError::InvalidParameters(
            "taker fee rate must lie in [0, 1)",
        ));
    }
    let mut rem_mm = initial_mm_shortfall.max(0);
    let mut rem_cash = initial_cash_shortfall.max(0);
    let mut summary = WaterfallSummary::default();

    if (rem_mm == 0 && rem_cash == 0) || max_levels == 0 {
        return Ok(summary);
    }

    for entry in priorities {
        if rem_mm == 0 && rem_cash == 0 {
            break;
        }
        validate_priority(entry)?;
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

        for level in levels.iter().take(max_levels) {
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

            let k_min = entry.min_lot.div_ceil(entry.lot_size);
            let k_max = grid_max / entry.lot_size;
            let price_i = i128::try_from(level.price_ticks)
                .map_err(|_| LiquidationError::ArithmeticOverflow)?;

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
            } else {
                let s = compute_col_slope(
                    price_i,
                    entry.contract_num,
                    entry.contract_den,
                    taker_fee_num,
                    taker_fee_den,
                    entry.credited_collateral_per_lot,
                );
                if max_col_gain > 0 {
                    slope = Some(s);
                    true
                } else if !s.positive {
                    false
                } else {
                    k_pos = match s.first_k_at_least(1, k_min, k_max, entry.lot_size)? {
                        Some(k_pos_lo) => find_k_col_gain_at_least(&ctx, &s, 1, k_pos_lo, k_max)?.0,
                        None => None,
                    };
                    let found = k_pos.is_some();
                    if found {
                        slope = Some(s);
                    }
                    found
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
                        Some(k_lo) => {
                            match find_k_col_gain_at_least(&ctx, s, rem_mm, k_lo, k_max)?.0 {
                                Some(k) => (k, true),
                                None => (k_max, false),
                            }
                        }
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
                && let Some(ref s) = slope
            {
                let (_, gain_at_cash) = ctx.proceeds(k_chosen)?;
                if gain_at_cash < rem_mm
                    && let Some(k_step) =
                        find_k_col_gain_at_least(&ctx, s, rem_mm, k_chosen + 1, k_max)?.0
                {
                    k_chosen = k_step;
                }
            }

            let close_lots = k_chosen * entry.lot_size;
            let (level_cash, level_col_gain) = ctx.proceeds(k_chosen)?;

            let intent_id = *next_intent_id;
            *next_intent_id = next_intent_id
                .checked_add(1)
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
            rem_mm = rem_mm.saturating_sub(level_col_gain).max(0);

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

fn find_k_col_gain_at_least(
    ctx: &LevelCtx,
    slope: &ColSlope,
    min_gain: i128,
    k_lo: u64,
    k_max: u64,
) -> Result<(Option<u64>, Option<u64>), LiquidationError> {
    let k_hi_opt = slope.first_k_at_least((min_gain as u128) + 2, k_lo, k_max, ctx.lot_size)?;
    let (scan_end, hi_guaranteed) = match k_hi_opt {
        Some(k_hi) => (k_hi, true),
        None => (k_max, false),
    };

    if scan_end.saturating_sub(k_lo) <= MAX_COLLATERAL_GAIN_SCAN {
        for k in k_lo..=scan_end {
            if ctx.proceeds(k)?.1 >= min_gain {
                return Ok((Some(k), k_hi_opt));
            }
        }
        return Ok((None, k_hi_opt));
    }

    let half = MAX_COLLATERAL_GAIN_SCAN / 2;
    for k in k_lo..(k_lo + half) {
        if ctx.proceeds(k)?.1 >= min_gain {
            return Ok((Some(k), k_hi_opt));
        }
    }

    if hi_guaranteed {
        let mut lo = k_lo + half;
        let mut hi = scan_end;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if ctx.proceeds(mid)?.1 >= min_gain {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let back_start = hi.saturating_sub(64).max(k_lo + half);
        let mut best = hi;
        for k in back_start..hi {
            if ctx.proceeds(k)?.1 >= min_gain {
                best = k;
                break;
            }
        }
        return Ok((Some(best), k_hi_opt));
    }

    let tail_start = scan_end.saturating_sub(half - 1).max(k_lo + half);
    for k in tail_start..=scan_end {
        if ctx.proceeds(k)?.1 >= min_gain {
            return Ok((Some(k), k_hi_opt));
        }
    }
    Ok((None, k_hi_opt))
}

struct ColSlope {
    positive: bool,
    num: [u128; 4],
    den: [u128; 4],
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
