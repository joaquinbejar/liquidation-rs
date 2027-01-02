//! Confirmed-ledger Auto-Deleveraging (`plan_adl_with_scratch`) FFI bindings.

use liquidation_core::adl::{
    AdlInstrumentInput, AdlPolicy, Adr0014Ranking, CounterpartyCandidate, LeftoverQuantaPolicy,
    plan_adl_with_scratch,
};
use liquidation_core::types::PositionSnapshot;

use crate::error::{FfiError, LIQ_STATUS_BUFFER_TOO_SMALL, LIQ_STATUS_INVALID_ENUM, liq_status_t};
use crate::guard::{
    check_bool, check_mut_slice_ptr, check_non_overlap, check_out_ptr, check_sized_out_ptr,
    check_struct_size, decode_mut_slice, decode_slice, ffi_guard_ptr_mut, read_ref, write_uninit,
};
use crate::intent::liq_intent_t;
use crate::scratch::{AdlInstrMeta, PendingPlan, liq_adl_plan_t, liq_scratch_t};
use crate::types::{liq_i128_t, liq_position_snapshot_t, liq_u128_t};

/// ADL allocation and cash-flow policy discriminator.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_adl_policy_kind_t {
    /// Exact Xynthex ADR 0014 §5 parity (`0 <= max_shift < 1`).
    LIQ_ADL_POLICY_ADR0014 = 0,
    /// Generic pro-rata shift allocator with explicit leftover quanta policy.
    LIQ_ADL_POLICY_GENERIC_PRO_RATA = 1,
}

/// Resolution policy for leftover rounding quanta under `LIQ_ADL_POLICY_GENERIC_PRO_RATA`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_leftover_quanta_policy_t {
    /// Leftover stays uncovered in `remaining_uncovered`.
    LIQ_LEFTOVER_REMAIN_UNCOVERED = 0,
    /// CCP pays leftover quanta as a top-up intent. The amount is reported in `ccp_top_up`, is already
    /// included in `actual_assigned` and is subtracted from `ccp_rounding_residual`.
    LIQ_LEFTOVER_CCP_ABSORBS = 1,
    /// Distributes 1 quantum at a time by largest remainder (`account_id` ascending tie-break) within
    /// per-counterparty shift caps. Quanta that no cap can take stay in `remaining_uncovered`.
    LIQ_LEFTOVER_LARGEST_REMAINDER_BY_ACCOUNT_ID = 2,
}

/// Opposite-side counterparty candidate supplied to [`liq_plan_adl`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_adl_candidate_t {
    /// Participant account identifier.
    pub account_id: u64,
    /// Signed position in lots on the deleveraged instrument.
    pub position_lots: i64,
    /// `1` if counterparty is currently in liquidation (`last_resort`), `0` otherwise.
    pub in_liquidation: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 7],
    /// Absolute mark notional value of the position in quote quanta.
    pub mark_value_quanta: liq_i128_t,
    /// Signed cost basis in quote quanta.
    pub basis_quanta: liq_i128_t,
    /// Signed unrealized PnL in quote quanta.
    pub upnl_quanta: liq_i128_t,
    /// Account collateral in quote quanta.
    pub collateral_quanta: liq_i128_t,
    /// Total account equity in quote quanta.
    pub equity_quanta: liq_i128_t,
    /// Maintenance margin requirement in quote quanta.
    pub margin_quanta: liq_i128_t,
    /// Counterparty's own shortfall `X > 0` snapshotted as the ADL step starts.
    pub shortfall_x_quanta: liq_i128_t,
}

impl liq_adl_candidate_t {
    #[inline]
    pub(crate) fn decode(&self) -> Result<CounterpartyCandidate, FfiError> {
        Ok(CounterpartyCandidate {
            account_id: self.account_id,
            position_lots: self.position_lots,
            mark_value_quanta: self.mark_value_quanta.into(),
            basis_quanta: self.basis_quanta.into(),
            upnl_quanta: self.upnl_quanta.into(),
            collateral_quanta: self.collateral_quanta.into(),
            equity_quanta: self.equity_quanta.into(),
            margin_quanta: self.margin_quanta.into(),
            in_liquidation: check_bool(self.in_liquidation)?,
            shortfall_x_quanta: self.shortfall_x_quanta.into(),
        })
    }
}

/// Per-instrument ADL input bundle supplied to [`liq_plan_adl`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct liq_adl_instrument_input_t {
    /// Instrument identifier.
    pub instrument_id: u64,
    /// Signed bankrupt position in lots (`> 0` long, `< 0` short).
    pub bankrupt_qty_lots: i64,
    /// Lot step (`>= 1`).
    pub lot_size: u64,
    /// `1` if option/everlasting option (`GenericProRata` zero-clamp applies), `0` otherwise.
    pub is_option: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 7],
    /// Settlement/mark price in ticks.
    pub mark_price_ticks: liq_u128_t,
    /// Contract multiplier numerator (`>= 1`).
    pub contract_num: liq_i128_t,
    /// Contract multiplier denominator (`>= 1`).
    pub contract_den: liq_i128_t,
    /// Eligible opposite-side counterparty candidates.
    pub candidates: *const liq_adl_candidate_t,
    /// Number of candidates (`0` allowed with `candidates == NULL`).
    pub candidates_len: usize,
}

