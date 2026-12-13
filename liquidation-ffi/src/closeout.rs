//! Stage-1 batch cancellation, Stage-2 collateral waterfall, and Stage-3 closeout planners.

use liquidation_core::closeout::{
    CloseoutConfig, CloseoutPolicy, plan_batch_with_scratch, plan_closeout_for_phase_with_scratch,
    plan_closeout_with_scratch,
};
use liquidation_core::types::{LiquidationPhase, PositionSnapshot};
use liquidation_core::waterfall::{CollateralPriority, plan_collateral_waterfall};

use crate::error::{
    FfiError, LIQ_STATUS_ARITHMETIC_OVERFLOW, LIQ_STATUS_BUFFER_TOO_SMALL, LIQ_STATUS_INVALID_ENUM,
    LIQ_STATUS_NULL_POINTER, liq_status_t,
};
use crate::guard::{
    check_bool, check_non_overlap, check_struct_size, decode_mut_slice, decode_slice,
    ffi_guard_ptr_mut, read_ref, write_ref,
};
use crate::intent::liq_intent_t;
use crate::model::liq_linear_model_t;
use crate::scratch::{
    PendingPlan, liq_batch_plan_t, liq_book_snapshot_t, liq_closeout_plan_t, liq_scratch_t,
    liq_waterfall_summary_t,
};
use crate::types::{
    account_health_from_c, close_tif_from_c, closeout_ordering_from_c, closeout_target_from_c,
    liq_account_snapshot_t, liq_closeout_policy_kind_t, liq_i128_t, liq_phase_state_t,
    liq_position_snapshot_t, liq_u128_t, ref_price_mode_from_c,
};

/// Single collateral asset configuration in priority liquidation order.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_collateral_priority_t {
    /// Spot asset / instrument identifier matching [`liq_book_snapshot_t`].
    pub asset_id: u64,
    /// Available whole lots held in this collateral asset.
    pub available_lots: u64,
    /// Minimum tradable lot size (`>= 1`).
    pub min_lot: u64,
    /// Lot step increment (`>= 1`).
    pub lot_size: u64,
    /// Reference price mode (`liq_reference_price_mode_t`).
    pub reference_mode: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Contract multiplier numerator.
    pub contract_num: liq_i128_t,
    /// Contract multiplier denominator (`>= 1`).
    pub contract_den: liq_i128_t,
    /// Index price in ticks.
    pub index_price_ticks: liq_u128_t,
    /// Mark price in ticks.
    pub mark_price_ticks: liq_u128_t,
    /// Instrument tick size (`>= 1`).
    pub tick_size: liq_u128_t,
    /// Existing collateral credit per lot before sale.
    pub credited_collateral_per_lot: liq_i128_t,
    /// Maximum allowed downward slippage numerator.
    pub max_slippage_num: liq_u128_t,
    /// Slippage denominator (`>= 1`, `num < den`).
    pub max_slippage_den: liq_u128_t,
}

impl liq_collateral_priority_t {
    #[inline]
    pub(crate) fn decode(&self) -> Result<CollateralPriority, FfiError> {
        Ok(CollateralPriority {
            asset_id: self.asset_id,
            available_lots: self.available_lots,
            min_lot: self.min_lot,
            lot_size: self.lot_size,
            contract_num: self.contract_num.into(),
            contract_den: self.contract_den.into(),
            index_price_ticks: self.index_price_ticks.into(),
            mark_price_ticks: self.mark_price_ticks.into(),
            tick_size: self.tick_size.into(),
            credited_collateral_per_lot: self.credited_collateral_per_lot.into(),
            max_slippage_num: self.max_slippage_num.into(),
            max_slippage_den: self.max_slippage_den.into(),
            reference_mode: ref_price_mode_from_c(self.reference_mode)?,
        })
    }
}

