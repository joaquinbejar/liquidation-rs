use liquidation_core::math::{RoundingMode, U256};
use liquidation_core::types::LiquidationError;

const BPS_SCALE: u32 = 10_000;
const BPS_SCALE_U128: u128 = 10_000;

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
