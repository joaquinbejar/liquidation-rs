use liquidation_core::math::{I256, RoundingMode};
use liquidation_core::types::{LiquidationError, LiquidationIntent};

/// Residual policy for rounding quanta leftover after floored [`plan_socialized_loss`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SocializedResidualPolicy {
    /// Remainder stays explicitly uncovered (`remaining_uncovered > 0`).
    #[default]
    RemainUncovered,
    /// CCP absorbs the floored rounding residual (`ccp_absorbed == rounding_residual`).
    CcpAbsorbs,
}

/// Profitable account eligible to absorb a floored socialized loss haircut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProfitableAccount {
    /// Account identifier.
    pub account_id: u64,
    /// Positive realized/unrealized profit balance in quote quanta.
    pub profit_quanta: i128,
}

/// Accounting summary produced by [`plan_socialized_loss`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SocializedLossSummary {
    /// Requested socialized deficit `Y >= 0`.
    pub y_requested: i128,
    /// Sum of floored haircuts (`sum_k floor(Y * profit_k / total_profit) <= Y`).
    pub actual_collected: i128,
    /// `min(Y, total_profit) - actual_collected` leftover due to per-account flooring.
    pub rounding_residual: i128,
    /// Quanta absorbed by the CCP under `SocializedResidualPolicy::CcpAbsorbs` (bounded by `rounding_residual`).
    pub ccp_absorbed: i128,
    /// Quanta still uncovered after applying `residual_policy`.
    pub remaining_uncovered: i128,
    /// Number of socialized-loss intents emitted ([`LiquidationIntent::ApplySocializedHaircut`]
    /// or [`LiquidationIntent::CcpSocializedResidual`]).
    pub intents_emitted: usize,
}

/// Computes floored proportional haircuts across `winners` sorted deterministically by `account_id`
/// ascending (`ADR 0005` §4, `Claude L11` & `Codex #4`).
///
/// Using `Floor` guarantees `sum(haircut_k) <= y_deficit` identically (never over-collecting up to `n/2` quanta).
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] if any winner has negative profit (also when
/// `y_deficit == 0`) or `y_deficit < 0`, or [`LiquidationError::ArithmeticOverflow`] on `i128` overflow.
pub fn plan_socialized_loss(
    y_deficit: i128,
    winners: &[ProfitableAccount],
    residual_policy: SocializedResidualPolicy,
    next_intent_id: &mut u64,
    sorted_scratch: &mut Vec<ProfitableAccount>,
    intents_out: &mut Vec<LiquidationIntent>,
) -> Result<SocializedLossSummary, LiquidationError> {
    if y_deficit < 0 {
        return Err(LiquidationError::InvalidParameters(
            "socialized loss deficit must be non-negative",
        ));
    }
    if winners.iter().any(|w| w.profit_quanta < 0) {
        return Err(LiquidationError::InvalidParameters(
            "profitable account profit_quanta must be non-negative",
        ));
    }
    if y_deficit == 0 || winners.is_empty() {
        return Ok(SocializedLossSummary {
            y_requested: y_deficit,
            remaining_uncovered: y_deficit,
            ..SocializedLossSummary::default()
        });
    }

    sorted_scratch.clear();
    let mut total_profit = 0_i128;
    for &w in winners {
        if w.profit_quanta > 0 {
            total_profit = total_profit
                .checked_add(w.profit_quanta)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            sorted_scratch.push(w);
        }
    }
    if total_profit == 0 {
        return Ok(SocializedLossSummary {
            y_requested: y_deficit,
            remaining_uncovered: y_deficit,
            ..SocializedLossSummary::default()
        });
    }
    sorted_scratch.sort_unstable_by_key(|a| a.account_id);

    let y_cap = y_deficit.min(total_profit);
    let structural_uncovered = y_deficit - y_cap;
    let mut actual_collected = 0_i128;
    let first_intent_idx = intents_out.len();

    for w in sorted_scratch.iter() {
        let haircut = I256::mul_i128(y_cap, w.profit_quanta)
            .div_round_i128(total_profit, RoundingMode::Floor)?
            .min(w.profit_quanta);
        if haircut > 0 {
            actual_collected = actual_collected
                .checked_add(haircut)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            let intent_id = *next_intent_id;
            *next_intent_id = next_intent_id
                .checked_add(1)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            intents_out.push(LiquidationIntent::ApplySocializedHaircut {
                intent_id,
                account: w.account_id,
                amount: haircut,
                ccp_residual: 0,
            });
        }
    }

    let rounding_residual = y_cap - actual_collected;
    let (ccp_absorbed, remaining_uncovered) = match residual_policy {
        SocializedResidualPolicy::CcpAbsorbs => (rounding_residual, structural_uncovered),
        SocializedResidualPolicy::RemainUncovered => (0, rounding_residual + structural_uncovered),
    };
    if residual_policy == SocializedResidualPolicy::CcpAbsorbs && ccp_absorbed > 0 {
        if let Some(LiquidationIntent::ApplySocializedHaircut { ccp_residual, .. }) =
            intents_out.get_mut(first_intent_idx)
        {
            *ccp_residual = ccp_absorbed;
        } else {
            let intent_id = *next_intent_id;
            *next_intent_id = next_intent_id
                .checked_add(1)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            intents_out.push(LiquidationIntent::CcpSocializedResidual {
                intent_id,
                amount: ccp_absorbed,
            });
        }
    }

    Ok(SocializedLossSummary {
        y_requested: y_deficit,
        actual_collected,
        rounding_residual,
        ccp_absorbed,
        remaining_uncovered,
        intents_emitted: intents_out.len() - first_intent_idx,
    })
}