/// Configuration for Stage-2 collateral waterfall and Stage-3 closeout planning.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_closeout_config_t {
    /// Must equal `sizeof(liq_closeout_config_t)`.
    pub struct_size: u32,
    /// Stage-3 policy discriminator (`liq_closeout_policy_kind_t`).
    pub policy_kind: u32,
    /// Ordering policy (`liq_closeout_ordering_t`, used for `STEPPED_BOOK_SWEEP`).
    pub ordering: u32,
    /// Closeout target (`liq_closeout_target_t`, used for `STEPPED_BOOK_SWEEP` / `PRO_RATA_PORTFOLIO`).
    pub target: u32,
    /// Uniform grid steps when `allow_non_monotone_fallback == 1` (`PRO_RATA_PORTFOLIO`).
    pub non_monotone_grid_steps: u32,
    /// Reference price mode (`liq_reference_price_mode_t`).
    pub reference_mode: u32,
    /// Maximum bounded search evaluations (`>= 1`).
    pub max_search_evals: u32,
    /// Order time-in-force (`liq_close_tif_t`).
    pub tif: u32,
    /// `1` to enable bounded non-monotone fallback search, `0` for strict monotone mode.
    pub allow_non_monotone_fallback: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 7],
    /// Maximum order book levels swept per instrument.
    pub max_levels: u64,
    /// Host-assigned auction id (`START_DUTCH_AUCTION`).
    pub auction_id: u64,
    /// Auction duration in nanoseconds (`START_DUTCH_AUCTION`).
    pub duration_ns: u64,
    /// Backstop pool identifier (`TRANSFER_TO_BACKSTOP`).
    pub backstop_pool_id: u64,
    /// Starting reserve price in ticks (`START_DUTCH_AUCTION`).
    pub reserve_price_ticks: liq_u128_t,
    /// Maximum allowed slippage numerator.
    pub max_slippage_num: liq_u128_t,
    /// Slippage denominator (`>= 1`, `num < den`).
    pub max_slippage_den: liq_u128_t,
    /// Taker fee numerator (`>= 0`).
    pub taker_fee_num: liq_i128_t,
    /// Taker fee denominator (`>= 1`).
    pub taker_fee_den: liq_i128_t,
}

impl liq_closeout_config_t {
    pub(crate) fn decode(&self) -> Result<CloseoutConfig, FfiError> {
        check_struct_size::<liq_closeout_config_t>(self.struct_size)?;
        let policy = match self.policy_kind {
            x if x == liq_closeout_policy_kind_t::LIQ_CLOSEOUT_POLICY_STEPPED_BOOK_SWEEP as u32 => {
                CloseoutPolicy::SteppedBookSweep {
                    ordering: closeout_ordering_from_c(self.ordering)?,
                    target: closeout_target_from_c(self.target)?,
                }
            }
            x if x == liq_closeout_policy_kind_t::LIQ_CLOSEOUT_POLICY_FULL_FLATTEN as u32 => {
                CloseoutPolicy::FullFlatten
            }
            x if x == liq_closeout_policy_kind_t::LIQ_CLOSEOUT_POLICY_PRO_RATA_PORTFOLIO as u32 => {
                CloseoutPolicy::ProRataPortfolio {
                    target: closeout_target_from_c(self.target)?,
                    non_monotone_grid_steps: self.non_monotone_grid_steps,
                }
            }
            x if x
                == liq_closeout_policy_kind_t::LIQ_CLOSEOUT_POLICY_START_DUTCH_AUCTION as u32 =>
            {
                CloseoutPolicy::StartDutchAuction {
                    auction_id: self.auction_id,
                    reserve_price_ticks: self.reserve_price_ticks.into(),
                    duration_ns: self.duration_ns,
                }
            }
            x if x
                == liq_closeout_policy_kind_t::LIQ_CLOSEOUT_POLICY_TRANSFER_TO_BACKSTOP as u32 =>
            {
                CloseoutPolicy::TransferToBackstop {
                    backstop_pool_id: self.backstop_pool_id,
                }
            }
            _ => {
                return Err(FfiError::simple(
                    LIQ_STATUS_INVALID_ENUM,
                    "invalid liq_closeout_policy_kind_t discriminant",
                ));
            }
        };
        let max_levels = usize::try_from(self.max_levels)
            .map_err(|_| FfiError::from(LIQ_STATUS_ARITHMETIC_OVERFLOW))?;
        Ok(CloseoutConfig {
            policy,
            reference_mode: ref_price_mode_from_c(self.reference_mode)?,
            max_slippage_num: self.max_slippage_num.into(),
            max_slippage_den: self.max_slippage_den.into(),
            max_levels,
            taker_fee_num: self.taker_fee_num.into(),
            taker_fee_den: self.taker_fee_den.into(),
            max_search_evals: self.max_search_evals,
            allow_non_monotone_fallback: check_bool(self.allow_non_monotone_fallback)?,
            tif: close_tif_from_c(self.tif)?,
        })
    }
}

