//! Opaque immutable linear margin model (`PerPositionLinearModel`) with exact rational rates.

use liquidation_core::traits::{LinearInstrumentRates, PerPositionLinearModel};
use liquidation_core::types::{LiquidationError, PositionSnapshot};

use crate::error::{FfiError, LIQ_STATUS_INVALID_PARAMETERS};
use crate::guard::{check_non_overlap, decode_slice, ffi_guard, read_ref, write_uninit};
use crate::types::{liq_i128_t, liq_position_snapshot_t};

/// Exact rational IM/MM rate schedule for a single instrument (`im_rate_num / rate_den`,
/// `mm_rate_num / rate_den`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_linear_instrument_rates_t {
    /// Initial margin rate numerator.
    pub im_rate_num: liq_i128_t,
    /// Maintenance margin rate numerator.
    pub mm_rate_num: liq_i128_t,
    /// Shared positive denominator (`>= 1`).
    pub rate_den: liq_i128_t,
}

impl From<&liq_linear_instrument_rates_t> for LinearInstrumentRates {
    #[inline]
    fn from(r: &liq_linear_instrument_rates_t) -> Self {
        Self {
            im_rate_num: r.im_rate_num.into(),
            mm_rate_num: r.mm_rate_num.into(),
            rate_den: r.rate_den.into(),
        }
    }
}

impl From<LinearInstrumentRates> for liq_linear_instrument_rates_t {
    #[inline]
    fn from(r: LinearInstrumentRates) -> Self {
        Self {
            im_rate_num: r.im_rate_num.into(),
            mm_rate_num: r.mm_rate_num.into(),
            rate_den: r.rate_den.into(),
        }
    }
}

/// Per-instrument linear rate entry passed to [`liq_linear_model_create`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_linear_instrument_entry_t {
    /// Instrument identifier.
    pub instrument_id: u64,
    /// Exact rational IM/MM rates for `instrument_id`.
    pub rates: liq_linear_instrument_rates_t,
}

/// Opaque, immutable handle wrapping [`PerPositionLinearModel`].
///
/// Safe for concurrent read-only sharing across threads after creation until
/// [`liq_linear_model_destroy`] is called after all readers finish.
pub struct liq_linear_model_t {
    pub(crate) inner: PerPositionLinearModel,
}

/// Allocates an immutable [`liq_linear_model_t`] from `(entries, entries_len)` and mandatory
/// `default_rates`.
///
/// `(NULL, 0)` is valid for `entries` when all instruments use `default_rates`.
///
/// # Safety
/// - `default_rates` and `out_model` must be valid, non-null, aligned pointers.
/// - When `entries_len > 0`, `entries` must point to `entries_len` readable entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_linear_model_create(
    entries: *const liq_linear_instrument_entry_t,
    entries_len: usize,
    default_rates: *const liq_linear_instrument_rates_t,
    out_model: *mut *mut liq_linear_model_t,
) -> crate::error::liq_status_t {
    ffi_guard(|| {
        check_non_overlap(entries, entries_len, out_model, 1)?;
        check_non_overlap(default_rates, 1, out_model, 1)?;
        // SAFETY: Non-overlap checked above; caller guarantees pointer validity for the call.
        let default_ref = unsafe { read_ref(default_rates)? };
        // SAFETY: Non-overlap checked above; `decode_slice` validates non-null (when len > 0), alignment, and byte bounds.
        let entries_slice = unsafe { decode_slice(entries, entries_len)? };
        // SAFETY: Non-overlap checked above; caller guarantees writable output slot.
        let out_slot = unsafe { write_uninit(out_model)? };

        let max_elems =
            (isize::MAX as usize) / core::mem::size_of::<(u64, LinearInstrumentRates)>().max(1);
        if entries_len > max_elems {
            return Err(FfiError::simple(
                LIQ_STATUS_INVALID_PARAMETERS,
                "entries_len exceeds addressable capacity",
            ));
        }
        let mut parsed: Vec<(u64, LinearInstrumentRates)> = Vec::new();
        if parsed.try_reserve_exact(entries_len).is_err() {
            return Err(FfiError::simple(
                LIQ_STATUS_INVALID_PARAMETERS,
                "failed to reserve linear model entries",
            ));
        }
        for e in entries_slice {
            parsed.push((e.instrument_id, LinearInstrumentRates::from(&e.rates)));
        }

        let inner = PerPositionLinearModel::new(parsed, LinearInstrumentRates::from(default_ref))?;
        out_slot.write(Box::into_raw(Box::new(liq_linear_model_t { inner })));
        Ok(())
    })
}

