//! Reusable opaque scratch workspace, converted book-liquidity view, and generation-checked
//! pending-result retrieval (`liq_scratch_copy_intents`, `liq_scratch_copy_batch_queue`).

use core::mem::MaybeUninit;
use core::ops::Range;

use liquidation_backstop::default_waterfall::{
    CcpWaterfallResult, ProfitableAccount, SocializedLossSummary, SurvivorDfMember,
};
use liquidation_core::adl::{AdlInstrumentInput, AdlPlan, CounterpartyCandidate};
use liquidation_core::closeout::CloseoutPlan;
use liquidation_core::scratch::LiquidationScratch;
use liquidation_core::traits::{BookLiquidityView, LiquidityLevel};
use liquidation_core::types::PositionSnapshot;
use liquidation_core::waterfall::{CollateralPriority, WaterfallSummary};

use crate::error::{
    FfiError, LIQ_STATUS_ARITHMETIC_OVERFLOW, LIQ_STATUS_BUFFER_TOO_SMALL,
    LIQ_STATUS_INVALID_PARAMETERS, LIQ_STATUS_NO_PENDING_RESULT, liq_status_t,
};
use crate::guard::{
    Poisonable, check_mut_slice_ptr, check_non_overlap, check_out_ptr, check_sized_out_ptr,
    check_struct_size, decode_mut_slice, decode_slice, ffi_guard, ffi_guard_ptr_mut,
    ffi_guard_ptr_read, read_ref, write_uninit,
};
use crate::intent::liq_intent_t;
use crate::types::{closeout_outcome_to_c, liq_i128_t, liq_plan_header_t, liq_u128_t};

/// Single aggregate depth level on the opposite side of an instrument's order book.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_liquidity_level_t {
    /// Price level in integer ticks.
    pub price_ticks: liq_u128_t,
    /// Available depth in whole lots.
    pub qty_lots: u64,
}

impl From<&liq_liquidity_level_t> for LiquidityLevel {
    #[inline]
    fn from(l: &liq_liquidity_level_t) -> Self {
        Self {
            price_ticks: l.price_ticks.into(),
            qty_lots: l.qty_lots,
        }
    }
}

/// Opposite-side book depth for a single instrument inside [`liq_book_snapshot_t`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct liq_book_instrument_t {
    /// Unique instrument identifier (must appear strictly ascending across `instruments`).
    pub instrument_id: u64,
    /// Opposite-side bid levels in best-first order (non-increasing `price_ticks`), used when `is_sell_close == true`.
    pub bids: *const liq_liquidity_level_t,
    /// Number of bid levels (`0` allowed with `bids == NULL`).
    pub bids_len: usize,
    /// Opposite-side ask levels in best-first order (non-decreasing `price_ticks`), used when `is_sell_close == false`.
    pub asks: *const liq_liquidity_level_t,
    /// Number of ask levels (`0` allowed with `asks == NULL`).
    pub asks_len: usize,
}

/// Order-book liquidity snapshot passed to closeout and collateral-waterfall planners.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct liq_book_snapshot_t {
    /// Must equal `sizeof(liq_book_snapshot_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Array of instrument depth entries in strictly ascending `instrument_id` order.
    pub instruments: *const liq_book_instrument_t,
    /// Number of entries in `instruments` (`0` allowed with `instruments == NULL`).
    pub instruments_len: usize,
}

/// Discriminator for the pending plan stored in [`liq_scratch_t`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_pending_plan_kind_t {
    /// No pending plan stored.
    LIQ_PENDING_NONE = 0,
    /// Phase-1 batch cancellation plan (`liq_plan_batch`).
    LIQ_PENDING_BATCH = 1,
    /// Phase-2 account closeout plan (`liq_plan_closeout` / `liq_plan_closeout_for_phase`).
    LIQ_PENDING_CLOSEOUT = 2,
    /// Standalone Stage-2 collateral waterfall (`liq_plan_collateral_waterfall`).
    LIQ_PENDING_COLLATERAL_WATERFALL = 3,
    /// ADL execution plan (`liq_plan_adl`).
    LIQ_PENDING_ADL = 4,
    /// Socialized loss haircut plan (`liq_plan_socialized_loss`).
    LIQ_PENDING_SOCIALIZED_LOSS = 5,
}

/// Output summary returned by [`crate::closeout::liq_plan_batch`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_batch_plan_t {
    /// Must equal `sizeof(liq_batch_plan_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Scratch-local monotonic result generation stamped for this plan.
    pub result_gen: u64,
    /// Number of deduplicated due accounts in deterministic ascending order.
    pub due_count: u64,
    /// Number of Phase-1 `CancelRestingOrders` intents stored in scratch.
    pub intents_count: u64,
}

/// Output summary returned by [`crate::closeout::liq_plan_closeout`] and
/// [`crate::closeout::liq_plan_closeout_for_phase`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_closeout_plan_t {
    /// Must equal `sizeof(liq_closeout_plan_t)`.
    pub struct_size: u32,
    /// Projected closeout outcome (`liq_closeout_outcome_t`).
    pub outcome: u32,
    /// Number of search evaluations consumed.
    pub evals_used: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Scratch-local monotonic result generation stamped for this plan.
    pub result_gen: u64,
    /// Number of intents generated in scratch.
    pub intents_count: u64,
    /// Number of positions projected to remain open after emitted intents.
    pub projected_remaining_positions: u64,
    /// Stale-plan & host idempotency header.
    pub header: liq_plan_header_t,
    /// Projected post-close cash balance in quote quanta.
    pub projected_cash: liq_i128_t,
    /// Projected post-close collateral in quote quanta.
    pub projected_collateral: liq_i128_t,
    /// Projected remaining shortfall `max(0, -projected_equity)` in quote quanta.
    pub projected_deficit: liq_i128_t,
}

