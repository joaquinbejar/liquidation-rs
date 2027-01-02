//! Health assessment, insurance draw math, position digest, `PlanHeader::validate`,
//! and stateful `LiquidationStateTracker` handle.

use liquidation_core::health::{
    LiquidationStateTracker, MarginCallConfig, assess_health, compute_insurance_draw,
};
use liquidation_core::types::{PlanHeader, PositionSnapshot, TimestampNs, position_digest};

use crate::error::{FfiError, LIQ_STATUS_INVALID_PARAMETERS, liq_status_t};
use crate::guard::{
    Poisonable, check_bool, check_non_overlap, check_struct_size, decode_slice, ffi_guard,
    ffi_guard_ptr_mut, ffi_guard_ptr_read, read_ref, write_sized_uninit, write_uninit,
};
use crate::types::{
    account_health_from_c, account_health_to_c, close_outcome_from_c, closeout_outcome_from_c,
    closeout_target_from_c, closeout_target_to_c, liq_account_snapshot_t, liq_i128_t,
    liq_insurance_draw_t, liq_phase_state_t, liq_plan_header_t, liq_position_snapshot_t,
    xynthex_outcome_to_c,
};

/// Configuration for [`liq_state_tracker_t`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_margin_call_config_t {
    /// Must equal `sizeof(liq_margin_call_config_t)`.
    pub struct_size: u32,
    /// Target margin level required to cure out of liquidation (`liq_closeout_target_t`).
    pub cure_target: u32,
    /// Hard maintenance fraction in bps (`0..=10_000`), valid iff `has_hard_mm_bps == 1`.
    pub hard_mm_bps: u32,
    /// `1` if `grace_duration_ns` is active; `0` for immediate escalation.
    pub has_grace_duration: u8,
    /// `1` if `hard_mm_bps` is active; `0` otherwise.
    pub has_hard_mm_bps: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 2],
    /// Grace window duration in nanoseconds (valid iff `has_grace_duration == 1`).
    pub grace_duration_ns: u64,
}

impl liq_margin_call_config_t {
    pub(crate) fn decode(&self) -> Result<MarginCallConfig, FfiError> {
        check_struct_size::<liq_margin_call_config_t>(self.struct_size)?;
        let cure_target = closeout_target_from_c(self.cure_target)?;
        let has_grace = check_bool(self.has_grace_duration)?;
        let has_hard = check_bool(self.has_hard_mm_bps)?;
        if has_hard && self.hard_mm_bps > 10_000 {
            return Err(FfiError::simple(
                LIQ_STATUS_INVALID_PARAMETERS,
                "hard_mm_bps must be <= 10_000",
            ));
        }
        Ok(MarginCallConfig {
            grace_duration_ns: has_grace.then_some(self.grace_duration_ns),
            cure_target,
            hard_mm_bps: has_hard.then_some(self.hard_mm_bps),
        })
    }
}

/// Opaque mutable handle owning a [`LiquidationStateTracker`] and panic-poisoning flag.
pub struct liq_state_tracker_t {
    pub(crate) inner: LiquidationStateTracker,
    pub(crate) poisoned: bool,
}

impl Poisonable for liq_state_tracker_t {
    #[inline]
    fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    #[inline]
    fn set_poisoned(&mut self) {
        self.poisoned = true;
    }
}

/// Evaluates an account's pure [`crate::types::liq_account_health_t`] from `snapshot` and optional `previous`.
///
/// # Safety
/// `snapshot` and `out_health` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_assess_health(
    snapshot: *const liq_account_snapshot_t,
    has_previous: u8,
    previous: u32,
    out_health: *mut u32,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(snapshot, 1, out_health, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid snapshot pointer.
        let snap = unsafe { read_ref(snapshot)? }.decode()?;
        let prev = if check_bool(has_previous)? {
            Some(account_health_from_c(previous)?)
        } else {
            None
        };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_health)? };
        out_slot.write(account_health_to_c(assess_health(&snap, prev)));
        Ok(())
    })
}