/// **Phase 1 ONLY**: Emits global `CancelRestingOrders` intents for all `due_accounts` in
/// deterministic ascending `account_id` order and stores the deduplicated due-account queue.
///
/// Invalidates any previous pending result in `scratch` as soon as planning starts (even on failure).
/// `(out_due_accounts, due_cap, out_due_len)` may all be `(NULL, 0, NULL)` to omit copying the
/// due queue directly (retrievable later via [`crate::scratch::liq_scratch_copy_batch_queue`]).
///
/// # Safety
/// - `scratch`, `out_intents_len`, and `out_plan` must be valid, non-null, aligned pointers.
/// - Input and output slices must satisfy FFI alignment, bounds, and non-overlap invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_plan_batch(
    scratch: *mut liq_scratch_t,
    due_accounts: *const u64,
    due_accounts_len: usize,
    start_intent_id: u64,
    out_intents: *mut liq_intent_t,
    intents_cap: usize,
    out_intents_len: *mut usize,
    out_due_accounts: *mut u64,
    due_cap: usize,
    out_due_len: *mut usize,
    out_plan: *mut liq_batch_plan_t,
) -> liq_status_t {
    // SAFETY: Caller guarantees `scratch` is valid when non-null.
    unsafe {
        ffi_guard_ptr_mut(scratch, |s| {
            s.invalidate_pending();

            let out_intents_len_ref = write_ref(out_intents_len)?;
            let out_plan_ref = write_ref(out_plan)?;
            check_struct_size::<liq_batch_plan_t>(out_plan_ref.struct_size)?;

            let due_in = decode_slice(due_accounts, due_accounts_len)?;
            let out_intents_slice = decode_mut_slice(out_intents, intents_cap)?;

            let want_due = !out_due_len.is_null();
            if !want_due && (!out_due_accounts.is_null() || due_cap > 0) {
                return Err(FfiError::from(LIQ_STATUS_NULL_POINTER));
            }
            let out_due_slice = if want_due {
                decode_mut_slice(out_due_accounts, due_cap)?
            } else {
                &mut []
            };

            check_non_overlap(due_accounts, due_accounts_len, out_intents, intents_cap)?;
            check_non_overlap(due_accounts, due_accounts_len, out_due_accounts, due_cap)?;
            check_non_overlap(out_intents, intents_cap, out_due_accounts, due_cap)?;
            check_non_overlap(out_intents, intents_cap, out_intents_len, 1)?;
            check_non_overlap(out_intents, intents_cap, out_plan, 1)?;
            if want_due {
                check_non_overlap(out_due_accounts, due_cap, out_due_len, 1)?;
                check_non_overlap(out_due_accounts, due_cap, out_plan, 1)?;
            }

            let result_gen = s.next_generation()?;
            s.due_accounts_conv.clear();
            s.due_accounts_conv.extend_from_slice(due_in);

            let due_queue =
                plan_batch_with_scratch(&s.due_accounts_conv, start_intent_id, &mut s.inner)?;
            let needed_due = due_queue.len();
            let needed_intents = s.inner.intents_buf.len();

            let plan_c = liq_batch_plan_t {
                struct_size: core::mem::size_of::<liq_batch_plan_t>() as u32,
                _pad0: 0,
                result_gen,
                due_count: needed_due as u64,
                intents_count: needed_intents as u64,
            };
            s.pending = PendingPlan::Batch {
                result_gen,
                plan: plan_c,
            };

            *out_intents_len_ref = needed_intents;
            if want_due {
                let out_due_len_ref = write_ref(out_due_len)?;
                *out_due_len_ref = needed_due;
            }
            *out_plan_ref = plan_c;

            if needed_intents == 0 && needed_due == 0 {
                return Ok(());
            }
            if intents_cap < needed_intents || (want_due && due_cap < needed_due) {
                return Err(FfiError::from(LIQ_STATUS_BUFFER_TOO_SMALL));
            }

            for (dst, src) in out_intents_slice[..needed_intents]
                .iter_mut()
                .zip(s.inner.intents_buf.iter())
            {
                *dst = liq_intent_t::from_core(src);
            }
            if want_due {
                out_due_slice[..needed_due].copy_from_slice(&s.inner.due_accounts_buf);
            }
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn plan_closeout_impl(
    scratch: *mut liq_scratch_t,
    plan_id: u64,
    account_id: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    snapshot: *const liq_account_snapshot_t,
    has_previous_health: u8,
    previous_health: u32,
    phase_opt: Option<*const liq_phase_state_t>,
    positions: *const liq_position_snapshot_t,
    positions_len: usize,
    collateral_priorities: *const liq_collateral_priority_t,
    priorities_len: usize,
    config: *const liq_closeout_config_t,
    model: *const liq_linear_model_t,
    book: *const liq_book_snapshot_t,
    out_intents: *mut liq_intent_t,
    intents_cap: usize,
    out_intents_len: *mut usize,
    out_plan: *mut liq_closeout_plan_t,
) -> liq_status_t {
    // SAFETY: Caller guarantees `scratch` is valid when non-null.
    unsafe {
        ffi_guard_ptr_mut(scratch, |s| {
            s.invalidate_pending();

            let out_intents_len_ref = write_ref(out_intents_len)?;
            let out_plan_ref = write_ref(out_plan)?;
            check_struct_size::<liq_closeout_plan_t>(out_plan_ref.struct_size)?;

            let out_intents_slice = decode_mut_slice(out_intents, intents_cap)?;
            check_non_overlap(out_intents, intents_cap, out_intents_len, 1)?;
            check_non_overlap(out_intents, intents_cap, out_plan, 1)?;
            check_non_overlap(out_intents_len, 1, out_plan, 1)?;

            let snap = read_ref(snapshot)?.decode()?;
            let prev = if check_bool(has_previous_health)? {
                Some(account_health_from_c(previous_health)?)
            } else {
                None
            };
            let phase: Option<LiquidationPhase> = match phase_opt {
                Some(ptr) => Some(read_ref(ptr)?.decode()?),
                None => None,
            };
            let pos_slice = decode_slice(positions, positions_len)?;
            let prio_slice = decode_slice(collateral_priorities, priorities_len)?;
            let cfg = read_ref(config)?.decode()?;
            let model_ref = read_ref(model)?;

            s.load_book(book)?;

            let result_gen = s.next_generation()?;
            s.positions_conv.clear();
            for p in pos_slice {
                s.positions_conv.push(PositionSnapshot::from(p));
            }
            s.priorities_conv.clear();
            for pr in prio_slice {
                s.priorities_conv.push(pr.decode()?);
            }

            let view = crate::scratch::ScratchBookView::new(&s.book_instruments, &s.book_levels);
            let plan = match phase {
                Some(ph) => plan_closeout_for_phase_with_scratch(
                    plan_id,
                    account_id,
                    confirmed_seq,
                    open_orders_count,
                    &snap,
                    prev,
                    ph,
                    &s.positions_conv,
                    &s.priorities_conv,
                    &cfg,
                    &model_ref.inner,
                    &view,
                    &mut s.inner,
                )?,
                None => plan_closeout_with_scratch(
                    plan_id,
                    account_id,
                    confirmed_seq,
                    open_orders_count,
                    &snap,
                    prev,
                    &s.positions_conv,
                    &s.priorities_conv,
                    &cfg,
                    &model_ref.inner,
                    &view,
                    &mut s.inner,
                )?,
            };

            let plan_c = liq_scratch_t::closeout_plan_c(result_gen, plan);
            s.pending = PendingPlan::Closeout {
                result_gen,
                plan: plan_c,
            };

            let needed = s.inner.intents_buf.len();
            *out_intents_len_ref = needed;
            *out_plan_ref = plan_c;

            if needed == 0 {
                return Ok(());
            }
            if intents_cap < needed {
                return Err(FfiError::from(LIQ_STATUS_BUFFER_TOO_SMALL));
            }
            for (dst, src) in out_intents_slice[..needed]
                .iter_mut()
                .zip(s.inner.intents_buf.iter())
            {
                *dst = liq_intent_t::from_core(src);
            }
            Ok(())
        })
    }
}

/// Evaluates Stage 2 (collateral waterfall) and Stage 3 (position closeout) for one account
/// on its confirmed ledger snapshot (`phase = None`).
///
/// # Safety
/// All required pointers must be valid, non-null, aligned, and non-overlapping with outputs.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn liq_plan_closeout(
    scratch: *mut liq_scratch_t,
    plan_id: u64,
    account_id: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    snapshot: *const liq_account_snapshot_t,
    has_previous_health: u8,
    previous_health: u32,
    positions: *const liq_position_snapshot_t,
    positions_len: usize,
    collateral_priorities: *const liq_collateral_priority_t,
    priorities_len: usize,
    config: *const liq_closeout_config_t,
    model: *const liq_linear_model_t,
    book: *const liq_book_snapshot_t,
    out_intents: *mut liq_intent_t,
    intents_cap: usize,
    out_intents_len: *mut usize,
    out_plan: *mut liq_closeout_plan_t,
) -> liq_status_t {
    // SAFETY: Caller guarantees all FFI pointer preconditions.
    unsafe {
        plan_closeout_impl(
            scratch,
            plan_id,
            account_id,
            confirmed_seq,
            open_orders_count,
            snapshot,
            has_previous_health,
            previous_health,
            None,
            positions,
            positions_len,
            collateral_priorities,
            priorities_len,
            config,
            model,
            book,
            out_intents,
            intents_cap,
            out_intents_len,
            out_plan,
        )
    }
}

/// Phase-aware variant of [`liq_plan_closeout`] honoring [`liq_phase_state_t`].
///
/// # Safety
/// All required pointers must be valid, non-null, aligned, and non-overlapping with outputs.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn liq_plan_closeout_for_phase(
    scratch: *mut liq_scratch_t,
    plan_id: u64,
    account_id: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    snapshot: *const liq_account_snapshot_t,
    has_previous_health: u8,
    previous_health: u32,
    phase: *const liq_phase_state_t,
    positions: *const liq_position_snapshot_t,
    positions_len: usize,
    collateral_priorities: *const liq_collateral_priority_t,
    priorities_len: usize,
    config: *const liq_closeout_config_t,
    model: *const liq_linear_model_t,
    book: *const liq_book_snapshot_t,
    out_intents: *mut liq_intent_t,
    intents_cap: usize,
    out_intents_len: *mut usize,
    out_plan: *mut liq_closeout_plan_t,
) -> liq_status_t {
    // SAFETY: Caller guarantees all FFI pointer preconditions.
    unsafe {
        plan_closeout_impl(
            scratch,
            plan_id,
            account_id,
            confirmed_seq,
            open_orders_count,
            snapshot,
            has_previous_health,
            previous_health,
            Some(phase),
            positions,
            positions_len,
            collateral_priorities,
            priorities_len,
            config,
            model,
            book,
            out_intents,
            intents_cap,
            out_intents_len,
            out_plan,
        )
    }
}

/// Plans Stage-2 multi-asset spot collateral waterfall sales using `scratch`.
///
/// # Safety
/// All required pointers must be valid, non-null, aligned, and non-overlapping with outputs.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn liq_plan_collateral_waterfall(
    scratch: *mut liq_scratch_t,
    account_id: u64,
    priorities: *const liq_collateral_priority_t,
    priorities_len: usize,
    book: *const liq_book_snapshot_t,
    initial_mm_shortfall: liq_i128_t,
    initial_cash_shortfall: liq_i128_t,
    max_levels: usize,
    taker_fee_num: liq_i128_t,
    taker_fee_den: liq_i128_t,
    start_intent_id: u64,
    out_intents: *mut liq_intent_t,
    intents_cap: usize,
    out_intents_len: *mut usize,
    out_summary: *mut liq_waterfall_summary_t,
) -> liq_status_t {
    // SAFETY: Caller guarantees `scratch` is valid when non-null.
    unsafe {
        ffi_guard_ptr_mut(scratch, |s| {
            s.invalidate_pending();

            let out_intents_len_ref = write_ref(out_intents_len)?;
            let out_summary_ref = write_ref(out_summary)?;
            check_struct_size::<liq_waterfall_summary_t>(out_summary_ref.struct_size)?;

            let out_intents_slice = decode_mut_slice(out_intents, intents_cap)?;
            check_non_overlap(out_intents, intents_cap, out_intents_len, 1)?;
            check_non_overlap(out_intents, intents_cap, out_summary, 1)?;
            check_non_overlap(out_intents_len, 1, out_summary, 1)?;

            let prio_slice = decode_slice(priorities, priorities_len)?;
            s.load_book(book)?;

            let result_gen = s.next_generation()?;
            s.priorities_conv.clear();
            for pr in prio_slice {
                s.priorities_conv.push(pr.decode()?);
            }
            s.inner.intents_buf.clear();

            let mut next_intent_id = start_intent_id;
            let view = crate::scratch::ScratchBookView::new(&s.book_instruments, &s.book_levels);
            let summary = plan_collateral_waterfall(
                account_id,
                &s.priorities_conv,
                &view,
                initial_mm_shortfall.into(),
                initial_cash_shortfall.into(),
                max_levels,
                taker_fee_num.into(),
                taker_fee_den.into(),
                &mut next_intent_id,
                &mut s.inner.intents_buf,
            )?;

            let summary_c = liq_scratch_t::waterfall_summary_c(result_gen, summary, next_intent_id);
            s.pending = PendingPlan::CollateralWaterfall {
                result_gen,
                summary: summary_c,
            };

            let needed = s.inner.intents_buf.len();
            *out_intents_len_ref = needed;
            *out_summary_ref = summary_c;

            if needed == 0 {
                return Ok(());
            }
            if intents_cap < needed {
                return Err(FfiError::from(LIQ_STATUS_BUFFER_TOO_SMALL));
            }
            for (dst, src) in out_intents_slice[..needed]
                .iter_mut()
                .zip(s.inner.intents_buf.iter())
            {
                *dst = liq_intent_t::from_core(src);
            }
            Ok(())
        })
    }
}
