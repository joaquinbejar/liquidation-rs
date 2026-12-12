//! Shared deterministic fixtures and helpers for `liquidation-examples`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use liquidation_rs::prelude::*;

/// Simple deterministic opposite-side order book fixture for examples.
#[derive(Debug, Clone)]
pub struct DemoOrderBook {
    /// Bids hit when closing long positions or selling spot collateral.
    pub bids: Vec<LiquidityLevel>,
    /// Asks lifted when closing short positions.
    pub asks: Vec<LiquidityLevel>,
}

impl BookLiquidityView for DemoOrderBook {
    fn opposite_levels(&self, _instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        if is_sell_close {
            &self.bids
        } else {
            &self.asks
        }
    }
}

/// Builds a standard linear per-position margin model (10% IM, 5% MM).
///
/// # Errors
/// Propagates [`LiquidationError`] from [`PerPositionLinearModel::new`].
pub fn standard_linear_model() -> Result<PerPositionLinearModel, LiquidationError> {
    PerPositionLinearModel::new(
        [],
        LinearInstrumentRates {
            im_rate_num: 10,
            mm_rate_num: 5,
            rate_den: 100,
        },
    )
}

/// Builds a deterministic sample derivative position snapshot.
#[must_use]
pub const fn sample_position(
    instrument_id: u64,
    quantity_lots: i64,
    mark_price_ticks: u128,
) -> PositionSnapshot {
    let abs_qty = quantity_lots.unsigned_abs() as i128;
    let notional = abs_qty * (mark_price_ticks as i128);
    PositionSnapshot {
        instrument_id,
        quantity_lots,
        mark_price_ticks,
        index_price_ticks: mark_price_ticks,
        tick_size: 1,
        contract_num: 1,
        contract_den: 1,
        lot_size: 1,
        initial_margin: notional / 10,
        maintenance_margin: notional / 20,
        estimated_cash_release_per_lot: 0,
        delta_notional: notional,
        estimated_slippage_bps: 10,
    }
}

#[cfg(doctest)]
#[doc = include_str!("../../README.md")]
mod _readme_doctests {}
