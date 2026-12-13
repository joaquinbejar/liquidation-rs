//! Insurance fund handle, residual decision, Dutch auction, penalty split,
//! socialized loss, and 4-stage CCP default waterfall FFI bindings.

use liquidation_backstop::auction::{
    DutchAuctionConfig, PenaltySplit, PenaltySplitConfig, cancel_auction_intent,
    dutch_auction_clearing_price, dutch_auction_discount_bps, settle_auction_bid,
    split_liquidation_penalty,
};
use liquidation_backstop::default_waterfall::{
    ProfitableAccount, SocializedResidualPolicy, SurvivorDfMember, evaluate_ccp_waterfall,
    plan_socialized_loss,
};
use liquidation_backstop::insurance::{
    DefaultWaterfallPolicy, InsuranceFund, InsuranceFundConfig, ResidualDecision, decide_residual,
};
use liquidation_core::types::TimestampNs;

use crate::error::{FfiError, LIQ_STATUS_BUFFER_TOO_SMALL, LIQ_STATUS_INVALID_ENUM, liq_status_t};
use crate::guard::{
    Poisonable, check_bool, check_mut_slice_ptr, check_non_overlap, check_out_ptr,
    check_sized_out_ptr, check_struct_size, decode_mut_slice, decode_slice, ffi_guard,
    ffi_guard_ptr_mut, ffi_guard_ptr_read, read_ref, write_sized_uninit, write_uninit,
};
use crate::intent::liq_intent_t;
use crate::scratch::{
    PendingPlan, liq_ccp_waterfall_result_t, liq_scratch_t, liq_socialized_loss_summary_t,
    liq_survivor_debit_t,
};
use crate::types::{
    account_health_from_c, auction_cancel_reason_from_c, insurance_inflow_source_from_c,
    liq_i128_t, liq_insurance_draw_t, liq_u128_t,
};

/// Configuration for [`liq_insurance_fund_t`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_insurance_fund_config_t {
    /// Must equal `sizeof(liq_insurance_fund_config_t)`.
    pub struct_size: u32,
    /// `1` to enable penalty/residual inflows; `0` for Xynthex v1 default (no inflows).
    pub allow_penalty_inflows: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 3],
}

impl liq_insurance_fund_config_t {
    #[inline]
    pub(crate) fn decode(&self) -> Result<InsuranceFundConfig, FfiError> {
        check_struct_size::<liq_insurance_fund_config_t>(self.struct_size)?;
        Ok(InsuranceFundConfig {
            allow_penalty_inflows: check_bool(self.allow_penalty_inflows)?,
        })
    }
}

/// Venue residual waterfall policy discriminator.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_waterfall_policy_t {
    /// Exact Xynthex ADR 0014 §4 step 5 policy.
    LIQ_WATERFALL_POLICY_XYNTHEX_ADR0014 = 0,
    /// Generic CEX/DeFi waterfall: draw immediately before ADL.
    LIQ_WATERFALL_POLICY_DRAW_FIRST = 1,
}

/// Discriminator for [`liq_residual_decision_t`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_residual_decision_kind_t {
    /// Account returned to `Healthy`; release any earmark.
    LIQ_RESIDUAL_RECOVERED = 0,
    /// Leave open without drawing insurance or running ADL.
    LIQ_RESIDUAL_OPEN_NO_DRAW = 1,
    /// Draw `amount` directly from the fund.
    LIQ_RESIDUAL_DRAW = 2,
    /// Run ADL to shift deficit `amount` (`y`), followed by insurance settlement.
    LIQ_RESIDUAL_RUN_ADL = 3,
}

/// Pure output decision produced by [`liq_decide_residual`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_residual_decision_t {
    /// Must equal `sizeof(liq_residual_decision_t)`.
    pub struct_size: u32,
    /// Decision discriminator (`liq_residual_decision_kind_t`).
    pub kind: u32,
    /// `1` if sellable collateral postpones immediate draw to earmark (`LIQ_RESIDUAL_RUN_ADL`).
    pub postpone_draw_if_sellable: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 7],
    /// Draw amount (`LIQ_RESIDUAL_DRAW`) or ADL target `y` (`LIQ_RESIDUAL_RUN_ADL`).
    pub amount: liq_i128_t,
    /// Confirmed draw amount budgeted after ADL closes (`LIQ_RESIDUAL_RUN_ADL`).
    pub insurance_draw_after_adl: liq_i128_t,
}

