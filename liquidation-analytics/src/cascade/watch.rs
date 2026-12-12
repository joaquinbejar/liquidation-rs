use std::collections::BinaryHeap;

use liquidation_core::health::assess_health;
use liquidation_core::types::{AccountHealth, AccountSnapshot};

use crate::error::AnalyticsError;

use super::types::{
    DownWatchEntry, SNAPSHOT_CLAMP, SNAPSHOT_SCALE, SimulatedAccount, UpWatchEntry, to_scaled_i128,
};

#[inline]
pub(super) fn scaled_health_components(
    acct: &SimulatedAccount,
    current_mark: f64,
) -> Result<(i128, i128, bool), AnalyticsError> {
    let abs_qty = if acct.position_qty >= 0.0 {
        acct.position_qty
    } else {
        -acct.position_qty
    };
    let notional = abs_qty * current_mark;
    let equity = acct.initial_cash + acct.position_qty * (current_mark - acct.entry_price);
    let im = notional * acct.initial_margin_rate;
    let mm = notional * acct.maintenance_margin_rate;

    let eq_i = to_scaled_i128(equity)?;
    let snap = AccountSnapshot::new(eq_i, eq_i, eq_i, to_scaled_i128(im)?, to_scaled_i128(mm)?);
    let breached = assess_health(&snap, None) != AccountHealth::Healthy;
    Ok((eq_i, snap.maintenance_margin, breached))
}

#[inline]
pub(super) fn is_account_breached(
    acct: &SimulatedAccount,
    current_mark: f64,
) -> Result<bool, AnalyticsError> {
    Ok(scaled_health_components(acct, current_mark)?.2)
}