/// Output summary returned by [`crate::closeout::liq_plan_collateral_waterfall`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_waterfall_summary_t {
    /// Must equal `sizeof(liq_waterfall_summary_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Scratch-local monotonic result generation stamped for this plan.
    pub result_gen: u64,
    /// Number of `SubmitSpotCollateralSale` intents emitted.
    pub intents_emitted: u64,
    /// Next intent ID after all emitted intents.
    pub next_intent_id_out: u64,
    /// Net quote cash proceeds raised after taker fees.
    pub net_cash_proceeds: liq_i128_t,
    /// Net collateral improvement across emitted sales.
    pub net_collateral_gain: liq_i128_t,
}

/// Accounting & reconciliation metrics emitted alongside ADL intents.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_adl_record_t {
    /// Must equal `sizeof(liq_adl_record_t)`.
    pub struct_size: u32,
    /// `1` when `max_shift_clamped` is populated (`GenericProRata`), `0` for `Adr0014`.
    pub has_max_shift_clamped: u8,
    /// Whether per-counterparty shift cap clamped (`GenericProRata` only).
    pub max_shift_clamped: u8,
    /// Explicit zero padding.
    pub _pad0: [u8; 2],
    /// Requested ADL shift amount `Y`.
    pub y_requested: liq_i128_t,
    /// Bankrupt-proportioned shift target `floor(Y * N / N_all)`.
    pub y_s: liq_i128_t,
    /// Capped shift target `min(Y_s, floor(max_shift * N))`.
    pub y_prime: liq_i128_t,
    /// Total mark notional closed across all counterparties (`N_all`).
    pub n_all: liq_i128_t,
    /// Non-bankrupt mark notional closed (`N`).
    pub n_shifted: liq_i128_t,
    /// Canonical `Y - Y'` integer difference.
    pub theoretical_unallocated: liq_i128_t,
    /// Post-ADL shortfall implied by rounded bankrupt-side cash flows.
    pub expected_confirmed_residual: liq_i128_t,
    /// Total shift recorded as assigned. Whether it includes `ccp_top_up` depends on the policy:
    ///
    /// - `LIQ_ADL_POLICY_ADR0014`: sum of the counterparty-side shifts of the flows not closed at mark.
    ///   `ccp_top_up` is NOT included.
    /// - `LIQ_ADL_POLICY_GENERIC_PRO_RATA`: sum of the shifts delivered by the flows plus `ccp_top_up`.
    ///   Only `LIQ_LEFTOVER_CCP_ABSORBS` can make `ccp_top_up` non-zero; under the other leftover
    ///   policies this is the sum of the flow shifts alone.
    ///
    /// Do not add `ccp_top_up` to this field: under `LIQ_ADL_POLICY_GENERIC_PRO_RATA` that counts the
    /// top-up twice. The amount covered, CCP top-up included, is `y_requested - remaining_uncovered`
    /// under every policy.
    pub actual_assigned: liq_i128_t,
    /// Part of `Y` left uncovered after the flows and after `ccp_top_up`. Always equal to
    /// `expected_confirmed_residual`:
    ///
    /// - `LIQ_ADL_POLICY_ADR0014`: `max(0, Y - bankrupt-side shift gain)`, or `0` when a top-up is
    ///   emitted. Both sides of a flow round separately, so this can differ from `Y - actual_assigned`.
    /// - `LIQ_ADL_POLICY_GENERIC_PRO_RATA`: `Y - actual_assigned`, where `actual_assigned` already
    ///   includes `ccp_top_up`.
    ///
    /// Do not subtract `ccp_top_up` from this field: it is already discounted.
    pub remaining_uncovered: liq_i128_t,
    /// Net CCP rounding residual maintaining exact zero sum.
    pub ccp_rounding_residual: liq_i128_t,
    /// Amount of the emitted `LIQ_INTENT_CCP_ADL_TOP_UP` intent (`0` when none is emitted):
    ///
    /// - `LIQ_ADL_POLICY_ADR0014`: bankrupt-side rounding shortfall, paid only when `Y' == Y`. Not
    ///   included in `actual_assigned`.
    /// - `LIQ_ADL_POLICY_GENERIC_PRO_RATA` with `LIQ_LEFTOVER_CCP_ABSORBS`: `Y'` minus the sum of the
    ///   floored shares, paid also when `Y' < Y`. Already included in `actual_assigned`.
    /// - `LIQ_ADL_POLICY_GENERIC_PRO_RATA` with any other leftover policy: always `0`.
    ///
    /// `remaining_uncovered` already discounts it under every policy. Do not add it again.
    pub ccp_top_up: liq_i128_t,
}

