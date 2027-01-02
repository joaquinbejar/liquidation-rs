use liquidation_core::math::{I256, RoundingMode};
use liquidation_core::types::LiquidationError;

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
/// Returns [`LiquidationError::InvalidParameters`] on negative balances or deficit, whether or not the
/// stage that uses the balance is reached, or [`LiquidationError::ArithmeticOverflow`] on `i128` overflow.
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
    if survivors.iter().any(|m| m.contribution_quanta < 0) {
        return Err(LiquidationError::InvalidParameters(
            "survivor default-fund contribution must be non-negative",
        ));
    }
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
