use crate::math::{RoundingMode, U256};
use crate::scratch::{LiquidationScratch, RankedCloseCandidate};
use crate::types::{CloseoutOrdering, PositionSnapshot};

pub(super) fn rank_closeout_candidates(
    ordering: CloseoutOrdering,
    scratch: &mut LiquidationScratch,
) {
    scratch.ranked_buf.clear();
    for (idx, pos) in scratch.positions_buf.iter().enumerate() {
        if pos.quantity_lots == 0 {
            continue;
        }
        let sort_key = match ordering {
            CloseoutOrdering::LargestMaintenance | CloseoutOrdering::ProRata => {
                pos.maintenance_margin
            }
            CloseoutOrdering::CashFirst => pos.estimated_cash_release_per_lot,
            CloseoutOrdering::LowestSlippage => -i128::from(pos.estimated_slippage_bps),
            CloseoutOrdering::HighestDeltaRisk => pos.delta_notional.saturating_abs(),
        };
        scratch.ranked_buf.push(RankedCloseCandidate {
            pos_index: idx,
            instrument_id: pos.instrument_id,
            sort_key,
        });
    }
    if ordering == CloseoutOrdering::HighestDeltaRisk {
        scratch.ranked_buf.sort_unstable_by(|a, b| {
            scratch.positions_buf[b.pos_index]
                .delta_notional
                .unsigned_abs()
                .cmp(
                    &scratch.positions_buf[a.pos_index]
                        .delta_notional
                        .unsigned_abs(),
                )
                .then_with(|| a.instrument_id.cmp(&b.instrument_id))
                .then_with(|| a.pos_index.cmp(&b.pos_index))
        });
    } else {
        scratch.ranked_buf.sort_unstable_by(|a, b| {
            b.sort_key
                .cmp(&a.sort_key)
                .then_with(|| a.instrument_id.cmp(&b.instrument_id))
                .then_with(|| a.pos_index.cmp(&b.pos_index))
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn estimate_linear_tiers_min_k(
    pos: &PositionSnapshot,
    exec_price_ticks: u128,
    base_cash: i128,
    base_col: i128,
    cur_target_margin: i128,
    target_rate_num: i128,
    rate_den: i128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    close_cap: u64,
) -> Option<u64> {
    if pos.quantity_lots == 0
        || pos.lot_size == 0
        || pos.contract_num <= 0
        || pos.contract_den <= 0
        || rate_den <= 0
        || target_rate_num < 0
        || taker_fee_den <= 0
        || taker_fee_num < 0
        || close_cap <= 1
    {
        return None;
    }
    let mark_i = i128::try_from(pos.mark_price_ticks).ok()?;
    let exec_i = i128::try_from(exec_price_ticks).ok()?;
    let units_contract = i128::from(pos.lot_size).checked_mul(pos.contract_num)?;
    let price_diff = if pos.quantity_lots > 0 {
        exec_i.checked_sub(mark_i)?
    } else {
        mark_i.checked_sub(exec_i)?
    };

    let margin_gap = cur_target_margin.checked_sub(base_col)?.max(0);
    let mut k_est = 1_u64;

    if margin_gap > 0 {
        let denom_rf = rate_den.checked_mul(taker_fee_den)?;
        let denom_common = pos.contract_den.checked_mul(denom_rf)?;
        let rel_i = mark_i
            .checked_mul(target_rate_num)?
            .checked_mul(taker_fee_den)?;
        let pnl_i = price_diff.checked_mul(denom_rf)?;
        let fee_i = exec_i.checked_mul(taker_fee_num)?.checked_mul(rate_den)?;
        let per_unit_slope = rel_i.checked_add(pnl_i)?.checked_sub(fee_i)?;
        if per_unit_slope <= 0 {
            return None;
        }
        let gap_scaled = U256::mul_u128(margin_gap.unsigned_abs(), denom_common.unsigned_abs());
        let slope_num =
            U256::mul_u128(units_contract.unsigned_abs(), per_unit_slope.unsigned_abs());
        let q = gap_scaled
            .div_round_u256(slope_num, RoundingMode::Up)
            .ok()?;
        let k_margin = if q.hi != 0 {
            close_cap
        } else {
            u64::try_from(q.lo).unwrap_or(close_cap)
        };
        k_est = k_est.max(k_margin);
    }

    if base_cash < 0 {
        let cash_gap = base_cash.saturating_neg().max(0);
        let denom_cash = pos.contract_den.checked_mul(taker_fee_den)?;
        let rel_term = pos.estimated_cash_release_per_lot.checked_mul(denom_cash)?;
        let pnl_fee_unit = price_diff
            .checked_mul(taker_fee_den)?
            .checked_sub(exec_i.checked_mul(taker_fee_num)?)?;
        let cash_slope = rel_term.checked_add(units_contract.checked_mul(pnl_fee_unit)?)?;
        if cash_slope <= 0 {
            return None;
        }
        let gap_scaled = U256::mul_u128(cash_gap.unsigned_abs(), denom_cash.unsigned_abs());
        let q = gap_scaled
            .div_round_u256(U256::from_u128(cash_slope.unsigned_abs()), RoundingMode::Up)
            .ok()?;
        let k_cash = if q.hi != 0 {
            close_cap
        } else {
            u64::try_from(q.lo).unwrap_or(close_cap)
        };
        k_est = k_est.max(k_cash);
    }

    Some(k_est.clamp(1, close_cap))
}
