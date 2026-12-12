use crate::math::{RoundingMode, U256};
use crate::scratch::{EuclidBlockState, EuclidModFrame, EuclidQueryEntry};
use crate::traits::{MarginModel, MonotonicityQuery, PredicateContext};
use crate::types::{AccountSnapshot, CloseoutTarget, LiquidationError, PositionSnapshot};

use super::{
    BandSearchOutcome, CloseoutConfig, SingleLevelEval, eval_single_level_k_counted,
    fill_deltas_with_fee,
};
use crate::scratch::LiquidationScratch;

#[inline]
fn ceil_mul_div_u64_opt(a: u128, b: u128, d: u128, cap: u64) -> Option<u64> {
    if d == 0 {
        return None;
    }
    if a == 0 || b == 0 {
        return Some(0);
    }
    let prod = U256::mul_u128(a, b);
    let Ok((q, r)) = prod.div_rem_u128(d) else {
        return None;
    };
    let q_ceil = if r > 0 { q.checked_add(U256::ONE)? } else { q };
    if q_ceil.hi != 0 {
        return None;
    }
    let k = u64::try_from(q_ceil.lo).ok()?;
    (k <= cap).then_some(k)
}

#[inline]
fn floor_mul_div_u64_cap(a: u128, b: u128, d: u128, cap: u64) -> u64 {
    if a == 0 || b == 0 || d == 0 {
        return 0;
    }
    let prod = U256::mul_u128(a, b);
    let Ok((q, _)) = prod.div_rem_u128(d) else {
        return 0;
    };
    if q.hi != 0 {
        cap
    } else {
        u64::try_from(q.lo).map_or(cap, |v| v.min(cap))
    }
}

struct AffineLegInterval {
    lo: u64,
    upper: u64,
    guar: Option<(u64, u64)>,
}