impl liq_residual_decision_t {
    fn from_core(d: ResidualDecision) -> Self {
        let mut out = Self {
            struct_size: core::mem::size_of::<Self>() as u32,
            ..Self::default()
        };
        match d {
            ResidualDecision::Recovered => {
                out.kind = liq_residual_decision_kind_t::LIQ_RESIDUAL_RECOVERED as u32;
            }
            ResidualDecision::OpenNoDraw => {
                out.kind = liq_residual_decision_kind_t::LIQ_RESIDUAL_OPEN_NO_DRAW as u32;
            }
            ResidualDecision::Draw { amount } => {
                out.kind = liq_residual_decision_kind_t::LIQ_RESIDUAL_DRAW as u32;
                out.amount = amount.into();
            }
            ResidualDecision::RunAdl {
                y,
                postpone_draw_if_sellable,
                insurance_draw_after_adl,
            } => {
                out.kind = liq_residual_decision_kind_t::LIQ_RESIDUAL_RUN_ADL as u32;
                out.amount = y.into();
                out.postpone_draw_if_sellable = u8::from(postpone_draw_if_sellable);
                out.insurance_draw_after_adl = insurance_draw_after_adl.into();
            }
        }
        out
    }
}

/// Stateless configuration for a deterministic Dutch liquidation auction.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_dutch_auction_config_t {
    /// Must equal `sizeof(liq_dutch_auction_config_t)`.
    pub struct_size: u32,
    /// Initial discount (or short buy-in premium) in basis points at `start_ts_ns`.
    pub start_discount_bps: u32,
    /// Maximum discount (or short buy-in premium) in basis points at `start_ts_ns + duration_ns`.
    pub max_discount_bps: u32,
    /// `1` when selling long exposure (price decays); `0` when buying short (price climbs).
    pub is_sell: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 3],
    /// Unique auction identifier.
    pub auction_id: u64,
    /// Liquidated account identifier.
    pub account: u64,
    /// Auction start timestamp in nanoseconds.
    pub start_ts_ns: u64,
    /// Auction duration in nanoseconds (`> 0`).
    pub duration_ns: u64,
    /// Instrument tick size (`>= 1`).
    pub tick_size: liq_u128_t,
}

impl liq_dutch_auction_config_t {
    #[inline]
    pub(crate) fn decode(&self) -> Result<DutchAuctionConfig, FfiError> {
        check_struct_size::<liq_dutch_auction_config_t>(self.struct_size)?;
        Ok(DutchAuctionConfig {
            auction_id: self.auction_id,
            account: self.account,
            start_ts: TimestampNs(self.start_ts_ns),
            duration_ns: self.duration_ns,
            start_discount_bps: self.start_discount_bps,
            max_discount_bps: self.max_discount_bps,
            tick_size: self.tick_size.into(),
            is_sell: check_bool(self.is_sell)?,
        })
    }
}

/// Basis-point split policy for liquidation penalties (`sum == 10_000`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_penalty_split_config_t {
    /// Must equal `sizeof(liq_penalty_split_config_t)`.
    pub struct_size: u32,
    /// Share paid to liquidator/filler in bps.
    pub liquidator_bps: u32,
    /// Share routed to insurance fund in bps (when enabled).
    pub insurance_bps: u32,
    /// Share routed to venue/treasury in bps.
    pub venue_bps: u32,
    /// `1` if insurance fund accepts penalty inflows; `0` otherwise.
    pub insurance_inflows_enabled: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 3],
}

impl liq_penalty_split_config_t {
    #[inline]
    pub(crate) fn decode(&self) -> Result<PenaltySplitConfig, FfiError> {
        check_struct_size::<liq_penalty_split_config_t>(self.struct_size)?;
        Ok(PenaltySplitConfig {
            liquidator_bps: self.liquidator_bps,
            insurance_bps: self.insurance_bps,
            venue_bps: self.venue_bps,
            insurance_inflows_enabled: check_bool(self.insurance_inflows_enabled)?,
        })
    }
}

