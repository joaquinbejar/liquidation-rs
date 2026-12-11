//! Socialized loss haircut planning (`floor` per account) and TradFi 4-stage CCP default waterfall (`ADR 0005` §4).

use crate::math::{I256, RoundingMode};
use crate::types::{LiquidationError, LiquidationIntent};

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
/// Returns [`LiquidationError::InvalidParameters`] if any winner has negative profit or `y_deficit < 0`,
/// or [`LiquidationError::ArithmeticOverflow`] on `i128` overflow.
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
        if w.profit_quanta < 0 {
            return Err(LiquidationError::InvalidParameters(
                "profitable account profit_quanta must be non-negative",
            ));
        }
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

/// Stage in the standard TradFi 4-stage CCP default waterfall (`ADR 0005` §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CcpWaterfallStage {
    /// Defaulter initial margin.
    DefaulterIm,
    /// Defaulter default-fund contribution.
    DefaulterDf,
    /// CCP Skin-in-the-Game (`SITG`).
    CcpSitg,
    /// Non-defaulting clearing members' default-fund contributions pro-rata (floored).
    SurvivorsDfProRata,
}

/// Clearing member contribution available in `SurvivorsDfProRata`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SurvivorDfMember {
    /// Clearing member account identifier.
    pub account_id: u64,
    /// Default-fund contribution balance in quote quanta.
    pub contribution_quanta: i128,
}

/// Output result of evaluating the 4-stage TradFi [`evaluate_ccp_waterfall`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CcpWaterfallResult {
    /// Amount absorbed by defaulter's initial margin.
    pub defaulter_im_drawn: i128,
    /// Amount absorbed by defaulter's default-fund contribution.
    pub defaulter_df_drawn: i128,
    /// Amount absorbed by CCP skin-in-the-game.
    pub ccp_sitg_drawn: i128,
    /// Sum of floored survivor default-fund assessments.
    pub survivors_df_drawn: i128,
    /// Uncovered loss remaining after all 4 stages (including any floor remainder).
    pub remaining_uncovered: i128,
}

/// Evaluates `[DefaulterIm, DefaulterDf, CcpSitg, SurvivorsDfProRata]` with floored survivor
/// allocation (`ADR 0005` §4).
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] on negative balances or deficit, or
/// [`LiquidationError::ArithmeticOverflow`] on `i128` overflow.
pub fn evaluate_ccp_waterfall(
    deficit: i128,
    defaulter_im: i128,
    defaulter_df: i128,
    ccp_sitg: i128,
    survivors: &[SurvivorDfMember],
    sorted_survivors_scratch: &mut Vec<SurvivorDfMember>,
    survivor_debits_out: &mut Vec<(u64, i128)>,
) -> Result<CcpWaterfallResult, LiquidationError> {
    if deficit < 0 || defaulter_im < 0 || defaulter_df < 0 || ccp_sitg < 0 {
        return Err(LiquidationError::InvalidParameters(
            "CCP waterfall deficit and tranches must be non-negative",
        ));
    }
    survivor_debits_out.clear();
    let mut rem = deficit;

    let d_im = rem.min(defaulter_im);
    rem -= d_im;
    let d_df = rem.min(defaulter_df);
    rem -= d_df;
    let d_sitg = rem.min(ccp_sitg);
    rem -= d_sitg;

    let mut surv_drawn = 0_i128;
    if rem > 0 && !survivors.is_empty() {
        sorted_survivors_scratch.clear();
        let mut total_df = 0_i128;
        for &m in survivors {
            if m.contribution_quanta < 0 {
                return Err(LiquidationError::InvalidParameters(
                    "survivor default-fund contribution must be non-negative",
                ));
            }
            if m.contribution_quanta > 0 {
                total_df = total_df
                    .checked_add(m.contribution_quanta)
                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                sorted_survivors_scratch.push(m);
            }
        }
        if total_df > 0 {
            sorted_survivors_scratch.sort_unstable_by_key(|m| m.account_id);
            let target = rem.min(total_df);
            for m in sorted_survivors_scratch.iter() {
                let debit = I256::mul_i128(target, m.contribution_quanta)
                    .div_round_i128(total_df, RoundingMode::Floor)?
                    .min(m.contribution_quanta);
                if debit > 0 {
                    surv_drawn = surv_drawn
                        .checked_add(debit)
                        .ok_or(LiquidationError::ArithmeticOverflow)?;
                    survivor_debits_out.push((m.account_id, debit));
                }
            }
            rem -= surv_drawn;
        }
    }

    Ok(CcpWaterfallResult {
        defaulter_im_drawn: d_im,
        defaulter_df_drawn: d_df,
        ccp_sitg_drawn: d_sitg,
        survivors_df_drawn: surv_drawn,
        remaining_uncovered: rem,
    })
}