#[inline]
fn overflow_safe_cap(abs_q: f64, rate: f64) -> f64 {
    if rate > 0.0 {
        let cap = ((f64::MAX / abs_q) / rate / SNAPSHOT_SCALE) * 0.5;
        if cap.is_finite() { cap } else { f64::INFINITY }
    } else {
        f64::INFINITY
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WatchBounds {
    pub(super) current_mark: f64,
    pub(super) min_mark_floor: f64,
    pub(super) lower_limit: f64,
    pub(super) upper_limit: f64,
}

pub(super) struct WatchQueues {
    pub(super) band_down: BinaryHeap<DownWatchEntry>,
    pub(super) band_up: BinaryHeap<UpWatchEntry>,
    pub(super) always_watch: Vec<usize>,
    pub(super) watch_gen: Vec<u64>,
}

impl WatchQueues {
    pub(super) fn new(always_watch: Vec<usize>, num_accounts: usize) -> Self {
        Self {
            band_down: BinaryHeap::new(),
            band_up: BinaryHeap::new(),
            always_watch,
            watch_gen: vec![0_u64; num_accounts],
        }
    }
}

/// Schedules a healthy watch-band account into tight sorted threshold queues or drops it
/// permanently when it is provably healthy across all reachable marks for its side.
///
/// Returns `true` if handled (either dropped permanently or queued in `band_down`/`band_up`),
/// or `false` if non-finite intermediate bounds require keeping it in `always_watch`.
pub(super) fn schedule_watch_account(
    idx: usize,
    acct: &SimulatedAccount,
    bounds: WatchBounds,
    eq_i: i128,
    mm_i: i128,
    queues: &mut WatchQueues,
) -> bool {
    let WatchBounds {
        current_mark,
        min_mark_floor,
        lower_limit,
        upper_limit,
    } = bounds;
    const TWO_POW_52: i128 = 1_i128 << 52;
    const CLAMP_I128: i128 = SNAPSHOT_CLAMP as i128;
    let u = 0.5 * f64::EPSILON;

    let q = acct.position_qty;
    if q > 0.0 {
        // For Downward accounts (finite upper_limit), test the extreme reachable range
        // [min_mark_floor, upper_limit]: since eq_i(M) and mm_i(M) are non-decreasing in M,
        // eq_i(min_mark_floor) >= max(0, mm_i(upper_limit)) proves Healthy for all M in
        // [min_mark_floor, upper_limit], and M > upper_limit is healthy by trigger construction.
        if upper_limit.is_finite() {
            let eq_min = acct.initial_cash + q * (min_mark_floor - acct.entry_price);
            let eq_max = acct.initial_cash + q * (upper_limit - acct.entry_price);
            let im_max = q * upper_limit * acct.initial_margin_rate;
            let mm_max = q * upper_limit * acct.maintenance_margin_rate;
            if let (Ok(eq_min_i), Ok(_), Ok(_), Ok(mm_max_i)) = (
                to_scaled_i128(eq_min),
                to_scaled_i128(eq_max),
                to_scaled_i128(im_max),
                to_scaled_i128(mm_max),
            ) && eq_min_i >= 0
                && eq_min_i >= mm_max_i
            {
                return true;
            }
        }

        // If mark drifted outside the trigger region (possible on an oscillating reversal),
        // re-arm strictly at the trigger boundary instead of computing band thresholds outside it.
        if current_mark < lower_limit {
            queues.watch_gen[idx] += 1;
            let generation = queues.watch_gen[idx];
            queues.band_up.push(UpWatchEntry {
                threshold: lower_limit,
                lower_limit,
                upper_limit,
                idx,
                generation,
            });
            return true;
        }
        if current_mark > upper_limit {
            queues.watch_gen[idx] += 1;
            let generation = queues.watch_gen[idx];
            queues.band_down.push(DownWatchEntry {
                threshold: upper_limit,
                lower_limit,
                upper_limit,
                idx,
                generation,
            });
            return true;
        }

        // Downward move (M < current_mark): mm_i(M) <= mm_i(current_mark) = m, so health holds
        // until eq_i(M) <= m - 1.
        let target_val_down = if mm_i >= CLAMP_I128 {
            SNAPSHOT_CLAMP
        } else if mm_i < TWO_POW_52 {
            (mm_i as f64) - 0.5
        } else {
            mm_i as f64
        };
        let target_eq_down = target_val_down / SNAPSHOT_SCALE;
        let q_entry = q * acct.entry_price;
        let raw_down = (q_entry - acct.initial_cash + target_eq_down) / q;
        let scale_down = q_entry + acct.initial_cash.abs() + target_eq_down.abs();
        let margin_down = 32.0 * u * (scale_down / q + raw_down.abs()) + 1.0e-300;
        let mut p_down = raw_down + margin_down;
        if p_down.is_nan() {
            return false;
        }
        if p_down >= current_mark {
            p_down = libm::nextafter(current_mark, f64::NEG_INFINITY);
        }

        // Upward move (M > current_mark): eq_i(M) >= eq_i(current_mark) = k, so health holds
        // until mm_i(M) >= k + 1 (or scaled im/mm approaches overflow).
        let mut p_up = if eq_i >= CLAMP_I128 || acct.maintenance_margin_rate == 0.0 {
            f64::INFINITY
        } else {
            let target_val_up = if eq_i < TWO_POW_52 {
                (eq_i as f64) + 0.5
            } else {
                eq_i as f64
            };
            let denom = q * acct.maintenance_margin_rate * SNAPSHOT_SCALE;
            let raw_up = target_val_up / denom;
            raw_up * (1.0 - 32.0 * u) - 1.0e-300
        };
        if p_up.is_nan() {
            return false;
        }
        if !p_up.is_finite() {
            p_up = overflow_safe_cap(q, acct.initial_margin_rate)
                .min(overflow_safe_cap(q, acct.maintenance_margin_rate))
                .min(overflow_safe_cap(q, 1.0));
        }
        if p_up <= current_mark {
            p_up = libm::nextafter(current_mark, f64::INFINITY);
        }

        queues.watch_gen[idx] += 1;
        let generation = queues.watch_gen[idx];
        if p_down >= lower_limit {
            queues.band_down.push(DownWatchEntry {
                threshold: p_down,
                lower_limit,
                upper_limit,
                idx,
                generation,
            });
        }
        if p_up <= upper_limit && p_up.is_finite() {
            queues.band_up.push(UpWatchEntry {
                threshold: p_up,
                lower_limit,
                upper_limit,
                idx,
                generation,
            });
        }
        true
    } else {
        // Short (q < 0): eq_i(M) is non-increasing and mm_i(M) is non-decreasing, so
        // is_account_breached is strictly monotone in M and can never breach for M <= current_mark.
        let abs_q = -q;
        let mid = mm_i + (eq_i - mm_i) / 2;

        let target_val_eq = if mid >= CLAMP_I128 {
            SNAPSHOT_CLAMP
        } else if mid < TWO_POW_52 {
            (mid as f64) - 0.5
        } else {
            mid as f64
        };
        let target_eq = target_val_eq / SNAPSHOT_SCALE;
        let q_entry = abs_q * acct.entry_price;
        let raw_eq = (acct.initial_cash + q_entry - target_eq) / abs_q;
        let scale_eq = acct.initial_cash.abs() + q_entry + target_eq.abs();
        let margin_eq = 32.0 * u * (scale_eq / abs_q + raw_eq.abs()) + 1.0e-300;
        let p_up_eq = raw_eq - margin_eq;

        let p_up_mm = if mid >= CLAMP_I128 || acct.maintenance_margin_rate == 0.0 {
            f64::INFINITY
        } else {
            let target_val_mm = if mid < TWO_POW_52 {
                (mid as f64) + 0.5
            } else {
                mid as f64
            };
            let raw_mm = target_val_mm / (abs_q * acct.maintenance_margin_rate * SNAPSHOT_SCALE);
            raw_mm * (1.0 - 32.0 * u) - 1.0e-300
        };

        if p_up_eq.is_nan() || p_up_mm.is_nan() {
            return false;
        }
        let mut p_up = p_up_eq.min(p_up_mm);

        if eq_i > mm_i {
            let denom = abs_q * (1.0 + acct.maintenance_margin_rate);
            let raw_ex = (acct.initial_cash + q_entry) / denom;
            let scale_ex = acct.initial_cash.abs() + q_entry;
            let margin_ex = 32.0 * u * (scale_ex / denom + raw_ex.abs()) + 1.0e-300;
            let p_exact_lower = raw_ex - margin_ex;
            if p_exact_lower.is_finite() && p_exact_lower > p_up {
                p_up = p_exact_lower;
            }
        }

        if !p_up.is_finite() {
            p_up = overflow_safe_cap(abs_q, acct.initial_margin_rate)
                .min(overflow_safe_cap(abs_q, acct.maintenance_margin_rate))
                .min(overflow_safe_cap(abs_q, 1.0));
        }
        if p_up <= current_mark {
            p_up = libm::nextafter(current_mark, f64::INFINITY);
        }

        if p_up.is_finite() {
            queues.watch_gen[idx] += 1;
            let generation = queues.watch_gen[idx];
            queues.band_up.push(UpWatchEntry {
                threshold: p_up,
                lower_limit,
                upper_limit,
                idx,
                generation,
            });
        }
        true
    }
}

#[inline]
pub(super) fn check_always_watch(
    accounts: &[SimulatedAccount],
    liquidated: &[bool],
    current_mark: f64,
    min_mark_floor: f64,
    queues: &mut WatchQueues,
    round_breached: &mut Vec<usize>,
) -> Result<(), AnalyticsError> {
    let mut i = 0;
    while i < queues.always_watch.len() {
        let idx = queues.always_watch[i];
        if liquidated[idx] {
            queues.always_watch.swap_remove(i);
            continue;
        }
        let (eq_i, mm_i, breached) = scaled_health_components(&accounts[idx], current_mark)?;
        if breached {
            round_breached.push(idx);
            queues.always_watch.swap_remove(i);
        } else if schedule_watch_account(
            idx,
            &accounts[idx],
            WatchBounds {
                current_mark,
                min_mark_floor,
                lower_limit: min_mark_floor,
                upper_limit: f64::INFINITY,
            },
            eq_i,
            mm_i,
            queues,
        ) {
            queues.always_watch.swap_remove(i);
        } else {
            i += 1;
        }
    }
    Ok(())
}