/// Exact conserved allocation of a liquidation penalty in quanta.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_penalty_split_t {
    /// Must equal `sizeof(liq_penalty_split_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Input penalty amount in quanta.
    pub total_penalty_quanta: liq_u128_t,
    /// Quanta allocated to the liquidator.
    pub liquidator_quanta: liq_u128_t,
    /// Quanta allocated to the insurance fund.
    pub insurance_quanta: liq_u128_t,
    /// Quanta allocated to the venue.
    pub venue_quanta: liq_u128_t,
}

impl liq_penalty_split_t {
    #[inline]
    fn from_core(s: PenaltySplit) -> Self {
        Self {
            struct_size: core::mem::size_of::<Self>() as u32,
            _pad0: 0,
            total_penalty_quanta: s.total_penalty_quanta.into(),
            liquidator_quanta: s.liquidator_quanta.into(),
            insurance_quanta: s.insurance_quanta.into(),
            venue_quanta: s.venue_quanta.into(),
        }
    }
}

/// Residual policy for rounding quanta leftover after floored [`liq_plan_socialized_loss`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_socialized_residual_policy_t {
    /// Remainder stays explicitly uncovered (`remaining_uncovered > 0`).
    LIQ_SOCIALIZED_REMAIN_UNCOVERED = 0,
    /// CCP absorbs floored rounding residual (`ccp_absorbed == rounding_residual`).
    LIQ_SOCIALIZED_CCP_ABSORBS = 1,
}

/// Profitable account eligible to absorb a floored socialized loss haircut.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_profitable_account_t {
    /// Account identifier.
    pub account_id: u64,
    /// Positive realized/unrealized profit balance in quote quanta.
    pub profit_quanta: liq_i128_t,
}

impl From<&liq_profitable_account_t> for ProfitableAccount {
    #[inline]
    fn from(c: &liq_profitable_account_t) -> Self {
        Self {
            account_id: c.account_id,
            profit_quanta: c.profit_quanta.into(),
        }
    }
}

/// Clearing member contribution available in `SurvivorsDfProRata`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_survivor_df_member_t {
    /// Clearing member account identifier.
    pub account_id: u64,
    /// Default-fund contribution balance in quote quanta.
    pub contribution_quanta: liq_i128_t,
}

impl From<&liq_survivor_df_member_t> for SurvivorDfMember {
    #[inline]
    fn from(c: &liq_survivor_df_member_t) -> Self {
        Self {
            account_id: c.account_id,
            contribution_quanta: c.contribution_quanta.into(),
        }
    }
}

/// Opaque mutable handle owning an [`InsuranceFund`] and panic-poisoning flag.
pub struct liq_insurance_fund_t {
    pub(crate) inner: InsuranceFund,
    pub(crate) poisoned: bool,
}

impl Poisonable for liq_insurance_fund_t {
    #[inline]
    fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    #[inline]
    fn set_poisoned(&mut self) {
        self.poisoned = true;
    }
}

/// Creates a new [`liq_insurance_fund_t`] with `initial_balance >= 0`, optional `config` (`NULL` for default),
/// preallocated `capacity` for concurrent earmarks, and immutable `hash_seed`.
///
/// # Safety
/// - `out_fund` must be a valid, non-null, aligned writable pointer.
/// - If non-null, `config` must point to a valid [`liq_insurance_fund_config_t`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_create(
    initial_balance: liq_i128_t,
    config: *const liq_insurance_fund_config_t,
    capacity: usize,
    hash_seed: u64,
    out_fund: *mut *mut liq_insurance_fund_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(config, 1, out_fund, 1)?;
        let cfg = if config.is_null() {
            InsuranceFundConfig::default()
        } else {
            // SAFETY: Non-overlapping verified above; caller guarantees valid pointer when non-null.
            unsafe { read_ref(config)? }.decode()?
        };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_fund)? };
        let inner = InsuranceFund::with_config_capacity_and_seed(
            initial_balance.into(),
            cfg,
            capacity,
            hash_seed,
        )?;
        out_slot.write(Box::into_raw(Box::new(liq_insurance_fund_t {
            inner,
            poisoned: false,
        })));
        Ok(())
    })
}