/// Computes how much of `shortfall` can be covered by `available_fund`.
///
/// # Safety
/// `out_draw` must be a valid, non-null, aligned writable [`liq_insurance_draw_t`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_compute_insurance_draw(
    shortfall: liq_i128_t,
    available_fund: liq_i128_t,
    out_draw: *mut liq_insurance_draw_t,
) -> liq_status_t {
    ffi_guard(|| {
        // SAFETY: Caller guarantees valid writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_draw)? };
        out_slot.write(liq_insurance_draw_t::from_core(compute_insurance_draw(
            shortfall.into(),
            available_fund.into(),
        )));
        Ok(())
    })
}

/// Computes the deterministic 64-bit open-position digest for [`liq_plan_header_t`].
///
/// # Safety
/// - `out_digest` must be a valid, non-null, aligned writable pointer.
/// - When `positions_len > 0`, `positions` must point to `positions_len` valid elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_position_digest(
    positions: *const liq_position_snapshot_t,
    positions_len: usize,
    out_digest: *mut u64,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(positions, positions_len, out_digest, 1)?;
        // SAFETY: Non-overlapping verified above; `decode_slice` checks `(NULL, len > 0)`, alignment, and byte bounds.
        let slice = unsafe { decode_slice(positions, positions_len)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_digest)? };

        const STACK_CAP: usize = 16;
        if slice.len() <= STACK_CAP {
            let mut stack = [PositionSnapshot {
                instrument_id: 0,
                quantity_lots: 0,
                mark_price_ticks: 0,
                index_price_ticks: 0,
                tick_size: 1,
                contract_num: 1,
                contract_den: 1,
                lot_size: 1,
                initial_margin: 0,
                maintenance_margin: 0,
                estimated_cash_release_per_lot: 0,
                delta_notional: 0,
                estimated_slippage_bps: 0,
            }; STACK_CAP];
            for (dst, src) in stack[..slice.len()].iter_mut().zip(slice.iter()) {
                *dst = PositionSnapshot::from(src);
            }
            out_slot.write(position_digest(&stack[..slice.len()]));
        } else {
            let mut vec = Vec::new();
            if vec.try_reserve_exact(slice.len()).is_err() {
                return Err(FfiError::simple(
                    LIQ_STATUS_INVALID_PARAMETERS,
                    "failed to reserve position digest buffer",
                ));
            }
            for src in slice {
                vec.push(PositionSnapshot::from(src));
            }
            out_slot.write(position_digest(&vec));
        }
        Ok(())
    })
}

/// Validates all confirmed-ledger preconditions recorded in `header` via `PlanHeader::validate`.
///
/// Returns `LIQ_STATUS_STALE_PLAN` on `confirmed_seq` mismatch and
/// `LIQ_STATUS_PLAN_PRECONDITION_MISMATCH` (with structured field details in
/// [`crate::error::liq_last_error_detail`]) on `account_id`, `open_orders`, or `position_digest` mismatch.
///
/// # Safety
/// `header` must be a valid, non-null, aligned pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_plan_header_validate(
    header: *const liq_plan_header_t,
    actual_account_id: u64,
    actual_confirmed_seq: u64,
    actual_open_orders: u32,
    actual_position_digest: u64,
) -> liq_status_t {
    ffi_guard(|| {
        // SAFETY: Caller guarantees valid header pointer.
        let h_ref = unsafe { read_ref(header)? };
        PlanHeader::from(h_ref).validate(
            actual_account_id,
            actual_confirmed_seq,
            actual_open_orders,
            actual_position_digest,
        )?;
        Ok(())
    })
}

