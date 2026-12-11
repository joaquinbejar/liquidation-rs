//! Auto-deleveraging (`AdlEngine`) ranking, allocation, and zero-sum CCP settlement (`ADR 0005` §3).

use crate::math::{I256, RoundingMode, U256, mul_div_i128};
use crate::scratch::{AdlRankingKey, LiquidationScratch};
use crate::types::{
    LiquidationError, LiquidationIntent, PlanHeader, PositionSnapshot, position_digest,
};

/// Raw counterparty candidate supplied by the host before `i64` bounds validation (`architecture.md` §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CounterpartyCandidate {
    /// Participant account identifier.
    pub account_id: u64,
    /// Signed position in lots on the deleveraged instrument (must be opposite sign to bankrupt account).
    pub position_lots: i64,
    /// Absolute mark notional value of the position in quote quanta (`N`).
    pub mark_value_quanta: i128,
    /// Signed cost basis in quote quanta (`basis`).
    pub basis_quanta: i128,
    /// Signed unrealized PnL in quote quanta (`u`).
    pub upnl_quanta: i128,
    /// Account collateral in quote quanta (`k`).
    pub collateral_quanta: i128,
    /// Total account equity in quote quanta.
    pub equity_quanta: i128,
    /// Maintenance margin requirement in quote quanta.
    pub margin_quanta: i128,
    /// Whether this counterparty is currently in liquidation (`last_resort`, ranked after healthy holders).
    pub in_liquidation: bool,
    /// Counterparty's own shortfall `X > 0` snapshotted **as the ADL step starts** (closes at mark when `> 0`).
    pub shortfall_x_quanta: i128,
}

/// Validated candidate holding `i64`-checked `(u, b, n, k)` ranking factors snapshotted as the ADL step starts.
///
/// Constructing this upfront catches any `i64` overflow before sorting so [`AdlRankingPolicy::cmp_priority`]
/// is infallible and compatible with `slice::sort_by` (`Claude L2-3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ValidatedAdlCandidate {
    /// Original host candidate fields.
    pub raw: CounterpartyCandidate,
    /// Signed uPnL factor (`i64`).
    pub u: i64,
    /// Clamped basis magnitude denominator `max(|basis|, 1)` (`i64`).
    pub b: i64,
    /// Clamped mark notional magnitude `max(|notional|, 1)` (`i64`).
    pub n: i64,
    /// Clamped collateral factor `max(collateral, 1)` (`i64`).
    pub k: i64,
}

impl ValidatedAdlCandidate {
    /// Validates `(u, b, n, k)` `i64` bounds upfront before sorting.
    ///
    /// # Errors
    /// Returns [`LiquidationError::ArithmeticOverflow`] if any ranking factor exceeds `i64` range
    /// (ECON 2.2 rule 5).
    pub fn try_from_candidate(c: CounterpartyCandidate) -> Result<Self, LiquidationError> {
        let u = i64::try_from(c.upnl_quanta).map_err(|_| LiquidationError::ArithmeticOverflow)?;
        let b = i64::try_from(c.basis_quanta.unsigned_abs().max(1))
            .map_err(|_| LiquidationError::ArithmeticOverflow)?;
        let n = i64::try_from(c.mark_value_quanta.unsigned_abs().max(1))
            .map_err(|_| LiquidationError::ArithmeticOverflow)?;
        let k = i64::try_from(c.collateral_quanta.max(1))
            .map_err(|_| LiquidationError::ArithmeticOverflow)?;
        Ok(Self { raw: c, u, b, n, k })
    }
}

/// Pure, infallible strict total ordering policy for ranking ADL counterparties.
pub trait AdlRankingPolicy {
    /// Lower [`core::cmp::Ordering::Less`] is deleveraged first.
    ///
    /// Implementations MUST partition `in_liquidation` after healthy counterparties and MUST
    /// tie-break deterministically by `a.raw.account_id.cmp(&b.raw.account_id)`.
    fn cmp_priority(
        &self,
        a: &ValidatedAdlCandidate,
        b: &ValidatedAdlCandidate,
    ) -> core::cmp::Ordering;

    /// Returns `true` when this ranking policy matches [`Adr0014Ranking`] and can rank using
    /// precomputed [`AdlRankingKey`]s directly.
    #[inline]
    fn uses_adr0014_keys(&self) -> bool {
        false
    }
}