/// Confirmed-ledger ADL execution plan returned by [`crate::adl::liq_plan_adl`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_adl_plan_t {
    /// Must equal `sizeof(liq_adl_plan_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Scratch-local monotonic result generation stamped for this plan.
    pub result_gen: u64,
    /// Number of ADL intents emitted in scratch.
    pub intents_count: u64,
    /// Preconditions and deterministic digest header.
    pub header: liq_plan_header_t,
    /// Accounting & reconciliation metrics.
    pub record: liq_adl_record_t,
}

/// Accounting summary returned by [`crate::backstop::liq_plan_socialized_loss`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_socialized_loss_summary_t {
    /// Must equal `sizeof(liq_socialized_loss_summary_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Scratch-local monotonic result generation stamped for this plan.
    pub result_gen: u64,
    /// Number of socialized-loss intents emitted.
    pub intents_emitted: u64,
    /// Next intent ID after all emitted intents.
    pub next_intent_id_out: u64,
    /// Requested socialized deficit `Y >= 0`.
    pub y_requested: liq_i128_t,
    /// Sum of floored haircuts.
    pub actual_collected: liq_i128_t,
    /// Leftover due to per-account flooring.
    pub rounding_residual: liq_i128_t,
    /// Quanta absorbed by the CCP under `LIQ_SOCIALIZED_CCP_ABSORBS`.
    pub ccp_absorbed: liq_i128_t,
    /// Quanta still uncovered after applying `residual_policy`.
    pub remaining_uncovered: liq_i128_t,
}

/// Unified metadata returned by [`liq_scratch_copy_intents`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_plan_meta_t {
    /// Must equal `sizeof(liq_plan_meta_t)`.
    pub struct_size: u32,
    /// Active plan kind (`liq_pending_plan_kind_t`).
    pub plan_kind: u32,
    /// Scratch-local monotonic result generation.
    pub result_gen: u64,
    /// Number of stored intents.
    pub intents_len: u64,
    /// Populated for `LIQ_PENDING_CLOSEOUT` and `LIQ_PENDING_ADL`; zeroed otherwise.
    pub header: liq_plan_header_t,
    /// Populated when `plan_kind == LIQ_PENDING_CLOSEOUT`.
    pub closeout: liq_closeout_plan_t,
    /// Populated when `plan_kind == LIQ_PENDING_BATCH`.
    pub batch: liq_batch_plan_t,
    /// Populated when `plan_kind == LIQ_PENDING_COLLATERAL_WATERFALL`.
    pub waterfall: liq_waterfall_summary_t,
    /// Populated when `plan_kind == LIQ_PENDING_ADL`.
    pub adl: liq_adl_plan_t,
    /// Populated when `plan_kind == LIQ_PENDING_SOCIALIZED_LOSS`.
    pub socialized: liq_socialized_loss_summary_t,
}

/// Survivor default-fund debit emitted by [`crate::backstop::liq_evaluate_ccp_waterfall`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_survivor_debit_t {
    /// Clearing member account identifier.
    pub account_id: u64,
    /// Debited default-fund contribution in quote quanta.
    pub debit_quanta: liq_i128_t,
}

/// Output summary returned by [`crate::backstop::liq_evaluate_ccp_waterfall`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_ccp_waterfall_result_t {
    /// Must equal `sizeof(liq_ccp_waterfall_result_t)`.
    pub struct_size: u32,
    /// Explicit zero padding.
    pub _pad0: u32,
    /// Scratch-local generation stamped for `liq_scratch_copy_ccp_debits`.
    pub result_gen: u64,
    /// Number of survivor debits recorded in scratch.
    pub debits_count: u64,
    /// Amount absorbed by defaulter's initial margin.
    pub defaulter_im_drawn: liq_i128_t,
    /// Amount absorbed by defaulter's default-fund contribution.
    pub defaulter_df_drawn: liq_i128_t,
    /// Amount absorbed by CCP skin-in-the-game.
    pub ccp_sitg_drawn: liq_i128_t,
    /// Sum of floored survivor default-fund assessments.
    pub survivors_df_drawn: liq_i128_t,
    /// Uncovered loss remaining after all 4 stages.
    pub remaining_uncovered: liq_i128_t,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ScratchBookInstrument {
    pub(crate) instrument_id: u64,
    pub(crate) bid_start: usize,
    pub(crate) bid_len: usize,
    pub(crate) ask_start: usize,
    pub(crate) ask_len: usize,
}

pub(crate) struct ScratchBookView<'a> {
    instruments: &'a [ScratchBookInstrument],
    levels: &'a [LiquidityLevel],
}

impl<'a> ScratchBookView<'a> {
    #[inline]
    pub(crate) const fn new(
        instruments: &'a [ScratchBookInstrument],
        levels: &'a [LiquidityLevel],
    ) -> Self {
        Self {
            instruments,
            levels,
        }
    }
}