/// Creates a stateful [`liq_state_tracker_t`] initialized in `LIQ_PHASE_INACTIVE`.
///
/// Passing `config == NULL` uses [`MarginCallConfig::default`].
///
/// # Safety
/// - `out_tracker` must be a valid, non-null, aligned writable pointer.
/// - When non-null, `config` must point to a valid [`liq_margin_call_config_t`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_state_tracker_create(
    config: *const liq_margin_call_config_t,
    out_tracker: *mut *mut liq_state_tracker_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(config, 1, out_tracker, 1)?;
        let cfg = if config.is_null() {
            MarginCallConfig::default()
        } else {
            // SAFETY: Non-overlapping verified above; caller guarantees valid config pointer when non-null.
            unsafe { read_ref(config)? }.decode()?
        };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_tracker)? };
        out_slot.write(Box::into_raw(Box::new(liq_state_tracker_t {
            inner: LiquidationStateTracker::new(cfg),
            poisoned: false,
        })));
        Ok(())
    })
}

/// Destroys a [`liq_state_tracker_t`] created by [`liq_state_tracker_create`] (NULL-safe, panic-safe).
///
/// # Safety
/// `tracker` must be `NULL` or a live exclusive pointer returned by [`liq_state_tracker_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_state_tracker_destroy(tracker: *mut liq_state_tracker_t) {
    if tracker.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Non-null exclusive pointer owned by caller on destroy.
        unsafe { drop(Box::from_raw(tracker)) };
    }));
}

/// Reads the current operational phase from `tracker`.
///
/// # Safety
/// `tracker` and `out_phase` must be valid, non-null, aligned pointers with `out_phase->struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_state_tracker_phase(
    tracker: *const liq_state_tracker_t,
    out_phase: *mut liq_phase_state_t,
) -> liq_status_t {
    let body = |t: &liq_state_tracker_t| -> Result<(), FfiError> {
        // SAFETY: Caller guarantees valid writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_phase)? };
        out_slot.write(liq_phase_state_t::from_core(t.inner.phase()));
        Ok(())
    };
    // SAFETY: Caller guarantees `tracker` is valid when non-null.
    unsafe { ffi_guard_ptr_read(tracker, body) }
}

/// Reads the most recently assessed health from `tracker`.
///
/// # Safety
/// `tracker`, `out_has_health`, and `out_health` must be valid, non-null, aligned pointers,
/// with `out_has_health` and `out_health` non-overlapping.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_state_tracker_last_health(
    tracker: *const liq_state_tracker_t,
    out_has_health: *mut u8,
    out_health: *mut u32,
) -> liq_status_t {
    let body = |t: &liq_state_tracker_t| -> Result<(), FfiError> {
        check_non_overlap(out_has_health, 1, out_health, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let has_slot = unsafe { write_uninit(out_has_health)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let health_slot = unsafe { write_uninit(out_health)? };
        match t.inner.last_health() {
            Some(h) => {
                has_slot.write(1);
                health_slot.write(account_health_to_c(h));
            }
            None => {
                has_slot.write(0);
                health_slot.write(0);
            }
        }
        Ok(())
    };
    // SAFETY: Caller guarantees `tracker` is valid when non-null.
    unsafe { ffi_guard_ptr_read(tracker, body) }
}

/// Reads the configured cure target from `tracker`.
///
/// # Safety
/// `tracker` and `out_target` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_state_tracker_cure_target(
    tracker: *const liq_state_tracker_t,
    out_target: *mut u32,
) -> liq_status_t {
    let body = |t: &liq_state_tracker_t| -> Result<(), FfiError> {
        // SAFETY: Caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_target)? };
        out_slot.write(closeout_target_to_c(t.inner.cure_target()));
        Ok(())
    };
    // SAFETY: Caller guarantees `tracker` is valid when non-null.
    unsafe { ffi_guard_ptr_read(tracker, body) }
}

/// Updates `tracker` phase from `snapshot` and monotonic `now_ns`.
///
/// # Safety
/// `tracker`, `snapshot`, and `out_phase` must be valid, non-null, aligned pointers with
/// `snapshot->struct_size` and `out_phase->struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_state_tracker_on_snapshot(
    tracker: *mut liq_state_tracker_t,
    snapshot: *const liq_account_snapshot_t,
    now_ns: u64,
    out_phase: *mut liq_phase_state_t,
) -> liq_status_t {
    let body = |t: &mut liq_state_tracker_t| -> Result<(), FfiError> {
        check_non_overlap(snapshot, 1, out_phase, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid snapshot pointer.
        let snap = unsafe { read_ref(snapshot)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_phase)? };
        let phase = t.inner.on_snapshot(&snap, TimestampNs(now_ns))?;
        out_slot.write(liq_phase_state_t::from_core(phase));
        Ok(())
    };
    // SAFETY: Caller guarantees `tracker` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(tracker, body) }
}