/// Exact Xynthex ADR 0014 §5 ADL ranking rule (`last_resort` partition, `u > 0` first, exact `I256`
/// 4-factor cross-multiplication, `account_id` ascending).
#[derive(Debug, Clone, Copy, Default)]
pub struct Adr0014Ranking;

impl AdlRankingPolicy for Adr0014Ranking {
    #[inline]
    fn uses_adr0014_keys(&self) -> bool {
        true
    }

    #[inline]
    fn cmp_priority(
        &self,
        a: &ValidatedAdlCandidate,
        b: &ValidatedAdlCandidate,
    ) -> core::cmp::Ordering {
        let tier_and_group = a
            .raw
            .in_liquidation
            .cmp(&b.raw.in_liquidation)
            .then_with(|| (b.u > 0).cmp(&(a.u > 0)));
        if tier_and_group != core::cmp::Ordering::Equal {
            return tier_and_group;
        }
        // Within the same (last_resort, u > 0) group, compare exact scores via I256 cross-mul.
        let (num_a, den_a, num_b, den_b) = if a.u > 0 {
            (
                i128::from(a.u) * i128::from(a.n),
                i128::from(a.b) * i128::from(a.k),
                i128::from(b.u) * i128::from(b.n),
                i128::from(b.b) * i128::from(b.k),
            )
        } else {
            (
                i128::from(a.u) * i128::from(a.k),
                i128::from(a.b) * i128::from(a.n),
                i128::from(b.u) * i128::from(b.k),
                i128::from(b.b) * i128::from(b.n),
            )
        };
        if let (Some(lhs128), Some(rhs128)) = (num_a.checked_mul(den_b), num_b.checked_mul(den_a)) {
            return rhs128
                .cmp(&lhs128)
                .then_with(|| a.raw.account_id.cmp(&b.raw.account_id));
        }
        let lhs = I256::mul_i128(num_a, den_b);
        let rhs = I256::mul_i128(num_b, den_a);
        // Descending score: compare rhs against lhs.
        rhs.cmp(&lhs)
            .then_with(|| a.raw.account_id.cmp(&b.raw.account_id))
    }
}

/// Resolution policy for small leftover rounding quanta (`Y' - sum(applied_shift_k)`) under
/// [`AdlPolicy::GenericProRata`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LeftoverQuantaPolicy {
    /// Leftover stays uncovered in `remaining_uncovered`.
    #[default]
    RemainUncovered,
    /// CCP absorbs the leftover quanta into `ccp_rounding_residual`.
    CcpAbsorbs,
    /// Distributes 1 quantum at a time by largest integer remainder (tie-break `account_id` ascending)
    /// within per-counterparty shift caps.
    LargestRemainderByAccountId,
}

/// ADL allocation and cash-flow computation policy (ADR 0005 §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AdlPolicy {
    /// Exact Xynthex ADR 0014 §5 parity: validates `0 <= max_shift < 1`, applies `N / N_all`,
    /// single `I256` division per flow, bankrupt `Up` vs counterparty `HalfToEven`, `CcpAdlTopUp`
    /// when `Y' == Y`, and separates `theoretical_unallocated` (`Y - Y'`) from `expected_confirmed_residual`.
    Adr0014 {
        /// Maximum shift numerator (`0 <= num < den`).
        max_shift_num: i128,
        /// Maximum shift denominator (`> 0`).
        max_shift_den: i128,
    },
    /// Generic pro-rata shift allocator tracking exact per-counterparty rounded flows and explicit
    /// leftover quantum redistribution (allows `max_shift >= 1` with option zero-clamp).
    GenericProRata {
        /// Maximum shift numerator (`>= 0`).
        max_shift_num: i128,
        /// Maximum shift denominator (`> 0`).
        max_shift_den: i128,
        /// Leftover rounding quanta policy.
        leftover_policy: LeftoverQuantaPolicy,
    },
}

/// Per-instrument ADL input bundle supplied for the bankrupt account.
#[derive(Debug, Clone, Copy)]
pub struct AdlInstrumentInput<'a> {
    /// Instrument identifier.
    pub instrument_id: u64,
    /// Signed bankrupt position in lots (`> 0` long, `< 0` short).
    pub bankrupt_qty_lots: i64,
    /// Settlement/mark price in ticks.
    pub mark_price_ticks: u128,
    /// Lot step (`>= 1`).
    pub lot_size: u64,
    /// Contract multiplier numerator (`>= 1`).
    pub contract_num: i128,
    /// Contract multiplier denominator (`>= 1`).
    pub contract_den: i128,
    /// Whether this instrument is an option or everlasting option (subject to `>= 0` clamp in `GenericProRata`).
    pub is_option: bool,
    /// Eligible opposite-side counterparty candidates snapshotted as the ADL step starts.
    pub candidates: &'a [CounterpartyCandidate],
}