impl BookLiquidityView for ScratchBookView<'_> {
    #[inline]
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        match self
            .instruments
            .binary_search_by_key(&instrument_id, |i| i.instrument_id)
        {
            Ok(idx) => {
                let entry = &self.instruments[idx];
                let range: Range<usize> = if is_sell_close {
                    entry.bid_start..entry.bid_start + entry.bid_len
                } else {
                    entry.ask_start..entry.ask_start + entry.ask_len
                };
                &self.levels[range]
            }
            Err(_) => &[],
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AdlInstrMeta {
    pub(crate) instrument_id: u64,
    pub(crate) bankrupt_qty_lots: i64,
    pub(crate) mark_price_ticks: u128,
    pub(crate) lot_size: u64,
    pub(crate) contract_num: i128,
    pub(crate) contract_den: i128,
    pub(crate) is_option: bool,
    pub(crate) cand_start: usize,
    pub(crate) cand_len: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum PendingPlan {
    None,
    Batch {
        result_gen: u64,
        plan: liq_batch_plan_t,
    },
    Closeout {
        result_gen: u64,
        plan: liq_closeout_plan_t,
    },
    CollateralWaterfall {
        result_gen: u64,
        summary: liq_waterfall_summary_t,
    },
    Adl {
        result_gen: u64,
        plan: liq_adl_plan_t,
    },
    SocializedLoss {
        result_gen: u64,
        summary: liq_socialized_loss_summary_t,
    },
}

/// Opaque reusable scratch workspace owning [`LiquidationScratch`], conversion vectors,
/// converted order-book depth buffers, and pending plan metadata.
pub struct liq_scratch_t {
    pub(crate) inner: LiquidationScratch,
    pub(crate) positions_conv: Vec<PositionSnapshot>,
    pub(crate) priorities_conv: Vec<CollateralPriority>,
    pub(crate) due_accounts_conv: Vec<u64>,
    pub(crate) book_instruments: Vec<ScratchBookInstrument>,
    pub(crate) book_levels: Vec<LiquidityLevel>,
    pub(crate) adl_candidates_storage: Vec<CounterpartyCandidate>,
    pub(crate) adl_instr_metas: Vec<AdlInstrMeta>,
    pub(crate) adl_inputs_buf: Vec<AdlInstrumentInput<'static>>,
    pub(crate) winners_conv: Vec<ProfitableAccount>,
    pub(crate) winners_scratch: Vec<ProfitableAccount>,
    pub(crate) survivors_conv: Vec<SurvivorDfMember>,
    pub(crate) survivors_scratch: Vec<SurvivorDfMember>,
    pub(crate) ccp_debits_buf: Vec<(u64, i128)>,
    pub(crate) last_result_gen: u64,
    pub(crate) pending: PendingPlan,
    pub(crate) ccp_debits_gen: Option<u64>,
    pub(crate) poisoned: bool,
}

impl Poisonable for liq_scratch_t {
    #[inline]
    fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    #[inline]
    fn set_poisoned(&mut self) {
        self.poisoned = true;
    }
}

impl liq_scratch_t {
    pub(crate) fn invalidate_pending(&mut self) {
        self.pending = PendingPlan::None;
        self.ccp_debits_gen = None;
    }

    pub(crate) fn next_generation(&mut self) -> Result<u64, FfiError> {
        let Some(result_gen) = self.last_result_gen.checked_add(1) else {
            return Err(FfiError::simple(
                LIQ_STATUS_ARITHMETIC_OVERFLOW,
                "result_gen exhausted u64::MAX",
            ));
        };
        self.last_result_gen = result_gen;
        Ok(result_gen)
    }

    /// Converts and validates a [`liq_book_snapshot_t`] into reusable scratch buffers.
    ///
    /// # Safety
    /// `book_ptr` and nested level slices must satisfy the FFI pointer guarantees when non-empty.
    pub(crate) unsafe fn load_book(
        &mut self,
        book_ptr: *const liq_book_snapshot_t,
    ) -> Result<(), FfiError> {
        // SAFETY: Caller guarantees valid pointer when non-null.
        let book = unsafe { read_ref(book_ptr)? };
        check_struct_size::<liq_book_snapshot_t>(book.struct_size)?;
        // SAFETY: `decode_slice` validates pointer/len/alignment/overflow.
        let instrs = unsafe { decode_slice(book.instruments, book.instruments_len)? };

        self.book_instruments.clear();
        self.book_levels.clear();

        let mut prev_id: Option<u64> = None;
        for entry in instrs {
            if let Some(prev) = prev_id
                && entry.instrument_id <= prev
            {
                return Err(FfiError::simple(
                    LIQ_STATUS_INVALID_PARAMETERS,
                    "book instruments must have strictly ascending unique instrument_id",
                ));
            }
            prev_id = Some(entry.instrument_id);

            // SAFETY: `decode_slice` validates pointer/len/alignment/overflow.
            let bids = unsafe { decode_slice(entry.bids, entry.bids_len)? };
            let bid_start = self.book_levels.len();
            let mut prev_bid: Option<u128> = None;
            for b in bids {
                let lvl = LiquidityLevel::from(b);
                if let Some(prev) = prev_bid
                    && lvl.price_ticks > prev
                {
                    return Err(FfiError::simple(
                        LIQ_STATUS_INVALID_PARAMETERS,
                        "book bid levels must be in best-first (descending price_ticks) order",
                    ));
                }
                prev_bid = Some(lvl.price_ticks);
                self.book_levels.push(lvl);
            }
            let bid_len = self.book_levels.len() - bid_start;

            // SAFETY: `decode_slice` validates pointer/len/alignment/overflow.
            let asks = unsafe { decode_slice(entry.asks, entry.asks_len)? };
            let ask_start = self.book_levels.len();
            let mut prev_ask: Option<u128> = None;
            for a in asks {
                let lvl = LiquidityLevel::from(a);
                if let Some(prev) = prev_ask
                    && lvl.price_ticks < prev
                {
                    return Err(FfiError::simple(
                        LIQ_STATUS_INVALID_PARAMETERS,
                        "book ask levels must be in best-first (ascending price_ticks) order",
                    ));
                }
                prev_ask = Some(lvl.price_ticks);
                self.book_levels.push(lvl);
            }
            let ask_len = self.book_levels.len() - ask_start;

            self.book_instruments.push(ScratchBookInstrument {
                instrument_id: entry.instrument_id,
                bid_start,
                bid_len,
                ask_start,
                ask_len,
            });
        }

        Ok(())
    }

    pub(crate) fn closeout_plan_c(result_gen: u64, plan: CloseoutPlan) -> liq_closeout_plan_t {
        liq_closeout_plan_t {
            struct_size: core::mem::size_of::<liq_closeout_plan_t>() as u32,
            outcome: closeout_outcome_to_c(plan.outcome),
            evals_used: plan.evals_used,
            _pad0: 0,
            result_gen,
            intents_count: plan.intents_count as u64,
            projected_remaining_positions: plan.projected_remaining_positions as u64,
            header: plan.header.into(),
            projected_cash: plan.projected_cash.into(),
            projected_collateral: plan.projected_collateral.into(),
            projected_deficit: plan.projected_deficit.into(),
        }
    }

    pub(crate) fn waterfall_summary_c(
        result_gen: u64,
        summary: WaterfallSummary,
        next_intent_id_out: u64,
    ) -> liq_waterfall_summary_t {
        liq_waterfall_summary_t {
            struct_size: core::mem::size_of::<liq_waterfall_summary_t>() as u32,
            _pad0: 0,
            result_gen,
            intents_emitted: summary.intents_emitted as u64,
            next_intent_id_out,
            net_cash_proceeds: summary.net_cash_proceeds.into(),
            net_collateral_gain: summary.net_collateral_gain.into(),
        }
    }

    pub(crate) fn adl_plan_c(result_gen: u64, plan: AdlPlan) -> liq_adl_plan_t {
        let (has_max_shift_clamped, max_shift_clamped) = match plan.record.max_shift_clamped {
            Some(v) => (1u8, u8::from(v)),
            None => (0u8, 0u8),
        };
        liq_adl_plan_t {
            struct_size: core::mem::size_of::<liq_adl_plan_t>() as u32,
            _pad0: 0,
            result_gen,
            intents_count: plan.intents_count as u64,
            header: plan.header.into(),
            record: liq_adl_record_t {
                struct_size: core::mem::size_of::<liq_adl_record_t>() as u32,
                has_max_shift_clamped,
                max_shift_clamped,
                _pad0: [0; 2],
                y_requested: plan.record.y_requested.into(),
                y_s: plan.record.y_s.into(),
                y_prime: plan.record.y_prime.into(),
                n_all: plan.record.n_all.into(),
                n_shifted: plan.record.n_shifted.into(),
                theoretical_unallocated: plan.record.theoretical_unallocated.into(),
                expected_confirmed_residual: plan.record.expected_confirmed_residual.into(),
                actual_assigned: plan.record.actual_assigned.into(),
                remaining_uncovered: plan.record.remaining_uncovered.into(),
                ccp_rounding_residual: plan.record.ccp_rounding_residual.into(),
                ccp_top_up: plan.record.ccp_top_up.into(),
            },
        }
    }

    pub(crate) fn socialized_summary_c(
        result_gen: u64,
        summary: SocializedLossSummary,
        next_intent_id_out: u64,
    ) -> liq_socialized_loss_summary_t {
        liq_socialized_loss_summary_t {
            struct_size: core::mem::size_of::<liq_socialized_loss_summary_t>() as u32,
            _pad0: 0,
            result_gen,
            intents_emitted: summary.intents_emitted as u64,
            next_intent_id_out,
            y_requested: summary.y_requested.into(),
            actual_collected: summary.actual_collected.into(),
            rounding_residual: summary.rounding_residual.into(),
            ccp_absorbed: summary.ccp_absorbed.into(),
            remaining_uncovered: summary.remaining_uncovered.into(),
        }
    }

    pub(crate) fn ccp_result_c(
        result_gen: u64,
        res: CcpWaterfallResult,
        debits_count: usize,
    ) -> liq_ccp_waterfall_result_t {
        liq_ccp_waterfall_result_t {
            struct_size: core::mem::size_of::<liq_ccp_waterfall_result_t>() as u32,
            _pad0: 0,
            result_gen,
            debits_count: debits_count as u64,
            defaulter_im_drawn: res.defaulter_im_drawn.into(),
            defaulter_df_drawn: res.defaulter_df_drawn.into(),
            ccp_sitg_drawn: res.ccp_sitg_drawn.into(),
            survivors_df_drawn: res.survivors_df_drawn.into(),
            remaining_uncovered: res.remaining_uncovered.into(),
        }
    }

    pub(crate) fn fill_meta(
        &self,
        meta: &mut MaybeUninit<liq_plan_meta_t>,
    ) -> Result<(), FfiError> {
        let mut out = liq_plan_meta_t {
            struct_size: core::mem::size_of::<liq_plan_meta_t>() as u32,
            ..liq_plan_meta_t::default()
        };
        match self.pending {
            PendingPlan::None => {
                return Err(FfiError::from(LIQ_STATUS_NO_PENDING_RESULT));
            }
            PendingPlan::Batch { result_gen, plan } => {
                out.plan_kind = liq_pending_plan_kind_t::LIQ_PENDING_BATCH as u32;
                out.result_gen = result_gen;
                out.intents_len = self.inner.intents_buf.len() as u64;
                out.batch = plan;
            }
            PendingPlan::Closeout { result_gen, plan } => {
                out.plan_kind = liq_pending_plan_kind_t::LIQ_PENDING_CLOSEOUT as u32;
                out.result_gen = result_gen;
                out.intents_len = self.inner.intents_buf.len() as u64;
                out.header = plan.header;
                out.closeout = plan;
            }
            PendingPlan::CollateralWaterfall {
                result_gen,
                summary,
            } => {
                out.plan_kind = liq_pending_plan_kind_t::LIQ_PENDING_COLLATERAL_WATERFALL as u32;
                out.result_gen = result_gen;
                out.intents_len = self.inner.intents_buf.len() as u64;
                out.waterfall = summary;
            }
            PendingPlan::Adl { result_gen, plan } => {
                out.plan_kind = liq_pending_plan_kind_t::LIQ_PENDING_ADL as u32;
                out.result_gen = result_gen;
                out.intents_len = self.inner.intents_buf.len() as u64;
                out.header = plan.header;
                out.adl = plan;
            }
            PendingPlan::SocializedLoss {
                result_gen,
                summary,
            } => {
                out.plan_kind = liq_pending_plan_kind_t::LIQ_PENDING_SOCIALIZED_LOSS as u32;
                out.result_gen = result_gen;
                out.intents_len = self.inner.intents_buf.len() as u64;
                out.socialized = summary;
            }
        }
        meta.write(out);
        Ok(())
    }
}

fn try_vec_cap<T>(cap: usize) -> Result<Vec<T>, FfiError> {
    let elem = core::mem::size_of::<T>().max(1);
    let max_elems = (isize::MAX as usize) / elem;
    if cap > max_elems {
        return Err(FfiError::simple(
            LIQ_STATUS_INVALID_PARAMETERS,
            "scratch capacity exceeds addressable memory",
        ));
    }
    let mut v = Vec::new();
    if cap > 0 && v.try_reserve(cap).is_err() {
        return Err(FfiError::simple(
            LIQ_STATUS_INVALID_PARAMETERS,
            "failed to reserve scratch buffer capacity",
        ));
    }
    Ok(v)
}

/// Allocates a reusable [`liq_scratch_t`] pre-warmed with the requested capacities.
///
/// # Safety
/// `out_scratch` must be a valid, non-null, aligned writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_scratch_create(
    positions_cap: usize,
    intents_cap: usize,
    accounts_cap: usize,
    out_scratch: *mut *mut liq_scratch_t,
) -> liq_status_t {
    ffi_guard(|| {
        // SAFETY: Caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_scratch)? };

        let levels_cap = positions_cap.saturating_mul(4);
        let positions_conv = try_vec_cap::<PositionSnapshot>(positions_cap)?;
        let priorities_conv = try_vec_cap::<CollateralPriority>(positions_cap)?;
        let due_accounts_conv = try_vec_cap::<u64>(accounts_cap)?;
        let book_instruments = try_vec_cap::<ScratchBookInstrument>(positions_cap)?;
        let book_levels = try_vec_cap::<LiquidityLevel>(levels_cap)?;
        let adl_candidates_storage = try_vec_cap::<CounterpartyCandidate>(accounts_cap)?;
        let adl_instr_metas = try_vec_cap::<AdlInstrMeta>(positions_cap)?;
        let adl_inputs_buf = try_vec_cap::<AdlInstrumentInput<'static>>(positions_cap)?;
        let winners_conv = try_vec_cap::<ProfitableAccount>(accounts_cap)?;
        let winners_scratch = try_vec_cap::<ProfitableAccount>(accounts_cap)?;
        let survivors_conv = try_vec_cap::<SurvivorDfMember>(accounts_cap)?;
        let survivors_scratch = try_vec_cap::<SurvivorDfMember>(accounts_cap)?;
        let ccp_debits_buf = try_vec_cap::<(u64, i128)>(accounts_cap)?;

        // Check core `LiquidationScratch` capacity limits before `with_capacity` panics on OOM.
        let _ = try_vec_cap::<PositionSnapshot>(positions_cap)?;
        let _ = try_vec_cap::<crate::intent::liq_intent_t>(intents_cap)?;
        let _ = try_vec_cap::<u64>(accounts_cap)?;
        let _ = try_vec_cap::<LiquidityLevel>(levels_cap)?;

        let inner = LiquidationScratch::with_capacity(positions_cap, intents_cap, accounts_cap);
        out_slot.write(Box::into_raw(Box::new(liq_scratch_t {
            inner,
            positions_conv,
            priorities_conv,
            due_accounts_conv,
            book_instruments,
            book_levels,
            adl_candidates_storage,
            adl_instr_metas,
            adl_inputs_buf,
            winners_conv,
            winners_scratch,
            survivors_conv,
            survivors_scratch,
            ccp_debits_buf,
            last_result_gen: 0,
            pending: PendingPlan::None,
            ccp_debits_gen: None,
            poisoned: false,
        })));
        Ok(())
    })
}

/// Destroys a [`liq_scratch_t`] created by [`liq_scratch_create`] (NULL-safe, panic-safe).
///
/// # Safety
/// `scratch` must be `NULL` or a live exclusive pointer returned by [`liq_scratch_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_scratch_destroy(scratch: *mut liq_scratch_t) {
    if scratch.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Non-null exclusive pointer owned by caller on destroy.
        unsafe { drop(Box::from_raw(scratch)) };
    }));
}