#[inline]
fn affine_leg_interval(
    val0: i128,
    req: i128,
    slope_num: i128,
    slope_den: u128,
    slack_quanta: i128,
    close_cap: u64,
) -> Option<AffineLegInterval> {
    if close_cap == 0 || slope_den == 0 {
        return None;
    }
    let gap = if req > val0 { req.abs_diff(val0) } else { 0 };
    let surplus = if val0 >= req { val0.abs_diff(req) } else { 0 };
    let slack_u = u128::try_from(slack_quanta.max(0)).unwrap_or(0);

    if slope_num > 0 {
        let sn = slope_num as u128;
        let lo = if val0 >= req || gap <= slack_u {
            1_u64
        } else {
            ceil_mul_div_u64_opt(gap - slack_u, slope_den, sn, close_cap)?.max(1)
        };
        let guar = if val0 >= req && surplus >= slack_u {
            Some((1_u64, close_cap))
        } else {
            let rhs = if val0 >= req {
                Some(slack_u - surplus)
            } else {
                gap.checked_add(slack_u)
            };
            rhs.and_then(|r| ceil_mul_div_u64_opt(r, slope_den, sn, close_cap))
                .map(|k| (k.max(1), close_cap))
        };
        Some(AffineLegInterval {
            lo,
            upper: close_cap,
            guar,
        })
    } else if slope_num == 0 {
        if val0 < req && gap > slack_u {
            return None;
        }
        let guar = (val0 >= req && surplus >= slack_u).then_some((1_u64, close_cap));
        Some(AffineLegInterval {
            lo: 1_u64,
            upper: close_cap,
            guar,
        })
    } else {
        let sn = slope_num.unsigned_abs();
        if val0 < req && gap > slack_u {
            return None;
        }
        let rhs_ok = if val0 >= req {
            surplus.saturating_add(slack_u)
        } else {
            slack_u - gap
        };
        let upper = floor_mul_div_u64_cap(rhs_ok, slope_den, sn, close_cap);
        if upper == 0 {
            return None;
        }
        let guar = if val0 >= req && surplus >= slack_u {
            let g_hi = floor_mul_div_u64_cap(surplus - slack_u, slope_den, sn, close_cap);
            (g_hi >= 1).then_some((1_u64, g_hi))
        } else {
            None
        };
        Some(AffineLegInterval {
            lo: 1_u64,
            upper,
            guar,
        })
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn affine_band_window(
    cur_target_margin: i128,
    proj_collateral: i128,
    proj_cash: i128,
    close_cap: u64,
    margin_slope_num: i128,
    margin_slope_den: u128,
    margin_slack_quanta: i128,
    cash_slope_num: i128,
    cash_slope_den: u128,
    cash_slack_quanta: i128,
) -> Option<(u64, u64, Option<u64>)> {
    let m = affine_leg_interval(
        proj_collateral,
        cur_target_margin,
        margin_slope_num,
        margin_slope_den,
        margin_slack_quanta,
        close_cap,
    )?;
    let c = affine_leg_interval(
        proj_cash,
        0,
        cash_slope_num,
        cash_slope_den,
        cash_slack_quanta,
        close_cap,
    )?;
    let lo = m.lo.max(c.lo);
    let upper = m.upper.min(c.upper).min(close_cap);
    if lo > upper {
        return None;
    }
    let k_cert = match (m.guar, c.guar) {
        (Some((mg_lo, mg_hi)), Some((cg_lo, cg_hi))) => {
            let cert_lo = lo.max(mg_lo).max(cg_lo);
            let cert_hi = upper.min(mg_hi).min(cg_hi);
            (cert_lo <= cert_hi).then_some(cert_lo)
        }
        _ => None,
    };
    Some((lo, upper, k_cert))
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn affine_band_cannot_cure(
    additive: bool,
    target: CloseoutTarget,
    marks_known: bool,
    running_im: i128,
    running_mm: i128,
    proj_collateral: i128,
    proj_cash: i128,
    close_cap: u64,
    margin_slope_num: i128,
    margin_slope_den: u128,
    margin_slack_quanta: i128,
    cash_slope_num: i128,
    cash_slope_den: u128,
    cash_slack_quanta: i128,
) -> bool {
    if !additive || target == CloseoutTarget::Flat {
        return false;
    }
    if !marks_known {
        return true;
    }
    let cur_target_margin = match target {
        CloseoutTarget::Initial => running_im,
        CloseoutTarget::Maintenance => running_mm,
        CloseoutTarget::Flat => return false,
    };
    affine_band_window(
        cur_target_margin,
        proj_collateral,
        proj_cash,
        close_cap,
        margin_slope_num,
        margin_slope_den,
        margin_slack_quanta,
        cash_slope_num,
        cash_slope_den,
        cash_slack_quanta,
    )
    .is_none()
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn analytic_cure_estimate_k(
    cur_target_margin: i128,
    proj_collateral: i128,
    proj_cash: i128,
    lo: u64,
    upper: u64,
    margin_slope_num: i128,
    margin_slope_den: u128,
    cash_slope_num: i128,
    cash_slope_den: u128,
) -> u64 {
    let mut k_est = lo;
    let margin_gap = cur_target_margin.saturating_sub(proj_collateral).max(0);
    if margin_gap > 0 && margin_slope_num > 0 {
        let km = ceil_mul_div_u64_opt(
            margin_gap as u128,
            margin_slope_den,
            margin_slope_num as u128,
            upper,
        )
        .unwrap_or(upper);
        k_est = k_est.max(km);
    }
    let cash_gap = proj_cash.saturating_neg().max(0);
    if cash_gap > 0 && cash_slope_num > 0 {
        let kc = ceil_mul_div_u64_opt(
            cash_gap as u128,
            cash_slope_den,
            cash_slope_num as u128,
            upper,
        )
        .unwrap_or(upper);
        k_est = k_est.max(kc);
    }
    k_est.clamp(lo, upper)
}

#[inline]
pub(super) const fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

#[inline]
fn gcd_u256_u128(a: U256, b: u128) -> u128 {
    if b == 0 {
        return 0;
    }
    let Ok((_, r)) = a.div_rem_u128(b) else {
        return 1;
    };
    gcd_u128(b, r)
}

/// Computes the modular multiplicative inverse `a^{-1} mod m` (`0 <= x < m`) via the iterative
/// extended Euclidean algorithm using `U256` products so `u128` cannot overflow.
#[inline]
pub(super) fn mod_inv_u128(a: u128, m: u128) -> Option<u128> {
    if m == 0 {
        return None;
    }
    if m == 1 {
        return Some(0);
    }
    let a_red = a % m;
    if a_red == 0 {
        return None;
    }
    let mut t = 0_u128;
    let mut new_t = 1_u128;
    let mut r = m;
    let mut new_r = a_red;
    while new_r != 0 {
        let q = r / new_r;
        let rem = r % new_r;
        r = new_r;
        new_r = rem;
        let (_, q_nt_mod) = U256::mul_u128(q, new_t).div_rem_u128(m).ok()?;
        let next_t = if t >= q_nt_mod {
            t - q_nt_mod
        } else {
            m - (q_nt_mod - t)
        };
        t = new_t;
        new_t = next_t;
    }
    if r != 1 {
        return None;
    }
    Some(t)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PnlDirection {
    Favorable,
    AtMark,
    Adverse,
}

#[derive(Clone, Copy)]
enum PnlStepCtx {
    AtMark,
    Adverse {
        a: U256,
        c_d: u128,
        a_ge_cd: bool,
    },
    Favorable {
        a: U256,
        c_d: u128,
        a_mod: u128,
        a_ge_cd: bool,
        cur_k: u64,
        cur_rem: u128,
    },
    Overflow {
        favorable: bool,
    },
}

#[derive(Clone, Copy)]
struct LinearMarginCtx {
    r_n: u128,
    r_d: u128,
    c_d: u128,
    e_u256: U256,
    mm_drop_per_lot_ge_one: bool,
}

#[derive(Clone, Copy)]
struct AffineBreakContext {
    pnl_step: PnlStepCtx,
    supports_margin_drop: bool,
    linear_margin: Option<LinearMarginCtx>,
}

impl AffineBreakContext {
    #[inline]
    fn new<M: MarginModel + ?Sized>(
        pos: &PositionSnapshot,
        price_ticks: u128,
        target: CloseoutTarget,
        model: &M,
        k_init: u64,
    ) -> Self {
        let is_sell = pos.quantity_lots > 0;
        let pnl_step = if price_ticks == pos.mark_price_ticks {
            PnlStepCtx::AtMark
        } else {
            let favorable = (is_sell && price_ticks > pos.mark_price_ticks)
                || (!is_sell && price_ticks < pos.mark_price_ticks);
            if let (Ok(c_n), Ok(c_d)) = (
                u128::try_from(pos.contract_num),
                u128::try_from(pos.contract_den),
            ) && pos.lot_size > 0
                && c_n > 0
                && c_d > 0
                && let Some(a) = U256::mul_u128(u128::from(pos.lot_size), c_n)
                    .mul_u256_u128(price_ticks.abs_diff(pos.mark_price_ticks))
            {
                if favorable {
                    if let Ok((_, a_mod)) = a.div_rem_u128(c_d)
                        && let Ok((_, cur_rem)) =
                            U256::mul_u128(u128::from(k_init), a_mod).div_rem_u128(c_d)
                    {
                        PnlStepCtx::Favorable {
                            a,
                            c_d,
                            a_mod,
                            a_ge_cd: a >= U256::from_u128(c_d),
                            cur_k: k_init,
                            cur_rem,
                        }
                    } else {
                        PnlStepCtx::Overflow { favorable: true }
                    }
                } else {
                    PnlStepCtx::Adverse {
                        a,
                        c_d,
                        a_ge_cd: a >= U256::from_u128(c_d),
                    }
                }
            } else {
                PnlStepCtx::Overflow { favorable }
            }
        };

        let supports_margin_drop = model.supports_next_margin_drop();
        let linear_margin = if supports_margin_drop
            && pos.lot_size > 0
            && pos.contract_num > 0
            && pos.contract_den > 0
            && pos.mark_price_ticks > 0
            && let Some((r_n, r_d)) = model.single_leg_linear_margin_rate(pos.instrument_id, target)
            && r_n > 0
            && r_d > 0
            && let Ok(c_n) = u128::try_from(pos.contract_num)
            && let Ok(c_d) = u128::try_from(pos.contract_den)
            && let Some(e_u256) =
                U256::mul_u128(u128::from(pos.lot_size), c_n).mul_u256_u128(pos.mark_price_ticks)
            && let Ok((e_div_cd, _e_mod_cd)) = e_u256.div_rem_u128(c_d)
        {
            let mm_drop_per_lot_ge_one = if e_div_cd.hi != 0 {
                true
            } else {
                U256::mul_u128(e_div_cd.lo, r_n) >= U256::from_u128(r_d)
            };
            Some(LinearMarginCtx {
                r_n,
                r_d,
                c_d,
                e_u256,
                mm_drop_per_lot_ge_one,
            })
        } else {
            None
        };

        Self {
            pnl_step,
            supports_margin_drop,
            linear_margin,
        }
    }
}

#[inline]
fn pnl_k_rem_ctx(
    k: u64,
    a_mod: u128,
    c_d: u128,
    cur_k: &mut u64,
    cur_rem: &mut u128,
) -> Option<u128> {
    if k == *cur_k {
        return Some(*cur_rem);
    }
    let rem = if let Some(dk) = k.checked_sub(*cur_k) {
        if dk == 1 {
            match cur_rem.checked_add(a_mod) {
                Some(sum) => {
                    if sum >= c_d {
                        sum - c_d
                    } else {
                        sum
                    }
                }
                None => {
                    let (_, r) = U256::mul_u128(u128::from(k), a_mod)
                        .div_rem_u128(c_d)
                        .ok()?;
                    r
                }
            }
        } else if let Some(prod) = u128::from(dk).checked_mul(a_mod)
            && let Some(sum) = cur_rem.checked_add(prod)
        {
            sum % c_d
        } else {
            let (_, r) = U256::mul_u128(u128::from(k), a_mod)
                .div_rem_u128(c_d)
                .ok()?;
            r
        }
    } else {
        let (_, r) = U256::mul_u128(u128::from(k), a_mod)
            .div_rem_u128(c_d)
            .ok()?;
        r
    };
    *cur_k = k;
    *cur_rem = rem;
    Some(rem)
}

#[inline]
fn next_pnl_increase_k_ctx(pnl_step: &mut PnlStepCtx, k: u64, bound_hi: u64) -> Option<u64> {
    if k >= bound_hi {
        return None;
    }
    match pnl_step {
        PnlStepCtx::AtMark
        | PnlStepCtx::Adverse { .. }
        | PnlStepCtx::Overflow { favorable: false } => None,
        PnlStepCtx::Overflow { favorable: true } => Some(k + 1),
        PnlStepCtx::Favorable {
            a,
            c_d,
            a_mod,
            a_ge_cd,
            cur_k,
            cur_rem,
        } => {
            if *a_ge_cd {
                return Some(k + 1);
            }
            let Some(rem) = pnl_k_rem_ctx(k, *a_mod, *c_d, cur_k, cur_rem) else {
                return Some(k + 1);
            };
            let need = *c_d - rem;
            let delta_k = need.div_ceil(a.lo);
            let rem_span = u128::from(bound_hi - k);
            (delta_k <= rem_span).then_some(k + delta_k as u64)
        }
    }
}

/// Finds the smallest `k` in `k_lo..=k_hi` such that `(k * step) % modulus` lies in
/// `target_lo..=target_hi` in `O(log modulus)` steps with zero heap allocations on warm scratch.
pub(super) fn min_k_with_mod_in_range(
    k_lo: u64,
    k_hi: u64,
    step: u128,
    modulus: u128,
    target_lo: u128,
    target_hi: u128,
    frames: &mut Vec<EuclidModFrame>,
) -> Option<u64> {
    if k_lo > k_hi || modulus == 0 || target_lo > target_hi || target_hi >= modulus {
        return None;
    }
    let s_init = step % modulus;
    let (_, rem0) = U256::mul_u128(u128::from(k_lo), s_init)
        .div_rem_u128(modulus)
        .ok()?;
    if target_lo <= rem0 && rem0 <= target_hi {
        return Some(k_lo);
    }
    if s_init == 0 || k_lo == k_hi {
        return None;
    }
    let t_max = k_hi - k_lo;
    let (l_init, r_init) = if rem0 < target_lo {
        (target_lo - rem0, target_hi - rem0)
    } else {
        (modulus - rem0 + target_lo, modulus - rem0 + target_hi)
    };

    frames.clear();
    if frames.capacity() < 192 {
        frames.reserve_exact(192);
    }
    let mut m = modulus;
    let mut s = s_init;
    let mut l = l_init;
    let mut r = r_init;
    let mut ans_u128: Option<u128> = None;

    for _ in 0..192 {
        let q0 = l / s;
        let r_l = l % s;
        if r_l == 0 || (s - r_l) <= (r - l) {
            let t1 = q0 + u128::from(r_l != 0);
            ans_u128 = Some(t1);
            break;
        }
        let s_next = m % s;
        if s_next == 0 || frames.len() >= 192 {
            return None;
        }
        frames.push(EuclidModFrame { m, s, l });

        let r_r = r % s;
        let l_next = s - r_r;
        let r_next = s - r_l;
        m = s;
        s = s_next;
        l = l_next;
        r = r_next;
    }

    let mut ans = ans_u128?;
    if ans > u128::from(t_max) {
        return None;
    }
    for frame in frames.iter().rev() {
        let num = U256::mul_u128(ans, frame.m).checked_add(U256::from_u128(frame.l))?;
        let (q_res, rem) = num.div_rem_u128(frame.s).ok()?;
        let t_u256 = if rem > 0 {
            q_res.checked_add(U256::ONE)?
        } else {
            q_res
        };
        if t_u256.hi != 0 || t_u256.lo > u128::from(t_max) {
            return None;
        }
        ans = t_u256.lo;
    }
    Some(k_lo + ans as u64)
}

pub(super) enum EuclidBlockStep {
    Exact(Option<u64>),
    LowerBound(u64),
    LowerBoundHasCure(u64),
    Unsupported,
}

const _: () = assert!(core::mem::size_of::<EuclidBlockStep>() <= 16);

#[inline]
fn compute_mod_intervals(
    need: i128,
    rem1: u128,
    rem2: u128,
    d_raw: u128,
    b: u128,
) -> ([(u128, u128); 2], usize) {
    let mut intervals = [(0_u128, 0_u128); 2];
    let mut n_intervals = 0_usize;
    match need {
        n if n < 0 => {}
        0 => {
            if rem1 == 0 && rem2 == 0 {
                intervals[0] = (0, 0);
                n_intervals = 1;
            }
        }
        1 => {
            if rem2 == 0 {
                if rem1 <= 1 {
                    intervals[0] = (0, d_raw - 1);
                    n_intervals = 1;
                } else {
                    intervals[0] = (0, 0);
                    intervals[1] = (rem1, d_raw - 1);
                    n_intervals = 2;
                }
            } else if rem1 <= b {
                intervals[0] = (rem1, b);
                n_intervals = 1;
            }
        }
        2 => {
            if rem2 == 0 || b + 1 >= rem1 {
                intervals[0] = (0, d_raw - 1);
                n_intervals = 1;
            } else {
                intervals[0] = (0, b);
                intervals[1] = (rem1, d_raw - 1);
                n_intervals = 2;
            }
        }
        _ => {
            intervals[0] = (0, d_raw - 1);
            n_intervals = 1;
        }
    }
    (intervals, n_intervals)
}

#[inline]
fn subtract_intervals(
    base: &[(u128, u128)],
    n_base: usize,
    sub: &[(u128, u128)],
    n_sub: usize,
) -> ([(u128, u128); 4], usize) {
    let mut out = [(0_u128, 0_u128); 4];
    let mut n_out = n_base.min(4);
    out[..n_out].copy_from_slice(&base[..n_out]);
    for &(sl, sr) in &sub[..n_sub] {
        let mut next = [(0_u128, 0_u128); 4];
        let mut n_next = 0_usize;
        for &(bl, br) in &out[..n_out] {
            if sr < bl || sl > br {
                if n_next < 4 {
                    next[n_next] = (bl, br);
                    n_next += 1;
                }
            } else {
                if bl < sl && n_next < 4 {
                    next[n_next] = (bl, sl - 1);
                    n_next += 1;
                }
                if sr < br && n_next < 4 {
                    next[n_next] = (sr + 1, br);
                    n_next += 1;
                }
            }
        }
        out = next;
        n_out = n_next;
    }
    (out, n_out)
}

#[derive(Clone, Copy)]
pub(super) struct RegimeCaseSpec {
    pub(super) ivs: [(u128, u128); 4],
    pub(super) n_ivs: usize,
    pub(super) r_lo: u128,
    pub(super) r_hi: u128,
    pub(super) k_lo: u64,
    pub(super) k_hi: u64,
    pub(super) is_borrow: bool,
}

pub(super) enum LinearScanResult {
    Found(u64),
    Exhausted,
    Paused(u64),
    Unsupported,
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn plateau_k_cures_eval(
    kp: u64,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
) -> Option<bool> {
    let rem_kp = u128::from(q - kp);
    let notional_m = e_u256
        .mul_u256_u128(rem_kp)?
        .div_round_u128(c_d, RoundingMode::Up)
        .ok()?;
    let req_kp = U256::mul_u128(notional_m, r_n)
        .div_round_u128(r_d, RoundingMode::Up)
        .ok()?;
    let kp_e = e_u256.mul_u256_u128(u128::from(kp))?;
    let exec_gross_num = match dir {
        PnlDirection::AtMark => kp_e,
        PnlDirection::Favorable => {
            let kp_a = U256::mul_u128(u128::from(kp), a);
            if is_sell {
                kp_e.checked_add(kp_a)?
            } else {
                kp_e.checked_sub(kp_a)?
            }
        }
        PnlDirection::Adverse => {
            let kp_a = U256::mul_u128(u128::from(kp), a);
            if is_sell {
                kp_e.checked_sub(kp_a)?
            } else {
                kp_e.checked_add(kp_a)?
            }
        }
    };
    let (eg_kp, _) = exec_gross_num.div_rem_u128(c_d).ok()?;
    let fee_kp = eg_kp
        .mul_u256_u128(f_n)?
        .div_round_u128(f_d, RoundingMode::Up)
        .ok()?;
    let total = req_kp.checked_add(fee_kp)?;
    Some(total <= target_u)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn linear_plateau_scan(
    scan_lo: u64,
    scan_hi: u64,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    evals_used: &mut u32,
    eval_limit: u32,
) -> LinearScanResult {
    const LINEAR_SCAN_PER_EVAL: u32 = 8;
    if scan_lo > scan_hi {
        return LinearScanResult::Exhausted;
    }
    let mut rejects = 0_u32;
    for kp in scan_lo..=scan_hi {
        if *evals_used >= eval_limit {
            return LinearScanResult::Paused(kp);
        }
        let Some(cures) = plateau_k_cures_eval(
            kp, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
        ) else {
            return LinearScanResult::Unsupported;
        };
        if cures {
            return LinearScanResult::Found(kp);
        }
        rejects += 1;
        if rejects >= LINEAR_SCAN_PER_EVAL {
            rejects = 0;
            *evals_used += 1;
            if *evals_used >= eval_limit {
                return if kp >= scan_hi {
                    LinearScanResult::Exhausted
                } else {
                    LinearScanResult::Paused(kp + 1)
                };
            }
        }
    }
    LinearScanResult::Exhausted
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn build_exact_y_eager(
    specs: &[RegimeCaseSpec],
    inv_rn: u128,
    c_d: u128,
    d_raw: u128,
    queries: &mut Vec<EuclidQueryEntry>,
) -> bool {
    queries.clear();
    for spec in specs {
        for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
            if lx == 0 && rx == d_raw - 1 {
                if queries.len() >= MAX_EXACT_Y_QUERIES {
                    return false;
                }
                queries.push(EuclidQueryEntry {
                    lo_mod: spec.r_lo,
                    hi_mod: spec.r_hi,
                    y_offset: 0,
                    base_r_lo: spec.r_lo,
                    base_r_hi: spec.r_hi,
                    k_lo: spec.k_lo,
                    k_hi: spec.k_hi,
                    win_k_hi: 0,
                    cached_hit: 0,
                    solved_from: 0,
                    mod_kind: 0,
                    is_borrow: spec.is_borrow,
                });
            } else {
                for x in lx..=rx {
                    if queries.len() >= MAX_EXACT_Y_QUERIES {
                        return false;
                    }
                    let Ok((_, y)) = U256::mul_u128(x, inv_rn).div_rem_u128(d_raw) else {
                        return false;
                    };
                    let y_offset = y * c_d;
                    queries.push(EuclidQueryEntry {
                        lo_mod: y_offset + spec.r_lo,
                        hi_mod: y_offset + spec.r_hi,
                        y_offset,
                        base_r_lo: spec.r_lo,
                        base_r_hi: spec.r_hi,
                        k_lo: spec.k_lo,
                        k_hi: spec.k_hi,
                        win_k_hi: 0,
                        cached_hit: 0,
                        solved_from: 0,
                        mod_kind: 1,
                        is_borrow: spec.is_borrow,
                    });
                }
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
pub(super) fn build_exact_y_chunk(
    specs: &[RegimeCaseSpec],
    chunk_idx: usize,
    search_lo: u64,
    search_hi: u64,
    inv_rn: u128,
    c_d: u128,
    d_raw: u128,
    max_queries: usize,
    queries: &mut Vec<EuclidQueryEntry>,
) -> bool {
    queries.clear();
    let start_entry = (chunk_idx as u128) * (max_queries as u128);
    let end_entry = start_entry + (max_queries as u128);
    let mut pos_entry = 0_u128;
    for spec in specs {
        let spec_alive = spec.k_lo <= search_hi && spec.k_hi >= search_lo;
        for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
            let count = if lx == 0 && rx == d_raw - 1 {
                1_u128
            } else {
                rx - lx + 1
            };
            let next_pos = pos_entry + count;
            if next_pos <= start_entry || pos_entry >= end_entry {
                pos_entry = next_pos;
                continue;
            }
            if spec_alive {
                if lx == 0 && rx == d_raw - 1 {
                    if queries.len() < max_queries {
                        queries.push(EuclidQueryEntry {
                            lo_mod: spec.r_lo,
                            hi_mod: spec.r_hi,
                            y_offset: 0,
                            base_r_lo: spec.r_lo,
                            base_r_hi: spec.r_hi,
                            k_lo: spec.k_lo,
                            k_hi: spec.k_hi,
                            win_k_hi: 0,
                            cached_hit: 0,
                            solved_from: 0,
                            mod_kind: 0,
                            is_borrow: spec.is_borrow,
                        });
                    }
                } else {
                    let skip = start_entry.saturating_sub(pos_entry);
                    let take_end = (end_entry - pos_entry).min(count);
                    for offset in skip..take_end {
                        if queries.len() >= max_queries {
                            break;
                        }
                        let x = lx + offset;
                        let Ok((_, y)) = U256::mul_u128(x, inv_rn).div_rem_u128(d_raw) else {
                            return false;
                        };
                        let y_offset = y * c_d;
                        queries.push(EuclidQueryEntry {
                            lo_mod: y_offset + spec.r_lo,
                            hi_mod: y_offset + spec.r_hi,
                            y_offset,
                            base_r_lo: spec.r_lo,
                            base_r_hi: spec.r_hi,
                            k_lo: spec.k_lo,
                            k_hi: spec.k_hi,
                            win_k_hi: 0,
                            cached_hit: 0,
                            solved_from: 0,
                            mod_kind: 1,
                            is_borrow: spec.is_borrow,
                        });
                    }
                }
            }
            pos_entry = next_pos;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn build_z_lift(
    specs: &[RegimeCaseSpec],
    e_u256: U256,
    rn_red: u128,
    c_d: u128,
    d_raw: u128,
    max_queries: usize,
    queries: &mut Vec<EuclidQueryEntry>,
) -> Option<(u128, u128, bool)> {
    let m_mod = c_d.checked_mul(d_raw)?;
    let e_rn = e_u256.mul_u256_u128(rn_red)?;
    let (_, step_z) = e_rn.div_rem_u128(m_mod).ok()?;
    queries.clear();
    let mut has_superset = false;
    for spec in specs {
        for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
            if lx == 0 && rx == d_raw - 1 {
                if queries.len() >= max_queries {
                    return None;
                }
                queries.push(EuclidQueryEntry {
                    lo_mod: spec.r_lo,
                    hi_mod: spec.r_hi,
                    y_offset: 0,
                    base_r_lo: spec.r_lo,
                    base_r_hi: spec.r_hi,
                    k_lo: spec.k_lo,
                    k_hi: spec.k_hi,
                    win_k_hi: 0,
                    cached_hit: 0,
                    solved_from: 0,
                    mod_kind: 0,
                    is_borrow: spec.is_borrow,
                });
            } else {
                let lo_z = lx
                    .checked_mul(c_d)
                    .and_then(|v| v.checked_add(spec.r_lo.checked_mul(rn_red)?));
                let hi_z = rx
                    .checked_mul(c_d)
                    .and_then(|v| v.checked_add(spec.r_hi.checked_mul(rn_red)?));
                let use_z = if let (Some(lz), Some(hz)) = (lo_z, hi_z) {
                    let z_span = hz - lz;
                    let cd_span = (spec.r_hi - spec.r_lo).saturating_mul(d_raw);
                    z_span < m_mod - 1 && z_span <= cd_span
                } else {
                    false
                };
                if use_z {
                    has_superset = true;
                    let lo_mod = lo_z.unwrap() % m_mod;
                    let hi_mod = hi_z.unwrap() % m_mod;
                    if lo_mod <= hi_mod {
                        if queries.len() >= max_queries {
                            return None;
                        }
                        queries.push(EuclidQueryEntry {
                            lo_mod,
                            hi_mod,
                            y_offset: 0,
                            base_r_lo: spec.r_lo,
                            base_r_hi: spec.r_hi,
                            k_lo: spec.k_lo,
                            k_hi: spec.k_hi,
                            win_k_hi: 0,
                            cached_hit: 0,
                            solved_from: 0,
                            mod_kind: 2,
                            is_borrow: spec.is_borrow,
                        });
                    } else {
                        if queries.len() + 2 > max_queries {
                            return None;
                        }
                        queries.push(EuclidQueryEntry {
                            lo_mod,
                            hi_mod: m_mod - 1,
                            y_offset: 0,
                            base_r_lo: spec.r_lo,
                            base_r_hi: spec.r_hi,
                            k_lo: spec.k_lo,
                            k_hi: spec.k_hi,
                            win_k_hi: 0,
                            cached_hit: 0,
                            solved_from: 0,
                            mod_kind: 2,
                            is_borrow: spec.is_borrow,
                        });
                        queries.push(EuclidQueryEntry {
                            lo_mod: 0,
                            hi_mod,
                            y_offset: 0,
                            base_r_lo: spec.r_lo,
                            base_r_hi: spec.r_hi,
                            k_lo: spec.k_lo,
                            k_hi: spec.k_hi,
                            win_k_hi: 0,
                            cached_hit: 0,
                            solved_from: 0,
                            mod_kind: 2,
                            is_borrow: spec.is_borrow,
                        });
                    }
                } else {
                    has_superset = true;
                    if queries.len() >= max_queries {
                        return None;
                    }
                    queries.push(EuclidQueryEntry {
                        lo_mod: spec.r_lo,
                        hi_mod: spec.r_hi,
                        y_offset: 0,
                        base_r_lo: spec.r_lo,
                        base_r_hi: spec.r_hi,
                        k_lo: spec.k_lo,
                        k_hi: spec.k_hi,
                        win_k_hi: 0,
                        cached_hit: 0,
                        solved_from: 0,
                        mod_kind: 0,
                        is_borrow: spec.is_borrow,
                    });
                }
            }
        }
    }
    Some((m_mod, step_z, has_superset))
}

#[cold]
#[inline(never)]
fn count_alive_entries_from(
    specs: &[RegimeCaseSpec],
    from_chunk_idx: usize,
    search_lo: u64,
    search_hi: u64,
    d_raw: u128,
    max_chunk_queries: usize,
) -> (u128, u128) {
    let start_entry = (from_chunk_idx as u128) * (max_chunk_queries as u128);
    let next_chunk_end = start_entry + (max_chunk_queries as u128);
    let mut rem_all = 0_u128;
    let mut next_chunk_alive = 0_u128;
    let mut pos_entry = 0_u128;
    for spec in specs {
        let spec_alive = spec.k_lo <= search_hi && spec.k_hi >= search_lo;
        for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
            let count = if lx == 0 && rx == d_raw - 1 {
                1_u128
            } else {
                rx - lx + 1
            };
            let next_pos = pos_entry + count;
            if spec_alive && next_pos > start_entry {
                let overlap_all = next_pos - pos_entry.max(start_entry);
                rem_all = rem_all.saturating_add(overlap_all);
                if pos_entry < next_chunk_end {
                    let overlap_next = next_pos.min(next_chunk_end) - pos_entry.max(start_entry);
                    next_chunk_alive = next_chunk_alive.saturating_add(overlap_next);
                }
            }
            pos_entry = next_pos;
        }
    }
    (rem_all, next_chunk_alive)
}

#[cold]
#[inline(never)]
fn count_uncached_queries(
    queries: &[EuclidQueryEntry],
    cur_lo: u64,
    borrow_lo: u64,
    search_hi: u64,
    dir: PnlDirection,
    is_sell: bool,
) -> u128 {
    let mut uncached = 0_u128;
    for q_entry in queries {
        let eff_k_hi = q_entry.k_hi.min(search_hi);
        let eff_lo = if q_entry.is_borrow {
            cur_lo.max(borrow_lo).max(q_entry.k_lo)
        } else {
            cur_lo.max(q_entry.k_lo)
        };
        if eff_lo > eff_k_hi {
            continue;
        }
        let is_windowed_borrow = q_entry.is_borrow
            && q_entry.mod_kind != 2
            && ((dir == PnlDirection::Favorable && !is_sell)
                || (dir == PnlDirection::Adverse && is_sell));
        let cache_valid = if is_windowed_borrow {
            q_entry.solved_from != 0
                && q_entry.solved_from <= eff_lo
                && eff_lo <= q_entry.win_k_hi
                && ((q_entry.cached_hit != 0 && q_entry.cached_hit >= eff_lo)
                    || (q_entry.cached_hit == 0 && q_entry.win_k_hi >= eff_k_hi))
        } else {
            q_entry.solved_from != 0
                && q_entry.solved_from <= eff_lo
                && (q_entry.cached_hit == 0 || q_entry.cached_hit >= eff_lo)
        };
        if !cache_valid {
            uncached += 1;
        }
    }
    uncached
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn write_euclid_state_and_pause(
    state: &mut EuclidBlockState,
    dir: u8,
    c_pnl: u128,
    target_u: u128,
    block_end: u64,
    escalated: bool,
    has_superset: bool,
    z_rejects: u32,
    chunk_idx: usize,
    total_chunks: usize,
    chunk_search_lo: u64,
    chunk_search_hi: u64,
    chunk_best_cure: Option<u64>,
    cur_lo: u64,
    borrow_lo: u64,
    m_mod: u128,
    step_w: u128,
    step_z: u128,
    k_pnl: Option<u64>,
) -> EuclidBlockStep {
    if total_chunks <= 1 && cur_lo > block_end {
        if state.valid {
            state.valid = false;
        }
        return EuclidBlockStep::Exact(chunk_best_cure.or(k_pnl));
    }
    debug_assert!(!escalated || step_w != 0 || m_mod == 0);
    *state = EuclidBlockState {
        valid: true,
        dir,
        c_pnl,
        target_u,
        block_end,
        escalated,
        has_superset,
        z_rejects,
        chunk_idx,
        total_chunks,
        chunk_search_lo,
        chunk_search_hi,
        chunk_best_cure,
        cur_lo,
        borrow_lo,
        m_mod,
        step_w,
        step_z,
    };
    let next_k = if total_chunks <= 1 {
        cur_lo
    } else {
        chunk_search_lo
    };
    if chunk_best_cure.is_some() {
        EuclidBlockStep::LowerBoundHasCure(next_k)
    } else {
        EuclidBlockStep::LowerBound(next_k)
    }
}

pub(super) const MAX_EXACT_Y_QUERIES: usize = 256;
pub(super) const EAGER_EXACT_Y_QUERIES: u128 = 32;
const MAX_Z_LIFT_QUERIES: usize = 32;
pub(super) const SHORT_SPAN_LINEAR_LIMIT: u128 = 64;
pub(super) const EUCLID_OPS_PER_EVAL: u32 = 16;

pub(super) struct LocalEuclidVars {
    pub(super) escalated: bool,
    pub(super) has_superset: bool,
    pub(super) z_rejects: u32,
    pub(super) chunk_idx: usize,
    pub(super) total_chunks: usize,
    pub(super) chunk_search_lo: u64,
    pub(super) chunk_search_hi: u64,
    pub(super) chunk_best_cure: Option<u64>,
    pub(super) cur_lo: u64,
    pub(super) borrow_lo: u64,
    pub(super) m_mod: u128,
    pub(super) step_w: u128,
    pub(super) step_z: u128,
}

pub(super) struct EuclidProblemCtx<'a> {
    pub(super) specs: &'a [RegimeCaseSpec],
    pub(super) q: u64,
    pub(super) k_pnl: Option<u64>,
    pub(super) block_end: u64,
    pub(super) dir: PnlDirection,
    pub(super) dir_code: u8,
    pub(super) is_sell: bool,
    pub(super) e_u256: U256,
    pub(super) a: u128,
    pub(super) c_d: u128,
    pub(super) c_pnl: u128,
    pub(super) rn_red: u128,
    pub(super) d_raw: u128,
    pub(super) r_n: u128,
    pub(super) r_d: u128,
    pub(super) f_n: u128,
    pub(super) f_d: u128,
    pub(super) target_u: u128,
    pub(super) expanded_x_total: u128,
    pub(super) total_exact_entries: u128,
    pub(super) total_chunks_all: usize,
}

#[inline]
fn compute_ylift_params(
    expanded_x_total: u128,
    c_d: u128,
    d_raw: u128,
    e_u256: U256,
    rn_red: u128,
) -> Option<(u128, u128, u128)> {
    if expanded_x_total > 0 {
        let m = c_d.checked_mul(d_raw)?;
        let (_, step_w) = e_u256.div_rem_u128(m).ok()?;
        let inv_rn = mod_inv_u128(rn_red, d_raw)?;
        Some((m, step_w, inv_rn))
    } else {
        Some((0_u128, 0_u128, 0_u128))
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
pub(super) fn run_linear_with_state(
    scan_lo: u64,
    scan_hi: u64,
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> EuclidBlockStep {
    match linear_plateau_scan(
        scan_lo,
        scan_hi,
        ctx.q,
        ctx.dir,
        ctx.is_sell,
        ctx.e_u256,
        ctx.a,
        ctx.c_d,
        ctx.r_n,
        ctx.r_d,
        ctx.f_n,
        ctx.f_d,
        ctx.target_u,
        evals_used,
        eval_limit,
    ) {
        LinearScanResult::Found(kp) => {
            if state.valid {
                state.valid = false;
            }
            EuclidBlockStep::Exact(Some(kp))
        }
        LinearScanResult::Exhausted => {
            if state.valid {
                state.valid = false;
            }
            EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl))
        }
        LinearScanResult::Paused(next_k) => {
            if lv.chunk_best_cure.is_none() {
                if state.valid {
                    state.valid = false;
                }
                return EuclidBlockStep::LowerBound(next_k);
            }
            if lv.escalated {
                euclid_queries.clear();
            }
            write_euclid_state_and_pause(
                state,
                ctx.dir_code,
                ctx.c_pnl,
                ctx.target_u,
                ctx.block_end,
                lv.escalated,
                false,
                lv.z_rejects,
                lv.chunk_idx,
                lv.total_chunks,
                next_k,
                lv.chunk_search_hi,
                lv.chunk_best_cure,
                next_k,
                next_k,
                lv.m_mod,
                lv.step_w,
                lv.step_z,
                ctx.k_pnl,
            )
        }
        LinearScanResult::Unsupported => {
            if state.valid {
                state.valid = false;
            }
            EuclidBlockStep::Unsupported
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
pub(super) fn resume_euclid_state(
    k: u64,
    ctx: &EuclidProblemCtx<'_>,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Result<LocalEuclidVars, EuclidBlockStep> {
    let mut lv = LocalEuclidVars {
        escalated: state.escalated,
        has_superset: state.has_superset,
        z_rejects: state.z_rejects,
        chunk_idx: state.chunk_idx,
        total_chunks: state.total_chunks,
        chunk_search_lo: state.chunk_search_lo.max(k + 1),
        chunk_search_hi: state.chunk_search_hi.min(ctx.block_end),
        chunk_best_cure: state.chunk_best_cure,
        cur_lo: state.cur_lo,
        borrow_lo: state.borrow_lo,
        m_mod: state.m_mod,
        step_w: state.step_w,
        step_z: state.step_z,
    };

    if lv
        .chunk_best_cure
        .is_some_and(|bc| bc < lv.chunk_search_lo || bc > ctx.block_end)
    {
        lv.chunk_best_cure = None;
        lv.chunk_search_hi = ctx.block_end;
        lv.chunk_idx = 0;
        lv.cur_lo = k + 1;
        lv.borrow_lo = k + 1;
        lv.chunk_search_lo = k + 1;
        if lv.escalated {
            euclid_queries.clear();
        }
    } else if lv.total_chunks <= 1 {
        lv.cur_lo = state.cur_lo.max(k + 1);
        lv.borrow_lo = state.borrow_lo.max(k + 1);
        lv.chunk_search_lo = lv.cur_lo;
    } else {
        lv.cur_lo = state.cur_lo.max(lv.chunk_search_lo);
        lv.borrow_lo = state.borrow_lo.max(lv.chunk_search_lo);
    }

    let mut active_lo = if lv.total_chunks <= 1 {
        lv.cur_lo
    } else {
        lv.chunk_search_lo
    };
    if active_lo > lv.chunk_search_hi {
        if let Some(bc) = lv.chunk_best_cure
            && bc == k + 1
            && bc <= ctx.block_end
        {
            state.valid = false;
            return Err(EuclidBlockStep::Exact(Some(bc)));
        }
        if lv.chunk_best_cure.is_none() && lv.chunk_search_hi == ctx.block_end {
            state.valid = false;
            return Err(EuclidBlockStep::Exact(ctx.k_pnl));
        }
        lv.chunk_best_cure = None;
        lv.chunk_search_hi = ctx.block_end;
        lv.chunk_idx = 0;
        lv.cur_lo = k + 1;
        lv.borrow_lo = k + 1;
        lv.chunk_search_lo = k + 1;
        active_lo = k + 1;
        if lv.escalated {
            euclid_queries.clear();
        }
    }
    if (lv.chunk_best_cure.is_some() || ctx.block_end < state.block_end)
        && range_cannot_cure(
            active_lo,
            lv.chunk_search_hi,
            ctx.q,
            ctx.dir,
            ctx.is_sell,
            ctx.e_u256,
            ctx.a,
            ctx.c_d,
            ctx.r_n,
            ctx.r_d,
            ctx.f_n,
            ctx.f_d,
            ctx.target_u,
        )
    {
        state.valid = false;
        return Err(EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl)));
    }
    let remaining_span = u128::from(lv.chunk_search_hi - active_lo).saturating_add(1);

    let mut short_prefix_probed = false;
    if lv.escalated {
        let (should_linear, cur_uncached) = if euclid_queries.is_empty() {
            let rem_entries = count_alive_entries_from(
                ctx.specs,
                lv.chunk_idx,
                active_lo,
                lv.chunk_search_hi,
                ctx.d_raw,
                MAX_EXACT_Y_QUERIES,
            )
            .0;
            (remaining_span <= 8 || remaining_span <= rem_entries, 0_u128)
        } else {
            let cur_uncached = count_uncached_queries(
                euclid_queries,
                lv.cur_lo,
                lv.borrow_lo,
                lv.chunk_search_hi,
                ctx.dir,
                ctx.is_sell,
            );
            if cur_uncached == 0 {
                (false, 0_u128)
            } else {
                let later = if lv.chunk_idx + 1 < lv.total_chunks {
                    count_alive_entries_from(
                        ctx.specs,
                        lv.chunk_idx + 1,
                        lv.chunk_search_lo,
                        lv.chunk_search_hi,
                        ctx.d_raw,
                        MAX_EXACT_Y_QUERIES,
                    )
                    .0
                } else {
                    0
                };
                let rem_entries = cur_uncached.saturating_add(later);
                let chunk_evals = cur_uncached.div_ceil(u128::from(EUCLID_OPS_PER_EVAL));
                let linear_evals = remaining_span.div_ceil(8);
                (
                    remaining_span <= 8
                        || (chunk_evals >= linear_evals && remaining_span <= rem_entries),
                    cur_uncached,
                )
            }
        };

        if should_linear {
            return Err(run_linear_with_state(
                active_lo,
                lv.chunk_search_hi,
                ctx,
                &mut lv,
                evals_used,
                eval_limit,
                euclid_queries,
                state,
            ));
        }

        if euclid_queries.is_empty() {
            if *evals_used < eval_limit && remaining_span <= SHORT_SPAN_LINEAR_LIMIT {
                short_prefix_probed = true;
                if let Some(step) = probe_short_chunk_prefix(ctx, &mut lv, state) {
                    return Err(step);
                }
            }
            let Some((_, _, inv_rn)) = compute_ylift_params(
                ctx.expanded_x_total,
                ctx.c_d,
                ctx.d_raw,
                ctx.e_u256,
                ctx.rn_red,
            ) else {
                state.valid = false;
                return Err(EuclidBlockStep::Unsupported);
            };
            if !build_exact_y_chunk(
                ctx.specs,
                lv.chunk_idx,
                lv.chunk_search_lo,
                lv.chunk_search_hi,
                inv_rn,
                ctx.c_d,
                ctx.d_raw,
                MAX_EXACT_Y_QUERIES,
                euclid_queries,
            ) {
                state.valid = false;
                return Err(EuclidBlockStep::Unsupported);
            }
            if euclid_queries.is_empty()
                && let Some(step) = advance_euclid_chunk_inner(
                    ctx,
                    &mut lv,
                    evals_used,
                    eval_limit,
                    euclid_queries,
                    state,
                    !short_prefix_probed,
                )
            {
                return Err(step);
            }
        } else if cur_uncached > 0
            && (lv.chunk_idx > 0 || lv.chunk_best_cure.is_some())
            && *evals_used < eval_limit
            && remaining_span <= SHORT_SPAN_LINEAR_LIMIT
            && let Some(step) = probe_short_chunk_prefix_from(active_lo, ctx, &mut lv, state)
        {
            return Err(step);
        }
    } else if remaining_span <= 8 {
        return Err(run_linear_with_state(
            active_lo,
            lv.chunk_search_hi,
            ctx,
            &mut lv,
            evals_used,
            eval_limit,
            euclid_queries,
            state,
        ));
    }
    Ok(lv)
}

#[cold]
#[inline(never)]
pub(super) fn initial_ylift_fallback(
    k: u64,
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Option<EuclidBlockStep> {
    debug_assert!(*evals_used < eval_limit);
    let Some((m_mod, step_w, inv_rn)) = compute_ylift_params(
        ctx.expanded_x_total,
        ctx.c_d,
        ctx.d_raw,
        ctx.e_u256,
        ctx.rn_red,
    ) else {
        if state.valid {
            state.valid = false;
        }
        return Some(EuclidBlockStep::Unsupported);
    };
    let remaining_span = u128::from(ctx.block_end - k);
    if remaining_span <= 8
        || (remaining_span <= SHORT_SPAN_LINEAR_LIMIT
            && ctx.total_exact_entries > EAGER_EXACT_Y_QUERIES)
        || (remaining_span.saturating_mul(2) <= ctx.total_exact_entries && remaining_span <= 128)
    {
        return Some(run_linear_with_state(
            k + 1,
            ctx.block_end,
            ctx,
            lv,
            evals_used,
            eval_limit,
            euclid_queries,
            state,
        ));
    }
    lv.escalated = true;
    lv.has_superset = false;
    lv.total_chunks = ctx.total_chunks_all;
    lv.m_mod = m_mod;
    lv.step_w = step_w;
    lv.step_z = 0;
    if !build_exact_y_chunk(
        ctx.specs,
        0,
        lv.chunk_search_lo,
        lv.chunk_search_hi,
        inv_rn,
        ctx.c_d,
        ctx.d_raw,
        MAX_EXACT_Y_QUERIES,
        euclid_queries,
    ) {
        if state.valid {
            state.valid = false;
        }
        return Some(EuclidBlockStep::Unsupported);
    }
    None
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn advance_euclid_chunk_scalar(
    specs: &[RegimeCaseSpec],
    q: u64,
    k_pnl: Option<u64>,
    block_end: u64,
    dir: PnlDirection,
    dir_code: u8,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    c_pnl: u128,
    rn_red: u128,
    d_raw: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    expanded_x_total: u128,
    total_exact_entries: u128,
    total_chunks_all: usize,
    mut lv: LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Result<LocalEuclidVars, EuclidBlockStep> {
    let ctx = EuclidProblemCtx {
        specs,
        q,
        k_pnl,
        block_end,
        dir,
        dir_code,
        is_sell,
        e_u256,
        a,
        c_d,
        c_pnl,
        rn_red,
        d_raw,
        r_n,
        r_d,
        f_n,
        f_d,
        target_u,
        expanded_x_total,
        total_exact_entries,
        total_chunks_all,
    };
    match advance_euclid_chunk(&ctx, &mut lv, evals_used, eval_limit, euclid_queries, state) {
        Some(step) => Err(step),
        None => Ok(lv),
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn escalate_or_linear_scalar(
    specs: &[RegimeCaseSpec],
    q: u64,
    k_pnl: Option<u64>,
    block_end: u64,
    dir: PnlDirection,
    dir_code: u8,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    c_pnl: u128,
    rn_red: u128,
    d_raw: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    expanded_x_total: u128,
    total_exact_entries: u128,
    total_chunks_all: usize,
    mut lv: LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Result<Option<LocalEuclidVars>, EuclidBlockStep> {
    let ctx = EuclidProblemCtx {
        specs,
        q,
        k_pnl,
        block_end,
        dir,
        dir_code,
        is_sell,
        e_u256,
        a,
        c_d,
        c_pnl,
        rn_red,
        d_raw,
        r_n,
        r_d,
        f_n,
        f_d,
        target_u,
        expanded_x_total,
        total_exact_entries,
        total_chunks_all,
    };
    match escalate_or_linear_on_z_reject(
        &ctx,
        &mut lv,
        evals_used,
        eval_limit,
        euclid_queries,
        state,
    ) {
        Ok(true) => Ok(Some(lv)),
        Ok(false) => Ok(None),
        Err(step) => Err(step),
    }
}

/// Probes at most 7 leading lots (`< LINEAR_SCAN_PER_EVAL = 8`, 0 charged evals) starting at
/// `start_lo` within a short chunk window before running Euclid queries. On a hit or unsupported
/// overflow, clears `state.valid` and returns the terminal `EuclidBlockStep`. On a miss, narrows
/// `lv.chunk_search_lo`, `lv.cur_lo`, and `lv.borrow_lo` past the probed prefix and returns `None`.
#[cold]
#[inline(never)]
fn probe_short_chunk_prefix_from(
    start_lo: u64,
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    state: &mut EuclidBlockState,
) -> Option<EuclidBlockStep> {
    const SHORT_CHUNK_PREFIX_LOTS: u64 = 7;
    let lo = start_lo;
    let hi = lv.chunk_search_hi;
    if lo > hi {
        if state.valid {
            state.valid = false;
        }
        return Some(EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl)));
    }
    let probe_hi = lo.saturating_add(SHORT_CHUNK_PREFIX_LOTS - 1).min(hi);
    for kp in lo..=probe_hi {
        match plateau_k_cures_eval(
            kp,
            ctx.q,
            ctx.dir,
            ctx.is_sell,
            ctx.e_u256,
            ctx.a,
            ctx.c_d,
            ctx.r_n,
            ctx.r_d,
            ctx.f_n,
            ctx.f_d,
            ctx.target_u,
        ) {
            Some(true) => {
                if state.valid {
                    state.valid = false;
                }
                return Some(EuclidBlockStep::Exact(Some(kp)));
            }
            Some(false) => {}
            None => {
                if state.valid {
                    state.valid = false;
                }
                return Some(EuclidBlockStep::Unsupported);
            }
        }
    }
    if probe_hi >= hi {
        if state.valid {
            state.valid = false;
        }
        return Some(EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl)));
    }
    let next_lo = probe_hi + 1;
    lv.chunk_search_lo = lv.chunk_search_lo.max(next_lo);
    lv.cur_lo = lv.cur_lo.max(next_lo);
    lv.borrow_lo = lv.borrow_lo.max(next_lo);
    None
}

#[cold]
#[inline(never)]
pub(super) fn probe_short_chunk_prefix(
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    state: &mut EuclidBlockState,
) -> Option<EuclidBlockStep> {
    probe_short_chunk_prefix_from(lv.chunk_search_lo, ctx, lv, state)
}

#[cold]
#[inline(never)]
pub(super) fn advance_euclid_chunk(
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Option<EuclidBlockStep> {
    advance_euclid_chunk_inner(ctx, lv, evals_used, eval_limit, euclid_queries, state, true)
}

#[cold]
#[inline(never)]
fn advance_euclid_chunk_inner(
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
    mut allow_short_probe: bool,
) -> Option<EuclidBlockStep> {
    let span = u128::from(lv.chunk_search_hi.saturating_sub(lv.chunk_search_lo)).saturating_add(1);
    if lv.escalated
        && lv.chunk_idx == 0
        && lv.total_chunks > 1
        && lv.chunk_best_cure == Some(ctx.block_end)
        && u128::from(lv.z_rejects) < ctx.total_exact_entries
        && span <= ctx.total_exact_entries.saturating_mul(64)
        && ctx.total_exact_entries > EAGER_EXACT_Y_QUERIES
        && let Some((m_mod, step_z, has_superset)) = build_z_lift(
            ctx.specs,
            ctx.e_u256,
            ctx.rn_red,
            ctx.c_d,
            ctx.d_raw,
            MAX_Z_LIFT_QUERIES,
            euclid_queries,
        )
    {
        lv.escalated = false;
        lv.total_chunks = 1;
        lv.chunk_idx = 0;
        lv.cur_lo = lv.chunk_search_lo;
        lv.borrow_lo = lv.chunk_search_lo;
        lv.m_mod = m_mod;
        lv.step_w = 0;
        lv.step_z = step_z;
        lv.has_superset = has_superset;
        return None;
    }
    while lv.chunk_idx + 1 < lv.total_chunks {
        lv.chunk_idx += 1;
        let (rem_entries, next_chunk_entries) = count_alive_entries_from(
            ctx.specs,
            lv.chunk_idx,
            lv.chunk_search_lo,
            lv.chunk_search_hi,
            ctx.d_raw,
            MAX_EXACT_Y_QUERIES,
        );
        if rem_entries == 0 {
            if state.valid {
                state.valid = false;
            }
            return Some(EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl)));
        }
        if next_chunk_entries == 0 {
            continue;
        }
        lv.cur_lo = lv.chunk_search_lo;
        lv.borrow_lo = lv.chunk_search_lo;
        let remaining_span =
            u128::from(lv.chunk_search_hi.saturating_sub(lv.chunk_search_lo)).saturating_add(1);
        if remaining_span <= 8 || remaining_span <= rem_entries {
            return Some(run_linear_with_state(
                lv.chunk_search_lo,
                lv.chunk_search_hi,
                ctx,
                lv,
                evals_used,
                eval_limit,
                euclid_queries,
                state,
            ));
        }
        if *evals_used >= eval_limit {
            euclid_queries.clear();
            return Some(write_euclid_state_and_pause(
                state,
                ctx.dir_code,
                ctx.c_pnl,
                ctx.target_u,
                ctx.block_end,
                lv.escalated,
                lv.has_superset,
                lv.z_rejects,
                lv.chunk_idx,
                lv.total_chunks,
                lv.chunk_search_lo,
                lv.chunk_search_hi,
                lv.chunk_best_cure,
                lv.cur_lo,
                lv.borrow_lo,
                lv.m_mod,
                lv.step_w,
                lv.step_z,
                ctx.k_pnl,
            ));
        }
        if allow_short_probe && remaining_span <= SHORT_SPAN_LINEAR_LIMIT {
            allow_short_probe = false;
            if let Some(step) = probe_short_chunk_prefix(ctx, lv, state) {
                return Some(step);
            }
        }
        let Some((_, _, inv_rn)) = compute_ylift_params(
            ctx.expanded_x_total,
            ctx.c_d,
            ctx.d_raw,
            ctx.e_u256,
            ctx.rn_red,
        ) else {
            if state.valid {
                state.valid = false;
            }
            return Some(EuclidBlockStep::Unsupported);
        };
        if !build_exact_y_chunk(
            ctx.specs,
            lv.chunk_idx,
            lv.chunk_search_lo,
            lv.chunk_search_hi,
            inv_rn,
            ctx.c_d,
            ctx.d_raw,
            MAX_EXACT_Y_QUERIES,
            euclid_queries,
        ) {
            if state.valid {
                state.valid = false;
            }
            return Some(EuclidBlockStep::Unsupported);
        }
        if euclid_queries.is_empty() {
            continue;
        }
        return None;
    }
    if state.valid {
        state.valid = false;
    }
    Some(EuclidBlockStep::Exact(lv.chunk_best_cure.or(ctx.k_pnl)))
}

#[cold]
#[inline(never)]
fn escalate_or_linear_on_z_reject(
    ctx: &EuclidProblemCtx<'_>,
    lv: &mut LocalEuclidVars,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> Result<bool, EuclidBlockStep> {
    let remaining_span = u128::from(lv.chunk_search_hi - lv.cur_lo).saturating_add(1);
    if remaining_span <= 8
        || (remaining_span <= SHORT_SPAN_LINEAR_LIMIT
            && ctx.total_exact_entries > EAGER_EXACT_Y_QUERIES)
        || (remaining_span.saturating_mul(2) <= ctx.total_exact_entries && remaining_span <= 128)
    {
        return Err(run_linear_with_state(
            lv.cur_lo,
            lv.chunk_search_hi,
            ctx,
            lv,
            evals_used,
            eval_limit,
            euclid_queries,
            state,
        ));
    }
    if remaining_span <= ctx.total_exact_entries.saturating_mul(2)
        && remaining_span > SHORT_SPAN_LINEAR_LIMIT
    {
        return Ok(false);
    }
    let y_worth_it = remaining_span > ctx.total_exact_entries.saturating_mul(64)
        || u128::from(lv.z_rejects) >= ctx.total_exact_entries
        || (lv.chunk_best_cure.is_none()
            && u128::from(lv.z_rejects)
                >= ctx.total_exact_entries.min(MAX_EXACT_Y_QUERIES as u128));
    if y_worth_it
        && let Some((m_mod, step_w, inv_rn)) = compute_ylift_params(
            ctx.expanded_x_total,
            ctx.c_d,
            ctx.d_raw,
            ctx.e_u256,
            ctx.rn_red,
        )
    {
        lv.escalated = true;
        lv.has_superset = false;
        lv.chunk_search_lo = lv.cur_lo;
        lv.chunk_idx = 0;
        lv.total_chunks = ctx.total_chunks_all;
        lv.m_mod = m_mod;
        lv.step_w = step_w;
        lv.step_z = 0;
        lv.borrow_lo = lv.chunk_search_lo;
        if !build_exact_y_chunk(
            ctx.specs,
            0,
            lv.chunk_search_lo,
            lv.chunk_search_hi,
            inv_rn,
            ctx.c_d,
            ctx.d_raw,
            MAX_EXACT_Y_QUERIES,
            euclid_queries,
        ) {
            if state.valid {
                state.valid = false;
            }
            return Err(EuclidBlockStep::Unsupported);
        }
        return Ok(true);
    }
    Ok(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RangeBoxBound {
    CannotCureAll,
    OnlyHiCanCure,
    MayCureInterior,
}

#[inline]
pub(super) fn req_min_at_rem_q(
    rem_q: u64,
    e_u256: U256,
    c_d: u128,
    r_n: u128,
    r_d: u128,
) -> Option<(U256, u128)> {
    if rem_q == 0 {
        return Some((U256::ZERO, 0_u128));
    }
    let req_min_n = e_u256.mul_u256_u128(u128::from(rem_q))?;
    let notional_min = req_min_n.div_round_u128(c_d, RoundingMode::Up).ok()?;
    let req_min = U256::mul_u128(notional_min, r_n)
        .div_round_u128(r_d, RoundingMode::Up)
        .ok()?;
    Some((req_min_n, req_min))
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn fee_min_at_lo(
    lo: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    f_n: u128,
    f_d: u128,
) -> Option<u128> {
    let lo_e = e_u256.mul_u256_u128(u128::from(lo))?;
    let eg_num_min = match dir {
        PnlDirection::AtMark => Some(lo_e),
        PnlDirection::Favorable => {
            let lo_a = U256::mul_u128(u128::from(lo), a);
            if is_sell {
                lo_e.checked_add(lo_a)
            } else {
                lo_e.checked_sub(lo_a)
            }
        }
        PnlDirection::Adverse => {
            let lo_a = U256::mul_u128(u128::from(lo), a);
            if is_sell {
                lo_e.checked_sub(lo_a)
            } else {
                lo_e.checked_add(lo_a)
            }
        }
    }?;
    let (eg_min, _) = eg_num_min.div_rem_u128(c_d).ok()?;
    let fee_num_min = eg_min.mul_u256_u128(f_n)?;
    fee_num_min.div_round_u128(f_d, RoundingMode::Up).ok()
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn range_cannot_cure(
    lo: u64,
    hi: u64,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
) -> bool {
    if lo > hi {
        return true;
    }
    if e_u256 < U256::from_u128(a) {
        return false;
    }
    let Some(rem_q) = q.checked_sub(hi) else {
        return false;
    };
    let Some((_, req_min)) = req_min_at_rem_q(rem_q, e_u256, c_d, r_n, r_d) else {
        return false;
    };
    let Some(fee_min) = fee_min_at_lo(lo, dir, is_sell, e_u256, a, c_d, f_n, f_d) else {
        return false;
    };
    req_min.saturating_add(fee_min) > target_u
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn range_box_bound(
    lo: u64,
    hi: u64,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
) -> RangeBoxBound {
    let e_ceil = e_u256.div_round_u128(c_d, RoundingMode::Up).ok();
    range_box_bound_with_e_ceil(
        lo, hi, q, dir, is_sell, e_u256, e_ceil, a, c_d, r_n, r_d, r_n, r_d, f_n, f_d, target_u,
    )
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn range_box_bound_only_hi_slow(
    req_min_n: U256,
    e_u256: U256,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    fee_min: u128,
    target_u: u128,
    slack: u128,
) -> RangeBoxBound {
    if slack > 0
        && let Some(e_plus) = e_u256.checked_add(U256::from_u128(c_d - 1))
        && let Some(lhs) = e_plus.mul_u256_u128(r_n)
        && let Some(rhs) = U256::mul_u128(slack, r_d).mul_u256_u128(c_d)
        && lhs <= rhs
    {
        return RangeBoxBound::MayCureInterior;
    }
    let Some(req_prev_n) = req_min_n.checked_add(e_u256) else {
        return RangeBoxBound::MayCureInterior;
    };
    let Ok(notional_prev) = req_prev_n.div_round_u128(c_d, RoundingMode::Up) else {
        return RangeBoxBound::MayCureInterior;
    };
    let Ok(req_prev) = U256::mul_u128(notional_prev, r_n).div_round_u128(r_d, RoundingMode::Up)
    else {
        return RangeBoxBound::MayCureInterior;
    };
    if req_prev.saturating_add(fee_min) > target_u {
        RangeBoxBound::OnlyHiCanCure
    } else {
        RangeBoxBound::MayCureInterior
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn range_box_bound_with_e_ceil(
    lo: u64,
    hi: u64,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    e_ceil: Option<u128>,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    rn_red: u128,
    d_raw: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
) -> RangeBoxBound {
    if lo > hi {
        return RangeBoxBound::CannotCureAll;
    }
    if e_u256 < U256::from_u128(a) {
        return RangeBoxBound::MayCureInterior;
    }
    let Some(rem_q) = q.checked_sub(hi) else {
        return RangeBoxBound::MayCureInterior;
    };
    let Some((req_min_n, req_min)) = req_min_at_rem_q(rem_q, e_u256, c_d, r_n, r_d) else {
        return RangeBoxBound::MayCureInterior;
    };
    let Some(fee_min) = fee_min_at_lo(lo, dir, is_sell, e_u256, a, c_d, f_n, f_d) else {
        return RangeBoxBound::MayCureInterior;
    };
    let sum_hi = req_min.saturating_add(fee_min);
    if sum_hi > target_u {
        return RangeBoxBound::CannotCureAll;
    }
    if hi <= lo {
        return RangeBoxBound::MayCureInterior;
    }
    let slack = target_u - sum_hi;
    if slack > 0
        && let Some(ec) = e_ceil
        && let Some(lhs) = ec.checked_mul(rn_red)
        && let Some(rhs) = slack.checked_mul(d_raw)
        && lhs <= rhs
    {
        return RangeBoxBound::MayCureInterior;
    }
    range_box_bound_only_hi_slow(req_min_n, e_u256, c_d, r_n, r_d, fee_min, target_u, slack)
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn eval_only_hi_can_cure(
    hi: u64,
    k_pnl: Option<u64>,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    state: &mut EuclidBlockState,
) -> EuclidBlockStep {
    if state.valid {
        state.valid = false;
    }
    match plateau_k_cures_eval(
        hi, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
    ) {
        Some(true) => EuclidBlockStep::Exact(Some(hi)),
        Some(false) => EuclidBlockStep::Exact(k_pnl),
        None => EuclidBlockStep::Unsupported,
    }
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn zero_room_box_or_linear_probe(
    k: u64,
    block_end: u64,
    k_pnl: Option<u64>,
    q: u64,
    dir: PnlDirection,
    is_sell: bool,
    e_u256: U256,
    e_ceil: Option<u128>,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    rn_red: u128,
    d_raw: u128,
    f_n: u128,
    f_d: u128,
    target_u: u128,
    evals_used: u32,
    state: &mut EuclidBlockState,
) -> Option<EuclidBlockStep> {
    match range_box_bound_with_e_ceil(
        k + 1,
        block_end,
        q,
        dir,
        is_sell,
        e_u256,
        e_ceil,
        a,
        c_d,
        r_n,
        r_d,
        rn_red,
        d_raw,
        f_n,
        f_d,
        target_u,
    ) {
        RangeBoxBound::CannotCureAll => {
            if state.valid {
                state.valid = false;
            }
            return Some(EuclidBlockStep::Exact(k_pnl));
        }
        RangeBoxBound::OnlyHiCanCure => {
            return Some(eval_only_hi_can_cure(
                block_end, k_pnl, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
                state,
            ));
        }
        RangeBoxBound::MayCureInterior => {}
    }
    let span = u128::from(block_end - k);
    if span <= 8 {
        let scan_hi = if span == 8 { k + 7 } else { block_end };
        let mut probe_evals = evals_used;
        let probe_limit = probe_evals.saturating_add(1);
        let step = match linear_plateau_scan(
            k + 1,
            scan_hi,
            q,
            dir,
            is_sell,
            e_u256,
            a,
            c_d,
            r_n,
            r_d,
            f_n,
            f_d,
            target_u,
            &mut probe_evals,
            probe_limit,
        ) {
            LinearScanResult::Found(kp) => EuclidBlockStep::Exact(Some(kp)),
            LinearScanResult::Exhausted if span < 8 => EuclidBlockStep::Exact(k_pnl),
            LinearScanResult::Exhausted => match plateau_k_cures_eval(
                block_end, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
            ) {
                Some(true) => EuclidBlockStep::Exact(Some(block_end)),
                Some(false) => EuclidBlockStep::LowerBound(block_end),
                None => EuclidBlockStep::Unsupported,
            },
            LinearScanResult::Paused(next_k) => EuclidBlockStep::LowerBound(next_k),
            LinearScanResult::Unsupported => EuclidBlockStep::Unsupported,
        };
        if state.valid {
            state.valid = false;
        }
        return Some(step);
    }
    None
}

#[cold]
#[inline(never)]
fn zero_room_specs_exceed_budget(
    specs: &[RegimeCaseSpec],
    lo: u64,
    hi: u64,
    d_raw: u128,
    total_exact_entries: u128,
    expanded_x_total: u128,
    win_max_val: u128,
) -> bool {
    if total_exact_entries <= EAGER_EXACT_Y_QUERIES {
        if expanded_x_total > 0 && win_max_val > 4_096 {
            return true;
        }
        let mut alive_exact = 0_u128;
        for spec in specs {
            if lo.max(spec.k_lo) <= spec.k_hi.min(hi) {
                for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
                    let cnt = if lx == 0 && rx == d_raw - 1 {
                        1
                    } else {
                        rx - lx + 1
                    };
                    alive_exact = alive_exact.saturating_add(cnt);
                    if alive_exact >= u128::from(EUCLID_OPS_PER_EVAL) {
                        return true;
                    }
                }
            }
        }
        false
    } else {
        if hi.saturating_sub(lo) >= 64 && total_exact_entries > 64 {
            return true;
        }
        let mut total_ivs = 0_usize;
        let mut alive_ivs = 0_u32;
        for spec in specs {
            total_ivs += spec.n_ivs;
            if total_ivs > MAX_Z_LIFT_QUERIES {
                return true;
            }
            if lo.max(spec.k_lo) <= spec.k_hi.min(hi) {
                alive_ivs = alive_ivs.saturating_add(spec.n_ivs as u32);
                if alive_ivs >= EUCLID_OPS_PER_EVAL {
                    return true;
                }
            }
        }
        false
    }
}

#[cold]
#[inline(never)]
fn zero_room_alive_queries_exceed_budget(
    euclid_queries: &[EuclidQueryEntry],
    lo: u64,
    hi: u64,
) -> bool {
    let mut alive_queries = 0_u32;
    for qe in euclid_queries {
        let eff_lo = lo.max(qe.k_lo);
        let eff_hi = qe.k_hi.min(hi);
        if eff_lo <= eff_hi {
            alive_queries += 1;
            if alive_queries >= EUCLID_OPS_PER_EVAL {
                return true;
            }
        }
    }
    false
}

#[cold]
#[inline(never)]
fn zero_room_uncached_exceed_budget(
    euclid_queries: &[EuclidQueryEntry],
    cur_lo: u64,
    borrow_lo: u64,
    search_hi: u64,
    euclid_ops: u32,
) -> bool {
    let mut need = 0_u32;
    for qe in euclid_queries {
        let eff_hi = qe.k_hi.min(search_hi);
        let eff_lo = if qe.is_borrow {
            cur_lo.max(borrow_lo).max(qe.k_lo)
        } else {
            cur_lo.max(qe.k_lo)
        };
        if eff_lo <= eff_hi
            && !(qe.solved_from != 0
                && qe.solved_from <= eff_lo
                && (qe.cached_hit == 0 || qe.cached_hit >= eff_lo))
        {
            need += 1;
            if euclid_ops + need >= EUCLID_OPS_PER_EVAL {
                return true;
            }
        }
    }
    false
}

/// Solves for the smallest `k' in (k + 1)..=block_end` satisfying the margin leg inside a
/// constant-PnL plateau (`Favorable` with `a < c_d`, `AtMark` with `a = 0`, or `Adverse`
/// with `a < c_d` plus global `U256` lower-bound pruning), or jumps straight to `k_pnl` / `None`
/// when no point in the plateau / remaining level satisfies the margin leg.
///
/// Charges `+1` to `*evals_used` for every failed candidate verification (`plateau_k_cures` or
/// periodic scan lot) up to `eval_limit`, stopping immediately and returning
/// `EuclidBlockStep::LowerBound(next_k)` as soon as `*evals_used >= eval_limit`.
#[allow(clippy::too_many_arguments)]
pub(super) fn exact_next_cure_in_pnl_block_inner(
    pos: &PositionSnapshot,
    k: u64,
    block_end: u64,
    k_pnl: Option<u64>,
    e_u256: U256,
    dir: PnlDirection,
    a_u256: U256,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    proj_collateral: i128,
    base_other_req: i128,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_frames: &mut Vec<EuclidModFrame>,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
) -> EuclidBlockStep {
    let mut local_state = EuclidBlockState::empty();
    exact_next_cure_in_pnl_block_with_state(
        pos,
        k,
        block_end,
        k_pnl,
        e_u256,
        dir,
        a_u256,
        c_d,
        r_n,
        r_d,
        taker_fee_num,
        taker_fee_den,
        proj_collateral,
        base_other_req,
        evals_used,
        eval_limit,
        euclid_frames,
        euclid_queries,
        &mut local_state,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exact_next_cure_in_pnl_block_with_state(
    pos: &PositionSnapshot,
    k: u64,
    block_end: u64,
    k_pnl: Option<u64>,
    e_u256: U256,
    dir: PnlDirection,
    a_u256: U256,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    proj_collateral: i128,
    base_other_req: i128,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_frames: &mut Vec<EuclidModFrame>,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    state: &mut EuclidBlockState,
) -> EuclidBlockStep {
    if block_end <= k || e_u256.is_zero() || c_d == 0 || r_n == 0 || r_d == 0 {
        return EuclidBlockStep::Unsupported;
    }
    let Ok(f_n) = u128::try_from(taker_fee_num) else {
        return EuclidBlockStep::Unsupported;
    };
    let Ok(f_d) = u128::try_from(taker_fee_den) else {
        return EuclidBlockStep::Unsupported;
    };
    if f_d == 0 {
        return EuclidBlockStep::Unsupported;
    }
    let q = pos.quantity_lots.unsigned_abs();
    if block_end > q {
        return EuclidBlockStep::Unsupported;
    }
    if dir != PnlDirection::AtMark && a_u256.is_zero() {
        return EuclidBlockStep::Unsupported;
    }
    let is_sell = pos.quantity_lots > 0;
    let lhs_rate = U256::mul_u128(r_n, f_d);
    let rhs_rate = U256::mul_u128(f_n, r_d);

    // Global U256 continuous lower-bound prune for Adverse (`a > 0`, even when `a >= c_d`).
    if dir == PnlDirection::Adverse {
        let Some(col_headroom) = proj_collateral.checked_sub(base_other_req) else {
            return EuclidBlockStep::Unsupported;
        };
        if col_headroom < 0 {
            return EuclidBlockStep::Exact(None);
        }
        let headroom_u = col_headroom as u128;
        if lhs_rate <= rhs_rate && (!is_sell || f_n < f_d) {
            let k1 = k + 1;
            let rem_k1 = u128::from(q - k1);
            if let Some(k1_e) = e_u256.mul_u256_u128(u128::from(k1))
                && let Some(k1_a) = a_u256.mul_u256_u128(u128::from(k1))
                && let Some(k1_e_exec) = if is_sell {
                    k1_e.checked_sub(k1_a)
                } else {
                    k1_e.checked_add(k1_a)
                }
                && k1_e_exec >= U256::from_u128(c_d - 1)
                && let Some(eg_min) = k1_e_exec.checked_sub(U256::from_u128(c_d - 1))
                && let Some(term_m) = e_u256
                    .mul_u256_u128(rem_k1)
                    .and_then(|v| v.mul_u256_u128(r_n))
                    .and_then(|v| v.mul_u256_u128(f_d))
                && let Some(term_f) = eg_min.mul_u256_u128(f_n).and_then(|v| v.mul_u256_u128(r_d))
                && let Some(term_p) = k1_a.mul_u256_u128(r_d).and_then(|v| v.mul_u256_u128(f_d))
                && let Some(sum_num) = term_m
                    .checked_add(term_f)
                    .and_then(|v| v.checked_add(term_p))
                && let Some(rhs_cap) = U256::mul_u128(r_d, f_d)
                    .mul_u256_u128(c_d)
                    .and_then(|v| v.mul_u256_u128(headroom_u))
                && sum_num > rhs_cap
            {
                return EuclidBlockStep::Exact(None);
            }
        }
    }

    if a_u256 >= U256::from_u128(c_d) {
        return EuclidBlockStep::Unsupported;
    }
    let a = match dir {
        PnlDirection::AtMark => 0_u128,
        PnlDirection::Favorable | PnlDirection::Adverse => a_u256.lo,
    };

    let (c_pnl, pnl_vs_mark_i, eg_off_base, exact_no_cure_k) = match dir {
        PnlDirection::AtMark => (0_u128, 0_i128, 0_i128, None),
        PnlDirection::Favorable => {
            let Ok((c_pnl_u256, _)) = U256::mul_u128(u128::from(k), a).div_rem_u128(c_d) else {
                return EuclidBlockStep::Unsupported;
            };
            if c_pnl_u256.hi != 0 {
                return EuclidBlockStep::Unsupported;
            }
            let c_p = c_pnl_u256.lo;
            let Ok(c_p_i) = i128::try_from(c_p) else {
                return EuclidBlockStep::Unsupported;
            };
            let off = if is_sell {
                c_p_i
            } else {
                let Some(neg_off) = c_p_i.checked_add(1).and_then(|v| v.checked_neg()) else {
                    return EuclidBlockStep::Unsupported;
                };
                neg_off
            };
            (c_p, c_p_i, off, k_pnl)
        }
        PnlDirection::Adverse => {
            let k1 = k + 1;
            let Ok(c_adv) = U256::mul_u128(u128::from(k1), a).div_round_u128(c_d, RoundingMode::Up)
            else {
                return EuclidBlockStep::Unsupported;
            };
            let Ok(c_adv_i) = i128::try_from(c_adv) else {
                return EuclidBlockStep::Unsupported;
            };
            let Some(neg_pnl) = c_adv_i.checked_neg() else {
                return EuclidBlockStep::Unsupported;
            };
            let off = if is_sell { neg_pnl } else { c_adv_i - 1 };
            (c_adv, neg_pnl, off, None)
        }
    };

    let Some(target_s) = proj_collateral
        .checked_sub(base_other_req)
        .and_then(|v| v.checked_add(pnl_vs_mark_i))
    else {
        return EuclidBlockStep::Unsupported;
    };
    if target_s < 0 {
        return EuclidBlockStep::Exact(exact_no_cure_k);
    }
    let Ok(target_u) = u128::try_from(target_s) else {
        return EuclidBlockStep::Unsupported;
    };

    let Ok((e_div_cd, e_mod_cd)) = e_u256.div_rem_u128(c_d) else {
        return EuclidBlockStep::Unsupported;
    };

    if e_mod_cd == 0 {
        if e_div_cd.hi != 0 || e_div_cd.lo == 0 {
            return EuclidBlockStep::Unsupported;
        }
        let e_q = e_div_cd.lo;

        // For short adverse with e_mod_cd == 0, `kp * a == c_adv * c_d` at `block_end` raises
        // `exec_gross` by 1 vs `(c_adv - 1)`. Handle 1-lot blocks with exact `+c_adv`, or narrow
        // multi-lot blocks to `block_end - 1` with `k_pnl = Some(block_end)` so every point in
        // `(k + 1)..=eff_block_end` has exact offset `+(c_adv - 1)`.
        let (eff_block_end, eff_k_pnl, eg_off) = if dir == PnlDirection::Adverse && !is_sell {
            let be_a = U256::mul_u128(u128::from(block_end), a);
            let target_prod = U256::mul_u128(c_pnl, c_d);
            if be_a == target_prod {
                if block_end == k + 1 {
                    (block_end, k_pnl, eg_off_base + 1)
                } else {
                    (block_end - 1, Some(block_end), eg_off_base)
                }
            } else {
                (block_end, k_pnl, eg_off_base)
            }
        } else {
            (block_end, k_pnl, eg_off_base)
        };

        if lhs_rate == rhs_rate {
            let g_r = gcd_u128(r_n, r_d);
            let rn_red = r_n / g_r;
            let d_raw = r_d / g_r;

            let n_slope = U256::mul_u128(e_q, rn_red);
            let Ok((_, step)) = n_slope.div_rem_u128(d_raw) else {
                return EuclidBlockStep::Unsupported;
            };

            let q_eq = U256::mul_u128(u128::from(q), e_q);
            let Some(n1) = q_eq.mul_u256_u128(rn_red) else {
                return EuclidBlockStep::Unsupported;
            };
            let Ok((q1_u256, rem1)) = n1.div_rem_u128(d_raw) else {
                return EuclidBlockStep::Unsupported;
            };
            if q1_u256.hi != 0 {
                return EuclidBlockStep::Unsupported;
            }
            let Ok(q1) = i128::try_from(q1_u256.lo) else {
                return EuclidBlockStep::Unsupported;
            };

            let (q2, rem2) = if eg_off >= 0 {
                let n2 = U256::mul_u128(eg_off as u128, rn_red);
                let Ok((q2_u256, r2)) = n2.div_rem_u128(d_raw) else {
                    return EuclidBlockStep::Unsupported;
                };
                if q2_u256.hi != 0 {
                    return EuclidBlockStep::Unsupported;
                }
                let Ok(q2_i) = i128::try_from(q2_u256.lo) else {
                    return EuclidBlockStep::Unsupported;
                };
                (q2_i, r2)
            } else {
                let abs_off = eg_off.unsigned_abs();
                let n2_abs = U256::mul_u128(abs_off, rn_red);
                let Ok((q_abs_u256, rem_abs)) = n2_abs.div_rem_u128(d_raw) else {
                    return EuclidBlockStep::Unsupported;
                };
                if q_abs_u256.hi != 0 {
                    return EuclidBlockStep::Unsupported;
                }
                let Ok(q_abs) = i128::try_from(q_abs_u256.lo) else {
                    return EuclidBlockStep::Unsupported;
                };
                if rem_abs == 0 {
                    (-q_abs, 0_u128)
                } else {
                    let Some(q_neg) = q_abs.checked_add(1) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    (-q_neg, d_raw - rem_abs)
                }
            };

            let Some(need) = q1.checked_add(q2).and_then(|b| target_s.checked_sub(b)) else {
                return EuclidBlockStep::Unsupported;
            };
            if need < 0 {
                return EuclidBlockStep::Exact(exact_no_cure_k);
            }
            if need >= 3 {
                return EuclidBlockStep::Exact(Some(k + 1));
            }

            let b = if rem2 == 0 { d_raw } else { d_raw - rem2 };
            let mut best: Option<u64> = None;
            let mut consider = |lo_r: u128, hi_r: u128| {
                if let Some(hit) = min_k_with_mod_in_range(
                    k + 1,
                    eff_block_end,
                    step,
                    d_raw,
                    lo_r,
                    hi_r,
                    euclid_frames,
                ) {
                    best = Some(best.map_or(hit, |prev| prev.min(hit)));
                }
            };

            match need {
                0 => {
                    if rem1 == 0 && rem2 == 0 {
                        consider(0, 0);
                    }
                }
                1 => {
                    if rem2 == 0 {
                        if rem1 <= 1 {
                            consider(0, d_raw - 1);
                        } else {
                            consider(0, 0);
                            consider(rem1, d_raw - 1);
                        }
                    } else if rem1 <= b {
                        consider(rem1, b);
                    }
                }
                2 => {
                    if rem2 == 0 || b + 1 >= rem1 {
                        consider(0, d_raw - 1);
                    } else {
                        consider(0, b);
                        consider(rem1, d_raw - 1);
                    }
                }
                _ => unreachable!(),
            }

            return EuclidBlockStep::Exact(best.or(eff_k_pnl));
        }

        if lhs_rate < rhs_rate {
            let k1 = k + 1;
            let rem_k1 = u128::from(q - k1);
            let k1_eq = match u128::from(k1).checked_mul(e_q) {
                Some(v) => v,
                None => return EuclidBlockStep::Unsupported,
            };
            let eg_k1 = if eg_off >= 0 {
                let Some(v) = k1_eq.checked_add(eg_off as u128) else {
                    return EuclidBlockStep::Unsupported;
                };
                v
            } else {
                let Some(v) = k1_eq.checked_sub(eg_off.unsigned_abs()) else {
                    return EuclidBlockStep::Unsupported;
                };
                v
            };
            let rd_fd = U256::mul_u128(r_d, f_d);
            let Some(term_m) = U256::mul_u128(rem_k1, e_q)
                .mul_u256_u128(r_n)
                .and_then(|v| v.mul_u256_u128(f_d))
            else {
                return EuclidBlockStep::Unsupported;
            };
            let Some(term_f) = U256::mul_u128(eg_k1, f_n).mul_u256_u128(r_d) else {
                return EuclidBlockStep::Unsupported;
            };
            let Some(sum_num) = term_m.checked_add(term_f) else {
                return EuclidBlockStep::Unsupported;
            };
            let Some(rhs_cap) = rd_fd.mul_u256_u128(target_u) else {
                return EuclidBlockStep::Unsupported;
            };
            if sum_num > rhs_cap {
                return EuclidBlockStep::Exact(eff_k_pnl);
            }

            let eq_rn = U256::mul_u128(e_q, r_n);
            let eq_fn = U256::mul_u128(e_q, f_n);
            let p_m = r_d / gcd_u256_u128(eq_rn, r_d);
            let p_f = f_d / gcd_u256_u128(eq_fn, f_d);
            let g_p = gcd_u128(p_m, p_f);
            let Some(period) = (p_m / g_p).checked_mul(p_f) else {
                return EuclidBlockStep::Unsupported;
            };
            const LINEAR_SCAN_PER_EVAL: u32 = 8;
            if period <= 64 {
                let scan_hi = eff_block_end.min(k.saturating_add(period as u64));
                let mut rejects = 0_u32;
                for kp in k1..=scan_hi {
                    if *evals_used >= eval_limit {
                        return EuclidBlockStep::LowerBound(kp);
                    }
                    let rem_kp = u128::from(q - kp);
                    let Some(req_num) = U256::mul_u128(rem_kp, e_q).mul_u256_u128(r_n) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    let Ok(req_kp) = req_num.div_round_u128(r_d, RoundingMode::Up) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    let Some(kp_eq) = u128::from(kp).checked_mul(e_q) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    let eg_kp = if eg_off >= 0 {
                        let Some(v) = kp_eq.checked_add(eg_off as u128) else {
                            return EuclidBlockStep::Unsupported;
                        };
                        v
                    } else {
                        let Some(v) = kp_eq.checked_sub(eg_off.unsigned_abs()) else {
                            return EuclidBlockStep::Unsupported;
                        };
                        v
                    };
                    let Ok(fee_kp) =
                        U256::mul_u128(eg_kp, f_n).div_round_u128(f_d, RoundingMode::Up)
                    else {
                        return EuclidBlockStep::Unsupported;
                    };
                    let Some(total) = req_kp.checked_add(fee_kp) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    if total <= target_u {
                        return EuclidBlockStep::Exact(Some(kp));
                    }
                    rejects += 1;
                    if rejects >= LINEAR_SCAN_PER_EVAL {
                        rejects = 0;
                        *evals_used += 1;
                        if *evals_used >= eval_limit {
                            return if kp >= scan_hi {
                                EuclidBlockStep::Exact(eff_k_pnl)
                            } else {
                                EuclidBlockStep::LowerBound(kp + 1)
                            };
                        }
                    }
                }
                return EuclidBlockStep::Exact(eff_k_pnl);
            }
        }

        return EuclidBlockStep::Unsupported;
    }

    // General fractional-mark case (`e_mod_cd != 0`).
    if lhs_rate == rhs_rate {
        let g_r = gcd_u128(r_n, r_d);
        let rn_red = r_n / g_r;
        let d_raw = r_d / g_r;
        if rn_red >= d_raw {
            return EuclidBlockStep::Unsupported;
        }
        let e_ceil = if e_div_cd.hi == 0 {
            e_div_cd.lo.checked_add(1)
        } else {
            None
        };

        let Some(q_e) = e_u256.mul_u256_u128(u128::from(q)) else {
            return EuclidBlockStep::Unsupported;
        };
        let Ok((m_q_u256, r_q)) = q_e.div_rem_u128(c_d) else {
            return EuclidBlockStep::Unsupported;
        };
        if m_q_u256.hi != 0 {
            return EuclidBlockStep::Unsupported;
        }
        let m_q = m_q_u256.lo;

        let n1 = U256::mul_u128(m_q, rn_red);
        let Ok((q1_u256, rem1)) = n1.div_rem_u128(d_raw) else {
            return EuclidBlockStep::Unsupported;
        };
        if q1_u256.hi != 0 {
            return EuclidBlockStep::Unsupported;
        }
        let Ok(q1) = i128::try_from(q1_u256.lo) else {
            return EuclidBlockStep::Unsupported;
        };

        let (q1_hi, rem1_hi) = if r_q > 0 {
            let Some(m_q_hi) = m_q.checked_add(1) else {
                return EuclidBlockStep::Unsupported;
            };
            let n1_hi = U256::mul_u128(m_q_hi, rn_red);
            let Ok((q1_hi_u256, rem1_hi)) = n1_hi.div_rem_u128(d_raw) else {
                return EuclidBlockStep::Unsupported;
            };
            if q1_hi_u256.hi != 0 {
                return EuclidBlockStep::Unsupported;
            }
            let Ok(q1_hi) = i128::try_from(q1_hi_u256.lo) else {
                return EuclidBlockStep::Unsupported;
            };
            (q1_hi, rem1_hi)
        } else {
            (0_i128, 0_u128)
        };

        let compute_q2_rem2 = |off: i128| -> Option<(i128, u128)> {
            if off >= 0 {
                let n2 = U256::mul_u128(off as u128, rn_red);
                let (q2_u256, r2) = n2.div_rem_u128(d_raw).ok()?;
                if q2_u256.hi != 0 {
                    return None;
                }
                Some((i128::try_from(q2_u256.lo).ok()?, r2))
            } else {
                let n2_abs = U256::mul_u128(off.unsigned_abs(), rn_red);
                let (q_abs_u256, rem_abs) = n2_abs.div_rem_u128(d_raw).ok()?;
                if q_abs_u256.hi != 0 {
                    return None;
                }
                let q_abs = i128::try_from(q_abs_u256.lo).ok()?;
                if rem_abs == 0 {
                    Some((-q_abs, 0_u128))
                } else {
                    let q_neg = q_abs.checked_add(1)?;
                    Some((-q_neg, d_raw - rem_abs))
                }
            }
        };

        // Split exec_gross into `eg_off_main` (conservative upper bound, always a cure) and
        // optional `eg_off_borrow` (1 unit smaller, conditional on `(r_k, r_a)` / `rem_neg`).
        let (eg_off_main, eg_off_borrow, r_a_lo, r_a_hi, rem_neg_min, rem_neg_max) = match dir {
            PnlDirection::AtMark => (0_i128, None, 0_u128, 0_u128, 0_u128, 0_u128),
            PnlDirection::Favorable => {
                let c_pnl_cd = U256::mul_u128(c_pnl, c_d);
                let Some(r_a_lo_u) = U256::mul_u128(u128::from(k + 1), a).checked_sub(c_pnl_cd)
                else {
                    return EuclidBlockStep::Unsupported;
                };
                let Some(r_a_hi_u) = U256::mul_u128(u128::from(block_end), a).checked_sub(c_pnl_cd)
                else {
                    return EuclidBlockStep::Unsupported;
                };
                if r_a_lo_u.hi != 0 || r_a_lo_u.lo >= c_d || r_a_hi_u.hi != 0 || r_a_hi_u.lo >= c_d
                {
                    return EuclidBlockStep::Unsupported;
                }
                if is_sell {
                    let Some(main_off) = pnl_vs_mark_i.checked_add(1) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    (
                        main_off,
                        Some(pnl_vs_mark_i),
                        r_a_lo_u.lo,
                        r_a_hi_u.lo,
                        0,
                        0,
                    )
                } else {
                    let Some(main_off) = pnl_vs_mark_i.checked_neg() else {
                        return EuclidBlockStep::Unsupported;
                    };
                    let Some(borrow_off) =
                        pnl_vs_mark_i.checked_add(1).and_then(|v| v.checked_neg())
                    else {
                        return EuclidBlockStep::Unsupported;
                    };
                    (main_off, Some(borrow_off), r_a_lo_u.lo, r_a_hi_u.lo, 0, 0)
                }
            }
            PnlDirection::Adverse => {
                let c_adv_cd = U256::mul_u128(c_pnl, c_d);
                let Some(rem_neg_max_u) =
                    c_adv_cd.checked_sub(U256::mul_u128(u128::from(k + 1), a))
                else {
                    return EuclidBlockStep::Unsupported;
                };
                let Some(rem_neg_min_u) =
                    c_adv_cd.checked_sub(U256::mul_u128(u128::from(block_end), a))
                else {
                    return EuclidBlockStep::Unsupported;
                };
                if rem_neg_max_u.hi != 0
                    || rem_neg_max_u.lo >= c_d
                    || rem_neg_min_u.hi != 0
                    || rem_neg_min_u.lo >= c_d
                {
                    return EuclidBlockStep::Unsupported;
                }
                if is_sell {
                    let Some(main_off) = pnl_vs_mark_i.checked_add(1) else {
                        return EuclidBlockStep::Unsupported;
                    };
                    (
                        main_off,
                        Some(pnl_vs_mark_i),
                        0,
                        0,
                        rem_neg_min_u.lo,
                        rem_neg_max_u.lo,
                    )
                } else {
                    let Some(main_off) = pnl_vs_mark_i.checked_neg() else {
                        return EuclidBlockStep::Unsupported;
                    };
                    (
                        main_off,
                        Some(main_off - 1),
                        0,
                        0,
                        rem_neg_min_u.lo,
                        rem_neg_max_u.lo,
                    )
                }
            }
        };

        let Some((q2_main, rem2_main)) = compute_q2_rem2(eg_off_main) else {
            return EuclidBlockStep::Unsupported;
        };
        let Some(need_main_a) = q1
            .checked_add(q2_main)
            .and_then(|b| target_s.checked_sub(b))
        else {
            return EuclidBlockStep::Unsupported;
        };
        let need_main_b = if r_q > 0 {
            let Some(n) = q1_hi
                .checked_add(q2_main)
                .and_then(|b| target_s.checked_sub(b))
            else {
                return EuclidBlockStep::Unsupported;
            };
            n
        } else {
            -1
        };

        if (r_q == 0 && need_main_a >= 3) || (r_q > 0 && need_main_a >= 3 && need_main_b >= 3) {
            return EuclidBlockStep::Exact(Some(k + 1));
        }

        let mut specs = [RegimeCaseSpec {
            ivs: [(0, 0); 4],
            n_ivs: 0,
            r_lo: 0,
            r_hi: 0,
            k_lo: 0,
            k_hi: 0,
            is_borrow: false,
        }; 4];
        let mut n_specs = 0_usize;

        let b_main = if rem2_main == 0 {
            d_raw
        } else {
            d_raw - rem2_main
        };
        let (ivs_ma, n_ma) = compute_mod_intervals(need_main_a, rem1, rem2_main, d_raw, b_main);
        if n_ma > 0 {
            let mut ivs4 = [(0_u128, 0_u128); 4];
            ivs4[..n_ma].copy_from_slice(&ivs_ma[..n_ma]);
            specs[n_specs] = RegimeCaseSpec {
                ivs: ivs4,
                n_ivs: n_ma,
                r_lo: r_q,
                r_hi: c_d - 1,
                k_lo: k + 1,
                k_hi: block_end,
                is_borrow: false,
            };
            n_specs += 1;
        }
        let (ivs_mb, n_mb) = if r_q > 0 {
            compute_mod_intervals(need_main_b, rem1_hi, rem2_main, d_raw, b_main)
        } else {
            ([(0, 0); 2], 0)
        };
        if n_mb > 0 {
            let mut ivs4 = [(0_u128, 0_u128); 4];
            ivs4[..n_mb].copy_from_slice(&ivs_mb[..n_mb]);
            specs[n_specs] = RegimeCaseSpec {
                ivs: ivs4,
                n_ivs: n_mb,
                r_lo: 0,
                r_hi: r_q - 1,
                k_lo: k + 1,
                k_hi: block_end,
                is_borrow: false,
            };
            n_specs += 1;
        }

        if let Some(off_b) = eg_off_borrow {
            let Some((q2_borrow, rem2_borrow)) = compute_q2_rem2(off_b) else {
                return EuclidBlockStep::Unsupported;
            };
            let b_borrow = if rem2_borrow == 0 {
                d_raw
            } else {
                d_raw - rem2_borrow
            };
            let intersect_borrow =
                |base_r_lo: u128, base_r_hi: u128| -> Option<(u128, u128, u64, u64)> {
                    match (dir, is_sell) {
                        (PnlDirection::AtMark, _) => None,
                        (PnlDirection::Favorable, false) => {
                            if r_a_hi == 0 {
                                return None;
                            }
                            let eff_r_lo = base_r_lo;
                            let eff_r_hi = base_r_hi.min(r_a_hi - 1);
                            if eff_r_lo > eff_r_hi {
                                return None;
                            }
                            let k_lo_b = if eff_r_lo > 0 {
                                let num = U256::mul_u128(c_pnl, c_d)
                                    .checked_add(U256::from_u128(eff_r_lo))?
                                    .checked_add(U256::ONE)?;
                                let min_kp = num.div_round_u128(a, RoundingMode::Up).ok()?;
                                u64::try_from(min_kp).ok()?.max(k + 1)
                            } else {
                                k + 1
                            };
                            (k_lo_b <= block_end).then_some((eff_r_lo, eff_r_hi, k_lo_b, block_end))
                        }
                        (PnlDirection::Favorable, true) => {
                            let eff_r_lo = base_r_lo;
                            let eff_r_hi = base_r_hi.min(c_d - 1 - r_a_lo);
                            if eff_r_lo > eff_r_hi {
                                return None;
                            }
                            let num = U256::mul_u128(c_pnl, c_d)
                                .checked_add(U256::from_u128(c_d))?
                                .checked_sub(U256::from_u128(eff_r_lo))?
                                .checked_sub(U256::ONE)?;
                            let (max_kp_u, _) = num.div_rem_u128(a).ok()?;
                            let k_hi_b = if max_kp_u.hi == 0 {
                                u64::try_from(max_kp_u.lo).map_or(block_end, |v| v.min(block_end))
                            } else {
                                block_end
                            };
                            (k < k_hi_b).then_some((eff_r_lo, eff_r_hi, k + 1, k_hi_b))
                        }
                        (PnlDirection::Adverse, false) => {
                            if rem_neg_max == 0 {
                                return None;
                            }
                            let eff_r_lo = base_r_lo;
                            let eff_r_hi = base_r_hi.min(rem_neg_max - 1);
                            if eff_r_lo > eff_r_hi {
                                return None;
                            }
                            let num = U256::mul_u128(c_pnl, c_d)
                                .checked_sub(U256::from_u128(eff_r_lo))?
                                .checked_sub(U256::ONE)?;
                            let (max_kp_u, _) = num.div_rem_u128(a).ok()?;
                            let k_hi_b = if max_kp_u.hi == 0 {
                                u64::try_from(max_kp_u.lo).map_or(block_end, |v| v.min(block_end))
                            } else {
                                block_end
                            };
                            (k < k_hi_b).then_some((eff_r_lo, eff_r_hi, k + 1, k_hi_b))
                        }
                        (PnlDirection::Adverse, true) => {
                            let eff_r_lo = base_r_lo;
                            let eff_r_hi = base_r_hi.min(c_d - 1 - rem_neg_min);
                            if eff_r_lo > eff_r_hi {
                                return None;
                            }
                            let k_lo_b = if eff_r_lo > 0 {
                                let num = U256::mul_u128(c_pnl - 1, c_d)
                                    .checked_add(U256::from_u128(eff_r_lo))?
                                    .checked_add(U256::ONE)?;
                                let min_kp = num.div_round_u128(a, RoundingMode::Up).ok()?;
                                u64::try_from(min_kp).ok()?.max(k + 1)
                            } else {
                                k + 1
                            };
                            (k_lo_b <= block_end).then_some((eff_r_lo, eff_r_hi, k_lo_b, block_end))
                        }
                    }
                };

            let Some(need_borrow_a) = q1
                .checked_add(q2_borrow)
                .and_then(|b| target_s.checked_sub(b))
            else {
                return EuclidBlockStep::Unsupported;
            };
            let (ivs_ba_raw, n_ba_raw) =
                compute_mod_intervals(need_borrow_a, rem1, rem2_borrow, d_raw, b_borrow);
            let (ivs_ba, n_ba) = subtract_intervals(&ivs_ba_raw, n_ba_raw, &ivs_ma, n_ma);
            if n_ba > 0
                && let Some((eff_r_lo, eff_r_hi, k_lo_b, k_hi_b)) = intersect_borrow(r_q, c_d - 1)
            {
                specs[n_specs] = RegimeCaseSpec {
                    ivs: ivs_ba,
                    n_ivs: n_ba,
                    r_lo: eff_r_lo,
                    r_hi: eff_r_hi,
                    k_lo: k_lo_b,
                    k_hi: k_hi_b,
                    is_borrow: true,
                };
                n_specs += 1;
            }
            if r_q > 0 {
                let Some(need_borrow_b) = q1_hi
                    .checked_add(q2_borrow)
                    .and_then(|b| target_s.checked_sub(b))
                else {
                    return EuclidBlockStep::Unsupported;
                };
                let (ivs_bb_raw, n_bb_raw) =
                    compute_mod_intervals(need_borrow_b, rem1_hi, rem2_borrow, d_raw, b_borrow);
                let (ivs_bb, n_bb) = subtract_intervals(&ivs_bb_raw, n_bb_raw, &ivs_mb, n_mb);
                if n_bb > 0
                    && let Some((eff_r_lo, eff_r_hi, k_lo_b, k_hi_b)) = intersect_borrow(0, r_q - 1)
                {
                    specs[n_specs] = RegimeCaseSpec {
                        ivs: ivs_bb,
                        n_ivs: n_bb,
                        r_lo: eff_r_lo,
                        r_hi: eff_r_hi,
                        k_lo: k_lo_b,
                        k_hi: k_hi_b,
                        is_borrow: true,
                    };
                    n_specs += 1;
                }
            }
        }

        if n_specs == 0 {
            if state.valid {
                state.valid = false;
            }
            return EuclidBlockStep::Exact(k_pnl);
        }
        let mut zero_room_box_checked = false;
        if !state.valid && *evals_used >= eval_limit {
            if let Some(step) = zero_room_box_or_linear_probe(
                k,
                block_end,
                k_pnl,
                q,
                dir,
                is_sell,
                e_u256,
                e_ceil,
                a,
                c_d,
                r_n,
                r_d,
                rn_red,
                d_raw,
                f_n,
                f_d,
                target_u,
                *evals_used,
                state,
            ) {
                return step;
            }
            zero_room_box_checked = true;
        }

        let mut n_full_cd = 0_usize;
        let mut expanded_x_total = 0_u128;
        for spec in &specs[..n_specs] {
            for &(lx, rx) in &spec.ivs[..spec.n_ivs] {
                if lx == 0 && rx == d_raw - 1 {
                    n_full_cd += 1;
                } else {
                    expanded_x_total = expanded_x_total.saturating_add(rx - lx + 1);
                }
            }
        }
        let total_exact_entries = (n_full_cd as u128).saturating_add(expanded_x_total);

        let dir_code: u8 = match dir {
            PnlDirection::Favorable => 0,
            PnlDirection::AtMark => 1,
            PnlDirection::Adverse => 2,
        };
        let total_chunks_all = if total_exact_entries == 0 {
            1_usize
        } else {
            let chunks_u128 = 1_u128 + (total_exact_entries - 1) / (MAX_EXACT_Y_QUERIES as u128);
            usize::try_from(chunks_u128).unwrap_or(usize::MAX)
        };
        let z_escalate_threshold: u128 = (total_exact_entries / 32).max(5);

        macro_rules! make_prob_ctx {
            () => {
                EuclidProblemCtx {
                    specs: &specs[..n_specs],
                    q,
                    k_pnl,
                    block_end,
                    dir,
                    dir_code,
                    is_sell,
                    e_u256,
                    a,
                    c_d,
                    c_pnl,
                    rn_red,
                    d_raw,
                    r_n,
                    r_d,
                    f_n,
                    f_d,
                    target_u,
                    expanded_x_total,
                    total_exact_entries,
                    total_chunks_all,
                }
            };
        }

        let mut st_escalated;
        let mut st_has_superset;
        let mut st_z_rejects = 0_u32;
        let mut st_chunk_idx = 0_usize;
        let mut st_total_chunks;
        let mut st_chunk_search_lo = k + 1;
        let mut st_chunk_search_hi = block_end;
        let mut st_chunk_best_cure: Option<u64> = None;
        let mut st_cur_lo = k + 1;
        let mut st_borrow_lo = k + 1;
        let mut st_m_mod;
        let mut st_step_w;
        let mut st_step_z;

        macro_rules! pack_lv {
            () => {
                LocalEuclidVars {
                    escalated: st_escalated,
                    has_superset: st_has_superset,
                    z_rejects: st_z_rejects,
                    chunk_idx: st_chunk_idx,
                    total_chunks: st_total_chunks,
                    chunk_search_lo: st_chunk_search_lo,
                    chunk_search_hi: st_chunk_search_hi,
                    chunk_best_cure: st_chunk_best_cure,
                    cur_lo: st_cur_lo,
                    borrow_lo: st_borrow_lo,
                    m_mod: st_m_mod,
                    step_w: st_step_w,
                    step_z: st_step_z,
                }
            };
        }
        macro_rules! unpack_lv {
            ($lv:expr) => {{
                let lv = $lv;
                st_escalated = lv.escalated;
                st_has_superset = lv.has_superset;
                st_z_rejects = lv.z_rejects;
                st_chunk_idx = lv.chunk_idx;
                st_total_chunks = lv.total_chunks;
                st_chunk_search_lo = lv.chunk_search_lo;
                st_chunk_search_hi = lv.chunk_search_hi;
                st_chunk_best_cure = lv.chunk_best_cure;
                st_cur_lo = lv.cur_lo;
                st_borrow_lo = lv.borrow_lo;
                st_m_mod = lv.m_mod;
                st_step_w = lv.step_w;
                st_step_z = lv.step_z;
            }};
        }

        if euclid_queries.capacity() < MAX_EXACT_Y_QUERIES {
            euclid_queries.reserve_exact(MAX_EXACT_Y_QUERIES);
        }
        let cache_matches = state.valid
            && state.dir == dir_code
            && state.c_pnl == c_pnl
            && state.target_u == target_u
            && block_end <= state.block_end
            && (k + 1) >= state.chunk_search_lo
            && !state
                .chunk_best_cure
                .is_some_and(|bc| k >= bc || bc > block_end)
            && (k < state.chunk_search_hi
                || state
                    .chunk_best_cure
                    .is_some_and(|bc| bc == k + 1 && bc <= block_end))
            && (state.escalated || !euclid_queries.is_empty());

        let mut effective_eval_limit = eval_limit;
        let mut zero_room_probe_saved_evals: Option<u32> = None;
        if cache_matches {
            let prob_ctx = make_prob_ctx!();
            match resume_euclid_state(k, &prob_ctx, evals_used, eval_limit, euclid_queries, state) {
                Ok(lv) => unpack_lv!(lv),
                Err(step) => return step,
            }
        } else {
            let mut box_checked = zero_room_box_checked;
            if *evals_used >= eval_limit {
                if !box_checked {
                    if let Some(step) = zero_room_box_or_linear_probe(
                        k,
                        block_end,
                        k_pnl,
                        q,
                        dir,
                        is_sell,
                        e_u256,
                        e_ceil,
                        a,
                        c_d,
                        r_n,
                        r_d,
                        rn_red,
                        d_raw,
                        f_n,
                        f_d,
                        target_u,
                        *evals_used,
                        state,
                    ) {
                        return step;
                    }
                    box_checked = true;
                }
                if *evals_used == u32::MAX {
                    if state.valid {
                        state.valid = false;
                    }
                    return EuclidBlockStep::LowerBound(k + 1);
                }
                zero_room_probe_saved_evals = Some(*evals_used);
                effective_eval_limit = *evals_used + 1;
            }
            let remaining_span = u128::from(block_end - k);
            if zero_room_probe_saved_evals.is_none() && remaining_span <= 8 {
                if range_cannot_cure(
                    k + 1,
                    block_end,
                    q,
                    dir,
                    is_sell,
                    e_u256,
                    a,
                    c_d,
                    r_n,
                    r_d,
                    f_n,
                    f_d,
                    target_u,
                ) {
                    if state.valid {
                        state.valid = false;
                    }
                    return EuclidBlockStep::Exact(k_pnl);
                }
                let prob_ctx = make_prob_ctx!();
                st_escalated = false;
                st_has_superset = false;
                st_total_chunks = 1;
                st_m_mod = 0;
                st_step_w = 0;
                st_step_z = 0;
                let mut lv = pack_lv!();
                return run_linear_with_state(
                    k + 1,
                    block_end,
                    &prob_ctx,
                    &mut lv,
                    evals_used,
                    eval_limit,
                    euclid_queries,
                    state,
                );
            }
            if !box_checked {
                match range_box_bound_with_e_ceil(
                    k + 1,
                    block_end,
                    q,
                    dir,
                    is_sell,
                    e_u256,
                    e_ceil,
                    a,
                    c_d,
                    r_n,
                    r_d,
                    rn_red,
                    d_raw,
                    f_n,
                    f_d,
                    target_u,
                ) {
                    RangeBoxBound::CannotCureAll => {
                        if state.valid {
                            state.valid = false;
                        }
                        return EuclidBlockStep::Exact(k_pnl);
                    }
                    RangeBoxBound::OnlyHiCanCure => {
                        return eval_only_hi_can_cure(
                            block_end, k_pnl, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d,
                            target_u, state,
                        );
                    }
                    RangeBoxBound::MayCureInterior => {}
                }
            }

            let win_max_val_pre = if dir == PnlDirection::Favorable && !is_sell {
                r_a_hi
            } else if dir == PnlDirection::Adverse && is_sell {
                c_d - rem_neg_min
            } else {
                0_u128
            };
            if zero_room_probe_saved_evals.is_some()
                && zero_room_specs_exceed_budget(
                    &specs[..n_specs],
                    k + 1,
                    block_end,
                    d_raw,
                    total_exact_entries,
                    expanded_x_total,
                    win_max_val_pre,
                )
            {
                if state.valid {
                    state.valid = false;
                }
                return EuclidBlockStep::LowerBound(k + 1);
            }

            if total_exact_entries <= EAGER_EXACT_Y_QUERIES
                && let Some((m_mod, step_w, inv_rn)) =
                    compute_ylift_params(expanded_x_total, c_d, d_raw, e_u256, rn_red)
            {
                st_escalated = true;
                st_has_superset = false;
                st_total_chunks = 1;
                st_m_mod = m_mod;
                st_step_w = step_w;
                st_step_z = 0;
                if !build_exact_y_eager(&specs[..n_specs], inv_rn, c_d, d_raw, euclid_queries) {
                    if state.valid {
                        state.valid = false;
                    }
                    return EuclidBlockStep::Unsupported;
                }
            } else if let Some((m_mod, step_z, has_superset)) = build_z_lift(
                &specs[..n_specs],
                e_u256,
                rn_red,
                c_d,
                d_raw,
                MAX_Z_LIFT_QUERIES,
                euclid_queries,
            ) {
                st_escalated = false;
                st_has_superset = has_superset;
                st_total_chunks = 1;
                st_m_mod = m_mod;
                st_step_w = 0;
                st_step_z = step_z;
            } else if zero_room_probe_saved_evals.is_some() {
                if state.valid {
                    state.valid = false;
                }
                return EuclidBlockStep::LowerBound(k + 1);
            } else {
                let prob_ctx = make_prob_ctx!();
                st_escalated = false;
                st_has_superset = false;
                st_total_chunks = 1;
                st_m_mod = 0;
                st_step_w = 0;
                st_step_z = 0;
                let mut lv = pack_lv!();
                if let Some(step) = initial_ylift_fallback(
                    k,
                    &prob_ctx,
                    &mut lv,
                    evals_used,
                    eval_limit,
                    euclid_queries,
                    state,
                ) {
                    return step;
                }
                unpack_lv!(lv);
            }
            if zero_room_probe_saved_evals.is_some()
                && zero_room_alive_queries_exceed_budget(euclid_queries, k + 1, block_end)
            {
                if state.valid {
                    state.valid = false;
                }
                return EuclidBlockStep::LowerBound(k + 1);
            }
        }

        let eval_limit = effective_eval_limit;
        let step = 'fresh: {
            let c_pnl_cd = U256::mul_u128(c_pnl, c_d);
            let (win_base, win_max_val) = if dir == PnlDirection::Favorable && !is_sell {
                (c_pnl_cd, r_a_hi)
            } else if dir == PnlDirection::Adverse && is_sell {
                (U256::mul_u128(c_pnl - 1, c_d), c_d - rem_neg_min)
            } else {
                (U256::ZERO, 0_u128)
            };
            let mut euclid_ops = 0_u32;

            macro_rules! pause_lb {
                () => {
                    write_euclid_state_and_pause(
                        state,
                        dir_code,
                        c_pnl,
                        target_u,
                        block_end,
                        st_escalated,
                        st_has_superset,
                        st_z_rejects,
                        st_chunk_idx,
                        st_total_chunks,
                        st_chunk_search_lo,
                        st_chunk_search_hi,
                        st_chunk_best_cure,
                        st_cur_lo,
                        st_borrow_lo,
                        st_m_mod,
                        st_step_w,
                        st_step_z,
                        k_pnl,
                    )
                };
            }

            for _ in 0..65_536_u32 {
                let active_hi = st_chunk_search_hi;
                let n_queries = euclid_queries.len();
                if n_queries == 0 || st_cur_lo > active_hi {
                    if st_escalated && st_chunk_idx + 1 < st_total_chunks {
                        match advance_euclid_chunk_scalar(
                            &specs[..n_specs],
                            q,
                            k_pnl,
                            block_end,
                            dir,
                            dir_code,
                            is_sell,
                            e_u256,
                            a,
                            c_d,
                            c_pnl,
                            rn_red,
                            d_raw,
                            r_n,
                            r_d,
                            f_n,
                            f_d,
                            target_u,
                            expanded_x_total,
                            total_exact_entries,
                            total_chunks_all,
                            pack_lv!(),
                            evals_used,
                            eval_limit,
                            euclid_queries,
                            state,
                        ) {
                            Ok(lv) => unpack_lv!(lv),
                            Err(step) => break 'fresh step,
                        }
                        continue;
                    }
                    if state.valid {
                        state.valid = false;
                    }
                    break 'fresh EuclidBlockStep::Exact(st_chunk_best_cure.or(k_pnl));
                }

                let has_main = euclid_queries.iter().any(|q_entry| !q_entry.is_borrow);
                let mut best: Option<u64> = None;
                let mut any_main_alive = false;
                let mut idx = 0_usize;
                while idx < n_queries {
                    let q_entry = &mut euclid_queries[idx];
                    let eff_k_hi = q_entry.k_hi.min(active_hi);
                    let eff_lo = if q_entry.is_borrow {
                        st_cur_lo.max(st_borrow_lo).max(q_entry.k_lo)
                    } else {
                        st_cur_lo.max(q_entry.k_lo)
                    };
                    if eff_lo > eff_k_hi {
                        idx += 1;
                        continue;
                    }
                    if let Some(b) = best
                        && eff_lo >= b
                    {
                        if !q_entry.is_borrow {
                            any_main_alive = true;
                        }
                        idx += 1;
                        continue;
                    }
                    let is_windowed_borrow = q_entry.is_borrow
                        && q_entry.mod_kind != 2
                        && ((dir == PnlDirection::Favorable && !is_sell)
                            || (dir == PnlDirection::Adverse && is_sell));
                    let is_tight_adv_borrow = q_entry.is_borrow
                        && q_entry.mod_kind != 2
                        && dir == PnlDirection::Adverse
                        && !is_sell;
                    let cache_valid = if is_windowed_borrow {
                        q_entry.solved_from != 0
                            && q_entry.solved_from <= eff_lo
                            && eff_lo <= q_entry.win_k_hi
                            && ((q_entry.cached_hit != 0 && q_entry.cached_hit >= eff_lo)
                                || (q_entry.cached_hit == 0 && q_entry.win_k_hi >= eff_k_hi))
                    } else {
                        q_entry.solved_from != 0
                            && q_entry.solved_from <= eff_lo
                            && (q_entry.cached_hit == 0 || q_entry.cached_hit >= eff_lo)
                    };
                    let hit = if cache_valid {
                        (q_entry.cached_hit != 0 && q_entry.cached_hit <= eff_k_hi)
                            .then_some(q_entry.cached_hit)
                    } else {
                        let (modulus, step) = match q_entry.mod_kind {
                            0 => (c_d, e_mod_cd),
                            1 => (st_m_mod, st_step_w),
                            _ => (st_m_mod, st_step_z),
                        };
                        if is_windowed_borrow {
                            let mut w_lo = if q_entry.solved_from != 0
                                && q_entry.solved_from <= eff_lo
                                && q_entry.cached_hit == 0
                                && eff_lo <= q_entry.win_k_hi
                            {
                                q_entry.win_k_hi + 1
                            } else {
                                eff_lo
                            };
                            let solved_start = if w_lo == eff_lo {
                                eff_lo
                            } else {
                                q_entry.solved_from
                            };
                            let mut hit_found: Option<u64> = None;
                            let mut handled_full = false;
                            // For mod_kind == 1 (exact y-lift modulo c_d * d_raw), each query covers
                            // only 1/d_raw of residues; probe [w_lo, eff_k_hi] once first so sparse
                            // empty queries finish in 1 Euclid call instead of O(log c_d) windows,
                            // falling back to span-doubling from h+1 only on a false borrow hit.
                            if q_entry.mod_kind == 1 && q_entry.win_k_hi == 0 && w_lo <= eff_k_hi {
                                if *evals_used >= eval_limit {
                                    break 'fresh pause_lb!();
                                }
                                let h_full = min_k_with_mod_in_range(
                                    w_lo,
                                    eff_k_hi,
                                    step,
                                    modulus,
                                    q_entry.lo_mod,
                                    q_entry.hi_mod,
                                    euclid_frames,
                                );
                                match h_full {
                                    None => {
                                        q_entry.win_k_hi = eff_k_hi;
                                        q_entry.solved_from = solved_start;
                                        q_entry.cached_hit = 0;
                                        handled_full = true;
                                    }
                                    Some(h) => {
                                        let is_genuine = U256::mul_u128(u128::from(h), e_mod_cd)
                                            .div_rem_u128(c_d)
                                            .ok()
                                            .zip(
                                                U256::mul_u128(u128::from(h), a)
                                                    .checked_sub(win_base),
                                            )
                                            .is_some_and(|((_, rk_h), val_h)| {
                                                val_h.hi == 0 && rk_h < val_h.lo
                                            });
                                        if is_genuine {
                                            q_entry.win_k_hi = eff_k_hi;
                                            q_entry.solved_from = solved_start;
                                            q_entry.cached_hit = h;
                                            hit_found = Some(h);
                                            handled_full = true;
                                        } else {
                                            q_entry.win_k_hi = h;
                                            q_entry.solved_from = solved_start;
                                            q_entry.cached_hit = 0;
                                            w_lo = h.saturating_add(1);
                                        }
                                    }
                                }
                                euclid_ops += 1;
                                if euclid_ops >= EUCLID_OPS_PER_EVAL {
                                    euclid_ops = 0;
                                    *evals_used += 1;
                                    if *evals_used >= eval_limit
                                        && (!handled_full || hit_found.is_none())
                                    {
                                        break 'fresh pause_lb!();
                                    }
                                }
                            }
                            if !handled_full {
                                if zero_room_probe_saved_evals.is_some() && win_max_val > 4_096 {
                                    break 'fresh pause_lb!();
                                }
                                loop {
                                    if w_lo > eff_k_hi || best.is_some_and(|b| w_lo >= b) {
                                        break;
                                    }
                                    if *evals_used >= eval_limit {
                                        break 'fresh pause_lb!();
                                    }
                                    let val_s_u =
                                        U256::mul_u128(u128::from(w_lo), a).checked_sub(win_base);
                                    let span = match val_s_u {
                                        Some(v) if v.hi == 0 && v.lo > q_entry.base_r_lo => {
                                            v.lo - q_entry.base_r_lo
                                        }
                                        _ => 1,
                                    };
                                    let val_cap = q_entry
                                        .base_r_lo
                                        .saturating_add(
                                            span.saturating_mul(2).max(span.saturating_add(a)),
                                        )
                                        .min(win_max_val);
                                    let new_wkhi = win_base
                                        .checked_add(U256::from_u128(val_cap))
                                        .and_then(|num| num.div_rem_u128(a).ok())
                                        .map_or(eff_k_hi, |(q_u, _)| {
                                            if q_u.hi == 0 {
                                                u64::try_from(q_u.lo)
                                                    .map_or(eff_k_hi, |v| v.clamp(w_lo, eff_k_hi))
                                            } else {
                                                eff_k_hi
                                            }
                                        });
                                    let win_r_hi = q_entry.base_r_hi.min(val_cap.saturating_sub(1));
                                    let (lo_m, hi_m) = if win_r_hi >= q_entry.base_r_lo {
                                        (
                                            q_entry.y_offset + q_entry.base_r_lo,
                                            q_entry.y_offset + win_r_hi,
                                        )
                                    } else {
                                        (q_entry.lo_mod, q_entry.hi_mod)
                                    };
                                    let hit_w = min_k_with_mod_in_range(
                                        w_lo,
                                        new_wkhi,
                                        step,
                                        modulus,
                                        lo_m,
                                        hi_m,
                                        euclid_frames,
                                    );
                                    q_entry.win_k_hi = new_wkhi;
                                    q_entry.solved_from = solved_start;
                                    q_entry.cached_hit = hit_w.unwrap_or(0);
                                    euclid_ops += 1;
                                    if euclid_ops >= EUCLID_OPS_PER_EVAL {
                                        euclid_ops = 0;
                                        *evals_used += 1;
                                        if *evals_used >= eval_limit {
                                            break 'fresh pause_lb!();
                                        }
                                    }
                                    if let Some(h) = hit_w {
                                        hit_found = Some(h);
                                        break;
                                    }
                                    if new_wkhi >= eff_k_hi {
                                        break;
                                    }
                                    w_lo = new_wkhi + 1;
                                }
                            }
                            hit_found
                        } else if is_tight_adv_borrow {
                            let rem_neg_eff_u =
                                c_pnl_cd.checked_sub(U256::mul_u128(u128::from(eff_lo), a));
                            match rem_neg_eff_u {
                                Some(rn) if rn.hi == 0 && rn.lo <= q_entry.base_r_lo => {
                                    q_entry.solved_from = eff_lo;
                                    q_entry.cached_hit = 0;
                                    None
                                }
                                Some(rn) if rn.hi == 0 => {
                                    if *evals_used >= eval_limit {
                                        break 'fresh pause_lb!();
                                    }
                                    let win_r_hi = q_entry.base_r_hi.min(rn.lo - 1);
                                    let lo_m = q_entry.y_offset + q_entry.base_r_lo;
                                    let hi_m = q_entry.y_offset + win_r_hi;
                                    let h = min_k_with_mod_in_range(
                                        eff_lo,
                                        eff_k_hi,
                                        step,
                                        modulus,
                                        lo_m,
                                        hi_m,
                                        euclid_frames,
                                    );
                                    q_entry.solved_from = eff_lo;
                                    q_entry.cached_hit = h.unwrap_or(0);
                                    euclid_ops += 1;
                                    if euclid_ops >= EUCLID_OPS_PER_EVAL {
                                        euclid_ops = 0;
                                        *evals_used += 1;
                                        if *evals_used >= eval_limit {
                                            break 'fresh pause_lb!();
                                        }
                                    }
                                    h
                                }
                                _ => {
                                    if *evals_used >= eval_limit {
                                        break 'fresh pause_lb!();
                                    }
                                    let h = min_k_with_mod_in_range(
                                        eff_lo,
                                        eff_k_hi,
                                        step,
                                        modulus,
                                        q_entry.lo_mod,
                                        q_entry.hi_mod,
                                        euclid_frames,
                                    );
                                    q_entry.solved_from = eff_lo;
                                    q_entry.cached_hit = h.unwrap_or(0);
                                    euclid_ops += 1;
                                    if euclid_ops >= EUCLID_OPS_PER_EVAL {
                                        euclid_ops = 0;
                                        *evals_used += 1;
                                        if *evals_used >= eval_limit {
                                            break 'fresh pause_lb!();
                                        }
                                    }
                                    h
                                }
                            }
                        } else {
                            if *evals_used >= eval_limit {
                                break 'fresh pause_lb!();
                            }
                            let h = min_k_with_mod_in_range(
                                eff_lo,
                                eff_k_hi,
                                step,
                                modulus,
                                q_entry.lo_mod,
                                q_entry.hi_mod,
                                euclid_frames,
                            );
                            q_entry.solved_from = eff_lo;
                            q_entry.cached_hit = h.unwrap_or(0);
                            euclid_ops += 1;
                            if euclid_ops >= EUCLID_OPS_PER_EVAL {
                                euclid_ops = 0;
                                *evals_used += 1;
                                if *evals_used >= eval_limit {
                                    break 'fresh pause_lb!();
                                }
                            }
                            h
                        }
                    };
                    let is_borrow = q_entry.is_borrow;
                    if let Some(h) = hit {
                        if !is_borrow {
                            any_main_alive = true;
                        }
                        best = Some(best.map_or(h, |p| p.min(h)));
                        if best == Some(st_cur_lo) {
                            if !is_borrow
                                || euclid_queries[(idx + 1)..n_queries]
                                    .iter()
                                    .any(|q| !q.is_borrow)
                            {
                                any_main_alive = true;
                            }
                            break;
                        }
                    }
                    idx += 1;
                }
                let Some(cand) = best else {
                    if st_escalated && st_chunk_idx + 1 < st_total_chunks {
                        match advance_euclid_chunk_scalar(
                            &specs[..n_specs],
                            q,
                            k_pnl,
                            block_end,
                            dir,
                            dir_code,
                            is_sell,
                            e_u256,
                            a,
                            c_d,
                            c_pnl,
                            rn_red,
                            d_raw,
                            r_n,
                            r_d,
                            f_n,
                            f_d,
                            target_u,
                            expanded_x_total,
                            total_exact_entries,
                            total_chunks_all,
                            pack_lv!(),
                            evals_used,
                            eval_limit,
                            euclid_queries,
                            state,
                        ) {
                            Ok(lv) => unpack_lv!(lv),
                            Err(step) => break 'fresh step,
                        }
                        continue;
                    }
                    if state.valid {
                        state.valid = false;
                    }
                    break 'fresh EuclidBlockStep::Exact(st_chunk_best_cure.or(k_pnl));
                };
                let Some(cures) = plateau_k_cures_eval(
                    cand, q, dir, is_sell, e_u256, a, c_d, r_n, r_d, f_n, f_d, target_u,
                ) else {
                    if state.valid {
                        state.valid = false;
                    }
                    break 'fresh EuclidBlockStep::Unsupported;
                };
                if cures {
                    if st_total_chunks <= 1 {
                        if state.valid {
                            state.valid = false;
                        }
                        break 'fresh EuclidBlockStep::Exact(Some(cand));
                    }
                    st_chunk_best_cure = Some(st_chunk_best_cure.map_or(cand, |b| b.min(cand)));
                    if cand <= st_chunk_search_lo {
                        if state.valid {
                            state.valid = false;
                        }
                        break 'fresh EuclidBlockStep::Exact(Some(cand));
                    }
                    st_chunk_search_hi = st_chunk_search_hi.min(cand - 1);
                    if range_cannot_cure(
                        st_chunk_search_lo,
                        st_chunk_search_hi,
                        q,
                        dir,
                        is_sell,
                        e_u256,
                        a,
                        c_d,
                        r_n,
                        r_d,
                        f_n,
                        f_d,
                        target_u,
                    ) {
                        if state.valid {
                            state.valid = false;
                        }
                        break 'fresh EuclidBlockStep::Exact(st_chunk_best_cure);
                    }
                    if st_chunk_idx + 1 < st_total_chunks {
                        match advance_euclid_chunk_scalar(
                            &specs[..n_specs],
                            q,
                            k_pnl,
                            block_end,
                            dir,
                            dir_code,
                            is_sell,
                            e_u256,
                            a,
                            c_d,
                            c_pnl,
                            rn_red,
                            d_raw,
                            r_n,
                            r_d,
                            f_n,
                            f_d,
                            target_u,
                            expanded_x_total,
                            total_exact_entries,
                            total_chunks_all,
                            pack_lv!(),
                            evals_used,
                            eval_limit,
                            euclid_queries,
                            state,
                        ) {
                            Ok(lv) => unpack_lv!(lv),
                            Err(step) => break 'fresh step,
                        }
                        continue;
                    }
                    if state.valid {
                        state.valid = false;
                    }
                    break 'fresh EuclidBlockStep::Exact(st_chunk_best_cure);
                }
                euclid_ops += 1;
                if euclid_ops >= EUCLID_OPS_PER_EVAL {
                    euclid_ops = 0;
                    *evals_used += 1;
                }
                if ((dir == PnlDirection::Favorable) || (dir == PnlDirection::Adverse && is_sell))
                    && let Ok((_, r_k_c)) =
                        U256::mul_u128(u128::from(cand), e_mod_cd).div_rem_u128(c_d)
                {
                    if dir == PnlDirection::Favorable && is_sell {
                        if let Some(r_a_c_u) =
                            U256::mul_u128(u128::from(cand), a).checked_sub(c_pnl_cd)
                            && r_a_c_u.hi == 0
                            && r_a_c_u.lo < c_d
                            && r_k_c + r_a_c_u.lo >= c_d
                            && e_mod_cd > 0
                        {
                            let dt = (c_d - r_k_c).div_ceil(e_mod_cd);
                            st_borrow_lo = st_borrow_lo
                                .max(cand.saturating_add(u64::try_from(dt).unwrap_or(u64::MAX)));
                        }
                    } else if let Some(val_c_u) =
                        U256::mul_u128(u128::from(cand), a).checked_sub(win_base)
                        && val_c_u.hi == 0
                        && val_c_u.lo <= c_d
                        && r_k_c >= val_c_u.lo
                    {
                        let val_c = val_c_u.lo;
                        if e_mod_cd >= a && e_mod_cd > 0 {
                            let dt = (c_d - r_k_c).div_ceil(e_mod_cd);
                            st_borrow_lo = st_borrow_lo
                                .max(cand.saturating_add(u64::try_from(dt).unwrap_or(u64::MAX)));
                        } else if e_mod_cd < a {
                            let dt1 = (r_k_c - val_c) / (a - e_mod_cd) + 1;
                            let dt = if e_mod_cd > 0 {
                                dt1.min((c_d - r_k_c).div_ceil(e_mod_cd))
                            } else {
                                dt1
                            };
                            st_borrow_lo = st_borrow_lo
                                .max(cand.saturating_add(u64::try_from(dt).unwrap_or(u64::MAX)));
                        }
                    }
                }
                st_cur_lo = cand + 1;
                if !has_main || !any_main_alive {
                    st_cur_lo = st_cur_lo.max(st_borrow_lo);
                }
                if !st_escalated && st_has_superset {
                    st_z_rejects += 1;
                    if st_cur_lo > st_chunk_search_hi {
                        if state.valid {
                            state.valid = false;
                        }
                        break 'fresh EuclidBlockStep::Exact(st_chunk_best_cure.or(k_pnl));
                    }
                    if u128::from(st_z_rejects) >= z_escalate_threshold {
                        if zero_room_probe_saved_evals.is_some() {
                            break 'fresh pause_lb!();
                        }
                        match escalate_or_linear_scalar(
                            &specs[..n_specs],
                            q,
                            k_pnl,
                            block_end,
                            dir,
                            dir_code,
                            is_sell,
                            e_u256,
                            a,
                            c_d,
                            c_pnl,
                            rn_red,
                            d_raw,
                            r_n,
                            r_d,
                            f_n,
                            f_d,
                            target_u,
                            expanded_x_total,
                            total_exact_entries,
                            total_chunks_all,
                            pack_lv!(),
                            evals_used,
                            eval_limit,
                            euclid_queries,
                            state,
                        ) {
                            Ok(Some(lv)) => {
                                unpack_lv!(lv);
                                if *evals_used >= eval_limit {
                                    break 'fresh pause_lb!();
                                }
                                continue;
                            }
                            Ok(None) => {}
                            Err(step) => break 'fresh step,
                        }
                    }
                }
                if zero_room_probe_saved_evals.is_some()
                    && zero_room_uncached_exceed_budget(
                        euclid_queries,
                        st_cur_lo,
                        st_borrow_lo,
                        st_chunk_search_hi,
                        euclid_ops,
                    )
                {
                    break 'fresh pause_lb!();
                }
                if *evals_used >= eval_limit {
                    break 'fresh pause_lb!();
                }
            }
            pause_lb!()
        };
        if let Some(saved) = zero_room_probe_saved_evals
            && (*evals_used > saved
                || matches!(
                    step,
                    EuclidBlockStep::LowerBound(_) | EuclidBlockStep::LowerBoundHasCure(_)
                ))
        {
            *evals_used = saved;
            if state.valid {
                state.valid = false;
            }
            return EuclidBlockStep::LowerBound(k + 1);
        }
        return step;
    }

    if lhs_rate < rhs_rate {
        let eg_off = eg_off_base;
        let k1 = k + 1;
        let rem_k1 = u128::from(q - k1);
        let Some(term_m) = e_u256
            .mul_u256_u128(rem_k1)
            .and_then(|v| v.mul_u256_u128(r_n))
            .and_then(|v| v.mul_u256_u128(f_d))
        else {
            return EuclidBlockStep::Unsupported;
        };
        let Some(k1_e) = e_u256.mul_u256_u128(u128::from(k1)) else {
            return EuclidBlockStep::Unsupported;
        };
        let eg_num_opt = if eg_off >= 0 {
            k1_e.checked_add(U256::mul_u128(eg_off as u128, c_d))
                .and_then(|v| v.checked_sub(U256::from_u128(c_d - 1)))
        } else {
            U256::mul_u128(eg_off.unsigned_abs(), c_d)
                .checked_add(U256::from_u128(c_d - 1))
                .and_then(|s| k1_e.checked_sub(s))
        };
        if let Some(eg_num_min) = eg_num_opt
            && let Some(term_f) = eg_num_min
                .mul_u256_u128(f_n)
                .and_then(|v| v.mul_u256_u128(r_d))
            && let Some(sum_num) = term_m.checked_add(term_f)
            && let Some(rhs_cap) = U256::mul_u128(r_d, f_d)
                .mul_u256_u128(c_d)
                .and_then(|v| v.mul_u256_u128(target_u))
            && sum_num > rhs_cap
        {
            return EuclidBlockStep::Exact(k_pnl);
        }
    }

    EuclidBlockStep::Unsupported
}

/// Solves for the smallest `k' in (k + 1)..=block_end` satisfying the margin leg inside a
/// constant-PnL plateau, or jumps straight to `k_pnl` when no point in the plateau satisfies
/// the margin leg.
///
/// Returns `None` when the solver cannot apply cleanly (caller falls back to standard step).
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(super) fn exact_next_cure_in_pnl_block(
    pos: &PositionSnapshot,
    k: u64,
    block_end: u64,
    k_pnl: Option<u64>,
    e_u256: U256,
    a: u128,
    c_d: u128,
    r_n: u128,
    r_d: u128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    proj_collateral: i128,
    base_other_req: i128,
) -> Option<Option<u64>> {
    let mut evals_used = 0_u32;
    let mut frames = Vec::with_capacity(192);
    let mut queries = Vec::with_capacity(256);
    match exact_next_cure_in_pnl_block_inner(
        pos,
        k,
        block_end,
        k_pnl,
        e_u256,
        PnlDirection::Favorable,
        U256::from_u128(a),
        c_d,
        r_n,
        r_d,
        taker_fee_num,
        taker_fee_den,
        proj_collateral,
        base_other_req,
        &mut evals_used,
        u32::MAX,
        &mut frames,
        &mut queries,
    ) {
        EuclidBlockStep::Exact(res) => Some(res),
        EuclidBlockStep::LowerBound(_)
        | EuclidBlockStep::LowerBoundHasCure(_)
        | EuclidBlockStep::Unsupported => None,
    }
}

#[inline]
pub(super) const fn min_some(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x < y { x } else { y }),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[inline]
fn u256_ceil_div_delta_k(num: U256, den: U256, max_delta: u64) -> Option<u64> {
    if den.is_zero() || num.is_zero() {
        return Some(1);
    }
    let Ok((q, r)) = num.div_rem_u256(den) else {
        return Some(1);
    };
    let q_ceil = if !r.is_zero() {
        q.checked_add(U256::ONE)?
    } else {
        q
    };
    if q_ceil.hi != 0 {
        return None;
    }
    let dk = u64::try_from(q_ceil.lo).ok()?;
    (dk <= max_delta).then_some(dk.max(1))
}

#[cold]
#[inline(never)]
fn verified_cure_if_cash_ok(
    pos: &PositionSnapshot,
    vc: u64,
    price_ticks: u128,
    proj_cash: i128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    target: CloseoutTarget,
) -> Option<u64> {
    if target != CloseoutTarget::Flat
        && fill_deltas_with_fee(pos, vc, price_ticks, taker_fee_num, taker_fee_den)
            .ok()
            .and_then(|(cd, _, _)| proj_cash.checked_add(cd))
            .is_some_and(|cand_cash| cand_cash >= 0)
    {
        Some(vc)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn advance_or_prune_affine_k<M: MarginModel + ?Sized>(
    ctx: &mut AffineBreakContext,
    ev: &SingleLevelEval,
    k: u64,
    bound_hi: u64,
    price_ticks: u128,
    proj_cash: i128,
    proj_collateral: i128,
    base_other_req: i128,
    taker_fee_num: i128,
    taker_fee_den: i128,
    target: CloseoutTarget,
    pos: &PositionSnapshot,
    model: &M,
    evals_used: &mut u32,
    eval_limit: u32,
    euclid_frames: &mut Vec<EuclidModFrame>,
    euclid_queries: &mut Vec<EuclidQueryEntry>,
    euclid_state: &mut EuclidBlockState,
) -> Option<(u64, Option<u64>)> {
    if k >= bound_hi {
        return None;
    }

    let mut euclid_verified_cure: Option<u64> = None;
    let k_margin_req = if !ev.margin_ok {
        if ctx.supports_margin_drop {
            let mut handled_by_euclid = false;
            let mut euclid_next: Option<u64> = None;

            if let Some(lm) = ctx.linear_margin
                && !lm.e_u256.is_zero()
                && let Ok(f_n) = u128::try_from(taker_fee_num)
                && let Ok(f_d) = u128::try_from(taker_fee_den)
                && f_d > 0
                && (U256::mul_u128(lm.r_n, f_d) <= U256::mul_u128(f_n, lm.r_d)
                    || (matches!(ctx.pnl_step, PnlStepCtx::Adverse { .. })
                        && proj_collateral < base_other_req))
            {
                match &mut ctx.pnl_step {
                    PnlStepCtx::Favorable {
                        a,
                        c_d,
                        a_mod,
                        a_ge_cd: false,
                        cur_k,
                        cur_rem,
                    } if lm.c_d == *c_d => {
                        if let Some(rem) = pnl_k_rem_ctx(k, *a_mod, *c_d, cur_k, cur_rem) {
                            let need = *c_d - rem;
                            let delta_k = need.div_ceil(a.lo);
                            let rem_span = u128::from(bound_hi - k);
                            let k_pnl = (delta_k <= rem_span).then_some(k + delta_k as u64);
                            let block_end = k_pnl.map_or(bound_hi, |kp| kp - 1);
                            if block_end > k {
                                match exact_next_cure_in_pnl_block_with_state(
                                    pos,
                                    k,
                                    block_end,
                                    k_pnl,
                                    lm.e_u256,
                                    PnlDirection::Favorable,
                                    *a,
                                    *c_d,
                                    lm.r_n,
                                    lm.r_d,
                                    taker_fee_num,
                                    taker_fee_den,
                                    proj_collateral,
                                    base_other_req,
                                    evals_used,
                                    eval_limit,
                                    euclid_frames,
                                    euclid_queries,
                                    euclid_state,
                                ) {
                                    EuclidBlockStep::Exact(res) => {
                                        handled_by_euclid = true;
                                        euclid_next = res;
                                    }
                                    EuclidBlockStep::LowerBound(next_k) => {
                                        handled_by_euclid = true;
                                        euclid_next = Some(next_k);
                                    }
                                    EuclidBlockStep::LowerBoundHasCure(next_k) => {
                                        handled_by_euclid = true;
                                        euclid_next = Some(next_k);
                                        euclid_verified_cure = euclid_state.chunk_best_cure;
                                    }
                                    EuclidBlockStep::Unsupported => {}
                                }
                            }
                        }
                    }
                    PnlStepCtx::AtMark => {
                        match exact_next_cure_in_pnl_block_with_state(
                            pos,
                            k,
                            bound_hi,
                            None,
                            lm.e_u256,
                            PnlDirection::AtMark,
                            U256::ZERO,
                            lm.c_d,
                            lm.r_n,
                            lm.r_d,
                            taker_fee_num,
                            taker_fee_den,
                            proj_collateral,
                            base_other_req,
                            evals_used,
                            eval_limit,
                            euclid_frames,
                            euclid_queries,
                            euclid_state,
                        ) {
                            EuclidBlockStep::Exact(res) => {
                                handled_by_euclid = true;
                                euclid_next = res;
                            }
                            EuclidBlockStep::LowerBound(next_k) => {
                                handled_by_euclid = true;
                                euclid_next = Some(next_k);
                            }
                            EuclidBlockStep::LowerBoundHasCure(next_k) => {
                                handled_by_euclid = true;
                                euclid_next = Some(next_k);
                                euclid_verified_cure = euclid_state.chunk_best_cure;
                            }
                            EuclidBlockStep::Unsupported => {}
                        }
                    }
                    PnlStepCtx::Adverse { a, c_d, a_ge_cd } if lm.c_d == *c_d => {
                        let (block_end, k_pnl) = if !*a_ge_cd {
                            let k1 = k + 1;
                            if let Ok(c_adv) = U256::mul_u128(u128::from(k1), a.lo)
                                .div_round_u128(*c_d, RoundingMode::Up)
                                && let Ok((end_u256, _)) =
                                    U256::mul_u128(c_adv, *c_d).div_rem_u128(a.lo)
                            {
                                if end_u256.hi != 0 || end_u256.lo >= u128::from(bound_hi) {
                                    (bound_hi, None)
                                } else {
                                    let be = end_u256.lo as u64;
                                    (be, Some(be + 1))
                                }
                            } else {
                                (bound_hi, None)
                            }
                        } else {
                            (bound_hi, None)
                        };
                        if block_end > k {
                            match exact_next_cure_in_pnl_block_with_state(
                                pos,
                                k,
                                block_end,
                                k_pnl,
                                lm.e_u256,
                                PnlDirection::Adverse,
                                *a,
                                *c_d,
                                lm.r_n,
                                lm.r_d,
                                taker_fee_num,
                                taker_fee_den,
                                proj_collateral,
                                base_other_req,
                                evals_used,
                                eval_limit,
                                euclid_frames,
                                euclid_queries,
                                euclid_state,
                            ) {
                                EuclidBlockStep::Exact(res) => {
                                    handled_by_euclid = true;
                                    euclid_next = res;
                                }
                                EuclidBlockStep::LowerBound(next_k) => {
                                    handled_by_euclid = true;
                                    euclid_next = Some(next_k);
                                }
                                EuclidBlockStep::LowerBoundHasCure(next_k) => {
                                    handled_by_euclid = true;
                                    euclid_next = Some(next_k);
                                    euclid_verified_cure = euclid_state.chunk_best_cure;
                                }
                                EuclidBlockStep::Unsupported => {}
                            }
                        }
                    }
                    _ => {}
                }
            }

            if handled_by_euclid {
                Some(euclid_next?)
            } else if let Some(lm) = ctx.linear_margin
                && lm.mm_drop_per_lot_ge_one
            {
                const LINEAR_SCAN_PER_EVAL: u32 = 8;
                let scan_next = if *evals_used >= eval_limit {
                    Some(k + 1)
                } else if let Ok(f_n) = u128::try_from(taker_fee_num)
                    && let Ok(f_d) = u128::try_from(taker_fee_den)
                    && f_d > 0
                    && let Ok(c_n) = u128::try_from(pos.contract_num)
                    && c_n > 0
                    && pos.lot_size > 0
                    && let Some(lot_cn) = u128::from(pos.lot_size).checked_mul(c_n)
                {
                    let exec_per_lot = U256::mul_u128(lot_cn, price_ticks);
                    let q = pos.quantity_lots.unsigned_abs();
                    let is_sell = pos.quantity_lots > 0;
                    let diff = price_ticks.abs_diff(pos.mark_price_ticks);
                    let favorable = (is_sell && price_ticks > pos.mark_price_ticks)
                        || (!is_sell && price_ticks < pos.mark_price_ticks);
                    let a_u256 = U256::mul_u128(lot_cn, diff);
                    let scan_hi = bound_hi.min(k.saturating_add(64));
                    let mut rejects = 0_u32;
                    let mut found: Option<u64> = None;
                    let mut stop_at: Option<u64> = None;
                    for kp in (k + 1)..=scan_hi {
                        let eval_opt = (|| -> Option<bool> {
                            let kp_i = i128::from(kp);
                            let units_kp = kp_i.checked_mul(i128::from(pos.lot_size))?;
                            let _units_cn = units_kp.checked_mul(pos.contract_num)?;
                            let rem_kp = u128::from(q - kp);
                            if rem_kp > 0 {
                                let rem_i = i128::try_from(rem_kp).ok()?;
                                let qty_units = rem_i.checked_mul(i128::from(pos.lot_size))?;
                                let mark_i = i128::try_from(pos.mark_price_ticks).ok()?;
                                let _qty_mark = qty_units.checked_mul(mark_i)?;
                            }
                            let notional_kp = lm
                                .e_u256
                                .mul_u256_u128(rem_kp)?
                                .div_round_u128(lm.c_d, RoundingMode::Up)
                                .ok()?;
                            let pos_req_kp = U256::mul_u128(notional_kp, lm.r_n)
                                .div_round_u128(lm.r_d, RoundingMode::Up)
                                .ok()?;
                            let tot_req =
                                base_other_req.checked_add(i128::try_from(pos_req_kp).ok()?)?;

                            let (eg_u256, _) = exec_per_lot
                                .mul_u256_u128(u128::from(kp))?
                                .div_rem_u128(lm.c_d)
                                .ok()?;
                            if eg_u256.hi != 0 || i128::try_from(eg_u256.lo).is_err() {
                                return None;
                            }
                            let fee_kp = eg_u256
                                .mul_u256_u128(f_n)?
                                .div_round_u128(f_d, RoundingMode::Up)
                                .ok()?;
                            let fee_i = i128::try_from(fee_kp).ok()?;
                            let pnl_vs_mark = if diff == 0 {
                                0_i128
                            } else if favorable {
                                let (q_pnl, _) = a_u256
                                    .mul_u256_u128(u128::from(kp))?
                                    .div_rem_u128(lm.c_d)
                                    .ok()?;
                                if q_pnl.hi != 0 {
                                    return None;
                                }
                                i128::try_from(q_pnl.lo).ok()?
                            } else {
                                let q_pnl = a_u256
                                    .mul_u256_u128(u128::from(kp))?
                                    .div_round_u128(lm.c_d, RoundingMode::Up)
                                    .ok()?;
                                i128::try_from(q_pnl).ok()?.checked_neg()?
                            };
                            let col_delta = pnl_vs_mark.checked_sub(fee_i)?;
                            let cand_col = proj_collateral.checked_add(col_delta)?;
                            let margin_ok = cand_col >= tot_req;
                            let released_cash =
                                kp_i.checked_mul(pos.estimated_cash_release_per_lot)?;
                            let cash_delta = released_cash.checked_add(col_delta)?;
                            let cand_cash = proj_cash.checked_add(cash_delta)?;
                            let cash_ok = cand_cash >= 0;
                            Some(margin_ok && cash_ok)
                        })();
                        match eval_opt {
                            Some(true) | None => {
                                found = Some(kp);
                                break;
                            }
                            Some(false) => {
                                rejects += 1;
                                if rejects >= LINEAR_SCAN_PER_EVAL {
                                    rejects = 0;
                                    *evals_used += 1;
                                    if *evals_used >= eval_limit {
                                        stop_at = (kp < bound_hi).then_some(kp + 1);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if let Some(hit) = found {
                        Some(hit)
                    } else if *evals_used >= eval_limit {
                        stop_at
                    } else {
                        (scan_hi < bound_hi).then_some(scan_hi + 1)
                    }
                } else {
                    Some(k + 1)
                };
                Some(scan_next?)
            } else {
                let k_mm = model
                    .next_margin_drop_k(pos, target, k, bound_hi)
                    .map(|km| km.max(k + 1));
                let k_pnl = next_pnl_increase_k_ctx(&mut ctx.pnl_step, k, bound_hi);
                Some(min_some(k_mm, k_pnl)?)
            }
        } else {
            Some(k + 1)
        }
    } else {
        None
    };

    let k_cash_req = match proj_cash.checked_add(ev.cash_delta) {
        Some(cash_after) if cash_after < 0 => {
            let def = cash_after.unsigned_abs();
            let rel = pos.estimated_cash_release_per_lot;
            let max_delta = bound_hi - k;
            match &mut ctx.pnl_step {
                PnlStepCtx::AtMark
                | PnlStepCtx::Adverse { .. }
                | PnlStepCtx::Overflow { favorable: false } => {
                    if rel <= 0 {
                        return None;
                    }
                    let rel_u = rel as u128;
                    let dk = def.div_ceil(rel_u);
                    if dk > u128::from(max_delta) {
                        return None;
                    }
                    Some(k + (dk as u64).max(1))
                }
                PnlStepCtx::Overflow { favorable: true } => Some(k + 1),
                PnlStepCtx::Favorable {
                    a,
                    c_d,
                    a_mod,
                    cur_k,
                    cur_rem,
                    ..
                } => {
                    let rel_u = if rel > 0 { rel as u128 } else { 0_u128 };
                    let Some(rem) = pnl_k_rem_ctx(k, *a_mod, *c_d, cur_k, cur_rem) else {
                        return Some((k_margin_req.unwrap_or(k + 1), None));
                    };
                    let Some(need) = U256::mul_u128(def, *c_d).checked_sub(U256::from_u128(rem))
                    else {
                        return Some((k_margin_req.unwrap_or(k + 1), None));
                    };
                    let Some(slope_den) = a.checked_add(U256::mul_u128(rel_u, *c_d)) else {
                        return Some((k_margin_req.unwrap_or(k + 1), None));
                    };
                    let dk = u256_ceil_div_delta_k(need, slope_den, max_delta)?;
                    Some(k + dk)
                }
            }
        }
        _ => None,
    };

    let verified_cure = euclid_verified_cure.and_then(|vc| {
        verified_cure_if_cash_ok(
            pos,
            vc,
            price_ticks,
            proj_cash,
            taker_fee_num,
            taker_fee_den,
            target,
        )
    });

    let next_k = match (k_margin_req, k_cash_req) {
        (Some(km), Some(kc)) => km.max(kc),
        (Some(km), None) => km,
        (None, Some(kc)) => kc,
        (None, None) => k + 1,
    };
    Some((next_k, verified_cure))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn solve_affine_band_level<M: MarginModel + ?Sized>(
    pos_idx: usize,
    price_ticks: u128,
    target: CloseoutTarget,
    running_im: i128,
    running_mm: i128,
    proj_collateral: i128,
    proj_cash: i128,
    close_cap: u64,
    margin_slope_num: i128,
    margin_slope_den: u128,
    margin_slack_quanta: i128,
    cash_slope_num: i128,
    cash_slope_den: u128,
    cash_slack_quanta: i128,
    eval_cap: &SingleLevelEval,
    marks_known: bool,
    additive: bool,
    base_other_im: i128,
    base_other_mm: i128,
    config: &CloseoutConfig,
    model: &M,
    scratch: &mut LiquidationScratch,
    evals_used: &mut u32,
) -> Result<BandSearchOutcome, LiquidationError> {
    if !additive || target == CloseoutTarget::Flat {
        return Ok(BandSearchOutcome::Found(
            eval_cap.cures.then_some(close_cap),
        ));
    }
    if !marks_known {
        return Ok(BandSearchOutcome::Found(None));
    }
    let cur_target_margin = match target {
        CloseoutTarget::Initial => running_im,
        CloseoutTarget::Maintenance => running_mm,
        CloseoutTarget::Flat => 0,
    };
    let base_other_req = match target {
        CloseoutTarget::Initial => base_other_im,
        CloseoutTarget::Maintenance => base_other_mm,
        CloseoutTarget::Flat => 0,
    };
    let window_opt = {
        let cur_snap = AccountSnapshot {
            cash: proj_cash,
            equity: proj_collateral,
            collateral: proj_collateral,
            initial_margin: running_im,
            maintenance_margin: running_mm,
            marks_known,
        };
        let ctx = PredicateContext {
            snapshot: &cur_snap,
            positions: &scratch.positions_buf,
            target,
            taker_fee_num: config.taker_fee_num,
            taker_fee_den: config.taker_fee_den,
            query: MonotonicityQuery::SingleLegCloseAtIndex {
                instrument_id: scratch.positions_buf[pos_idx].instrument_id,
                position_index: pos_idx,
                price_ticks,
                level_lots: close_cap,
            },
        };
        match model.exact_single_leg_cure_bounds(
            &ctx,
            pos_idx,
            price_ticks,
            close_cap,
            base_other_req,
        ) {
            Some(exact_opt) => exact_opt,
            None => affine_band_window(
                cur_target_margin,
                proj_collateral,
                proj_cash,
                close_cap,
                margin_slope_num,
                margin_slope_den,
                margin_slack_quanta,
                cash_slope_num,
                cash_slope_den,
                cash_slack_quanta,
            ),
        }
    };
    let Some((lo, mut upper, k_cert)) = window_opt else {
        return Ok(BandSearchOutcome::Found(
            eval_cap.cures.then_some(close_cap),
        ));
    };

    let pos = scratch.positions_buf[pos_idx];
    let k0 = analytic_cure_estimate_k(
        cur_target_margin,
        proj_collateral,
        proj_cash,
        lo,
        upper,
        margin_slope_num,
        margin_slope_den,
        cash_slope_num,
        cash_slope_den,
    );

    let mut best_verified_k: Option<u64> = eval_cap.cures.then_some(close_cap);
    if lo >= close_cap || lo > upper {
        return Ok(BandSearchOutcome::Found(best_verified_k));
    }

    let Some(ev_lo) = eval_single_level_k_counted(
        pos_idx,
        lo,
        price_ticks,
        proj_cash,
        proj_collateral,
        marks_known,
        target,
        additive,
        base_other_im,
        base_other_mm,
        config,
        model,
        scratch,
        evals_used,
    )?
    else {
        return Ok(match best_verified_k {
            Some(bk) => BandSearchOutcome::Found(Some(bk)),
            None => BandSearchOutcome::BudgetHitNoCure,
        });
    };
    if ev_lo.cures {
        return Ok(BandSearchOutcome::Found(Some(lo)));
    }

    let mut break_ctx = AffineBreakContext::new(&pos, price_ticks, target, model, lo);
    scratch.euclid_state.valid = false;
    let pre_limit_lo = *evals_used;
    let Some((mut k, vc_lo)) = advance_or_prune_affine_k(
        &mut break_ctx,
        &ev_lo,
        lo,
        upper,
        price_ticks,
        proj_cash,
        proj_collateral,
        base_other_req,
        config.taker_fee_num,
        config.taker_fee_den,
        target,
        &pos,
        model,
        evals_used,
        pre_limit_lo,
        &mut scratch.euclid_frames_buf,
        &mut scratch.euclid_queries_buf,
        &mut scratch.euclid_state,
    ) else {
        return Ok(BandSearchOutcome::Found(best_verified_k));
    };
    if marks_known && let Some(vc) = vc_lo {
        best_verified_k = Some(best_verified_k.map_or(vc, |bk| bk.min(vc)));
        upper = upper.min(vc.saturating_sub(1));
    }

    // Probe k0 / k_cert up front right after lo fails (while we have no interior cure better
    // than close_cap) so budget exhaustion returns a near-minimal verified cure instead of
    // falling back to whole-level close_cap. Never bisect non-monotone intervals.
    let rem_budget = config.max_search_evals.saturating_sub(*evals_used);
    let probe_hi = upper.min(close_cap.saturating_sub(1));
    let mut k0_failed = false;
    if rem_budget > 0 && best_verified_k.is_none_or(|bk| bk == close_cap) && k <= probe_hi {
        let kc_in = k_cert.filter(|&kc| kc >= k && kc <= probe_hi);
        let k0_in = (k0 >= k && k0 <= probe_hi && Some(k0) != kc_in).then_some(k0);
        let (first, second) = match (k0_in, kc_in) {
            (Some(a), Some(b)) => {
                if best_verified_k.is_none() && rem_budget == 1 {
                    (Some(b), None)
                } else if a <= b {
                    (Some(a), Some(b))
                } else {
                    (Some(b), Some(a))
                }
            }
            (Some(a), None) => (Some(a), None),
            (None, Some(b)) => (Some(b), None),
            (None, None) => (None, None),
        };

        if let Some(p1) = first
            && let Some(ev1) = eval_single_level_k_counted(
                pos_idx,
                p1,
                price_ticks,
                proj_cash,
                proj_collateral,
                marks_known,
                target,
                additive,
                base_other_im,
                base_other_mm,
                config,
                model,
                scratch,
                evals_used,
            )?
        {
            if ev1.cures {
                best_verified_k = Some(best_verified_k.map_or(p1, |bk| bk.min(p1)));
                upper = upper.min(p1.saturating_sub(1));
            } else {
                if p1 == k0 {
                    k0_failed = true;
                }
                if p1 == k {
                    let pre_limit_p1 = *evals_used;
                    let Some((next_k, vc_p1)) = advance_or_prune_affine_k(
                        &mut break_ctx,
                        &ev1,
                        k,
                        upper,
                        price_ticks,
                        proj_cash,
                        proj_collateral,
                        base_other_req,
                        config.taker_fee_num,
                        config.taker_fee_den,
                        target,
                        &pos,
                        model,
                        evals_used,
                        pre_limit_p1,
                        &mut scratch.euclid_frames_buf,
                        &mut scratch.euclid_queries_buf,
                        &mut scratch.euclid_state,
                    ) else {
                        return Ok(BandSearchOutcome::Found(best_verified_k));
                    };
                    if marks_known && let Some(vc) = vc_p1 {
                        best_verified_k = Some(best_verified_k.map_or(vc, |bk| bk.min(vc)));
                        upper = upper.min(vc.saturating_sub(1));
                    }
                    k = next_k;
                }
                if let Some(p2) = second
                    && p2 >= k
                    && p2 <= upper.min(close_cap.saturating_sub(1))
                    && *evals_used < config.max_search_evals
                    && let Some(ev2) = eval_single_level_k_counted(
                        pos_idx,
                        p2,
                        price_ticks,
                        proj_cash,
                        proj_collateral,
                        marks_known,
                        target,
                        additive,
                        base_other_im,
                        base_other_mm,
                        config,
                        model,
                        scratch,
                        evals_used,
                    )?
                {
                    if ev2.cures {
                        best_verified_k = Some(best_verified_k.map_or(p2, |bk| bk.min(p2)));
                        upper = upper.min(p2.saturating_sub(1));
                    } else {
                        if p2 == k0 {
                            k0_failed = true;
                        }
                        if p2 == k {
                            let pre_limit_p2 = *evals_used;
                            let Some((next_k, vc_p2)) = advance_or_prune_affine_k(
                                &mut break_ctx,
                                &ev2,
                                k,
                                upper,
                                price_ticks,
                                proj_cash,
                                proj_collateral,
                                base_other_req,
                                config.taker_fee_num,
                                config.taker_fee_den,
                                target,
                                &pos,
                                model,
                                evals_used,
                                pre_limit_p2,
                                &mut scratch.euclid_frames_buf,
                                &mut scratch.euclid_queries_buf,
                                &mut scratch.euclid_state,
                            ) else {
                                return Ok(BandSearchOutcome::Found(best_verified_k));
                            };
                            if marks_known && let Some(vc) = vc_p2 {
                                best_verified_k = Some(best_verified_k.map_or(vc, |bk| bk.min(vc)));
                                upper = upper.min(vc.saturating_sub(1));
                            }
                            k = next_k;
                        }
                    }
                }
            }
        }
    }

    let k_start = k;
    let rem = config.max_search_evals.saturating_sub(*evals_used);
    let snap_adverse = !matches!(
        break_ctx.pnl_step,
        PnlStepCtx::Favorable { .. } | PnlStepCtx::Overflow { favorable: true }
    ) && break_ctx.supports_margin_drop
        && !break_ctx
            .linear_margin
            .is_some_and(|lm| lm.mm_drop_per_lot_ge_one);

    if let Some(mut bk) = best_verified_k {
        if k > upper || k == close_cap {
            return Ok(BandSearchOutcome::Found(Some(bk)));
        }
        let left_init = if k0_failed && k0 >= k_start && k0 < bk {
            k0
        } else {
            k_start
        };
        let span = bk.saturating_sub(left_init);
        let log_span: u32 = if span <= 1 {
            0
        } else {
            64 - (span - 1).leading_zeros()
        };
        let shrink_reserve = (rem / 2).min(log_span.saturating_add(u32::from(log_span >= 4)));
        let walk_budget = rem.saturating_sub(shrink_reserve);

        let mut walk_eval_limit = (*evals_used).saturating_add(walk_budget);
        while k <= upper {
            let rem_left = config.max_search_evals.saturating_sub(*evals_used);
            if rem_left == 0 {
                break;
            }
            if u128::from(bk.saturating_sub(k)) <= u128::from(rem_left) {
                walk_eval_limit = config.max_search_evals;
            }
            if *evals_used >= walk_eval_limit {
                break;
            }
            if k == close_cap {
                return Ok(BandSearchOutcome::Found(Some(bk)));
            }
            let Some(ev) = eval_single_level_k_counted(
                pos_idx,
                k,
                price_ticks,
                proj_cash,
                proj_collateral,
                marks_known,
                target,
                additive,
                base_other_im,
                base_other_mm,
                config,
                model,
                scratch,
                evals_used,
            )?
            else {
                return Ok(BandSearchOutcome::Found(Some(bk)));
            };
            if ev.cures {
                return Ok(BandSearchOutcome::Found(Some(k.min(bk))));
            }
            let Some((next_k, vc_opt)) = advance_or_prune_affine_k(
                &mut break_ctx,
                &ev,
                k,
                upper,
                price_ticks,
                proj_cash,
                proj_collateral,
                base_other_req,
                config.taker_fee_num,
                config.taker_fee_den,
                target,
                &pos,
                model,
                evals_used,
                walk_eval_limit,
                &mut scratch.euclid_frames_buf,
                &mut scratch.euclid_queries_buf,
                &mut scratch.euclid_state,
            ) else {
                return Ok(BandSearchOutcome::Found(Some(bk)));
            };
            if marks_known && let Some(vc) = vc_opt {
                bk = bk.min(vc);
                upper = upper.min(vc.saturating_sub(1));
            }
            k = next_k;
        }
        if k > upper || k == close_cap {
            return Ok(BandSearchOutcome::Found(Some(bk)));
        }

        // Phase 2: budget-monotone reserved shrink-only bisection on [left_init, bk].
        let k_reached = k.saturating_sub(1);
        let mut left_probe = left_init;
        let mut bisect_step = 0_u32;
        while *evals_used < config.max_search_evals && left_probe + 1 < bk {
            let div = if bisect_step < 2 { 3 } else { 2 };
            bisect_step += 1;
            let raw_mid = left_probe + ((bk - left_probe) / div).max(1);
            let mut mid = if snap_adverse && raw_mid < bk - 1 {
                model
                    .next_margin_drop_k(&pos, target, raw_mid, bk - 1)
                    .unwrap_or(raw_mid)
            } else {
                raw_mid
            };
            if mid < raw_mid || mid >= bk {
                mid = raw_mid;
            }
            if mid <= k_reached {
                left_probe = mid;
                continue;
            }
            let Some(ev_mid) = eval_single_level_k_counted(
                pos_idx,
                mid,
                price_ticks,
                proj_cash,
                proj_collateral,
                marks_known,
                target,
                additive,
                base_other_im,
                base_other_mm,
                config,
                model,
                scratch,
                evals_used,
            )?
            else {
                break;
            };
            if ev_mid.cures {
                bk = mid;
            } else {
                left_probe = mid;
            }
        }
        if left_probe + 1 >= bk && *evals_used < config.max_search_evals {
            let mut walk_hi = upper.min(bk.saturating_sub(1));
            while k <= walk_hi && *evals_used < config.max_search_evals {
                let Some(ev) = eval_single_level_k_counted(
                    pos_idx,
                    k,
                    price_ticks,
                    proj_cash,
                    proj_collateral,
                    marks_known,
                    target,
                    additive,
                    base_other_im,
                    base_other_mm,
                    config,
                    model,
                    scratch,
                    evals_used,
                )?
                else {
                    break;
                };
                if ev.cures {
                    return Ok(BandSearchOutcome::Found(Some(k.min(bk))));
                }
                let Some((next_k, vc_opt)) = advance_or_prune_affine_k(
                    &mut break_ctx,
                    &ev,
                    k,
                    walk_hi,
                    price_ticks,
                    proj_cash,
                    proj_collateral,
                    base_other_req,
                    config.taker_fee_num,
                    config.taker_fee_den,
                    target,
                    &pos,
                    model,
                    evals_used,
                    config.max_search_evals,
                    &mut scratch.euclid_frames_buf,
                    &mut scratch.euclid_queries_buf,
                    &mut scratch.euclid_state,
                ) else {
                    return Ok(BandSearchOutcome::Found(Some(bk)));
                };
                if marks_known && let Some(vc) = vc_opt {
                    bk = bk.min(vc);
                    upper = upper.min(vc.saturating_sub(1));
                    walk_hi = upper.min(bk.saturating_sub(1));
                }
                k = next_k;
            }
        }
        return Ok(BandSearchOutcome::Found(Some(bk)));
    }

    // No verified cure yet (`best_verified_k.is_none()`): when the feasible window reaches
    // `close_cap` (`upper == close_cap`) yet `eval_cap` did not cure (rounding at cap /
    // interior non-monotone cure window), reserve up to 8 evals for deterministic
    // upper-window dyadic sampling using a fixed `[k_start, hi]` grid and non-decreasing
    // reserve `(rem / 4).min(8)`. When `upper < close_cap`, walk with the full remaining budget.
    if k > upper || k == close_cap {
        return Ok(BandSearchOutcome::Found(None));
    }
    let sample_reserve = if upper == close_cap {
        (rem / 4).min(8)
    } else {
        0
    };
    let walk_budget = rem.saturating_sub(sample_reserve);
    let hi = upper.min(close_cap.saturating_sub(1));

    const SAMPLE_FRACS: [(u128, u128); 8] = [
        (1, 1),
        (1, 2),
        (3, 4),
        (7, 8),
        (15, 16),
        (31, 32),
        (63, 64),
        (1, 4),
    ];
    let mut grid = [0_u64; 8];
    let mut grid_len = 0_usize;
    if upper == close_cap && k_start < hi {
        let span = hi - k_start;
        for &(num, den) in &SAMPLE_FRACS {
            let raw = k_start + ((u128::from(span) * num) / den) as u64;
            let mut s = raw.clamp(k_start + 1, hi);
            if snap_adverse
                && s < hi
                && let Some(next_s) = model.next_margin_drop_k(&pos, target, s, hi)
                && next_s > s
                && next_s <= hi
            {
                s = next_s;
            }
            if !grid[..grid_len].contains(&s) {
                grid[grid_len] = s;
                grid_len += 1;
            }
        }
    }

    let walk_eval_limit = (*evals_used).saturating_add(walk_budget);
    let mut found_vc: Option<u64> = None;
    while k <= upper && *evals_used < walk_eval_limit {
        if k == close_cap {
            return Ok(BandSearchOutcome::Found(found_vc));
        }
        let Some(ev) = eval_single_level_k_counted(
            pos_idx,
            k,
            price_ticks,
            proj_cash,
            proj_collateral,
            marks_known,
            target,
            additive,
            base_other_im,
            base_other_mm,
            config,
            model,
            scratch,
            evals_used,
        )?
        else {
            return Ok(found_vc.map_or(BandSearchOutcome::BudgetHitNoCure, |vc| {
                BandSearchOutcome::Found(Some(vc))
            }));
        };
        if ev.cures {
            return Ok(BandSearchOutcome::Found(Some(
                found_vc.map_or(k, |vc| vc.min(k)),
            )));
        }
        let Some((next_k, vc_opt)) = advance_or_prune_affine_k(
            &mut break_ctx,
            &ev,
            k,
            upper,
            price_ticks,
            proj_cash,
            proj_collateral,
            base_other_req,
            config.taker_fee_num,
            config.taker_fee_den,
            target,
            &pos,
            model,
            evals_used,
            walk_eval_limit,
            &mut scratch.euclid_frames_buf,
            &mut scratch.euclid_queries_buf,
            &mut scratch.euclid_state,
        ) else {
            return Ok(BandSearchOutcome::Found(found_vc));
        };
        if marks_known && let Some(vc) = vc_opt {
            found_vc = Some(found_vc.map_or(vc, |b| b.min(vc)));
            upper = upper.min(vc.saturating_sub(1));
        }
        k = next_k;
    }
    if k > upper || k == close_cap {
        return Ok(BandSearchOutcome::Found(found_vc));
    }

    let k_reached = k.saturating_sub(1);
    if k_reached >= hi
        || (found_vc.is_none() && sample_reserve == 0)
        || *evals_used >= config.max_search_evals
    {
        return Ok(found_vc.map_or(BandSearchOutcome::BudgetHitNoCure, |vc| {
            BandSearchOutcome::Found(Some(vc))
        }));
    }

    let sample_count = (sample_reserve as usize).min(grid_len);
    let mut found_bk: Option<u64> = found_vc;
    for &s in &grid[..sample_count] {
        if s <= k_reached || found_bk.is_some_and(|bk| s >= bk) {
            continue;
        }
        let Some(ev_s) = eval_single_level_k_counted(
            pos_idx,
            s,
            price_ticks,
            proj_cash,
            proj_collateral,
            marks_known,
            target,
            additive,
            base_other_im,
            base_other_mm,
            config,
            model,
            scratch,
            evals_used,
        )?
        else {
            break;
        };
        if ev_s.cures {
            found_bk = Some(s);
            break;
        }
    }

    let Some(mut bk) = found_bk else {
        return Ok(BandSearchOutcome::BudgetHitNoCure);
    };

    let mut left_probe = k_start;
    while *evals_used < config.max_search_evals && left_probe + 1 < bk {
        let raw_mid = left_probe + (bk - left_probe) / 2;
        let mut mid = if snap_adverse && raw_mid < bk - 1 {
            model
                .next_margin_drop_k(&pos, target, raw_mid, bk - 1)
                .unwrap_or(raw_mid)
        } else {
            raw_mid
        };
        if mid < raw_mid || mid >= bk {
            mid = raw_mid;
        }
        if mid <= k_reached {
            left_probe = mid;
            continue;
        }
        let Some(ev_mid) = eval_single_level_k_counted(
            pos_idx,
            mid,
            price_ticks,
            proj_cash,
            proj_collateral,
            marks_known,
            target,
            additive,
            base_other_im,
            base_other_mm,
            config,
            model,
            scratch,
            evals_used,
        )?
        else {
            break;
        };
        if ev_mid.cures {
            bk = mid;
        } else {
            left_probe = mid;
        }
    }

    if left_probe + 1 >= bk && *evals_used < config.max_search_evals {
        let mut walk_hi = upper.min(bk.saturating_sub(1));
        while k <= walk_hi && *evals_used < config.max_search_evals {
            let Some(ev) = eval_single_level_k_counted(
                pos_idx,
                k,
                price_ticks,
                proj_cash,
                proj_collateral,
                marks_known,
                target,
                additive,
                base_other_im,
                base_other_mm,
                config,
                model,
                scratch,
                evals_used,
            )?
            else {
                break;
            };
            if ev.cures {
                return Ok(BandSearchOutcome::Found(Some(k.min(bk))));
            }
            let Some((next_k, vc_opt)) = advance_or_prune_affine_k(
                &mut break_ctx,
                &ev,
                k,
                walk_hi,
                price_ticks,
                proj_cash,
                proj_collateral,
                base_other_req,
                config.taker_fee_num,
                config.taker_fee_den,
                target,
                &pos,
                model,
                evals_used,
                config.max_search_evals,
                &mut scratch.euclid_frames_buf,
                &mut scratch.euclid_queries_buf,
                &mut scratch.euclid_state,
            ) else {
                return Ok(BandSearchOutcome::Found(Some(bk)));
            };
            if marks_known && let Some(vc) = vc_opt {
                bk = bk.min(vc);
                upper = upper.min(vc.saturating_sub(1));
                walk_hi = upper.min(bk.saturating_sub(1));
            }
            k = next_k;
        }
    }

    Ok(BandSearchOutcome::Found(Some(bk)))
}