/// Scratch-stored matched close pair awaiting shifted/mark flow calculation once `N` and `N_all` are known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannedAdlMatch {
    /// Instrument identifier.
    pub instrument_id: u64,
    /// Bankrupt close sign (`+1` if bankrupt is long / sells to close, `-1` if short / buys to close).
    pub sign: i128,
    /// Selected counterparty account id.
    pub counterparty: u64,
    /// Closed lots (`>= 1`).
    pub qty_lots: u64,
    /// Exact numerator `A = qty_lots * lot_size * contract_num * mark_price_ticks`.
    pub value_num: U256,
    /// Exact denominator `D = contract_den`.
    pub value_den: u128,
    /// Rounded mark value of these lots (`round_half_even(A / D)`).
    pub mark_value_quanta: i128,
    /// `true` iff `counterparty.shortfall_x_quanta > 0` as the step starts.
    pub at_mark: bool,
    /// Whether the closed instrument is an option (`GenericProRata` clamp applies).
    pub is_option: bool,
    /// Remainder metadata for `LargestRemainderByAccountId` in `GenericProRata`.
    pub rem_for_distribution: i128,
    /// Applied shift in quanta for `GenericProRata`.
    pub applied_shift: i128,
    /// Max allowed shift cap in quanta for this close under `GenericProRata`.
    pub shift_cap: i128,
}

/// Output metrics emitted alongside ADL intents (`ADR 0005`, `Codex #4`, `Claude L2-2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AdlRecord {
    /// Requested ADL shift amount `Y = max(0, shortfall_x - insurance_budget)`.
    pub y_requested: i128,
    /// Bankrupt-proportioned shift target `floor(Y * N / N_all)`.
    pub y_s: i128,
    /// Capped shift target `min(Y_s, floor(max_shift * N))`.
    pub y_prime: i128,
    /// Total mark notional closed across all counterparties in quanta (`N_all`).
    pub n_all: i128,
    /// Non-bankrupt mark notional closed in quanta (`N`).
    pub n_shifted: i128,
    /// Canonical ADR 0014 §5 integer difference `Y - Y'` preserved for tape parity.
    pub theoretical_unallocated: i128,
    /// Post-ADL shortfall implied by the actual rounded bankrupt-side cash flows (reconciled
    /// post-execution against confirmed ledger `debt = max(0, -e_confirmed)`).
    pub expected_confirmed_residual: i128,
    /// Actual total shift assigned across counterparty flows.
    pub actual_assigned: i128,
    /// `Y - actual_assigned` uncovered by ADL (excluding CCP absorption).
    pub remaining_uncovered: i128,
    /// Net CCP rounding residual (`sum(-(own + other)) - ccp_top_up`) maintaining exact zero sum.
    pub ccp_rounding_residual: i128,
    /// Emitted `CcpAdlTopUp` amount when `Y' == Y` and rounding left `L` short (`0` otherwise).
    pub ccp_top_up: i128,
    /// Populated ONLY under [`AdlPolicy::GenericProRata`] (`None` under [`AdlPolicy::Adr0014`]).
    pub max_shift_clamped: Option<bool>,
}

/// Confirmed-ledger ADL execution plan returned by [`plan_adl_with_scratch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AdlPlan {
    /// Preconditions (`expected_confirmed_seq`) and deterministic digest header.
    pub header: PlanHeader,
    /// Accounting & reconciliation metrics.
    pub record: AdlRecord,
    /// Count of intents appended into [`LiquidationScratch::intents_buf`].
    pub intents_count: usize,
}