/// Reports whether `scratch` has been poisoned by an earlier internal panic.
///
/// # Safety
/// `scratch` and `out_poisoned` must be valid, non-null, aligned pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_scratch_is_poisoned(
    scratch: *const liq_scratch_t,
    out_poisoned: *mut u8,
) -> liq_status_t {
    ffi_guard(|| {
        // SAFETY: Caller guarantees valid pointer.
        let s = unsafe { read_ref(scratch)? };
        // SAFETY: Caller guarantees valid writable slot.
        let out_slot = unsafe { write_uninit(out_poisoned)? };
        out_slot.write(u8::from(s.poisoned));
        Ok(())
    })
}

/// Clears all internal scratch buffers and discards any pending plan result while retaining heap capacity.
///
/// # Safety
/// `scratch` must be a valid, non-null, aligned mutable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_scratch_clear(scratch: *mut liq_scratch_t) -> liq_status_t {
    let body = |s: &mut liq_scratch_t| -> Result<(), FfiError> {
        s.inner.clear();
        s.positions_conv.clear();
        s.priorities_conv.clear();
        s.due_accounts_conv.clear();
        s.book_instruments.clear();
        s.book_levels.clear();
        s.adl_candidates_storage.clear();
        s.adl_instr_metas.clear();
        s.adl_inputs_buf.clear();
        s.winners_conv.clear();
        s.winners_scratch.clear();
        s.survivors_conv.clear();
        s.survivors_scratch.clear();
        s.ccp_debits_buf.clear();
        s.pending = PendingPlan::None;
        s.ccp_debits_gen = None;
        Ok(())
    };
    // SAFETY: Caller guarantees `scratch` is valid when non-null.
    unsafe { ffi_guard_ptr_mut(scratch, body) }
}

