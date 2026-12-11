//! Stage-2 multi-asset spot collateral waterfall (ADR 0004 §1 Stage 2).

use crate::math::{RoundingMode, U256, ceil_to_tick, mul_div_i128};
use crate::traits::BookLiquidityView;
use crate::types::{LiquidationError, LiquidationIntent, ReferencePriceMode};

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

/// Sizes exact minimum whole spot lots across `priorities` so net proceeds cover `mm_shortfall`
/// (`max(0, mm - collateral)`) and `cash_shortfall` (`max(0, -cash)`) within closed tick-rounded
/// slippage bounds and `max_levels`.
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

            let price_i = i128::try_from(level.price_ticks)
                .map_err(|_| LiquidationError::ArithmeticOverflow)?;
            let gross_per_lot = mul_div_i128(
                price_i,
                entry.contract_num,
                entry.contract_den,
                RoundingMode::Floor,
            )?;
            let fee_per_lot = mul_div_i128(
                gross_per_lot,
                taker_fee_num,
                taker_fee_den,
                RoundingMode::Up,
            )?;
            let net_cash_per_lot = gross_per_lot
                .checked_sub(fee_per_lot)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            if net_cash_per_lot <= 0 {
                continue;
            }
            let net_col_per_lot = net_cash_per_lot
                .checked_sub(entry.credited_collateral_per_lot)
                .ok_or(LiquidationError::ArithmeticOverflow)?;

            let needed_for_cash = if rem_cash > 0 {
                rem_cash
                    .checked_add(net_cash_per_lot - 1)
                    .ok_or(LiquidationError::ArithmeticOverflow)?
                    / net_cash_per_lot
            } else {
                0
            };
            let needed_for_mm = if rem_mm > 0 {
                if net_col_per_lot <= 0 {
                    // Selling a haircutted collateral that does not improve net collateral cannot cure MM gap.
                    0
                } else {
                    rem_mm
                        .checked_add(net_col_per_lot - 1)
                        .ok_or(LiquidationError::ArithmeticOverflow)?
                        / net_col_per_lot
                }
            } else {
                0
            };

            let raw_needed = needed_for_cash.max(needed_for_mm);
            if raw_needed == 0 {
                continue;
            }
            let raw_u64 = u64::try_from(raw_needed).unwrap_or(u64::MAX);
            // Snap upward to lot_size multiple, respecting min_lot, capped at grid_max.
            let stepped = raw_u64
                .max(entry.min_lot)
                .div_ceil(entry.lot_size)
                .saturating_mul(entry.lot_size);
            let close_lots = stepped.min(grid_max);
            if close_lots < entry.min_lot {
                break;
            }

            let level_gross = mul_div_i128(
                gross_per_lot,
                i128::from(close_lots),
                1,
                RoundingMode::Floor,
            )?;
            let level_fee =
                mul_div_i128(level_gross, taker_fee_num, taker_fee_den, RoundingMode::Up)?;
            let level_cash = level_gross
                .checked_sub(level_fee)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            let level_credited = i128::from(close_lots)
                .checked_mul(entry.credited_collateral_per_lot)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            let level_col_gain = level_cash
                .checked_sub(level_credited)
                .ok_or(LiquidationError::ArithmeticOverflow)?;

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
