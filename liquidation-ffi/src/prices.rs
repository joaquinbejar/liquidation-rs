//! Stateless fixed-point analytical linear, inverse, and guarded single-leg option
//! liquidation/bankruptcy price helpers.

use core::ffi::c_char;

use liquidation_core::prices::{
    InversePositionParams, LinearPositionParams, LiquidationPriceResult, OptionLiqParams,
    inverse_bankruptcy_price, inverse_liquidation_price, linear_bankruptcy_price,
    linear_liquidation_price, linear_liquidation_price_cross,
    linear_liquidation_price_cross_ceteris_paribus, option_liquidation_price,
};
use liquidation_core::types::PositionSnapshot;

use crate::error::{FfiError, liq_status_t};
use crate::guard::{
    check_bool, check_non_overlap, check_struct_size, decode_slice, ffi_guard, read_ref,
    write_sized_uninit,
};
use crate::model::liq_linear_model_t;
use crate::types::{liq_account_snapshot_t, liq_i128_t, liq_position_snapshot_t, liq_u128_t};

/// Discriminator for [`liq_price_result_t`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_price_result_kind_t {
    /// Price in integer ticks rounded conservatively on the instrument tick grid.
    LIQ_PRICE_FOUND = 0,
    /// Position cannot be liquidated for any positive finite price.
    LIQ_PRICE_UNLIQUIDATABLE = 1,
    /// Invalid configuration or position parameters.
    LIQ_PRICE_INVALID_PARAMETERS = 2,
    /// Multi-leg Cross/Portfolio or uncertified domain does not guarantee monotonicity.
    LIQ_PRICE_UNSUPPORTED_NON_MONOTONE = 3,
    /// Monotonically verified at worst endpoint that no threshold crossing exists.
    LIQ_PRICE_NO_CROSSING_PROVEN = 4,
    /// Bounded search exhausted `max_search_evals` before converging.
    LIQ_PRICE_BUDGET_EXHAUSTED = 5,
}

/// Output of analytical or bounded liquidation/bankruptcy price calculations.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct liq_price_result_t {
    /// Must equal `sizeof(liq_price_result_t)`.
    pub struct_size: u32,
    /// Result discriminator (`liq_price_result_kind_t`).
    pub kind: u32,
    /// Price in integer ticks (valid iff `kind == LIQ_PRICE_FOUND`).
    pub price_ticks: liq_u128_t,
    /// Inline NUL-terminated reason when `kind == LIQ_PRICE_INVALID_PARAMETERS`.
    pub message: [c_char; 128],
}

impl liq_price_result_t {
    fn from_core(res: LiquidationPriceResult) -> Self {
        let mut out = Self {
            struct_size: core::mem::size_of::<Self>() as u32,
            kind: 0,
            price_ticks: liq_u128_t::default(),
            message: [0; 128],
        };
        match res {
            LiquidationPriceResult::Found(p) => {
                out.kind = liq_price_result_kind_t::LIQ_PRICE_FOUND as u32;
                out.price_ticks = p.into();
            }
            LiquidationPriceResult::Unliquidatable => {
                out.kind = liq_price_result_kind_t::LIQ_PRICE_UNLIQUIDATABLE as u32;
            }
            LiquidationPriceResult::InvalidParameters(msg) => {
                out.kind = liq_price_result_kind_t::LIQ_PRICE_INVALID_PARAMETERS as u32;
                let bytes = msg.as_bytes();
                let n = bytes.len().min(127);
                for (dst, &src) in out.message[..n].iter_mut().zip(&bytes[..n]) {
                    *dst = src as c_char;
                }
                out.message[n] = 0;
            }
            LiquidationPriceResult::UnsupportedNonMonotone => {
                out.kind = liq_price_result_kind_t::LIQ_PRICE_UNSUPPORTED_NON_MONOTONE as u32;
            }
            LiquidationPriceResult::NoCrossingProven => {
                out.kind = liq_price_result_kind_t::LIQ_PRICE_NO_CROSSING_PROVEN as u32;
            }
            LiquidationPriceResult::BudgetExhausted => {
                out.kind = liq_price_result_kind_t::LIQ_PRICE_BUDGET_EXHAUSTED as u32;
            }
        }
        out
    }
}

/// Parameters for a linear derivative contract (`Isolated` or buffer-allocated).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_linear_position_params_t {
    /// Must equal `sizeof(liq_linear_position_params_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Signed contracts in lots (`> 0` long, `< 0` short).
    pub quantity_lots: i64,
    /// Lot size (`>= 1`).
    pub lot_size: u64,
    /// Contract multiplier numerator (`>= 1`).
    pub contract_num: liq_i128_t,
    /// Contract multiplier denominator (`>= 1`).
    pub contract_den: liq_i128_t,
    /// Entry price in integer ticks (`>= 1`).
    pub entry_price_ticks: liq_u128_t,
    /// Allocated collateral / cross buffer in quote quanta (signed).
    pub allocated_collateral: liq_i128_t,
    /// Maintenance margin rate numerator (`>= 0`).
    pub maintenance_rate_num: liq_i128_t,
    /// Taker liquidation fee rate numerator (`>= 0`).
    pub fee_rate_num: liq_i128_t,
    /// Shared rate denominator (`>= 1`).
    pub rate_den: liq_i128_t,
    /// Price tick size (`>= 1`).
    pub tick_size: liq_u128_t,
}