/// Copies pending intents stored in `scratch` for `expected_result_gen` without re-running the planner.
///
/// - When `needed == 0`, returns `LIQ_STATUS_OK` with `*out_intents_len = 0` even when `(NULL, 0)`.
/// - Passing `(NULL, intents_cap > 0)` returns `LIQ_STATUS_NULL_POINTER`.
/// - When `needed > 0` and `intents_cap < needed`, writes `*out_intents_len = needed` and `*out_meta`
///   (if non-null) and returns `LIQ_STATUS_BUFFER_TOO_SMALL`, preserving the pending result.
///
/// # Safety
/// - `scratch` and `out_intents_len` must be valid, non-null, aligned pointers.
/// - `out_meta` may be `NULL`, or must be a valid writable [`liq_plan_meta_t`] with `struct_size` set.
/// - When `intents_cap > 0`, `out_intents` must point to `intents_cap` writable [`liq_intent_t`] elements
///   non-overlapping with `out_intents_len` and `out_meta`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_scratch_copy_intents(
    scratch: *const liq_scratch_t,
    expected_result_gen: u64,
    out_intents: *mut liq_intent_t,
    intents_cap: usize,
    out_intents_len: *mut usize,
    out_meta: *mut liq_plan_meta_t,
) -> liq_status_t {
    let body = |s: &liq_scratch_t| -> Result<(), FfiError> {
        check_out_ptr(out_intents_len)?;
        check_mut_slice_ptr(out_intents, intents_cap)?;
        check_non_overlap(out_intents, intents_cap, out_intents_len, 1)?;
        check_non_overlap(out_intents, intents_cap, out_meta, 1)?;
        check_non_overlap(out_intents_len, 1, out_meta, 1)?;
        if !out_meta.is_null() {
            // SAFETY: Caller guarantees `out_meta->struct_size` is initialized when non-null.
            unsafe { check_sized_out_ptr(out_meta)? };
        }

        let pending_gen = match s.pending {
            PendingPlan::None => None,
            PendingPlan::Batch { result_gen, .. }
            | PendingPlan::Closeout { result_gen, .. }
            | PendingPlan::CollateralWaterfall { result_gen, .. }
            | PendingPlan::Adl { result_gen, .. }
            | PendingPlan::SocializedLoss { result_gen, .. } => Some(result_gen),
        };
        if pending_gen != Some(expected_result_gen) || expected_result_gen == 0 {
            return Err(FfiError::from(LIQ_STATUS_NO_PENDING_RESULT));
        }

        let needed = s.inner.intents_buf.len();
        // SAFETY: Validated non-null, aligned, and non-overlapping above.
        unsafe { write_uninit(out_intents_len)? }.write(needed);
        if !out_meta.is_null() {
            // SAFETY: Validated non-null, aligned, `struct_size`-checked, and non-overlapping above.
            let meta_slot = unsafe { write_uninit(out_meta)? };
            s.fill_meta(meta_slot)?;
        }

        if needed == 0 {
            return Ok(());
        }
        if intents_cap < needed {
            return Err(FfiError::from(LIQ_STATUS_BUFFER_TOO_SMALL));
        }
        // SAFETY: Validated non-null, aligned, byte-bounded, and non-overlapping above.
        let out_slice = unsafe { decode_mut_slice(out_intents, intents_cap)? };
        for (dst, src) in out_slice[..needed]
            .iter_mut()
            .zip(s.inner.intents_buf.iter())
        {
            dst.write(liq_intent_t::from_core(src));
        }
        Ok(())
    };
    // SAFETY: Caller guarantees `scratch` is valid when non-null.
    unsafe { ffi_guard_ptr_read(scratch, body) }
}