/// ADL allocation policy configuration.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_adl_policy_t {
    /// Must equal `sizeof(liq_adl_policy_t)`.
    pub struct_size: u32,
    /// Policy discriminator (`liq_adl_policy_kind_t`).
    pub kind: u32,
    /// Leftover rounding quanta policy (`liq_leftover_quanta_policy_t`, `GENERIC_PRO_RATA` only).
    pub leftover_policy: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Maximum shift numerator.
    pub max_shift_num: liq_i128_t,
    /// Maximum shift denominator (`> 0`).
    pub max_shift_den: liq_i128_t,
}

impl liq_adl_policy_t {
    pub(crate) fn decode(&self) -> Result<AdlPolicy, FfiError> {
        check_struct_size::<liq_adl_policy_t>(self.struct_size)?;
        match self.kind {
            x if x == liq_adl_policy_kind_t::LIQ_ADL_POLICY_ADR0014 as u32 => {
                Ok(AdlPolicy::Adr0014 {
                    max_shift_num: self.max_shift_num.into(),
                    max_shift_den: self.max_shift_den.into(),
                })
            }
            x if x == liq_adl_policy_kind_t::LIQ_ADL_POLICY_GENERIC_PRO_RATA as u32 => {
                let leftover_policy = match self.leftover_policy {
                    y if y
                        == liq_leftover_quanta_policy_t::LIQ_LEFTOVER_REMAIN_UNCOVERED as u32 =>
                    {
                        LeftoverQuantaPolicy::RemainUncovered
                    }
                    y if y == liq_leftover_quanta_policy_t::LIQ_LEFTOVER_CCP_ABSORBS as u32 => {
                        LeftoverQuantaPolicy::CcpAbsorbs
                    }
                    y if y
                        == liq_leftover_quanta_policy_t::LIQ_LEFTOVER_LARGEST_REMAINDER_BY_ACCOUNT_ID
                            as u32 =>
                    {
                        LeftoverQuantaPolicy::LargestRemainderByAccountId
                    }
                    _ => {
                        return Err(FfiError::simple(
                            LIQ_STATUS_INVALID_ENUM,
                            "invalid liq_leftover_quanta_policy_t discriminant",
                        ));
                    }
                };
                Ok(AdlPolicy::GenericProRata {
                    max_shift_num: self.max_shift_num.into(),
                    max_shift_den: self.max_shift_den.into(),
                    leftover_policy,
                })
            }
            _ => Err(FfiError::simple(
                LIQ_STATUS_INVALID_ENUM,
                "invalid liq_adl_policy_kind_t discriminant",
            )),
        }
    }
}

struct ClearAdlInputsGuard<'a>(&'a mut Vec<AdlInstrumentInput<'static>>);

impl Drop for ClearAdlInputsGuard<'_> {
    fn drop(&mut self) {
        self.0.clear();
    }
}