/// Updates `tracker` phase from `snapshot`, monotonic `now_ns`, and explicit `has_open_positions`.
///
/// # Safety
/// `tracker`, `snapshot`, and `out_phase` must be valid, non-null, aligned pointers with
/// `snapshot->struct_size` and `out_phase->struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_state_tracker_on_snapshot_with_open_positions(
    tracker: *mut liq_state_tracker_t,
    snapshot: *const liq_account_snapshot_t,
    now_ns: u64,
    has_open_positions: u8,
    out_phase: *mut liq_phase_state_t,
) -> liq_status_t {
    let body = |t: &mut liq_state_tracker_t| -> Result<(), FfiError> {
        check_non_overlap(snapshot, 1, out_phase, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid snapshot pointer.
        let snap = unsafe { read_ref(snapshot)? }.decode()?;
        let open_pos = check_bool(has_open_positions)?;
        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_phase)? };
        let phase =
            t.inner
                .on_snapshot_with_open_positions(&snap, TimestampNs(now_ns), open_pos)?;
        out_slot.write(liq_phase_state_t::from_core(phase));
        Ok(())
    };
    // SAFETY: Caller guarantees `tracker` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(tracker, body) }
}

/// Transitions `tracker` into `LIQ_PHASE_AUCTION_PENDING`.
///
/// # Safety
/// `tracker` must be a valid, non-null, aligned mutable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_state_tracker_on_auction_started(
    tracker: *mut liq_state_tracker_t,
    auction_id: u64,
    deadline_ns: u64,
) -> liq_status_t {
    let body = |t: &mut liq_state_tracker_t| -> Result<(), FfiError> {
        t.inner
            .on_auction_started(auction_id, TimestampNs(deadline_ns));
        Ok(())
    };
    // SAFETY: Caller guarantees `tracker` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(tracker, body) }
}

/// Applies the outcome of a Stage-2/3 closeout plan and writes the resulting `liq_xynthex_outcome_t`.
///
/// # Safety
/// `tracker` and `out_xynthex_outcome` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_state_tracker_on_closeout_result(
    tracker: *mut liq_state_tracker_t,
    outcome: u32,
    has_open_positions_or_sellable: u8,
    has_deficit: u8,
    out_xynthex_outcome: *mut u32,
) -> liq_status_t {
    let body = |t: &mut liq_state_tracker_t| -> Result<(), FfiError> {
        let out_c = closeout_outcome_from_c(outcome)?;
        let has_open = check_bool(has_open_positions_or_sellable)?;
        let deficit = check_bool(has_deficit)?;
        // SAFETY: Caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_xynthex_outcome)? };
        out_slot.write(xynthex_outcome_to_c(
            t.inner.on_closeout_result(out_c, has_open, deficit),
        ));
        Ok(())
    };
    // SAFETY: Caller guarantees `tracker` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(tracker, body) }
}

/// Records a terminal confirmed deficit resolution outcome and writes the `liq_xynthex_outcome_t`.
///
/// # Safety
/// `tracker` and `out_xynthex_outcome` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_state_tracker_on_deficit_resolved(
    tracker: *mut liq_state_tracker_t,
    outcome: u32,
    out_xynthex_outcome: *mut u32,
) -> liq_status_t {
    let body = |t: &mut liq_state_tracker_t| -> Result<(), FfiError> {
        let close_c = close_outcome_from_c(outcome)?;
        // SAFETY: Caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_xynthex_outcome)? };
        out_slot.write(xynthex_outcome_to_c(t.inner.on_deficit_resolved(close_c)));
        Ok(())
    };
    // SAFETY: Caller guarantees `tracker` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(tracker, body) }
}