/// Copies the pending Phase-1 due-account queue stored in `scratch` for `expected_result_gen`.
///
/// Follows the exact same `needed == 0` / `LIQ_STATUS_BUFFER_TOO_SMALL` / `LIQ_STATUS_NO_PENDING_RESULT`
/// contract as [`liq_scratch_copy_intents`].
///
/// # Safety
/// - `scratch` and `out_due_len` must be valid, non-null, aligned pointers.
/// - When `due_cap > 0`, `out_due_accounts` must point to `due_cap` writable `uint64_t` elements
///   non-overlapping with `out_due_len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_scratch_copy_batch_queue(
    scratch: *const liq_scratch_t,
    expected_result_gen: u64,
    out_due_accounts: *mut u64,
    due_cap: usize,
    out_due_len: *mut usize,
) -> liq_status_t {
    let body = |s: &liq_scratch_t| -> Result<(), FfiError> {
        check_out_ptr(out_due_len)?;
        check_mut_slice_ptr(out_due_accounts, due_cap)?;
        check_non_overlap(out_due_accounts, due_cap, out_due_len, 1)?;

        match s.pending {
            PendingPlan::Batch { result_gen, .. }
                if result_gen == expected_result_gen && result_gen != 0 => {}
            _ => return Err(FfiError::from(LIQ_STATUS_NO_PENDING_RESULT)),
        }

        let needed = s.inner.due_accounts_buf.len();
        // SAFETY: Validated non-null, aligned, and non-overlapping above.
        unsafe { write_uninit(out_due_len)? }.write(needed);
        if needed == 0 {
            return Ok(());
        }
        if due_cap < needed {
            return Err(FfiError::from(LIQ_STATUS_BUFFER_TOO_SMALL));
        }
        // SAFETY: Validated non-null, aligned, byte-bounded, and non-overlapping above.
        let out_slice = unsafe { decode_mut_slice(out_due_accounts, due_cap)? };
        for (dst, &src) in out_slice[..needed]
            .iter_mut()
            .zip(s.inner.due_accounts_buf.iter())
        {
            dst.write(src);
        }
        Ok(())
    };
    // SAFETY: Caller guarantees `scratch` is valid when non-null.
    unsafe { ffi_guard_ptr_read(scratch, body) }
}