/// Frees a [`liq_linear_model_t`] created by [`liq_linear_model_create`].
///
/// Passing `NULL` is a safe no-op.
///
/// # Safety
/// `model` must be `NULL` or a live pointer returned by [`liq_linear_model_create`] with
/// no concurrent readers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_linear_model_destroy(model: *mut liq_linear_model_t) {
    if model.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Non-null live pointer owned exclusively by caller on destroy.
        unsafe { drop(Box::from_raw(model)) };
    }));
}

/// Looks up exact configured rates for `instrument_id` (falling back to `default_rates`).
///
/// # Safety
/// `model` and `out_rates` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_linear_model_rates_for(
    model: *const liq_linear_model_t,
    instrument_id: u64,
    out_rates: *mut liq_linear_instrument_rates_t,
) -> crate::error::liq_status_t {
    ffi_guard(|| {
        // SAFETY: Caller guarantees valid immutable `liq_linear_model_t`.
        let model_ref = unsafe { read_ref(model)? };
        // SAFETY: Caller guarantees valid writable `liq_linear_instrument_rates_t` slot.
        let out_slot = unsafe { write_uninit(out_rates)? };
        out_slot.write(model_ref.inner.rates_for(instrument_id).into());
        Ok(())
    })
}

/// Computes `(initial_margin, maintenance_margin)` across `(positions, positions_len)` with
/// zero heap allocations.
///
/// # Safety
/// - `model`, `out_im`, and `out_mm` must be valid, non-null, aligned pointers.
/// - `out_im` and `out_mm` must not overlap.
/// - When `positions_len > 0`, `positions` must point to `positions_len` valid snapshots.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_linear_model_margin_for(
    model: *const liq_linear_model_t,
    positions: *const liq_position_snapshot_t,
    positions_len: usize,
    out_im: *mut liq_i128_t,
    out_mm: *mut liq_i128_t,
) -> crate::error::liq_status_t {
    ffi_guard(|| {
        check_non_overlap(out_im, 1, out_mm, 1)?;
        check_non_overlap(positions, positions_len, out_im, 1)?;
        check_non_overlap(positions, positions_len, out_mm, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let model_ref = unsafe { read_ref(model)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid slice when `positions_len > 0`.
        let pos_slice = unsafe { decode_slice(positions, positions_len)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let im_slot = unsafe { write_uninit(out_im)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let mm_slot = unsafe { write_uninit(out_mm)? };

        let mut total_im = 0_i128;
        let mut total_mm = 0_i128;
        for c_pos in pos_slice {
            let pos = PositionSnapshot::from(c_pos);
            let (im, mm) = model_ref.inner.position_margin(&pos)?;
            total_im = total_im
                .checked_add(im)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
            total_mm = total_mm
                .checked_add(mm)
                .ok_or(LiquidationError::ArithmeticOverflow)?;
        }
        im_slot.write(total_im.into());
        mm_slot.write(total_mm.into());
        Ok(())
    })
}

/// Computes conservative `(initial_margin, maintenance_margin)` for a single position.
///
/// # Safety
/// `model`, `pos`, `out_im`, and `out_mm` must be valid, non-null, aligned pointers, with
/// `out_im` and `out_mm` non-overlapping.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_linear_model_position_margin(
    model: *const liq_linear_model_t,
    pos: *const liq_position_snapshot_t,
    out_im: *mut liq_i128_t,
    out_mm: *mut liq_i128_t,
) -> crate::error::liq_status_t {
    ffi_guard(|| {
        check_non_overlap(out_im, 1, out_mm, 1)?;
        check_non_overlap(pos, 1, out_im, 1)?;
        check_non_overlap(pos, 1, out_mm, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let model_ref = unsafe { read_ref(model)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid snapshot pointer.
        let pos_ref = unsafe { read_ref(pos)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let im_slot = unsafe { write_uninit(out_im)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let mm_slot = unsafe { write_uninit(out_mm)? };

        let (im, mm) = model_ref
            .inner
            .position_margin(&PositionSnapshot::from(pos_ref))?;
        im_slot.write(im.into());
        mm_slot.write(mm.into());
        Ok(())
    })
}