/// Destroys a [`liq_insurance_fund_t`] (NULL-safe, panic-safe).
///
/// # Safety
/// `fund` must be `NULL` or a live exclusive pointer returned by [`liq_insurance_fund_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_destroy(fund: *mut liq_insurance_fund_t) {
    if fund.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Non-null exclusive pointer owned by caller on destroy.
        unsafe { drop(Box::from_raw(fund)) };
    }));
}

/// Reports whether `fund` has been poisoned by an earlier internal panic.
///
/// # Safety
/// `fund` and `out_poisoned` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_is_poisoned(
    fund: *const liq_insurance_fund_t,
    out_poisoned: *mut u8,
) -> liq_status_t {
    ffi_guard(|| {
        // SAFETY: Caller guarantees valid pointer.
        let f = unsafe { read_ref(fund)? };
        // SAFETY: Caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_poisoned)? };
        out_slot.write(u8::from(f.poisoned));
        Ok(())
    })
}

/// Reads the total settled balance from `fund`.
///
/// # Safety
/// `fund` and `out_balance` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_balance(
    fund: *const liq_insurance_fund_t,
    out_balance: *mut liq_i128_t,
) -> liq_status_t {
    let body = |f: &liq_insurance_fund_t| -> Result<(), FfiError> {
        // SAFETY: Caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_balance)? };
        out_slot.write(f.inner.balance().into());
        Ok(())
    };
    // SAFETY: Caller guarantees `fund` is valid when non-null.
    unsafe { ffi_guard_ptr_read(fund, body) }
}

/// Reads the deterministic earmark table `hash_seed` from `fund`.
///
/// # Safety
/// `fund` and `out_seed` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_hash_seed(
    fund: *const liq_insurance_fund_t,
    out_seed: *mut u64,
) -> liq_status_t {
    let body = |f: &liq_insurance_fund_t| -> Result<(), FfiError> {
        // SAFETY: Caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_seed)? };
        out_slot.write(f.inner.hash_seed());
        Ok(())
    };
    // SAFETY: Caller guarantees `fund` is valid when non-null.
    unsafe { ffi_guard_ptr_read(fund, body) }
}

/// Reads the active earmark held for `account` (`0` if none).
///
/// # Safety
/// `fund` and `out_earmark` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_earmark_of(
    fund: *const liq_insurance_fund_t,
    account: u64,
    out_earmark: *mut liq_i128_t,
) -> liq_status_t {
    let body = |f: &liq_insurance_fund_t| -> Result<(), FfiError> {
        // SAFETY: Caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_earmark)? };
        out_slot.write(f.inner.earmark_of(account).into());
        Ok(())
    };
    // SAFETY: Caller guarantees `fund` is valid when non-null.
    unsafe { ffi_guard_ptr_read(fund, body) }
}

/// Reads the free balance available to `account`.
///
/// # Safety
/// `fund` and `out_free` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_free_balance_for(
    fund: *const liq_insurance_fund_t,
    account: u64,
    out_free: *mut liq_i128_t,
) -> liq_status_t {
    let body = |f: &liq_insurance_fund_t| -> Result<(), FfiError> {
        // SAFETY: Caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_free)? };
        out_slot.write(f.inner.free_balance_for(account).into());
        Ok(())
    };
    // SAFETY: Caller guarantees `fund` is valid when non-null.
    unsafe { ffi_guard_ptr_read(fund, body) }
}