impl liq_linear_position_params_t {
    #[inline]
    pub(crate) fn decode(&self) -> Result<LinearPositionParams, FfiError> {
        check_struct_size::<liq_linear_position_params_t>(self.struct_size)?;
        Ok(LinearPositionParams {
            quantity_lots: self.quantity_lots,
            lot_size: self.lot_size,
            contract_num: self.contract_num.into(),
            contract_den: self.contract_den.into(),
            entry_price_ticks: self.entry_price_ticks.into(),
            allocated_collateral: self.allocated_collateral.into(),
            maintenance_rate_num: self.maintenance_rate_num.into(),
            fee_rate_num: self.fee_rate_num.into(),
            rate_den: self.rate_den.into(),
            tick_size: self.tick_size.into(),
        })
    }
}

/// Parameters for an inverse derivative contract (`coin`-margined).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_inverse_position_params_t {
    /// Must equal `sizeof(liq_inverse_position_params_t)`.
    pub struct_size: u32,
    /// `1` if long, `0` if short.
    pub is_long: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 3],
    /// Absolute quote notional (`>= 1`).
    pub notional_units: liq_u128_t,
    /// Entry price in integer ticks (`>= 1`).
    pub entry_price_ticks: liq_u128_t,
    /// Coin collateral numerator (signed).
    pub coin_collateral_num: liq_i128_t,
    /// Coin collateral denominator (`>= 1`).
    pub coin_collateral_den: liq_i128_t,
    /// Maintenance margin rate numerator (`>= 0`).
    pub maintenance_rate_num: liq_i128_t,
    /// Taker liquidation fee rate numerator (`>= 0`).
    pub fee_rate_num: liq_i128_t,
    /// Shared rate denominator (`>= 1`).
    pub rate_den: liq_i128_t,
    /// Price tick size (`>= 1`).
    pub tick_size: liq_u128_t,
}

impl liq_inverse_position_params_t {
    #[inline]
    pub(crate) fn decode(&self) -> Result<InversePositionParams, FfiError> {
        check_struct_size::<liq_inverse_position_params_t>(self.struct_size)?;
        let is_long = check_bool(self.is_long)?;
        Ok(InversePositionParams {
            notional_units: self.notional_units.into(),
            entry_price_ticks: self.entry_price_ticks.into(),
            is_long,
            coin_collateral_num: self.coin_collateral_num.into(),
            coin_collateral_den: self.coin_collateral_den.into(),
            maintenance_rate_num: self.maintenance_rate_num.into(),
            fee_rate_num: self.fee_rate_num.into(),
            rate_den: self.rate_den.into(),
            tick_size: self.tick_size.into(),
        })
    }
}

/// Parameters for restricted single-leg short option liquidation price bisection.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_option_liq_params_t {
    /// Must equal `sizeof(liq_option_liq_params_t)`.
    pub struct_size: u32,
    /// Maximum bisection evaluations before returning `LIQ_PRICE_BUDGET_EXHAUSTED`.
    pub max_search_evals: u32,
    /// Option instrument identifier.
    pub instrument_id: u64,
    /// `1` for short call, `0` for short put.
    pub is_call: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 7],
    /// Lower search index bound in ticks.
    pub index_lo_ticks: liq_u128_t,
    /// Upper search index bound in ticks.
    pub index_hi_ticks: liq_u128_t,
    /// Underlying index tick step (`>= 1`).
    pub tick_size: liq_u128_t,
    /// Taker fee numerator (`>= 0`).
    pub taker_fee_num: liq_i128_t,
    /// Taker fee denominator (`>= 1`).
    pub taker_fee_den: liq_i128_t,
}

impl liq_option_liq_params_t {
    #[inline]
    pub(crate) fn decode(&self) -> Result<OptionLiqParams, FfiError> {
        check_struct_size::<liq_option_liq_params_t>(self.struct_size)?;
        let is_call = check_bool(self.is_call)?;
        Ok(OptionLiqParams {
            instrument_id: self.instrument_id,
            is_call,
            index_lo_ticks: self.index_lo_ticks.into(),
            index_hi_ticks: self.index_hi_ticks.into(),
            tick_size: self.tick_size.into(),
            taker_fee_num: self.taker_fee_num.into(),
            taker_fee_den: self.taker_fee_den.into(),
            max_search_evals: self.max_search_evals,
        })
    }
}

/// Computes exact linear liquidation price (`1 - m - f > 0` validated).
///
/// # Safety
/// `params` and `out_result` must be valid, non-null, aligned pointers with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_linear_liquidation_price(
    params: *const liq_linear_position_params_t,
    out_result: *mut liq_price_result_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(params, 1, out_result, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let p = unsafe { read_ref(params)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_result)? };
        out_slot.write(liq_price_result_t::from_core(linear_liquidation_price(&p)?));
        Ok(())
    })
}