/// Plans zero-allocation atomic ADL intents for `bankrupt_account` across `instruments` from a
/// confirmed post-closeout ledger snapshot (`ADR 0005` §3).
///
/// Counterparty `shortfall_x_quanta > 0` and `(u, b, n, k)` are snapshotted strictly **as the step
/// starts**; any `i64` ranking overflow returns [`LiquidationError::ArithmeticOverflow`] upfront before sorting.
///
/// # Errors
/// Returns [`LiquidationError::InvalidParameters`] on invalid `AdlPolicy` (e.g., `max_shift >= 1` under
/// `Adr0014`) or instrument params, [`LiquidationError::ArithmeticOverflow`] on `i64`/`i128` overflow.
#[allow(clippy::too_many_arguments)]
pub fn plan_adl_with_scratch<R: AdlRankingPolicy + ?Sized>(
    plan_id: u64,
    bankrupt_account: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    positions_for_digest: &[PositionSnapshot],
    y_requested: i128,
    instruments: &[AdlInstrumentInput<'_>],
    policy: AdlPolicy,
    ranking: &R,
    scratch: &mut LiquidationScratch,
) -> Result<AdlPlan, LiquidationError> {
    validate_adl_policy(policy)?;
    let y_req = y_requested.max(0);

    scratch.adl_candidates.clear();
    scratch.adl_order_buf.clear();
    scratch.adl_keys_buf.clear();
    scratch.adl_matches_buf.clear();
    scratch.intents_buf.clear();

    let header = PlanHeader {
        plan_id,
        account_id: bankrupt_account,
        expected_confirmed_seq: confirmed_seq,
        expected_open_orders: open_orders_count,
        expected_position_digest: position_digest(positions_for_digest),
    };

    let mut n_all = 0_i128;
    let mut n_shifted = 0_i128;

    // Pass 1: Match bankrupt positions against ranked opposite-side counterparties per instrument.
    for instr in instruments {
        if instr.contract_num <= 0 || instr.contract_den <= 0 || instr.lot_size == 0 {
            return Err(LiquidationError::InvalidParameters(
                "ADL instrument lot_size and contract multiplier must be positive",
            ));
        }
        if instr.bankrupt_qty_lots == 0 {
            continue;
        }
        let s_i: i128 = if instr.bankrupt_qty_lots > 0 { 1 } else { -1 };
        let mut remaining_lots = instr.bankrupt_qty_lots.unsigned_abs();

        if ranking.uses_adr0014_keys()
            && let Ok(_max_idx) = u32::try_from(instr.candidates.len())
        {
            scratch.adl_keys_buf.clear();
            for (orig_idx, &c) in instr.candidates.iter().enumerate() {
                if is_eligible_counterparty(instr.bankrupt_qty_lots, bankrupt_account, c) {
                    scratch
                        .adl_keys_buf
                        .push(build_adr0014_key(c, orig_idx as u32)?);
                }
            }
            if remaining_lots > 0 {
                select_in_geometric_chunks(&mut scratch.adl_keys_buf, cmp_adr0014_key, |key| {
                    let cand = instr.candidates[key.cand_idx as usize];
                    append_adl_match(
                        instr,
                        s_i,
                        cand,
                        &mut remaining_lots,
                        &mut n_all,
                        &mut n_shifted,
                        &mut scratch.adl_matches_buf,
                    )?;
                    Ok(remaining_lots > 0)
                })?;
            }
        } else {
            // Generic ranking policy fallback: snapshot ValidatedAdlCandidates and select over
            // compact 8-byte indices with geometric chunk doubling.
            scratch.adl_candidates.clear();
            scratch.adl_order_buf.clear();
            for &c in instr.candidates {
                if is_eligible_counterparty(instr.bankrupt_qty_lots, bankrupt_account, c) {
                    let ord_idx = scratch.adl_candidates.len();
                    scratch
                        .adl_candidates
                        .push(ValidatedAdlCandidate::try_from_candidate(c)?);
                    scratch.adl_order_buf.push(ord_idx);
                }
            }
            if remaining_lots > 0 {
                let cands = scratch.adl_candidates.as_slice();
                let matches_buf = &mut scratch.adl_matches_buf;
                select_in_geometric_chunks(
                    &mut scratch.adl_order_buf,
                    |&ia, &ib| ranking.cmp_priority(&cands[ia], &cands[ib]),
                    |&cand_idx| {
                        let cand = cands[cand_idx].raw;
                        append_adl_match(
                            instr,
                            s_i,
                            cand,
                            &mut remaining_lots,
                            &mut n_all,
                            &mut n_shifted,
                            matches_buf,
                        )?;
                        Ok(remaining_lots > 0)
                    },
                )?;
            }
        }
    }

    match policy {
        AdlPolicy::Adr0014 {
            max_shift_num,
            max_shift_den,
        } => execute_adr0014(
            header,
            bankrupt_account,
            y_req,
            n_all,
            n_shifted,
            max_shift_num,
            max_shift_den,
            scratch,
        ),
        AdlPolicy::GenericProRata {
            max_shift_num,
            max_shift_den,
            leftover_policy,
        } => execute_generic_prorata(
            header,
            bankrupt_account,
            y_req,
            n_all,
            n_shifted,
            max_shift_num,
            max_shift_den,
            leftover_policy,
            scratch,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_adr0014(
    header: PlanHeader,
    bankrupt_account: u64,
    y_req: i128,
    n_all: i128,
    n_shifted: i128,
    max_shift_num: i128,
    max_shift_den: i128,
    scratch: &mut LiquidationScratch,
) -> Result<AdlPlan, LiquidationError> {
    let (y_s, y_prime) = if n_shifted > 0 && n_all > 0 {
        let ys = mul_div_i128(y_req, n_shifted, n_all, RoundingMode::Floor)?;
        let cap = mul_div_i128(n_shifted, max_shift_num, max_shift_den, RoundingMode::Floor)?;
        (ys, ys.min(cap))
    } else {
        (0, 0)
    };

    let mut next_intent_id = 1_u64;
    let mut own_shift_gain_total = 0_i128;
    let mut counterparty_shift_paid_total = 0_i128;
    let mut ccp_rounding_residual = 0_i128;

    for m_idx in 0..scratch.adl_matches_buf.len() {
        let m = scratch.adl_matches_buf[m_idx];
        let (own, other) = if m.at_mark || n_shifted == 0 {
            let den = U256::from_u128(m.value_den);
            let (q, r) = m.value_num.div_rem_u256(den)?;
            let own = I256::round_quotient_parts(m.sign < 0, q, r, den, RoundingMode::Up)?;
            let other =
                I256::round_quotient_parts(m.sign > 0, q, r, den, RoundingMode::HalfToEven)?;
            (own, other)
        } else {
            // Single quotient+remainder per close: A * (N + s_i * Y') / (D * N).
            // Since 0 <= max_shift < 1, 0 < Y' < N so (N + s_i * Y') > 0 strictly.
            let shift_factor = n_shifted
                .checked_add(
                    m.sign
                        .checked_mul(y_prime)
                        .ok_or(LiquidationError::ArithmeticOverflow)?,
                )
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            if m.value_den == 1
                && m.value_num.hi == 0
                && let (Ok(v64), Ok(s64), Ok(n64)) = (
                    u64::try_from(m.value_num.lo),
                    u64::try_from(shift_factor),
                    u64::try_from(n_shifted),
                )
                && let Some(prod64) = v64.checked_mul(s64)
            {
                let q = U256::from_u128(u128::from(prod64 / n64));
                let r = U256::from_u128(u128::from(prod64 % n64));
                let den = U256::from_u128(u128::from(n64));
                let own = I256::round_quotient_parts(m.sign < 0, q, r, den, RoundingMode::Up)?;
                let other =
                    I256::round_quotient_parts(m.sign > 0, q, r, den, RoundingMode::HalfToEven)?;
                (own, other)
            } else {
                let mag = m
                    .value_num
                    .mul_u256_u128(shift_factor as u128)
                    .ok_or(LiquidationError::ArithmeticOverflow)?;
                let den = U256::mul_u128(m.value_den, n_shifted as u128);
                let (q, r) = mag.div_rem_u256(den)?;
                let own = I256::round_quotient_parts(m.sign < 0, q, r, den, RoundingMode::Up)?;
                let other =
                    I256::round_quotient_parts(m.sign > 0, q, r, den, RoundingMode::HalfToEven)?;
                (own, other)
            }
        };

        // Mark cash flow for bankrupt is `m.sign * m.mark_value_quanta`.
        let mark_cash = m
            .sign
            .checked_mul(m.mark_value_quanta)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        let own_gain = own
            .checked_sub(mark_cash)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        own_shift_gain_total = own_shift_gain_total
            .checked_add(own_gain)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        if !m.at_mark {
            // Counterparty shifted contribution toward bankrupt's deficit: -(other + mark_cash).
            let cp_shift = (-mark_cash)
                .checked_sub(other)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            counterparty_shift_paid_total = counterparty_shift_paid_total
                .checked_add(cp_shift)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
        }

        let flow_ccp = -(own
            .checked_add(other)
            .ok_or(LiquidationError::ArithmeticOverflow)?);
        ccp_rounding_residual = ccp_rounding_residual
            .checked_add(flow_ccp)
            .ok_or(LiquidationError::ArithmeticOverflow)?;

        scratch
            .intents_buf
            .push(LiquidationIntent::ExecuteAdlClose {
                intent_id: next_intent_id,
                bankrupt_account,
                counterparty: m.counterparty,
                instrument_id: m.instrument_id,
                qty_lots: m.qty_lots,
                bankrupt_cash_quanta: own,
                counterparty_cash_quanta: other,
                at_mark: m.at_mark,
            });
        next_intent_id += 1;
    }

    let theoretical_unallocated = y_req - y_prime;
    let mut expected_confirmed_residual = (y_req - own_shift_gain_total).max(0);
    let mut ccp_top_up = 0_i128;

    if y_prime == y_req && expected_confirmed_residual > 0 && !scratch.adl_matches_buf.is_empty() {
        ccp_top_up = expected_confirmed_residual;
        expected_confirmed_residual = 0;
        ccp_rounding_residual = ccp_rounding_residual
            .checked_sub(ccp_top_up)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        scratch.intents_buf.push(LiquidationIntent::CcpAdlTopUp {
            intent_id: next_intent_id,
            bankrupt_account,
            amount: ccp_top_up,
        });
    }

    let record = AdlRecord {
        y_requested: y_req,
        y_s,
        y_prime,
        n_all,
        n_shifted,
        theoretical_unallocated,
        expected_confirmed_residual,
        actual_assigned: counterparty_shift_paid_total,
        remaining_uncovered: expected_confirmed_residual,
        ccp_rounding_residual,
        ccp_top_up,
        max_shift_clamped: None,
    };
    Ok(AdlPlan {
        header,
        record,
        intents_count: scratch.intents_buf.len(),
    })
}

#[allow(clippy::too_many_arguments)]
fn execute_generic_prorata(
    header: PlanHeader,
    bankrupt_account: u64,
    y_req: i128,
    n_all: i128,
    n_shifted: i128,
    max_shift_num: i128,
    max_shift_den: i128,
    leftover_policy: LeftoverQuantaPolicy,
    scratch: &mut LiquidationScratch,
) -> Result<AdlPlan, LiquidationError> {
    let (y_s, y_prime) = if n_shifted > 0 && n_all > 0 {
        let ys = mul_div_i128(y_req, n_shifted, n_all, RoundingMode::Floor)?;
        let cap = mul_div_i128(n_shifted, max_shift_num, max_shift_den, RoundingMode::Floor)?;
        (ys, ys.min(cap))
    } else {
        (0, 0)
    };

    let mut assigned = 0_i128;
    if n_shifted > 0 && y_prime > 0 {
        let n_shifted_u128 = n_shifted as u128;
        let y_prime_u128 = y_prime as u128;
        for m in &mut scratch.adl_matches_buf {
            if m.at_mark {
                continue;
            }
            let cap = mul_div_i128(
                m.mark_value_quanta,
                max_shift_num,
                max_shift_den,
                RoundingMode::Floor,
            )?;
            let prod = U256::mul_u128(y_prime_u128, m.mark_value_quanta as u128);
            let (q_u256, rem_u128) = prod.div_rem_u128(n_shifted_u128)?;
            if q_u256.hi != 0 {
                return Err(LiquidationError::ArithmeticOverflow);
            }
            let floor_share =
                i128::try_from(q_u256.lo).map_err(|_| LiquidationError::ArithmeticOverflow)?;
            let applied = floor_share.min(cap);
            let rem = i128::try_from(rem_u128).map_err(|_| LiquidationError::ArithmeticOverflow)?;
            m.applied_shift = applied;
            m.shift_cap = cap;
            m.rem_for_distribution = rem;
            assigned = assigned
                .checked_add(applied)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
        }
    }

    let mut leftover = (y_prime - assigned).max(0);
    let mut ccp_absorb = 0_i128;

    match leftover_policy {
        LeftoverQuantaPolicy::RemainUncovered => {}
        LeftoverQuantaPolicy::CcpAbsorbs => {
            ccp_absorb = leftover;
        }
        LeftoverQuantaPolicy::LargestRemainderByAccountId if leftover > 0 => {
            // Collect non-bankrupt match indices in scratch.ranked_buf temporarily to rank by
            // (rem_for_distribution DESC, counterparty ASC) with zero allocations.
            scratch.ranked_buf.clear();
            for (idx, m) in scratch.adl_matches_buf.iter().enumerate() {
                if !m.at_mark && m.applied_shift < m.shift_cap {
                    scratch
                        .ranked_buf
                        .push(crate::scratch::RankedCloseCandidate {
                            pos_index: idx,
                            instrument_id: m.counterparty,
                            sort_key: m.rem_for_distribution,
                        });
                }
            }
            scratch.ranked_buf.sort_unstable_by(|a, b| {
                b.sort_key
                    .cmp(&a.sort_key)
                    .then_with(|| a.instrument_id.cmp(&b.instrument_id))
            });
            for cand in &scratch.ranked_buf {
                if leftover == 0 {
                    break;
                }
                let m = &mut scratch.adl_matches_buf[cand.pos_index];
                m.applied_shift += 1;
                leftover -= 1;
            }
        }
        LeftoverQuantaPolicy::LargestRemainderByAccountId => {}
    }

    let mut clamped_any = false;
    let mut next_intent_id = 1_u64;
    let mut match_assigned = 0_i128;
    let mut ccp_residual = 0_i128;

    for m in &mut scratch.adl_matches_buf {
        let base = m
            .sign
            .checked_mul(m.mark_value_quanta)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        let shift = if m.at_mark { 0 } else { m.applied_shift };
        let mut own = base
            .checked_add(shift)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        let mut other = -own;
        if m.is_option && ((m.sign > 0 && own < 0) || (m.sign < 0 && own > 0)) {
            own = 0;
            other = 0;
            clamped_any = true;
        }
        let delivered_shift = own
            .checked_sub(base)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        m.applied_shift = delivered_shift;
        match_assigned = match_assigned
            .checked_add(delivered_shift)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        ccp_residual = ccp_residual
            .checked_sub(
                own.checked_add(other)
                    .ok_or(LiquidationError::ArithmeticOverflow)?,
            )
            .ok_or(LiquidationError::ArithmeticOverflow)?;

        scratch
            .intents_buf
            .push(LiquidationIntent::ExecuteAdlClose {
                intent_id: next_intent_id,
                bankrupt_account,
                counterparty: m.counterparty,
                instrument_id: m.instrument_id,
                qty_lots: m.qty_lots,
                bankrupt_cash_quanta: own,
                counterparty_cash_quanta: other,
                at_mark: m.at_mark,
            });
        next_intent_id += 1;
    }

    let mut ccp_top_up = 0_i128;
    if ccp_absorb > 0 {
        ccp_top_up = ccp_absorb;
        ccp_residual = ccp_residual
            .checked_sub(ccp_top_up)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
        scratch.intents_buf.push(LiquidationIntent::CcpAdlTopUp {
            intent_id: next_intent_id,
            bankrupt_account,
            amount: ccp_top_up,
        });
    }

    let actual_assigned = match_assigned
        .checked_add(ccp_top_up)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let remaining_uncovered = (y_req - actual_assigned).max(0);
    let expected_confirmed_residual = (y_req - actual_assigned).max(0);
    let record = AdlRecord {
        y_requested: y_req,
        y_s,
        y_prime,
        n_all,
        n_shifted,
        theoretical_unallocated: y_req - y_prime,
        expected_confirmed_residual,
        actual_assigned,
        remaining_uncovered,
        ccp_rounding_residual: ccp_residual,
        ccp_top_up,
        max_shift_clamped: Some(clamped_any),
    };
    Ok(AdlPlan {
        header,
        record,
        intents_count: scratch.intents_buf.len(),
    })
}

const fn validate_adl_policy(policy: AdlPolicy) -> Result<(), LiquidationError> {
    match policy {
        AdlPolicy::Adr0014 {
            max_shift_num,
            max_shift_den,
        } => {
            if max_shift_den <= 0 || max_shift_num < 0 || max_shift_num >= max_shift_den {
                return Err(LiquidationError::InvalidParameters(
                    "Adr0014 requires 0 <= max_shift < 1",
                ));
            }
            Ok(())
        }
        AdlPolicy::GenericProRata {
            max_shift_num,
            max_shift_den,
            ..
        } => {
            if max_shift_den <= 0 || max_shift_num < 0 {
                return Err(LiquidationError::InvalidParameters(
                    "GenericProRata max_shift must be non-negative with positive denominator",
                ));
            }
            Ok(())
        }
    }
}

#[inline]
const fn is_eligible_counterparty(
    bankrupt_qty_lots: i64,
    bankrupt_account: u64,
    c: CounterpartyCandidate,
) -> bool {
    let opposite = (bankrupt_qty_lots > 0 && c.position_lots < 0)
        || (bankrupt_qty_lots < 0 && c.position_lots > 0);
    opposite && c.account_id != bankrupt_account
}

#[inline]
fn build_adr0014_key(
    c: CounterpartyCandidate,
    cand_idx: u32,
) -> Result<AdlRankingKey, LiquidationError> {
    let v = ValidatedAdlCandidate::try_from_candidate(c)?;
    let pos = v.u > 0;
    let (num, den) = if pos {
        (
            i128::from(v.u) * i128::from(v.n),
            i128::from(v.b) * i128::from(v.k),
        )
    } else {
        (
            i128::from(v.u) * i128::from(v.k),
            i128::from(v.b) * i128::from(v.n),
        )
    };
    Ok(AdlRankingKey {
        tier: (u8::from(v.raw.in_liquidation) << 1) | u8::from(!pos),
        num,
        den,
        account_id: v.raw.account_id,
        cand_idx,
    })
}

#[inline]
fn cmp_adr0014_key(a: &AdlRankingKey, b: &AdlRankingKey) -> core::cmp::Ordering {
    if a.tier != b.tier {
        return a.tier.cmp(&b.tier);
    }
    if let (Some(lhs128), Some(rhs128)) = (a.num.checked_mul(b.den), b.num.checked_mul(a.den)) {
        return rhs128
            .cmp(&lhs128)
            .then_with(|| a.account_id.cmp(&b.account_id));
    }
    let lhs = I256::mul_i128(a.num, b.den);
    let rhs = I256::mul_i128(b.num, a.den);
    rhs.cmp(&lhs).then_with(|| a.account_id.cmp(&b.account_id))
}

fn select_in_geometric_chunks<T, F, G>(
    items: &mut [T],
    mut cmp: F,
    mut on_item: G,
) -> Result<(), LiquidationError>
where
    F: FnMut(&T, &T) -> core::cmp::Ordering,
    G: FnMut(&T) -> Result<bool, LiquidationError>,
{
    let total = items.len();
    let mut cursor = 0_usize;
    let mut chunk = 64_usize;
    while cursor < total {
        let rem = total - cursor;
        let slice = &mut items[cursor..];
        if chunk >= rem / 2 {
            slice.sort_unstable_by(&mut cmp);
            for item in slice.iter() {
                if !on_item(item)? {
                    return Ok(());
                }
            }
            return Ok(());
        }
        slice.select_nth_unstable_by(chunk - 1, &mut cmp);
        slice[..chunk].sort_unstable_by(&mut cmp);
        for item in &slice[..chunk] {
            if !on_item(item)? {
                return Ok(());
            }
        }
        cursor += chunk;
        chunk = chunk.saturating_mul(2);
    }
    Ok(())
}

fn append_adl_match(
    instr: &AdlInstrumentInput<'_>,
    sign: i128,
    cand: CounterpartyCandidate,
    remaining_lots: &mut u64,
    n_all: &mut i128,
    n_shifted: &mut i128,
    matches_buf: &mut Vec<PlannedAdlMatch>,
) -> Result<(), LiquidationError> {
    let close_lots = (*remaining_lots).min(cand.position_lots.unsigned_abs());
    if close_lots == 0 {
        return Ok(());
    }
    *remaining_lots -= close_lots;

    let units = u128::from(close_lots)
        .checked_mul(u128::from(instr.lot_size))
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let scaled_units = U256::mul_u128(units, instr.contract_num as u128);
    let value_num = scaled_units
        .mul_u256_u128(instr.mark_price_ticks)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    let value_den = instr.contract_den as u128;
    let mv = if value_den == 1 && value_num.hi == 0 {
        i128::try_from(value_num.lo).map_err(|_| LiquidationError::ArithmeticOverflow)?
    } else {
        I256::from_parts(false, value_num)
            .div_round_i128(instr.contract_den, RoundingMode::HalfToEven)?
    };

    // Counterparty bankruptcy (`shortfall_x_quanta > 0`) snapshotted as the step starts.
    let at_mark = cand.shortfall_x_quanta > 0;
    *n_all = n_all
        .checked_add(mv)
        .ok_or(LiquidationError::ArithmeticOverflow)?;
    if !at_mark {
        *n_shifted = n_shifted
            .checked_add(mv)
            .ok_or(LiquidationError::ArithmeticOverflow)?;
    }

    matches_buf.push(PlannedAdlMatch {
        instrument_id: instr.instrument_id,
        sign,
        counterparty: cand.account_id,
        qty_lots: close_lots,
        value_num,
        value_den,
        mark_value_quanta: mv,
        at_mark,
        is_option: instr.is_option,
        rem_for_distribution: 0,
        applied_shift: 0,
        shift_cap: 0,
    });
    Ok(())
}