/// Sets or updates `account`'s earmark (capped by `free_balance_for(account)`), emitting 1 intent.
///
/// Output pointers are validated before mutating fund state.
///
/// # Safety
/// `fund`, `out_intent`, and `out_has_intent` must be valid, non-null, aligned pointers,
/// with `out_intent` and `out_has_intent` non-overlapping.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_set_earmark(
    fund: *mut liq_insurance_fund_t,
    account: u64,
    amount: liq_i128_t,
    intent_id: u64,
    out_intent: *mut liq_intent_t,
    out_has_intent: *mut u8,
) -> liq_status_t {
    let body = |f: &mut liq_insurance_fund_t| -> Result<(), FfiError> {
        check_non_overlap(out_intent, 1, out_has_intent, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let intent_slot = unsafe { write_uninit(out_intent)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let has_slot = unsafe { write_uninit(out_has_intent)? };

        let intent = f.inner.set_earmark(account, amount.into(), intent_id)?;
        intent_slot.write(liq_intent_t::from_core(&intent));
        has_slot.write(1);
        Ok(())
    };
    // SAFETY: Caller guarantees `fund` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(fund, body) }
}

/// Releases any active earmark belonging to `account`, emitting at most 1 intent.
///
/// # Safety
/// `fund`, `out_intent`, and `out_has_intent` must be valid, non-null, aligned pointers,
/// with `out_intent` and `out_has_intent` non-overlapping.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_release_earmark(
    fund: *mut liq_insurance_fund_t,
    account: u64,
    intent_id: u64,
    out_intent: *mut liq_intent_t,
    out_has_intent: *mut u8,
) -> liq_status_t {
    let body = |f: &mut liq_insurance_fund_t| -> Result<(), FfiError> {
        check_non_overlap(out_intent, 1, out_has_intent, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let intent_slot = unsafe { write_uninit(out_intent)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let has_slot = unsafe { write_uninit(out_has_intent)? };

        match f.inner.release_earmark(account, intent_id) {
            Some(intent) => {
                intent_slot.write(liq_intent_t::from_core(&intent));
                has_slot.write(1);
            }
            None => {
                intent_slot.write(liq_intent_t::zeroed());
                has_slot.write(0);
            }
        }
        Ok(())
    };
    // SAFETY: Caller guarantees `fund` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(fund, body) }
}

/// Executes an insurance draw for `account` against `free_balance_for(account)`, emitting at most 1 intent.
///
/// # Safety
/// `fund`, `out_draw`, `out_intent`, and `out_has_intent` must be valid, non-null, aligned,
/// pairwise non-overlapping pointers with `out_draw->struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_apply_draw(
    fund: *mut liq_insurance_fund_t,
    account: u64,
    shortfall: liq_i128_t,
    intent_id: u64,
    out_draw: *mut liq_insurance_draw_t,
    out_intent: *mut liq_intent_t,
    out_has_intent: *mut u8,
) -> liq_status_t {
    let body = |f: &mut liq_insurance_fund_t| -> Result<(), FfiError> {
        check_non_overlap(out_draw, 1, out_intent, 1)?;
        check_non_overlap(out_draw, 1, out_has_intent, 1)?;
        check_non_overlap(out_intent, 1, out_has_intent, 1)?;

        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let draw_slot = unsafe { write_sized_uninit(out_draw)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let intent_slot = unsafe { write_uninit(out_intent)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let has_slot = unsafe { write_uninit(out_has_intent)? };

        let (draw, maybe_intent) = f.inner.apply_draw(account, shortfall.into(), intent_id);
        draw_slot.write(liq_insurance_draw_t::from_core(draw));
        match maybe_intent {
            Some(intent) => {
                intent_slot.write(liq_intent_t::from_core(&intent));
                has_slot.write(1);
            }
            None => {
                intent_slot.write(liq_intent_t::zeroed());
                has_slot.write(0);
            }
        }
        Ok(())
    };
    // SAFETY: Caller guarantees `fund` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(fund, body) }
}

/// Applies an optional inflow into `fund` if `allow_penalty_inflows` is enabled, emitting at most 1 intent.
///
/// # Safety
/// `fund`, `out_intent`, and `out_has_intent` must be valid, non-null, aligned, non-overlapping pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_insurance_fund_credit_inflow(
    fund: *mut liq_insurance_fund_t,
    account: u64,
    amount: liq_i128_t,
    source: u32,
    intent_id: u64,
    out_intent: *mut liq_intent_t,
    out_has_intent: *mut u8,
) -> liq_status_t {
    let body = |f: &mut liq_insurance_fund_t| -> Result<(), FfiError> {
        check_non_overlap(out_intent, 1, out_has_intent, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let intent_slot = unsafe { write_uninit(out_intent)? };
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slots.
        let has_slot = unsafe { write_uninit(out_has_intent)? };
        let src = insurance_inflow_source_from_c(source)?;

        match f
            .inner
            .credit_inflow(account, amount.into(), src, intent_id)?
        {
            Some(intent) => {
                intent_slot.write(liq_intent_t::from_core(&intent));
                has_slot.write(1);
            }
            None => {
                intent_slot.write(liq_intent_t::zeroed());
                has_slot.write(0);
            }
        }
        Ok(())
    };
    // SAFETY: Caller guarantees `fund` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(fund, body) }
}

/// Pure residual decision evaluated strictly from confirmed post-closeout state.
///
/// # Safety
/// `out_decision` must be a valid, non-null, aligned writable pointer with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_decide_residual(
    health: u32,
    shortfall_x: liq_i128_t,
    free_insurance: liq_i128_t,
    has_positions: u8,
    has_sellable_collateral: u8,
    policy: u32,
    out_decision: *mut liq_residual_decision_t,
) -> liq_status_t {
    ffi_guard(|| {
        // SAFETY: Caller guarantees valid writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_decision)? };

        let h = account_health_from_c(health)?;
        let pos = check_bool(has_positions)?;
        let sellable = check_bool(has_sellable_collateral)?;
        let pol = match policy {
            x if x == liq_waterfall_policy_t::LIQ_WATERFALL_POLICY_XYNTHEX_ADR0014 as u32 => {
                DefaultWaterfallPolicy::XynthexAdr0014
            }
            x if x == liq_waterfall_policy_t::LIQ_WATERFALL_POLICY_DRAW_FIRST as u32 => {
                DefaultWaterfallPolicy::DrawFirst
            }
            _ => {
                return Err(FfiError::simple(
                    LIQ_STATUS_INVALID_ENUM,
                    "invalid liq_waterfall_policy_t discriminant",
                ));
            }
        };

        let dec = decide_residual(
            h,
            shortfall_x.into(),
            free_insurance.into(),
            pos,
            sellable,
            pol,
        );
        out_slot.write(liq_residual_decision_t::from_core(dec));
        Ok(())
    })
}

/// Computes the Dutch auction discount/premium in basis points at `now_ts_ns`.
///
/// # Safety
/// `config` and `out_bps` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_dutch_auction_discount_bps(
    config: *const liq_dutch_auction_config_t,
    now_ts_ns: u64,
    out_bps: *mut u32,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(config, 1, out_bps, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let cfg = unsafe { read_ref(config)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_bps)? };
        out_slot.write(dutch_auction_discount_bps(&cfg, TimestampNs(now_ts_ns))?);
        Ok(())
    })
}