/// Copies survivor default-fund debits computed by [`crate::backstop::liq_evaluate_ccp_waterfall`]
/// for `expected_result_gen`.
///
/// # Safety
/// - `scratch` and `out_debits_len` must be valid, non-null, aligned pointers.
/// - When `debits_cap > 0`, `out_debits` must point to `debits_cap` writable [`liq_survivor_debit_t`]
///   elements non-overlapping with `out_debits_len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn liq_scratch_copy_ccp_debits(
    scratch: *const liq_scratch_t,
    expected_result_gen: u64,
    out_debits: *mut liq_survivor_debit_t,
    debits_cap: usize,
    out_debits_len: *mut usize,
) -> liq_status_t {
    let body = |s: &liq_scratch_t| -> Result<(), FfiError> {
        check_out_ptr(out_debits_len)?;
        check_mut_slice_ptr(out_debits, debits_cap)?;
        check_non_overlap(out_debits, debits_cap, out_debits_len, 1)?;

        if s.ccp_debits_gen != Some(expected_result_gen) || expected_result_gen == 0 {
            return Err(FfiError::from(LIQ_STATUS_NO_PENDING_RESULT));
        }

        let needed = s.ccp_debits_buf.len();
        // SAFETY: Validated non-null, aligned, and non-overlapping above.
        unsafe { write_uninit(out_debits_len)? }.write(needed);
        if needed == 0 {
            return Ok(());
        }
        if debits_cap < needed {
            return Err(FfiError::from(LIQ_STATUS_BUFFER_TOO_SMALL));
        }
        // SAFETY: Validated non-null, aligned, byte-bounded, and non-overlapping above.
        let out_slice = unsafe { decode_mut_slice(out_debits, debits_cap)? };
        for (dst, &(account_id, debit_quanta)) in
            out_slice[..needed].iter_mut().zip(s.ccp_debits_buf.iter())
        {
            dst.write(liq_survivor_debit_t {
                account_id,
                debit_quanta: debit_quanta.into(),
            });
        }
        Ok(())
    };
    // SAFETY: Caller guarantees `scratch` is valid when non-null.
    unsafe { ffi_guard_ptr_read(scratch, body) }
}
