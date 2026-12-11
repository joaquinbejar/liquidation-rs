//! Pure integer Dutch auction curve pricing and liquidation penalty split.
//!
//! All timestamps, tick prices, discounts, and quanta splits use exact wide
//! integer arithmetic with zero floating-point operations or wall clocks.

use crate::math::{RoundingMode, U256, ceil_to_tick, floor_to_tick};
use crate::types::{AuctionCancelReason, LiquidationError, LiquidationIntent, TimestampNs};

const BPS_SCALE: u32 = 10_000;
const BPS_SCALE_U128: u128 = 10_000;

/// Stateless configuration for a deterministic Dutch liquidation auction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DutchAuctionConfig {
    /// Unique auction identifier supplied by the caller.
    pub auction_id: u64,
    /// Liquidated account identifier.
    pub account: u64,
    /// Auction start timestamp in nanoseconds.
    pub start_ts: TimestampNs,
    /// Auction duration in nanoseconds (must be strictly positive).
    pub duration_ns: u64,
    /// Initial discount (or short buy-in premium) in basis points at `start_ts`.
    pub start_discount_bps: u32,
    /// Maximum discount (or short buy-in premium) in basis points reached at `start_ts + duration_ns`.
    pub max_discount_bps: u32,
    /// Instrument tick size in price units (must be strictly positive).
    pub tick_size: u128,
    /// `true` when selling long exposure/collateral (price decays downward);
    /// `false` when buying back short exposure (price climbs upward).
    pub is_sell: bool,
}

impl DutchAuctionConfig {
    /// Validates auction configuration invariants.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] when `duration_ns == 0`,
    /// `tick_size == 0`, `start_discount_bps > max_discount_bps`,
    /// `max_discount_bps > 10_000`, or `is_sell && max_discount_bps >= 10_000`.
    pub const fn validate(&self) -> Result<(), LiquidationError> {
        if self.duration_ns == 0 {
            return Err(LiquidationError::InvalidParameters(
                "dutch auction duration_ns must be positive",
            ));
        }
        if self.tick_size == 0 {
            return Err(LiquidationError::InvalidParameters(
                "dutch auction tick_size must be positive",
            ));
        }
        if self.start_discount_bps > self.max_discount_bps {
            return Err(LiquidationError::InvalidParameters(
                "start_discount_bps must not exceed max_discount_bps",
            ));
        }
        if self.is_sell && self.max_discount_bps >= BPS_SCALE {
            return Err(LiquidationError::InvalidParameters(
                "sell auction max_discount_bps must be strictly less than 10_000 bps",
            ));
        }
        if self.max_discount_bps > BPS_SCALE {
            return Err(LiquidationError::InvalidParameters(
                "max_discount_bps must not exceed 10_000 bps",
            ));
        }
        Ok(())
    }
}

/// Computes the Dutch auction discount/premium in basis points at `now_ts`.
///
/// Formula:
/// `start_discount_bps + floor((max_discount_bps - start_discount_bps) * min(elapsed, duration) / duration)`.
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] for invalid configuration, or
/// [`LiquidationError::NonMonotonicTimestamp`] if `now_ts < config.start_ts`.
pub fn dutch_auction_discount_bps(
    config: &DutchAuctionConfig,
    now_ts: TimestampNs,
) -> Result<u32, LiquidationError> {
    config.validate()?;
    if now_ts.0 < config.start_ts.0 {
        return Err(LiquidationError::NonMonotonicTimestamp {
            previous_ns: config.start_ts.0,
            now_ns: now_ts.0,
        });
    }
    let elapsed_ns = (now_ts.0 - config.start_ts.0).min(config.duration_ns);
    let span_bps = u128::from(config.max_discount_bps - config.start_discount_bps);
    let step_bps = (span_bps * u128::from(elapsed_ns)) / u128::from(config.duration_ns);
    let step_u32 = u32::try_from(step_bps).map_err(|_| LiquidationError::ArithmeticOverflow)?;
    config
        .start_discount_bps
        .checked_add(step_u32)
        .ok_or(LiquidationError::ArithmeticOverflow)
}