/// Computes the tick-aligned Dutch auction clearing price at `now_ts_ns`.
///
/// # Safety
/// `config` and `out_price_ticks` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_dutch_auction_clearing_price(
    config: *const liq_dutch_auction_config_t,
    mark_price_ticks: liq_u128_t,
    now_ts_ns: u64,
    out_price_ticks: *mut liq_u128_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(config, 1, out_price_ticks, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let cfg = unsafe { read_ref(config)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_price_ticks)? };
        out_slot.write(
            dutch_auction_clearing_price(&cfg, mark_price_ticks.into(), TimestampNs(now_ts_ns))?
                .into(),
        );
        Ok(())
    })
}

/// Builds a `LIQ_INTENT_SETTLE_AUCTION` intent at the deterministic clearing price for `now_ts_ns`.
///
/// # Safety
/// `config` and `out_intent` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_settle_auction_bid(
    config: *const liq_dutch_auction_config_t,
    intent_id: u64,
    bidder_account: u64,
    mark_price_ticks: liq_u128_t,
    now_ts_ns: u64,
    out_intent: *mut liq_intent_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(config, 1, out_intent, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let cfg = unsafe { read_ref(config)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_intent)? };
        let intent = settle_auction_bid(
            &cfg,
            intent_id,
            bidder_account,
            mark_price_ticks.into(),
            TimestampNs(now_ts_ns),
        )?;
        out_slot.write(liq_intent_t::from_core(&intent));
        Ok(())
    })
}