/// Computes exact linear bankruptcy price (`m = 0`, `1 - f > 0` validated).
///
/// # Safety
/// `params` and `out_result` must be valid, non-null, aligned pointers with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_linear_bankruptcy_price(
    params: *const liq_linear_position_params_t,
    out_result: *mut liq_price_result_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(params, 1, out_result, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let p = unsafe { read_ref(params)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_result)? };
        out_slot.write(liq_price_result_t::from_core(linear_bankruptcy_price(&p)?));
        Ok(())
    })
}

/// Computes single-instrument `Cross` linear liquidation price using `available_cross_buffer`.
///
/// # Safety
/// `params` and `out_result` must be valid, non-null, aligned pointers with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_linear_liquidation_price_cross(
    params: *const liq_linear_position_params_t,
    available_cross_buffer: liq_i128_t,
    out_result: *mut liq_price_result_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(params, 1, out_result, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let p = unsafe { read_ref(params)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_result)? };
        out_slot.write(liq_price_result_t::from_core(
            linear_liquidation_price_cross(p, available_cross_buffer.into())?,
        ));
        Ok(())
    })
}

/// Computes single-instrument `Cross` linear liquidation price holding other positions fixed.
///
/// # Safety
/// `params` and `out_result` must be valid, non-null, aligned pointers with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_linear_liquidation_price_cross_ceteris_paribus(
    params: *const liq_linear_position_params_t,
    account_collateral: liq_i128_t,
    other_positions_mm: liq_i128_t,
    out_result: *mut liq_price_result_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(params, 1, out_result, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let p = unsafe { read_ref(params)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_result)? };
        out_slot.write(liq_price_result_t::from_core(
            linear_liquidation_price_cross_ceteris_paribus(
                p,
                account_collateral.into(),
                other_positions_mm.into(),
            )?,
        ));
        Ok(())
    })
}

/// Computes exact inverse contract liquidation price (`1 - m - f > 0` validated).
///
/// # Safety
/// `params` and `out_result` must be valid, non-null, aligned pointers with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_inverse_liquidation_price(
    params: *const liq_inverse_position_params_t,
    out_result: *mut liq_price_result_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(params, 1, out_result, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let p = unsafe { read_ref(params)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_result)? };
        out_slot.write(liq_price_result_t::from_core(inverse_liquidation_price(
            &p,
        )?));
        Ok(())
    })
}

/// Computes exact inverse contract bankruptcy price (`m = 0`, `1 - f > 0` validated).
///
/// # Safety
/// `params` and `out_result` must be valid, non-null, aligned pointers with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_inverse_bankruptcy_price(
    params: *const liq_inverse_position_params_t,
    out_result: *mut liq_price_result_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(params, 1, out_result, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let p = unsafe { read_ref(params)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_result)? };
        out_slot.write(liq_price_result_t::from_core(inverse_bankruptcy_price(&p)?));
        Ok(())
    })
}

/// Guarded single-leg short option liquidation price check against `liq_linear_model_t`.
///
/// Because ABI `0.1` exposes [`liq_linear_model_t`] (`PerPositionLinearModel`, zero callbacks),
/// invalid parameters return `LIQ_PRICE_INVALID_PARAMETERS`, while valid inputs return
/// `LIQ_PRICE_UNSUPPORTED_NON_MONOTONE` (since linear margin models do not certify option
/// scenario monotonicity).
///
/// # Safety
/// - `model`, `snapshot`, `params`, and `out_result` must be valid, non-null, aligned pointers.
/// - When `positions_len > 0`, `positions` must point to `positions_len` readable elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_option_liquidation_price(
    model: *const liq_linear_model_t,
    snapshot: *const liq_account_snapshot_t,
    positions: *const liq_position_snapshot_t,
    positions_len: usize,
    params: *const liq_option_liq_params_t,
    out_result: *mut liq_price_result_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(snapshot, 1, out_result, 1)?;
        check_non_overlap(positions, positions_len, out_result, 1)?;
        check_non_overlap(params, 1, out_result, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid immutable model pointer.
        let model_ref = unsafe { read_ref(model)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid snapshot pointer.
        let snap = unsafe { read_ref(snapshot)? }.decode()?;
        // SAFETY: Non-overlapping verified above; `decode_slice` checks `(NULL, len > 0)`, alignment, and byte bounds.
        let pos_slice = unsafe { decode_slice(positions, positions_len)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid params pointer.
        let opt_params = unsafe { read_ref(params)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_result)? };

        let res = if pos_slice.is_empty() {
            option_liquidation_price(&model_ref.inner, &snap, &[], &opt_params, |_| Ok(false))?
        } else if pos_slice.len() == 1 {
            let single = [PositionSnapshot::from(&pos_slice[0])];
            option_liquidation_price(&model_ref.inner, &snap, &single, &opt_params, |_| Ok(false))?
        } else {
            let pair = [
                PositionSnapshot::from(&pos_slice[0]),
                PositionSnapshot::from(&pos_slice[1]),
            ];
            option_liquidation_price(&model_ref.inner, &snap, &pair, &opt_params, |_| Ok(false))?
        };
        out_slot.write(liq_price_result_t::from_core(res));
        Ok(())
    })
}