/// Computes the tick-aligned Dutch auction clearing price at `now_ts`.
///
/// * When `config.is_sell == true`, clearing price decays as
///   `floor_to_tick(mark_price_ticks * (10_000 - discount_bps) / 10_000, tick_size)`.
/// * When `config.is_sell == false`, clearing price climbs as
///   `ceil_to_tick(mark_price_ticks * (10_000 + discount_bps) / 10_000, tick_size)`.
///
/// # Errors
/// Propagates configuration, timestamp, or tick-rounding arithmetic errors,
/// and returns [`LiquidationError::InvalidParameters`] if `mark_price_ticks == 0`
/// or a sell auction clearing price floors to zero.
pub fn dutch_auction_clearing_price(
    config: &DutchAuctionConfig,
    mark_price_ticks: u128,
    now_ts: TimestampNs,
) -> Result<u128, LiquidationError> {
    if mark_price_ticks == 0 {
        return Err(LiquidationError::InvalidParameters(
            "mark_price_ticks must be positive",
        ));
    }
    let discount_bps = dutch_auction_discount_bps(config, now_ts)?;
    let discount_u128 = u128::from(discount_bps);
    let den = U256::from_u128(BPS_SCALE_U128);
    if config.is_sell {
        let num = U256::mul_u128(mark_price_ticks, BPS_SCALE_U128 - discount_u128);
        let price = floor_to_tick(num, den, config.tick_size)?;
        if price == 0 {
            return Err(LiquidationError::InvalidParameters(
                "sell auction clearing price rounded to zero",
            ));
        }
        Ok(price)
    } else {
        let num = U256::mul_u128(mark_price_ticks, BPS_SCALE_U128 + discount_u128);
        ceil_to_tick(num, den, config.tick_size)
    }
}

/// Builds a [`LiquidationIntent::SettleAuction`] intent at the deterministic
/// clearing price for `now_ts`.
///
/// # Errors
/// Propagates errors from [`dutch_auction_clearing_price`], and returns
/// [`LiquidationError::InvalidParameters`] if `now_ts` is strictly past
/// `config.start_ts + config.duration_ns`.
pub fn settle_auction_bid(
    config: &DutchAuctionConfig,
    intent_id: u64,
    bidder_account: u64,
    mark_price_ticks: u128,
    now_ts: TimestampNs,
) -> Result<LiquidationIntent, LiquidationError> {
    let clearing_price_ticks = dutch_auction_clearing_price(config, mark_price_ticks, now_ts)?;
    let end_ts = u128::from(config.start_ts.0) + u128::from(config.duration_ns);
    if u128::from(now_ts.0) > end_ts {
        return Err(LiquidationError::InvalidParameters(
            "dutch auction has expired",
        ));
    }
    Ok(LiquidationIntent::SettleAuction {
        intent_id,
        account: config.account,
        auction_id: config.auction_id,
        bidder_account,
        clearing_price_ticks,
    })
}

/// Builds a [`LiquidationIntent::CancelAuction`] intent for `config`.
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] if `config` is invalid.
pub fn cancel_auction_intent(
    config: &DutchAuctionConfig,
    intent_id: u64,
    reason: AuctionCancelReason,
) -> Result<LiquidationIntent, LiquidationError> {
    config.validate()?;
    Ok(LiquidationIntent::CancelAuction {
        intent_id,
        account: config.account,
        auction_id: config.auction_id,
        reason,
    })
}

/// Basis-point split policy for liquidation penalties.
///
/// `liquidator_bps + insurance_bps + venue_bps` must equal `10_000`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PenaltySplitConfig {
    /// Share paid to the liquidator / auction filler in basis points.
    pub liquidator_bps: u32,
    /// Share routed to the insurance fund in basis points (when enabled).
    pub insurance_bps: u32,
    /// Share routed to the venue / treasury in basis points.
    pub venue_bps: u32,
    /// Whether the insurance fund accepts penalty inflows. When `false`,
    /// `insurance_quanta` is always `0` and any insurance share plus division
    /// remainder is routed to `venue_quanta` instead.
    pub insurance_inflows_enabled: bool,
}

impl PenaltySplitConfig {
    /// Validates that penalty shares sum to `10_000` basis points.
    ///
    /// # Errors
    /// Returns [`LiquidationError::InvalidParameters`] if the sum differs from `10_000`.
    pub const fn validate(&self) -> Result<(), LiquidationError> {
        let Some(sub) = self.liquidator_bps.checked_add(self.insurance_bps) else {
            return Err(LiquidationError::InvalidParameters(
                "penalty split bps overflow",
            ));
        };
        let Some(total) = sub.checked_add(self.venue_bps) else {
            return Err(LiquidationError::InvalidParameters(
                "penalty split bps overflow",
            ));
        };
        if total != BPS_SCALE {
            return Err(LiquidationError::InvalidParameters(
                "penalty split bps must sum to 10_000",
            ));
        }
        Ok(())
    }
}

