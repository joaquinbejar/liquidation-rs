//! Rust-side ABI layout canaries, 128-bit edge cases, error detail checks, and cbindgen header-drift verification.

use core::ffi::CStr;
use core::mem::{align_of, offset_of, size_of};

use liquidation_ffi::*;

#[test]
fn abi_version_and_crate_version() {
    let ver = liq_abi_version();
    assert_eq!(ver.major, LIQ_ABI_MAJOR);
    assert_eq!(ver.minor, LIQ_ABI_MINOR);
    assert_eq!(ver.patch, LIQ_ABI_PATCH);
    assert_eq!(ver.major, 0);
    assert_eq!(ver.minor, 1);
    assert_eq!(ver.feature_flags, 0);

    // SAFETY: `liq_crate_version()` returns a static NUL-terminated UTF-8 string.
    let cstr = unsafe { CStr::from_ptr(liq_crate_version()) };
    assert_eq!(cstr.to_str().unwrap(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn abi_layout_canaries() {
    assert_eq!(size_of::<liq_u128_t>(), 16);
    assert_eq!(align_of::<liq_u128_t>(), 8);
    assert_eq!(size_of::<liq_i128_t>(), 16);
    assert_eq!(align_of::<liq_i128_t>(), 8);

    assert_eq!(size_of::<liq_intent_t>(), 152);
    assert_eq!(align_of::<liq_intent_t>(), 8);
    assert_eq!(offset_of!(liq_intent_t, price_ticks), 88);
    assert_eq!(offset_of!(liq_intent_t, amount), 104);
    assert_eq!(offset_of!(liq_intent_t, amount2), 120);
    assert_eq!(offset_of!(liq_intent_t, tif), 136);

    assert_eq!(size_of::<liq_plan_header_t>(), 40);
    assert_eq!(align_of::<liq_plan_header_t>(), 8);
    assert_eq!(size_of::<liq_linear_instrument_rates_t>(), 48);
    assert_eq!(align_of::<liq_linear_instrument_rates_t>(), 8);
    assert_eq!(size_of::<liq_error_detail_t>(), 320);
    assert_eq!(align_of::<liq_error_detail_t>(), 8);
}

#[test]
fn i128_and_u128_two_limb_edge_cases() {
    let i_cases: [i128; 11] = [
        0,
        1,
        -1,
        i128::from(i64::MIN),
        i128::from(i64::MAX),
        1_i128 << 64,
        -(1_i128 << 64),
        (1_i128 << 64) - 1,
        -((1_i128 << 64) + 1),
        i128::MIN,
        i128::MAX,
    ];
    for val in i_cases {
        let c: liq_i128_t = val.into();
        let back: i128 = c.into();
        assert_eq!(back, val, "i128 round-trip failed for {val}");
    }

    let u_cases: [u128; 7] = [
        0,
        1,
        u128::from(u64::MAX),
        1_u128 << 64,
        (1_u128 << 64) + 12345,
        u128::MAX - 1,
        u128::MAX,
    ];
    for val in u_cases {
        let c: liq_u128_t = val.into();
        let back: u128 = c.into();
        assert_eq!(back, val, "u128 round-trip failed for {val}");
    }
}

#[test]
fn huge_capacity_returns_error_not_abort() {
    let mut scratch: *mut liq_scratch_t = core::ptr::null_mut();
    // SAFETY: `scratch` is a valid aligned local pointer.
    let st = unsafe { liq_scratch_create(usize::MAX, 16, 16, &mut scratch) };
    assert_eq!(st, LIQ_STATUS_INVALID_PARAMETERS);
    assert!(scratch.is_null());

    let mut fund: *mut liq_insurance_fund_t = core::ptr::null_mut();
    // SAFETY: `NULL` config selects default; `fund` is a valid aligned local pointer.
    let st2 = unsafe {
        liq_insurance_fund_create(
            liq_i128_t { lo: 100, hi: 0 },
            core::ptr::null(),
            usize::MAX,
            0,
            &mut fund,
        )
    };
    assert_eq!(st2, LIQ_STATUS_INVALID_PARAMETERS);
    assert!(fund.is_null());
}

#[test]
fn plan_header_validate_and_error_detail() {
    let header = liq_plan_header_t {
        plan_id: 7,
        account_id: 42,
        expected_confirmed_seq: 100,
        expected_position_digest: 0xDEAD_BEEF,
        expected_open_orders: 3,
        _pad0: 0,
    };
    // SAFETY: `header` is a valid aligned local reference.
    let rc = unsafe { liq_plan_header_validate(&header, 42, 100, 3, 0xDEAD_BEEF) };
    assert_eq!(rc, LIQ_STATUS_OK);

    // SAFETY: `header` is a valid aligned local reference.
    let rc = unsafe { liq_plan_header_validate(&header, 42, 101, 3, 0xDEAD_BEEF) };
    assert_eq!(rc, LIQ_STATUS_STALE_PLAN);
    let mut detail = liq_error_detail_t {
        struct_size: size_of::<liq_error_detail_t>() as u32,
        status: 0,
        precondition_field: 0,
        _pad0: 0,
        stale_expected_seq: 0,
        stale_actual_seq: 0,
        precondition_expected: 0,
        precondition_actual: 0,
        non_mono_prev_ns: 0,
        non_mono_now_ns: 0,
        message: [0; 256],
    };
    // SAFETY: `detail` is a valid aligned local struct with `struct_size` set.
    let rc = unsafe { liq_last_error_detail(&mut detail) };
    assert_eq!(rc, LIQ_STATUS_OK);
    assert_eq!(detail.status, LIQ_STATUS_STALE_PLAN);
    assert_eq!(detail.stale_expected_seq, 100);
    assert_eq!(detail.stale_actual_seq, 101);

    // SAFETY: `header` is a valid aligned local reference.
    let rc = unsafe { liq_plan_header_validate(&header, 42, 100, 9, 0xDEAD_BEEF) };
    assert_eq!(rc, LIQ_STATUS_PLAN_PRECONDITION_MISMATCH);
    // SAFETY: `detail` is a valid aligned local struct with `struct_size` set.
    let rc = unsafe { liq_last_error_detail(&mut detail) };
    assert_eq!(rc, LIQ_STATUS_OK);
    assert_eq!(detail.status, LIQ_STATUS_PLAN_PRECONDITION_MISMATCH);
    assert_eq!(
        detail.precondition_field,
        liq_precondition_field_t::LIQ_PRECONDITION_OPEN_ORDERS as u32
    );
    assert_eq!(detail.precondition_expected, 3);
    assert_eq!(detail.precondition_actual, 9);
}

#[test]
fn uninit_output_buffers_and_overlap_checks_are_sound() {
    use core::mem::MaybeUninit;
    use core::ptr;

    let mut scratch_uninit = MaybeUninit::<*mut liq_scratch_t>::uninit();
    // SAFETY: `scratch_uninit` is valid writable uninitialized memory.
    let rc = unsafe { liq_scratch_create(8, 32, 8, scratch_uninit.as_mut_ptr()) };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_scratch_create` succeeded and initialized `scratch_uninit`.
    let scratch = unsafe { scratch_uninit.assume_init() };
    assert!(!scratch.is_null());

    // 1. liq_plan_batch + copy_intents + copy_batch_queue with uninitialized MaybeUninit buffers
    //    and capacity (8) strictly greater than produced results (1).
    let due_in = [42_u64, 42_u64];
    let mut intents_buf = [const { MaybeUninit::<liq_intent_t>::uninit() }; 8];
    let mut due_buf = [const { MaybeUninit::<u64>::uninit() }; 8];
    let mut out_intents_len = MaybeUninit::<usize>::uninit();
    let mut out_due_len = MaybeUninit::<usize>::uninit();
    let mut bplan = MaybeUninit::<liq_batch_plan_t>::uninit();
    // SAFETY: Only `struct_size` at offset 0 is initialized; trailing fields/padding remain uninit.
    unsafe {
        ptr::addr_of_mut!((*bplan.as_mut_ptr()).struct_size)
            .write(size_of::<liq_batch_plan_t>() as u32);
    }

    // SAFETY: All pointers are valid, non-overlapping, and output buffers are writable MaybeUninit.
    let rc = unsafe {
        liq_plan_batch(
            scratch,
            due_in.as_ptr(),
            due_in.len(),
            100,
            intents_buf.as_mut_ptr().cast::<liq_intent_t>(),
            intents_buf.len(),
            out_intents_len.as_mut_ptr(),
            due_buf.as_mut_ptr().cast::<u64>(),
            due_buf.len(),
            out_due_len.as_mut_ptr(),
            bplan.as_mut_ptr(),
        )
    };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_plan_batch` succeeded and wrote lengths, plan, and prefix [0..1].
    let (bplan_val, n_intents, n_due) = unsafe {
        (
            bplan.assume_init(),
            out_intents_len.assume_init(),
            out_due_len.assume_init(),
        )
    };
    assert_eq!(n_intents, 1);
    assert_eq!(n_due, 1);
    // SAFETY: Prefix [0..1] was written by `liq_plan_batch`.
    let first_intent = unsafe { intents_buf[0].assume_init() };
    assert_eq!(first_intent.account, 42);
    assert_eq!(first_intent.intent_id, 100);
    // SAFETY: Prefix [0..1] was written by `liq_plan_batch`.
    assert_eq!(unsafe { due_buf[0].assume_init() }, 42);

    // Copy intents + meta into fresh uninit buffers (with cap 8 > needed 1).
    let mut copy_intents = [const { MaybeUninit::<liq_intent_t>::uninit() }; 8];
    let mut copy_len = MaybeUninit::<usize>::uninit();
    let mut meta = MaybeUninit::<liq_plan_meta_t>::uninit();
    // SAFETY: Only `struct_size` at offset 0 is initialized; remaining bytes stay uninit.
    unsafe {
        ptr::addr_of_mut!((*meta.as_mut_ptr()).struct_size)
            .write(size_of::<liq_plan_meta_t>() as u32);
    }
    // SAFETY: Buffers are valid, non-overlapping, and writable.
    let rc = unsafe {
        liq_scratch_copy_intents(
            scratch,
            bplan_val.result_gen,
            copy_intents.as_mut_ptr().cast::<liq_intent_t>(),
            copy_intents.len(),
            copy_len.as_mut_ptr(),
            meta.as_mut_ptr(),
        )
    };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_scratch_copy_intents` succeeded and wrote `copy_len`, `meta`, and prefix [0..1].
    unsafe {
        assert_eq!(copy_len.assume_init(), 1);
        assert_eq!(meta.assume_init().intents_len, 1);
        assert_eq!(copy_intents[0].assume_init().account, 42);
    }

    let mut copy_due = [const { MaybeUninit::<u64>::uninit() }; 8];
    let mut copy_due_len = MaybeUninit::<usize>::uninit();
    // SAFETY: Buffers are valid, non-overlapping, and writable.
    let rc = unsafe {
        liq_scratch_copy_batch_queue(
            scratch,
            bplan_val.result_gen,
            copy_due.as_mut_ptr().cast::<u64>(),
            copy_due.len(),
            copy_due_len.as_mut_ptr(),
        )
    };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_scratch_copy_batch_queue` succeeded and wrote length and prefix [0..1].
    unsafe {
        assert_eq!(copy_due_len.assume_init(), 1);
        assert_eq!(copy_due[0].assume_init(), 42);
    }

    // 2. Overlap detection happens BEFORE creating `&mut` references (zero UB under Miri).
    // SAFETY: Intentionally overlapping `out_intents` and `out_intents_len` to verify error return.
    let rc_overlap = unsafe {
        liq_scratch_copy_intents(
            scratch,
            bplan_val.result_gen,
            copy_intents.as_mut_ptr().cast::<liq_intent_t>(),
            copy_intents.len(),
            copy_intents.as_mut_ptr().cast::<usize>(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc_overlap, LIQ_STATUS_INVALID_PARAMETERS);

    // 3. liq_plan_socialized_loss + liq_evaluate_ccp_waterfall + copy_ccp_debits with uninit buffers.
    let winners = [
        liq_profitable_account_t {
            account_id: 1,
            profit_quanta: 100_i128.into(),
        },
        liq_profitable_account_t {
            account_id: 2,
            profit_quanta: 100_i128.into(),
        },
    ];
    let mut soc_summary = MaybeUninit::<liq_socialized_loss_summary_t>::uninit();
    // SAFETY: Only `struct_size` at offset 0 is initialized.
    unsafe {
        ptr::addr_of_mut!((*soc_summary.as_mut_ptr()).struct_size)
            .write(size_of::<liq_socialized_loss_summary_t>() as u32);
    }
    let mut soc_intents = [const { MaybeUninit::<liq_intent_t>::uninit() }; 8];
    let mut soc_len = MaybeUninit::<usize>::uninit();
    // SAFETY: All buffers are valid, non-overlapping, and writable.
    let rc = unsafe {
        liq_plan_socialized_loss(
            scratch,
            50_i128.into(),
            winners.as_ptr(),
            winners.len(),
            liq_socialized_residual_policy_t::LIQ_SOCIALIZED_CCP_ABSORBS as u32,
            1,
            soc_intents.as_mut_ptr().cast::<liq_intent_t>(),
            soc_intents.len(),
            soc_len.as_mut_ptr(),
            soc_summary.as_mut_ptr(),
        )
    };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_plan_socialized_loss` succeeded and wrote summary, length, and prefix [0..2].
    unsafe {
        assert_eq!(soc_len.assume_init(), 2);
        assert_eq!(soc_summary.assume_init().intents_emitted, 2);
        assert_eq!(soc_intents[0].assume_init().account, 1);
        assert_eq!(soc_intents[1].assume_init().account, 2);
    }

    let survivors = [
        liq_survivor_df_member_t {
            account_id: 10,
            contribution_quanta: 100_i128.into(),
        },
        liq_survivor_df_member_t {
            account_id: 20,
            contribution_quanta: 200_i128.into(),
        },
    ];
    let mut ccp_res = MaybeUninit::<liq_ccp_waterfall_result_t>::uninit();
    // SAFETY: Only `struct_size` at offset 0 is initialized.
    unsafe {
        ptr::addr_of_mut!((*ccp_res.as_mut_ptr()).struct_size)
            .write(size_of::<liq_ccp_waterfall_result_t>() as u32);
    }
    let mut debits = [const { MaybeUninit::<liq_survivor_debit_t>::uninit() }; 8];
    let mut debits_len = MaybeUninit::<usize>::uninit();
    // SAFETY: All buffers are valid, non-overlapping, and writable.
    let rc = unsafe {
        liq_evaluate_ccp_waterfall(
            scratch,
            150_i128.into(),
            0_i128.into(),
            0_i128.into(),
            0_i128.into(),
            survivors.as_ptr(),
            survivors.len(),
            debits.as_mut_ptr().cast::<liq_survivor_debit_t>(),
            debits.len(),
            debits_len.as_mut_ptr(),
            ccp_res.as_mut_ptr(),
        )
    };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_evaluate_ccp_waterfall` succeeded and wrote result, length, and prefix [0..2].
    let ccp_gen = unsafe {
        assert_eq!(debits_len.assume_init(), 2);
        assert_eq!(debits[0].assume_init().account_id, 10);
        assert_eq!(debits[1].assume_init().account_id, 20);
        ccp_res.assume_init().result_gen
    };

    let mut copy_debits = [const { MaybeUninit::<liq_survivor_debit_t>::uninit() }; 8];
    let mut copy_debits_len = MaybeUninit::<usize>::uninit();
    // SAFETY: All buffers are valid, non-overlapping, and writable.
    let rc = unsafe {
        liq_scratch_copy_ccp_debits(
            scratch,
            ccp_gen,
            copy_debits.as_mut_ptr().cast::<liq_survivor_debit_t>(),
            copy_debits.len(),
            copy_debits_len.as_mut_ptr(),
        )
    };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_scratch_copy_ccp_debits` succeeded and wrote length and prefix [0..2].
    unsafe {
        assert_eq!(copy_debits_len.assume_init(), 2);
        assert_eq!(copy_debits[0].assume_init().account_id, 10);
    }

    // 4. Pure uninitialized single-struct outputs + error detail with only struct_size initialized.
    let defaults = liq_linear_instrument_rates_t {
        im_rate_num: 1_i128.into(),
        mm_rate_num: 1_i128.into(),
        rate_den: 10_i128.into(),
    };
    let mut model_uninit = MaybeUninit::<*mut liq_linear_model_t>::uninit();
    // SAFETY: `defaults` and `model_uninit` are valid non-overlapping pointers.
    let rc =
        unsafe { liq_linear_model_create(ptr::null(), 0, &defaults, model_uninit.as_mut_ptr()) };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_linear_model_create` succeeded.
    let model = unsafe { model_uninit.assume_init() };

    let mut rates_out = MaybeUninit::<liq_linear_instrument_rates_t>::uninit();
    // SAFETY: `model` is live and `rates_out` is writable uninitialized memory.
    let rc = unsafe { liq_linear_model_rates_for(model, 99, rates_out.as_mut_ptr()) };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_linear_model_rates_for` succeeded.
    assert_eq!(unsafe { rates_out.assume_init() }, defaults);

    let mut im_out = MaybeUninit::<liq_i128_t>::uninit();
    // SAFETY: Intentionally passing `out_im == out_mm` to test overlap rejection before `&mut`.
    let rc = unsafe {
        liq_linear_model_margin_for(
            model,
            ptr::null(),
            0,
            im_out.as_mut_ptr(),
            im_out.as_mut_ptr(),
        )
    };
    assert_eq!(rc, LIQ_STATUS_INVALID_PARAMETERS);

    let mut err_detail = MaybeUninit::<liq_error_detail_t>::uninit();
    // SAFETY: Only `struct_size` at offset 0 is initialized; trailing fields/padding remain uninit.
    unsafe {
        ptr::addr_of_mut!((*err_detail.as_mut_ptr()).struct_size)
            .write(size_of::<liq_error_detail_t>() as u32);
    }
    // SAFETY: `err_detail` has `struct_size` initialized and is writable.
    let rc = unsafe { liq_last_error_detail(err_detail.as_mut_ptr()) };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_last_error_detail` succeeded and initialized all fields.
    let err_status = unsafe { err_detail.assume_init().status };
    assert_eq!(err_status, LIQ_STATUS_INVALID_PARAMETERS);

    // 5. liq_plan_closeout + liq_plan_adl with uninit [MaybeUninit<liq_intent_t>; 8] and cap > needed.
    let pos = liq_position_snapshot_t {
        instrument_id: 1,
        quantity_lots: 20,
        lot_size: 1,
        estimated_slippage_bps: 10,
        _pad0: 0,
        mark_price_ticks: 100_u128.into(),
        index_price_ticks: 100_u128.into(),
        tick_size: 1_u128.into(),
        contract_num: 1_i128.into(),
        contract_den: 1_i128.into(),
        initial_margin: 200_i128.into(),
        maintenance_margin: 100_i128.into(),
        estimated_cash_release_per_lot: 0_i128.into(),
        delta_notional: 2000_i128.into(),
    };
    let snap = liq_account_snapshot_t {
        struct_size: size_of::<liq_account_snapshot_t>() as u32,
        marks_known: 1,
        _pad0: [0; 3],
        cash: 100_i128.into(),
        equity: 70_i128.into(),
        collateral: 70_i128.into(),
        initial_margin: 200_i128.into(),
        maintenance_margin: 100_i128.into(),
    };
    let cfg = liq_closeout_config_t {
        struct_size: size_of::<liq_closeout_config_t>() as u32,
        policy_kind: liq_closeout_policy_kind_t::LIQ_CLOSEOUT_POLICY_STEPPED_BOOK_SWEEP as u32,
        ordering: liq_closeout_ordering_t::LIQ_CLOSEOUT_ORDER_LARGEST_MAINTENANCE as u32,
        target: liq_closeout_target_t::LIQ_CLOSEOUT_TARGET_MAINTENANCE as u32,
        non_monotone_grid_steps: 0,
        reference_mode: liq_reference_price_mode_t::LIQ_REF_PRICE_INDEX as u32,
        max_search_evals: 32,
        tif: liq_close_tif_t::LIQ_CLOSE_TIF_IOC as u32,
        allow_non_monotone_fallback: 0,
        _pad0: [0; 7],
        max_levels: 4,
        auction_id: 0,
        duration_ns: 0,
        backstop_pool_id: 0,
        reserve_price_ticks: 0_u128.into(),
        max_slippage_num: 5_u128.into(),
        max_slippage_den: 100_u128.into(),
        taker_fee_num: 1_i128.into(),
        taker_fee_den: 1000_i128.into(),
    };
    let bids = [liq_liquidity_level_t {
        price_ticks: 100_u128.into(),
        qty_lots: 20,
    }];
    let instr = [liq_book_instrument_t {
        instrument_id: 1,
        bids: bids.as_ptr(),
        bids_len: bids.len(),
        asks: ptr::null(),
        asks_len: 0,
    }];
    let book = liq_book_snapshot_t {
        struct_size: size_of::<liq_book_snapshot_t>() as u32,
        _pad0: 0,
        instruments: instr.as_ptr(),
        instruments_len: instr.len(),
    };
    let mut close_intents = [const { MaybeUninit::<liq_intent_t>::uninit() }; 8];
    let mut close_len = MaybeUninit::<usize>::uninit();
    let mut close_plan = MaybeUninit::<liq_closeout_plan_t>::uninit();
    // SAFETY: Only `struct_size` at offset 0 is initialized.
    unsafe {
        ptr::addr_of_mut!((*close_plan.as_mut_ptr()).struct_size)
            .write(size_of::<liq_closeout_plan_t>() as u32);
    }
    // SAFETY: All pointers are valid, non-overlapping, and output buffers are writable MaybeUninit.
    let rc = unsafe {
        liq_plan_closeout(
            scratch,
            501,
            10,
            42,
            0,
            &snap,
            0,
            0,
            &pos,
            1,
            ptr::null(),
            0,
            &cfg,
            model,
            &book,
            close_intents.as_mut_ptr().cast::<liq_intent_t>(),
            close_intents.len(),
            close_len.as_mut_ptr(),
            close_plan.as_mut_ptr(),
        )
    };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_plan_closeout` succeeded and wrote length, plan, and prefix [0..1].
    unsafe {
        assert_eq!(close_len.assume_init(), 1);
        assert_eq!(close_plan.assume_init().intents_count, 1);
        assert_eq!(close_intents[0].assume_init().qty_lots, 14);
    }

    let cands = [liq_adl_candidate_t {
        account_id: 101,
        position_lots: -5,
        in_liquidation: 0,
        _pad0: [0; 7],
        mark_value_quanta: 500_i128.into(),
        basis_quanta: 400_i128.into(),
        upnl_quanta: 100_i128.into(),
        collateral_quanta: 500_i128.into(),
        equity_quanta: 500_i128.into(),
        margin_quanta: 50_i128.into(),
        shortfall_x_quanta: 0_i128.into(),
    }];
    let adl_instr = [liq_adl_instrument_input_t {
        instrument_id: 1,
        bankrupt_qty_lots: 5,
        lot_size: 1,
        is_option: 0,
        _pad0: [0; 7],
        mark_price_ticks: 100_u128.into(),
        contract_num: 1_i128.into(),
        contract_den: 1_i128.into(),
        candidates: cands.as_ptr(),
        candidates_len: cands.len(),
    }];
    let adl_pol = liq_adl_policy_t {
        struct_size: size_of::<liq_adl_policy_t>() as u32,
        kind: liq_adl_policy_kind_t::LIQ_ADL_POLICY_ADR0014 as u32,
        leftover_policy: 0,
        _pad0: 0,
        max_shift_num: 1_i128.into(),
        max_shift_den: 2_i128.into(),
    };
    let mut adl_intents = [const { MaybeUninit::<liq_intent_t>::uninit() }; 8];
    let mut adl_len = MaybeUninit::<usize>::uninit();
    let mut adl_plan = MaybeUninit::<liq_adl_plan_t>::uninit();
    // SAFETY: Only `struct_size` at offset 0 is initialized.
    unsafe {
        ptr::addr_of_mut!((*adl_plan.as_mut_ptr()).struct_size)
            .write(size_of::<liq_adl_plan_t>() as u32);
    }
    // SAFETY: All pointers are valid, non-overlapping, and output buffers are writable MaybeUninit.
    let rc = unsafe {
        liq_plan_adl(
            scratch,
            701,
            2,
            5,
            0,
            ptr::null(),
            0,
            1_i128.into(),
            adl_instr.as_ptr(),
            adl_instr.len(),
            &adl_pol,
            adl_intents.as_mut_ptr().cast::<liq_intent_t>(),
            adl_intents.len(),
            adl_len.as_mut_ptr(),
            adl_plan.as_mut_ptr(),
        )
    };
    assert_eq!(rc, LIQ_STATUS_OK);
    // SAFETY: `liq_plan_adl` succeeded and wrote length, plan, and prefix [0..needed].
    unsafe {
        let n = adl_len.assume_init();
        assert!((1..=2).contains(&n));
        assert_eq!(adl_plan.assume_init().intents_count, n as u64);
        assert_eq!(adl_intents[0].assume_init().account, 2);
    }

    // SAFETY: Handles were allocated by `liq_linear_model_create` and `liq_scratch_create`.
    unsafe {
        liq_linear_model_destroy(model);
        liq_scratch_destroy(scratch);
    }
}

#[cfg(not(miri))]
#[test]
fn cbindgen_header_has_zero_drift() {
    use std::path::PathBuf;
    use std::process::Command;

    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg_path = crate_dir.join("cbindgen.toml");
    let header_path = crate_dir.join("include/liquidation.h");

    let Ok(output) = Command::new("cbindgen")
        .arg("--config")
        .arg(&cfg_path)
        .arg("--crate")
        .arg("liquidation-ffi")
        .current_dir(crate_dir.parent().unwrap())
        .output()
    else {
        // cbindgen binary not installed in this environment; Makefile `ffi-header-check` enforces CI.
        return;
    };
    assert!(
        output.status.success(),
        "cbindgen failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let generated = String::from_utf8(output.stdout).expect("cbindgen stdout utf8");
    let checked_in = std::fs::read_to_string(&header_path).expect("read include/liquidation.h");
    assert_eq!(
        generated, checked_in,
        "liquidation-ffi/include/liquidation.h drifted from cbindgen output"
    );
}