/// Builds a `LIQ_INTENT_CANCEL_AUCTION` intent for `config`.
///
/// # Safety
/// `config` and `out_intent` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_cancel_auction_intent(
    config: *const liq_dutch_auction_config_t,
    intent_id: u64,
    reason: u32,
    out_intent: *mut liq_intent_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(config, 1, out_intent, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let cfg = unsafe { read_ref(config)? }.decode()?;
        let cancel_reason = auction_cancel_reason_from_c(reason)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_intent)? };
        let intent = cancel_auction_intent(&cfg, intent_id, cancel_reason)?;
        out_slot.write(liq_intent_t::from_core(&intent));
        Ok(())
    })
}

/// Splits `total_penalty_quanta` across liquidator, insurance fund, and venue.
///
/// # Safety
/// `config` and `out_split` must be valid, non-null, aligned pointers with `struct_size` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_split_liquidation_penalty(
    total_penalty_quanta: liq_u128_t,
    config: *const liq_penalty_split_config_t,
    out_split: *mut liq_penalty_split_t,
) -> liq_status_t {
    ffi_guard(|| {
        check_non_overlap(config, 1, out_split, 1)?;
        // SAFETY: Non-overlapping verified above; caller guarantees valid pointers.
        let cfg = unsafe { read_ref(config)? }.decode()?;
        // SAFETY: Non-overlapping verified above; caller guarantees writable slot with `struct_size` set.
        let out_slot = unsafe { write_sized_uninit(out_split)? };
        let split = split_liquidation_penalty(total_penalty_quanta.into(), &cfg)?;
        out_slot.write(liq_penalty_split_t::from_core(split));
        Ok(())
    })
}