/// Exact conserved allocation of a liquidation penalty in quanta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PenaltySplit {
    /// Input penalty amount in quanta.
    pub total_penalty_quanta: u128,
    /// Quanta allocated to the liquidator.
    pub liquidator_quanta: u128,
    /// Quanta allocated to the insurance fund (`0` when inflows are disabled).
    pub insurance_quanta: u128,
    /// Quanta allocated to the venue.
    pub venue_quanta: u128,
}

/// Splits `total_penalty_quanta` exactly across liquidator, insurance fund, and venue.
///
/// Floors each share via exact `U256` arithmetic and assigns any integer division
/// remainder to `insurance_quanta` when `config.insurance_inflows_enabled` is
/// `true`, or to `venue_quanta` (alongside any configured insurance share) when
/// insurance inflows are disabled. Conservation holds unconditionally:
/// `liquidator_quanta + insurance_quanta + venue_quanta == total_penalty_quanta`.
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] when `config` shares do not sum to `10_000`.
pub fn split_liquidation_penalty(
    total_penalty_quanta: u128,
    config: &PenaltySplitConfig,
) -> Result<PenaltySplit, LiquidationError> {
    config.validate()?;
    let liquidator_quanta = U256::mul_u128(total_penalty_quanta, u128::from(config.liquidator_bps))
        .div_round_u128(BPS_SCALE_U128, RoundingMode::Floor)?;
    let insurance_base = U256::mul_u128(total_penalty_quanta, u128::from(config.insurance_bps))
        .div_round_u128(BPS_SCALE_U128, RoundingMode::Floor)?;
    let venue_base = U256::mul_u128(total_penalty_quanta, u128::from(config.venue_bps))
        .div_round_u128(BPS_SCALE_U128, RoundingMode::Floor)?;

    let assigned = liquidator_quanta
        .checked_add(insurance_base)
        .and_then(|v| v.checked_add(venue_base))
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let remainder = total_penalty_quanta
        .checked_sub(assigned)
        .ok_or(LiquidationError::ArithmeticOverflow)?;

    let (insurance_quanta, venue_quanta) = if config.insurance_inflows_enabled {
        let ins = insurance_base
            .checked_add(remainder)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        (ins, venue_base)
    } else {
        let venue = venue_base
            .checked_add(insurance_base)
            .and_then(|v| v.checked_add(remainder))
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        (0, venue)
    };

    Ok(PenaltySplit {
        total_penalty_quanta,
        liquidator_quanta,
        insurance_quanta,
        venue_quanta,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dutch_auction_validation_and_bounds() {
        let bad_dur = DutchAuctionConfig {
            auction_id: 1,
            account: 42,
            start_ts: TimestampNs(100),
            duration_ns: 0,
            start_discount_bps: 50,
            max_discount_bps: 500,
            tick_size: 1,
            is_sell: true,
        };
        assert!(matches!(
            bad_dur.validate(),
            Err(LiquidationError::InvalidParameters(_))
        ));

        let bad_order = DutchAuctionConfig {
            duration_ns: 1_000,
            start_discount_bps: 600,
            max_discount_bps: 500,
            ..bad_dur
        };
        assert!(matches!(
            bad_order.validate(),
            Err(LiquidationError::InvalidParameters(_))
        ));

        let cfg = DutchAuctionConfig {
            start_discount_bps: 100,
            ..bad_order
        };
        assert!(matches!(
            dutch_auction_discount_bps(&cfg, TimestampNs(99)),
            Err(LiquidationError::NonMonotonicTimestamp {
                previous_ns: 100,
                now_ns: 99
            })
        ));
    }

    #[test]
    fn penalty_split_conserves_total_and_handles_disabled_inflows() {
        let cfg_ins = PenaltySplitConfig {
            liquidator_bps: 3_333,
            insurance_bps: 3_333,
            venue_bps: 3_334,
            insurance_inflows_enabled: true,
        };
        let split = split_liquidation_penalty(1, &cfg_ins).unwrap();
        assert_eq!(split.liquidator_quanta, 0);
        assert_eq!(split.insurance_quanta, 1);
        assert_eq!(split.venue_quanta, 0);
        assert_eq!(
            split.liquidator_quanta + split.insurance_quanta + split.venue_quanta,
            1
        );

        let cfg_no_ins = PenaltySplitConfig {
            insurance_inflows_enabled: false,
            ..cfg_ins
        };
        let split2 = split_liquidation_penalty(101, &cfg_no_ins).unwrap();
        assert_eq!(split2.insurance_quanta, 0);
        assert_eq!(split2.liquidator_quanta + split2.venue_quanta, 101);
    }
}