/// Plans zero-allocation atomic ADL intents for `bankrupt_account` across `instruments`
/// using ADR 0014 ranking (`Adr0014Ranking`) and storing the result in `scratch`.
///
/// # Safety
/// All required pointers must be valid, non-null, aligned, and non-overlapping with outputs.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn liq_plan_adl(
    scratch: *mut liq_scratch_t,
    plan_id: u64,
    bankrupt_account: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    positions_for_digest: *const liq_position_snapshot_t,
    positions_for_digest_len: usize,
    y_requested: liq_i128_t,
    instruments: *const liq_adl_instrument_input_t,
    instruments_len: usize,
    policy: *const liq_adl_policy_t,
    out_intents: *mut liq_intent_t,
    intents_cap: usize,
    out_intents_len: *mut usize,
    out_plan: *mut liq_adl_plan_t,
) -> liq_status_t {
    let body = |s: &mut liq_scratch_t| -> Result<(), FfiError> {
        s.invalidate_pending();

        check_out_ptr(out_intents_len)?;
        // SAFETY: Caller guarantees `out_plan->struct_size` is initialized at offset 0.
        unsafe { check_sized_out_ptr(out_plan)? };
        check_mut_slice_ptr(out_intents, intents_cap)?;

        check_non_overlap(out_intents, intents_cap, out_intents_len, 1)?;
        check_non_overlap(out_intents, intents_cap, out_plan, 1)?;
        check_non_overlap(out_intents_len, 1, out_plan, 1)?;
        check_non_overlap(
            positions_for_digest,
            positions_for_digest_len,
            out_intents,
            intents_cap,
        )?;
        check_non_overlap(
            positions_for_digest,
            positions_for_digest_len,
            out_intents_len,
            1,
        )?;
        check_non_overlap(positions_for_digest, positions_for_digest_len, out_plan, 1)?;
        check_non_overlap(instruments, instruments_len, out_intents, intents_cap)?;
        check_non_overlap(instruments, instruments_len, out_intents_len, 1)?;
        check_non_overlap(instruments, instruments_len, out_plan, 1)?;
        check_non_overlap(policy, 1, out_intents, intents_cap)?;
        check_non_overlap(policy, 1, out_intents_len, 1)?;
        check_non_overlap(policy, 1, out_plan, 1)?;

        // SAFETY: Non-overlapping verified above; `decode_slice` checks bounds and alignment.
        let pos_slice = unsafe { decode_slice(positions_for_digest, positions_for_digest_len)? };
        // SAFETY: Non-overlapping verified above; `decode_slice` checks bounds and alignment.
        let instr_slice = unsafe { decode_slice(instruments, instruments_len)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid policy pointer.
        let policy_rust = unsafe { read_ref(policy)? }.decode()?;

        s.adl_inputs_buf.clear();
        s.adl_instr_metas.clear();
        s.adl_candidates_storage.clear();

        for instr in instr_slice {
            let is_option = check_bool(instr.is_option)?;
            check_non_overlap(
                instr.candidates,
                instr.candidates_len,
                out_intents,
                intents_cap,
            )?;
            check_non_overlap(instr.candidates, instr.candidates_len, out_intents_len, 1)?;
            check_non_overlap(instr.candidates, instr.candidates_len, out_plan, 1)?;
            // SAFETY: Non-overlapping verified above; `decode_slice` checks bounds and alignment.
            let cands = unsafe { decode_slice(instr.candidates, instr.candidates_len)? };
            let cand_start = s.adl_candidates_storage.len();
            for c in cands {
                s.adl_candidates_storage.push(c.decode()?);
            }
            let cand_len = s.adl_candidates_storage.len() - cand_start;
            s.adl_instr_metas.push(AdlInstrMeta {
                instrument_id: instr.instrument_id,
                bankrupt_qty_lots: instr.bankrupt_qty_lots,
                mark_price_ticks: instr.mark_price_ticks.into(),
                lot_size: instr.lot_size,
                contract_num: instr.contract_num.into(),
                contract_den: instr.contract_den.into(),
                is_option,
                cand_start,
                cand_len,
            });
        }

        s.positions_conv.clear();
        for p in pos_slice {
            s.positions_conv.push(PositionSnapshot::from(p));
        }

        let result_gen = s.next_generation()?;

        let adl_plan = {
            let guard = ClearAdlInputsGuard(&mut s.adl_inputs_buf);
            let candidates_storage = s.adl_candidates_storage.as_slice();
            for meta in &s.adl_instr_metas {
                let slice_ref: &[CounterpartyCandidate] =
                    &candidates_storage[meta.cand_start..meta.cand_start + meta.cand_len];
                // SAFETY: `candidates_storage` is not mutated or dropped while `guard.0` holds
                // slices into it, and `ClearAdlInputsGuard::drop` clears `guard.0` before returning.
                let static_slice: &'static [CounterpartyCandidate] =
                    unsafe { core::slice::from_raw_parts(slice_ref.as_ptr(), slice_ref.len()) };
                guard.0.push(AdlInstrumentInput {
                    instrument_id: meta.instrument_id,
                    bankrupt_qty_lots: meta.bankrupt_qty_lots,
                    mark_price_ticks: meta.mark_price_ticks,
                    lot_size: meta.lot_size,
                    contract_num: meta.contract_num,
                    contract_den: meta.contract_den,
                    is_option: meta.is_option,
                    candidates: static_slice,
                });
            }

            plan_adl_with_scratch(
                plan_id,
                bankrupt_account,
                confirmed_seq,
                open_orders_count,
                &s.positions_conv,
                y_requested.into(),
                guard.0.as_slice(),
                policy_rust,
                &Adr0014Ranking,
                &mut s.inner,
            )?
        };

        let plan_c = liq_scratch_t::adl_plan_c(result_gen, adl_plan);
        s.pending = PendingPlan::Adl {
            result_gen,
            plan: plan_c,
        };

        let needed = s.inner.intents_buf.len();
        // SAFETY: Validated non-null, aligned, and non-overlapping above.
        unsafe { write_uninit(out_intents_len)? }.write(needed);
        // SAFETY: Validated non-null, aligned, `struct_size`-checked, and non-overlapping above.
        unsafe { write_uninit(out_plan)? }.write(plan_c);

        if needed == 0 {
            return Ok(());
        }
        if intents_cap < needed {
            return Err(FfiError::from(LIQ_STATUS_BUFFER_TOO_SMALL));
        }
        // SAFETY: Validated non-null, aligned, byte-bounded, and non-overlapping above.
        let out_intents_slice = unsafe { decode_mut_slice(out_intents, intents_cap)? };
        for (dst, src) in out_intents_slice[..needed]
            .iter_mut()
            .zip(s.inner.intents_buf.iter())
        {
            dst.write(liq_intent_t::from_core(src));
        }
        Ok(())
    };
    // SAFETY: Caller guarantees `scratch` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(scratch, body) }
}