/// Computes floored proportional haircuts across `winners` sorted deterministically by `account_id`
/// ascending, storing the emitted intents in `scratch`.
///
/// # Safety
/// All required pointers must be valid, non-null, aligned, and non-overlapping with outputs.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn liq_plan_socialized_loss(
    scratch: *mut liq_scratch_t,
    y_deficit: liq_i128_t,
    winners: *const liq_profitable_account_t,
    winners_len: usize,
    residual_policy: u32,
    start_intent_id: u64,
    out_intents: *mut liq_intent_t,
    intents_cap: usize,
    out_intents_len: *mut usize,
    out_summary: *mut liq_socialized_loss_summary_t,
) -> liq_status_t {
    let body = |s: &mut liq_scratch_t| -> Result<(), FfiError> {
        s.invalidate_pending();

        check_out_ptr(out_intents_len)?;
        // SAFETY: Caller guarantees `out_summary->struct_size` is initialized at offset 0.
        unsafe { check_sized_out_ptr(out_summary)? };
        check_mut_slice_ptr(out_intents, intents_cap)?;

        check_non_overlap(out_intents, intents_cap, out_intents_len, 1)?;
        check_non_overlap(out_intents, intents_cap, out_summary, 1)?;
        check_non_overlap(out_intents_len, 1, out_summary, 1)?;
        check_non_overlap(winners, winners_len, out_intents, intents_cap)?;
        check_non_overlap(winners, winners_len, out_intents_len, 1)?;
        check_non_overlap(winners, winners_len, out_summary, 1)?;

        // SAFETY: Non-overlapping verified above; `decode_slice` checks bounds and alignment.
        let winners_slice = unsafe { decode_slice(winners, winners_len)? };
        let policy_rust = match residual_policy {
            x if x == liq_socialized_residual_policy_t::LIQ_SOCIALIZED_REMAIN_UNCOVERED as u32 => {
                SocializedResidualPolicy::RemainUncovered
            }
            x if x == liq_socialized_residual_policy_t::LIQ_SOCIALIZED_CCP_ABSORBS as u32 => {
                SocializedResidualPolicy::CcpAbsorbs
            }
            _ => {
                return Err(FfiError::simple(
                    LIQ_STATUS_INVALID_ENUM,
                    "invalid liq_socialized_residual_policy_t discriminant",
                ));
            }
        };

        let result_gen = s.next_generation()?;
        s.winners_conv.clear();
        for w in winners_slice {
            s.winners_conv.push(ProfitableAccount::from(w));
        }
        s.inner.intents_buf.clear();

        let mut next_intent_id = start_intent_id;
        let summary = plan_socialized_loss(
            y_deficit.into(),
            &s.winners_conv,
            policy_rust,
            &mut next_intent_id,
            &mut s.winners_scratch,
            &mut s.inner.intents_buf,
        )?;

        let summary_c = liq_scratch_t::socialized_summary_c(result_gen, summary, next_intent_id);
        s.pending = PendingPlan::SocializedLoss {
            result_gen,
            summary: summary_c,
        };

        let needed = s.inner.intents_buf.len();
        // SAFETY: Validated non-null, aligned, and non-overlapping above.
        unsafe { write_uninit(out_intents_len)? }.write(needed);
        // SAFETY: Validated non-null, aligned, `struct_size`-checked, and non-overlapping above.
        unsafe { write_uninit(out_summary)? }.write(summary_c);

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

/// Evaluates `[DefaulterIm, DefaulterDf, CcpSitg, SurvivorsDfProRata]` with floored survivor
/// allocation, storing survivor debits in `scratch`.
///
/// # Safety
/// All required pointers must be valid, non-null, aligned, and non-overlapping with outputs.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn liq_evaluate_ccp_waterfall(
    scratch: *mut liq_scratch_t,
    deficit: liq_i128_t,
    defaulter_im: liq_i128_t,
    defaulter_df: liq_i128_t,
    ccp_sitg: liq_i128_t,
    survivors: *const liq_survivor_df_member_t,
    survivors_len: usize,
    out_debits: *mut liq_survivor_debit_t,
    debits_cap: usize,
    out_debits_len: *mut usize,
    out_result: *mut liq_ccp_waterfall_result_t,
) -> liq_status_t {
    let body = |s: &mut liq_scratch_t| -> Result<(), FfiError> {
        s.invalidate_pending();

        check_out_ptr(out_debits_len)?;
        // SAFETY: Caller guarantees `out_result->struct_size` is initialized at offset 0.
        unsafe { check_sized_out_ptr(out_result)? };
        check_mut_slice_ptr(out_debits, debits_cap)?;

        check_non_overlap(out_debits, debits_cap, out_debits_len, 1)?;
        check_non_overlap(out_debits, debits_cap, out_result, 1)?;
        check_non_overlap(out_debits_len, 1, out_result, 1)?;
        check_non_overlap(survivors, survivors_len, out_debits, debits_cap)?;
        check_non_overlap(survivors, survivors_len, out_debits_len, 1)?;
        check_non_overlap(survivors, survivors_len, out_result, 1)?;

        // SAFETY: Non-overlapping verified above; `decode_slice` checks bounds and alignment.
        let surv_slice = unsafe { decode_slice(survivors, survivors_len)? };

        let result_gen = s.next_generation()?;
        s.survivors_conv.clear();
        for m in surv_slice {
            s.survivors_conv.push(SurvivorDfMember::from(m));
        }

        let res = evaluate_ccp_waterfall(
            deficit.into(),
            defaulter_im.into(),
            defaulter_df.into(),
            ccp_sitg.into(),
            &s.survivors_conv,
            &mut s.survivors_scratch,
            &mut s.ccp_debits_buf,
        )?;

        s.ccp_debits_gen = Some(result_gen);
        let needed = s.ccp_debits_buf.len();
        let res_c = liq_scratch_t::ccp_result_c(result_gen, res, needed);

        // SAFETY: Validated non-null, aligned, and non-overlapping above.
        unsafe { write_uninit(out_debits_len)? }.write(needed);
        // SAFETY: Validated non-null, aligned, `struct_size`-checked, and non-overlapping above.
        unsafe { write_uninit(out_result)? }.write(res_c);

        if needed == 0 {
            return Ok(());
        }
        if debits_cap < needed {
            return Err(FfiError::from(LIQ_STATUS_BUFFER_TOO_SMALL));
        }
        // SAFETY: Validated non-null, aligned, byte-bounded, and non-overlapping above.
        let out_debits_slice = unsafe { decode_mut_slice(out_debits, debits_cap)? };
        for (dst, &(account_id, debit_quanta)) in out_debits_slice[..needed]
            .iter_mut()
            .zip(s.ccp_debits_buf.iter())
        {
            dst.write(liq_survivor_debit_t {
                account_id,
                debit_quanta: debit_quanta.into(),
            });
        }
        Ok(())
    };
    // SAFETY: Caller guarantees `scratch` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(scratch, body) }
}
