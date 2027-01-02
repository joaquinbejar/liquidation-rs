#include <assert.h>
#include <limits.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "liquidation.h"

/* ---- 1. C11 ABI Layout Canaries (ADR 0006) ---- */
_Static_assert(sizeof(liq_u128_t) == 16 && _Alignof(liq_u128_t) == 8, "liq_u128_t layout");
_Static_assert(sizeof(liq_i128_t) == 16 && _Alignof(liq_i128_t) == 8, "liq_i128_t layout");
_Static_assert(sizeof(liq_intent_t) == 152 && _Alignof(liq_intent_t) == 8, "liq_intent_t layout");
_Static_assert(offsetof(liq_intent_t, price_ticks) == 88, "liq_intent_t.price_ticks offset");
_Static_assert(offsetof(liq_intent_t, amount) == 104, "liq_intent_t.amount offset");
_Static_assert(offsetof(liq_intent_t, amount2) == 120, "liq_intent_t.amount2 offset");
_Static_assert(offsetof(liq_intent_t, tif) == 136, "liq_intent_t.tif offset");
_Static_assert(sizeof(liq_plan_header_t) == 40 && _Alignof(liq_plan_header_t) == 8,
               "liq_plan_header_t layout");
_Static_assert(sizeof(liq_linear_instrument_rates_t) == 48 &&
                   _Alignof(liq_linear_instrument_rates_t) == 8,
               "liq_linear_instrument_rates_t layout");

static bool u128_eq(liq_u128_t a, liq_u128_t b) { return a.lo == b.lo && a.hi == b.hi; }
static bool i128_eq(liq_i128_t a, liq_i128_t b) { return a.lo == b.lo && a.hi == b.hi; }

static liq_account_snapshot_t make_snapshot(liq_i128_t cash,
                                            liq_i128_t equity,
                                            liq_i128_t collateral,
                                            liq_i128_t im,
                                            liq_i128_t mm,
                                            uint8_t marks_known) {
    liq_account_snapshot_t s;
    memset(&s, 0, sizeof(s));
    s.struct_size = (uint32_t)sizeof(s);
    s.marks_known = marks_known;
    s.cash = cash;
    s.equity = equity;
    s.collateral = collateral;
    s.initial_margin = im;
    s.maintenance_margin = mm;
    return s;
}

static liq_position_snapshot_t make_position(uint64_t instrument_id,
                                             int64_t qty_lots,
                                             uint64_t mark_ticks,
                                             uint64_t index_ticks) {
    liq_position_snapshot_t p;
    memset(&p, 0, sizeof(p));
    p.instrument_id = instrument_id;
    p.quantity_lots = qty_lots;
    p.lot_size = 1;
    p.estimated_slippage_bps = 10;
    p.mark_price_ticks = liq_u128_from_u64(mark_ticks);
    p.index_price_ticks = liq_u128_from_u64(index_ticks);
    p.tick_size = liq_u128_from_u64(1);
    p.contract_num = liq_i128_from_i64(1);
    p.contract_den = liq_i128_from_i64(1);
    p.initial_margin = liq_i128_from_i64(200);
    p.maintenance_margin = liq_i128_from_i64(100);
    p.estimated_cash_release_per_lot = liq_i128_from_i64(0);
    p.delta_notional = liq_i128_from_i64(2000);
    return p;
}

static void assert_intent_unused_zero(const liq_intent_t *it) {
    assert(it->_pad[0] == 0);
    switch (it->kind) {
        case LIQ_INTENT_CANCEL_RESTING_ORDERS:
            assert((it->flags & LIQ_INTENT_FLAG_HAS_ACCOUNT) != 0);
            assert(it->counterparty == 0 && it->instrument_id == 0 && it->asset == 0);
            assert(it->auction_id == 0 && it->bidder_account == 0 && it->backstop_pool_id == 0);
            assert(it->qty_lots == 0 && it->duration_ns == 0);
            assert(u128_eq(it->price_ticks, liq_u128_from_u64(0)));
            assert(i128_eq(it->amount, liq_i128_from_i64(0)));
            assert(i128_eq(it->amount2, liq_i128_from_i64(0)));
            assert(it->tif == 0 && it->cancel_reason == 0 && it->inflow_source == 0);
            assert(it->is_sell == 0 && it->reduce_only == 0 && it->at_mark == 0);
            break;
        case LIQ_INTENT_CCP_SOCIALIZED_RESIDUAL:
            assert((it->flags & LIQ_INTENT_FLAG_HAS_ACCOUNT) == 0);
            assert(it->account == 0);
            assert(it->counterparty == 0 && it->instrument_id == 0 && it->asset == 0);
            assert(it->auction_id == 0 && it->bidder_account == 0 && it->backstop_pool_id == 0);
            assert(it->qty_lots == 0 && it->duration_ns == 0);
            assert(u128_eq(it->price_ticks, liq_u128_from_u64(0)));
            assert(i128_eq(it->amount2, liq_i128_from_i64(0)));
            assert(it->tif == 0 && it->cancel_reason == 0 && it->inflow_source == 0);
            assert(it->is_sell == 0 && it->reduce_only == 0 && it->at_mark == 0);
            break;
        default:
            assert((it->flags & LIQ_INTENT_FLAG_HAS_ACCOUNT) != 0);
            break;
    }
}

static void test_versions_and_i128_edges(void) {
    liq_abi_version_t ver = liq_abi_version();
    assert(ver.major == LIQ_ABI_MAJOR);
    assert(ver.minor == LIQ_ABI_MINOR);
    assert(ver.major == 0u && ver.minor == 1u && ver.feature_flags == 0u);
    assert(liq_crate_version() != NULL && strlen(liq_crate_version()) > 0);
    assert(strcmp(liq_status_name(LIQ_STATUS_OK), "LIQ_STATUS_OK") == 0);

    /* liq_i128_t edge cases: 0, +-1, INT64_MIN, INT64_MAX, +-2^64, i128::MIN, i128::MAX, u128::MAX */
    liq_i128_t i_min = liq_i128_from_parts(0ULL, INT64_MIN);
    liq_i128_t i_max = liq_i128_from_parts(UINT64_MAX, INT64_MAX);
    liq_i128_t pos_2_64 = liq_i128_from_parts(0ULL, 1LL);
    liq_i128_t neg_2_64 = liq_i128_from_parts(0ULL, -1LL);
    liq_i128_t zero = liq_i128_from_i64(0);
    liq_i128_t one = liq_i128_from_i64(1);
    liq_i128_t neg_one = liq_i128_from_i64(-1);

    liq_insurance_draw_t draw;
    draw.struct_size = (uint32_t)sizeof(draw);
    assert(liq_compute_insurance_draw(i_min, one, &draw) == LIQ_STATUS_OK);
    assert(i128_eq(draw.drawn, zero) && i128_eq(draw.remaining_shortfall, zero));

    assert(liq_compute_insurance_draw(i_max, pos_2_64, &draw) == LIQ_STATUS_OK);
    assert(i128_eq(draw.drawn, pos_2_64));
    assert(i128_eq(draw.remaining_shortfall, liq_i128_from_parts(UINT64_MAX, INT64_MAX - 1)));

    assert(liq_compute_insurance_draw(neg_2_64, i_max, &draw) == LIQ_STATUS_OK);
    assert(i128_eq(draw.drawn, zero) && i128_eq(draw.remaining_shortfall, zero));

    assert(liq_compute_insurance_draw(liq_i128_from_i64(INT64_MAX),
                                      liq_i128_from_i64(INT64_MIN), &draw) == LIQ_STATUS_OK);
    assert(i128_eq(draw.drawn, zero));
    assert(i128_eq(draw.remaining_shortfall, liq_i128_from_i64(INT64_MAX)));

    liq_account_snapshot_t snap_neg = make_snapshot(neg_one, one, one, one, one, 1);
    uint32_t health = 99;
    assert(liq_assess_health(&snap_neg, 0, 0, &health) == LIQ_STATUS_OK);
    assert(health == LIQ_HEALTH_BANKRUPT);

    liq_penalty_split_config_t pcfg = {
        .struct_size = (uint32_t)sizeof(liq_penalty_split_config_t),
        .liquidator_bps = 10000,
        .insurance_bps = 0,
        .venue_bps = 0,
        .insurance_inflows_enabled = 0,
    };
    liq_penalty_split_t split;
    memset(&split, 0, sizeof(split));
    split.struct_size = (uint32_t)sizeof(split);
    liq_u128_t u_max = liq_u128_from_parts(UINT64_MAX, UINT64_MAX);
    assert(liq_split_liquidation_penalty(u_max, &pcfg, &split) == LIQ_STATUS_OK);
    assert(u128_eq(split.liquidator_quanta, u_max));
}

static void test_exact_rational_linear_model(void) {
    /* Exact 1/3 MM, 2/3 IM for instrument 10; non-zero default_rates (1/10 IM, 1/20 MM) for unknown */
    liq_linear_instrument_entry_t entries[1] = {{
        .instrument_id = 10,
        .rates = {
            .im_rate_num = liq_i128_from_i64(2),
            .mm_rate_num = liq_i128_from_i64(1),
            .rate_den = liq_i128_from_i64(3),
        },
    }};
    liq_linear_instrument_rates_t defaults = {
        .im_rate_num = liq_i128_from_i64(1),
        .mm_rate_num = liq_i128_from_i64(1),
        .rate_den = liq_i128_from_i64(20),
    };
    liq_linear_model_t *model = NULL;
    assert(liq_linear_model_create(entries, 1, &defaults, &model) == LIQ_STATUS_OK);
    assert(model != NULL);

    liq_linear_instrument_rates_t got_rates;
    assert(liq_linear_model_rates_for(model, 10, &got_rates) == LIQ_STATUS_OK);
    assert(i128_eq(got_rates.rate_den, liq_i128_from_i64(3)));
    assert(liq_linear_model_rates_for(model, 999, &got_rates) == LIQ_STATUS_OK);
    assert(i128_eq(got_rates.rate_den, liq_i128_from_i64(20)));

    /* Position on instrument 10: 1 lot * 100 ticks -> notional 100.
     * IM = ceil(100 * 2 / 3) = 67, MM = ceil(100 * 1 / 3) = 34.
     * Unknown instrument 999: 1 lot * 100 ticks -> notional 100.
     * IM = ceil(100 * 1 / 20) = 5, MM = ceil(100 * 1 / 20) = 5.
     * Combined IM = 72, MM = 39.
     */
    liq_position_snapshot_t pos[2] = {
        make_position(10, 1, 100, 100),
        make_position(999, -1, 100, 100),
    };
    liq_i128_t im = {0, 0}, mm = {0, 0};
    assert(liq_linear_model_position_margin(model, &pos[0], &im, &mm) == LIQ_STATUS_OK);
    assert(i128_eq(im, liq_i128_from_i64(67)) && i128_eq(mm, liq_i128_from_i64(34)));

    assert(liq_linear_model_margin_for(model, pos, 2, &im, &mm) == LIQ_STATUS_OK);
    assert(i128_eq(im, liq_i128_from_i64(72)) && i128_eq(mm, liq_i128_from_i64(39)));

    liq_linear_model_destroy(model);
}

static void test_two_phase_batch_closeout_copy_and_header_validation(void) {
    liq_scratch_t *scratch = NULL;
    assert(liq_scratch_create(8, 32, 8, &scratch) == LIQ_STATUS_OK);

    /* 1. Fresh scratch with needed == 0 (empty batch) succeeds even with (NULL, 0). */
    size_t out_intents_len = 99;
    size_t out_due_len = 99;
    liq_batch_plan_t bplan;
    memset(&bplan, 0, sizeof(bplan));
    bplan.struct_size = (uint32_t)sizeof(bplan);
    assert(liq_plan_batch(scratch, NULL, 0, 1, NULL, 0, &out_intents_len, NULL, 0, &out_due_len,
                          &bplan) == LIQ_STATUS_OK);
    assert(out_intents_len == 0 && out_due_len == 0 && bplan.result_gen == 1);

    liq_plan_meta_t meta;
    memset(&meta, 0, sizeof(meta));
    meta.struct_size = (uint32_t)sizeof(meta);
    assert(liq_scratch_copy_intents(scratch, bplan.result_gen, NULL, 0, &out_intents_len, &meta) ==
           LIQ_STATUS_OK);
    assert(out_intents_len == 0 && meta.plan_kind == LIQ_PENDING_BATCH);

    /* (NULL, cap > 0) must return LIQ_STATUS_NULL_POINTER. */
    assert(liq_scratch_copy_intents(scratch, bplan.result_gen, NULL, 1, &out_intents_len, NULL) ==
           LIQ_STATUS_NULL_POINTER);

    /* 2. start_intent_id = UINT64_MAX with [7, 7] succeeds (1 deduplicated cancel). */
    uint64_t dup_due[2] = {7, 7};
    liq_intent_t one_intent[2];
    uint64_t one_due[2];
    bplan.struct_size = (uint32_t)sizeof(bplan);
    assert(liq_plan_batch(scratch, dup_due, 2, UINT64_MAX, one_intent, 2, &out_intents_len,
                          one_due, 2, &out_due_len, &bplan) == LIQ_STATUS_OK);
    assert(out_intents_len == 1 && out_due_len == 1);
    assert(one_intent[0].kind == LIQ_INTENT_CANCEL_RESTING_ORDERS);
    assert(one_intent[0].intent_id == UINT64_MAX && one_intent[0].account == 7);
    assert(one_due[0] == 7);
    assert_intent_unused_zero(&one_intent[0]);

    /* 3. start_intent_id = UINT64_MAX with [7, 8] returns ARITHMETIC_OVERFLOW and leaves no pending result. */
    uint64_t two_due[2] = {7, 8};
    bplan.struct_size = (uint32_t)sizeof(bplan);
    assert(liq_plan_batch(scratch, two_due, 2, UINT64_MAX, one_intent, 2, &out_intents_len,
                          one_due, 2, &out_due_len, &bplan) == LIQ_STATUS_ARITHMETIC_OVERFLOW);
    assert(liq_scratch_copy_intents(scratch, bplan.result_gen, one_intent, 2, &out_intents_len,
                                    NULL) == LIQ_STATUS_NO_PENDING_RESULT);

    /* 4. Two short copies followed by sufficient copy via liq_scratch_copy_intents. */
    uint64_t three_due[3] = {30, 10, 20};
    bplan.struct_size = (uint32_t)sizeof(bplan);
    assert(liq_plan_batch(scratch, three_due, 3, 100, NULL, 0, &out_intents_len, NULL, 0,
                          &out_due_len, &bplan) == LIQ_STATUS_BUFFER_TOO_SMALL);
    assert(out_intents_len == 3 && out_due_len == 3);
    uint64_t saved_gen = bplan.result_gen;

    liq_intent_t small_buf[2];
    assert(liq_scratch_copy_intents(scratch, saved_gen, small_buf, 1, &out_intents_len, NULL) ==
           LIQ_STATUS_BUFFER_TOO_SMALL);
    assert(out_intents_len == 3);
    assert(liq_scratch_copy_intents(scratch, saved_gen, small_buf, 2, &out_intents_len, NULL) ==
           LIQ_STATUS_BUFFER_TOO_SMALL);
    assert(out_intents_len == 3);

    liq_intent_t full_buf[3];
    meta.struct_size = (uint32_t)sizeof(meta);
    assert(liq_scratch_copy_intents(scratch, saved_gen, full_buf, 3, &out_intents_len, &meta) ==
           LIQ_STATUS_OK);
    assert(out_intents_len == 3);
    assert(full_buf[0].account == 10 && full_buf[1].account == 20 && full_buf[2].account == 30);
    assert(full_buf[0].intent_id == 100 && full_buf[1].intent_id == 101 &&
           full_buf[2].intent_id == 102);

    uint64_t due_buf[3];
    assert(liq_scratch_copy_batch_queue(scratch, saved_gen, NULL, 0, &out_due_len) ==
           LIQ_STATUS_BUFFER_TOO_SMALL);
    assert(out_due_len == 3);
    assert(liq_scratch_copy_batch_queue(scratch, saved_gen, due_buf, 3, &out_due_len) ==
           LIQ_STATUS_OK);
    assert(due_buf[0] == 10 && due_buf[1] == 20 && due_buf[2] == 30);

    /* 5. Plan closeout (3-lot x 1-level vs 1-lot x 3-level books) + copying Plan A after failed Plan B. */
    liq_linear_instrument_rates_t defaults = {
        .im_rate_num = liq_i128_from_i64(10),
        .mm_rate_num = liq_i128_from_i64(5),
        .rate_den = liq_i128_from_i64(100),
    };
    liq_linear_model_t *model = NULL;
    assert(liq_linear_model_create(NULL, 0, &defaults, &model) == LIQ_STATUS_OK);

    liq_position_snapshot_t pos = make_position(1, 20, 100, 100);
    liq_account_snapshot_t snap = make_snapshot(
        liq_i128_from_i64(100), liq_i128_from_i64(70), liq_i128_from_i64(70),
        liq_i128_from_i64(200), liq_i128_from_i64(100), 1);

    liq_closeout_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    cfg.policy_kind = LIQ_CLOSEOUT_POLICY_STEPPED_BOOK_SWEEP;
    cfg.ordering = LIQ_CLOSEOUT_ORDER_LARGEST_MAINTENANCE;
    cfg.target = LIQ_CLOSEOUT_TARGET_MAINTENANCE;
    cfg.reference_mode = LIQ_REF_PRICE_INDEX;
    cfg.max_slippage_num = liq_u128_from_u64(5);
    cfg.max_slippage_den = liq_u128_from_u64(100);
    cfg.max_levels = 4;
    cfg.taker_fee_num = liq_i128_from_i64(1);
    cfg.taker_fee_den = liq_i128_from_i64(1000);
    cfg.max_search_evals = 32;
    cfg.tif = LIQ_CLOSE_TIF_IOC;

    liq_liquidity_level_t bids_3x1[1] = {{.price_ticks = liq_u128_from_u64(100), .qty_lots = 20}};
    liq_book_instrument_t instr_3x1[1] = {
        {.instrument_id = 1, .bids = bids_3x1, .bids_len = 1, .asks = NULL, .asks_len = 0}};
    liq_book_snapshot_t book_3x1 = {
        .struct_size = (uint32_t)sizeof(liq_book_snapshot_t),
        .instruments = instr_3x1,
        .instruments_len = 1,
    };

    liq_intent_t c_intents[8];
    liq_closeout_plan_t cplan;
    memset(&cplan, 0, sizeof(cplan));
    cplan.struct_size = (uint32_t)sizeof(cplan);
    assert(liq_plan_closeout(scratch, 501, 10, 42, 0, &snap, 0, 0, &pos, 1, NULL, 0, &cfg, model,
                             &book_3x1, c_intents, 8, &out_intents_len, &cplan) == LIQ_STATUS_OK);
    assert(cplan.outcome == LIQ_CLOSEOUT_OUTCOME_TARGET_MET);
    assert(out_intents_len == 1);
    assert(c_intents[0].kind == LIQ_INTENT_SUBMIT_CLOSE_ORDER);
    assert(c_intents[0].qty_lots == 7);
    assert_intent_unused_zero(&c_intents[0]);
    uint64_t plan_a_gen = cplan.result_gen;

    /* Validate header (AccountId, StalePlan, OpenOrders, PositionDigest) */
    uint64_t digest = 0;
    assert(liq_position_digest(&pos, 1, &digest) == LIQ_STATUS_OK);
    assert(cplan.header.expected_position_digest == digest);
    assert(liq_plan_header_validate(&cplan.header, 10, 42, 0, digest) == LIQ_STATUS_OK);

    assert(liq_plan_header_validate(&cplan.header, 10, 43, 0, digest) == LIQ_STATUS_STALE_PLAN);
    liq_error_detail_t detail;
    memset(&detail, 0, sizeof(detail));
    detail.struct_size = (uint32_t)sizeof(detail);
    assert(liq_last_error_detail(&detail) == LIQ_STATUS_OK);
    assert(detail.status == LIQ_STATUS_STALE_PLAN);
    assert(detail.stale_expected_seq == 42 && detail.stale_actual_seq == 43);
    assert(liq_last_error_message() != NULL && strlen(liq_last_error_message()) > 0);

    assert(liq_plan_header_validate(&cplan.header, 10, 42, 2, digest) ==
           LIQ_STATUS_PLAN_PRECONDITION_MISMATCH);
    assert(liq_last_error_detail(&detail) == LIQ_STATUS_OK);
    assert(detail.precondition_field == LIQ_PRECONDITION_OPEN_ORDERS);
    assert(detail.precondition_expected == 0 && detail.precondition_actual == 2);

    /* 1-lot x 3-level book (3 levels of 3 lots each -> emits multiple level close orders). */
    liq_liquidity_level_t bids_1x3[3] = {
        {.price_ticks = liq_u128_from_u64(100), .qty_lots = 3},
        {.price_ticks = liq_u128_from_u64(99), .qty_lots = 3},
        {.price_ticks = liq_u128_from_u64(98), .qty_lots = 3},
    };
    liq_book_instrument_t instr_1x3[1] = {
        {.instrument_id = 1, .bids = bids_1x3, .bids_len = 3, .asks = NULL, .asks_len = 0}};
    liq_book_snapshot_t book_1x3 = {
        .struct_size = (uint32_t)sizeof(liq_book_snapshot_t),
        .instruments = instr_1x3,
        .instruments_len = 1,
    };
    assert(liq_plan_closeout(scratch, 502, 10, 42, 0, &snap, 0, 0, &pos, 1, NULL, 0, &cfg, model,
                             &book_1x3, c_intents, 8, &out_intents_len, &cplan) == LIQ_STATUS_OK);
    assert(out_intents_len == 3);
    plan_a_gen = cplan.result_gen;

    /* Phase-aware closeout: Active + Flat closes healthy account with open position. */
    liq_account_snapshot_t healthy_snap = make_snapshot(
        liq_i128_from_i64(500), liq_i128_from_i64(500), liq_i128_from_i64(500),
        liq_i128_from_i64(200), liq_i128_from_i64(100), 1);
    liq_closeout_config_t flat_cfg = cfg;
    flat_cfg.policy_kind = LIQ_CLOSEOUT_POLICY_STEPPED_BOOK_SWEEP;
    flat_cfg.target = LIQ_CLOSEOUT_TARGET_FLAT;
    liq_phase_state_t active_phase;
    memset(&active_phase, 0, sizeof(active_phase));
    active_phase.struct_size = (uint32_t)sizeof(active_phase);
    active_phase.kind = LIQ_PHASE_ACTIVE;
    assert(liq_plan_closeout_for_phase(scratch, 503, 10, 43, 0, &healthy_snap, 0, 0, &active_phase,
                                       &pos, 1, NULL, 0, &flat_cfg, model, &book_3x1, c_intents,
                                       8, &out_intents_len, &cplan) == LIQ_STATUS_OK);
    assert(cplan.outcome == LIQ_CLOSEOUT_OUTCOME_TARGET_MET && out_intents_len == 1 &&
           c_intents[0].qty_lots == 20);
    plan_a_gen = cplan.result_gen;

    /* Now start Plan B that fails (unsorted book instruments) -> Plan A is invalidated! */
    liq_book_instrument_t bad_instrs[2] = {
        {.instrument_id = 5, .bids = NULL, .bids_len = 0, .asks = NULL, .asks_len = 0},
        {.instrument_id = 5, .bids = NULL, .bids_len = 0, .asks = NULL, .asks_len = 0},
    };
    liq_book_snapshot_t bad_book = {
        .struct_size = (uint32_t)sizeof(liq_book_snapshot_t),
        .instruments = bad_instrs,
        .instruments_len = 2,
    };
    assert(liq_plan_closeout(scratch, 504, 10, 44, 0, &snap, 0, 0, &pos, 1, NULL, 0, &cfg, model,
                             &bad_book, c_intents, 8, &out_intents_len,
                             &cplan) == LIQ_STATUS_INVALID_PARAMETERS);
    assert(liq_scratch_copy_intents(scratch, plan_a_gen, c_intents, 8, &out_intents_len, NULL) ==
           LIQ_STATUS_NO_PENDING_RESULT);

    /* Unsorted bid levels (ascending instead of descending) -> LIQ_STATUS_INVALID_PARAMETERS. */
    liq_liquidity_level_t bad_bids[2] = {
        {.price_ticks = liq_u128_from_u64(98), .qty_lots = 1},
        {.price_ticks = liq_u128_from_u64(100), .qty_lots = 1},
    };
    liq_book_instrument_t bad_bid_instr[1] = {
        {.instrument_id = 1, .bids = bad_bids, .bids_len = 2, .asks = NULL, .asks_len = 0}};
    liq_book_snapshot_t bad_bid_book = {
        .struct_size = (uint32_t)sizeof(liq_book_snapshot_t),
        .instruments = bad_bid_instr,
        .instruments_len = 1,
    };
    assert(liq_plan_closeout(scratch, 505, 10, 44, 0, &snap, 0, 0, &pos, 1, NULL, 0, &cfg, model,
                             &bad_bid_book, c_intents, 8, &out_intents_len,
                             &cplan) == LIQ_STATUS_INVALID_PARAMETERS);

    liq_linear_model_destroy(model);
    liq_scratch_destroy(scratch);
}

static void test_all_remaining_intents_and_backstop(void) {
    liq_scratch_t *scratch = NULL;
    assert(liq_scratch_create(8, 32, 16, &scratch) == LIQ_STATUS_OK);

    liq_linear_instrument_rates_t defaults = {
        .im_rate_num = liq_i128_from_i64(10),
        .mm_rate_num = liq_i128_from_i64(5),
        .rate_den = liq_i128_from_i64(100),
    };
    liq_linear_model_t *model = NULL;
    assert(liq_linear_model_create(NULL, 0, &defaults, &model) == LIQ_STATUS_OK);

    liq_intent_t intents[16];
    size_t intents_len = 0;

    /* Variant 2: SubmitSpotCollateralSale via liq_plan_collateral_waterfall */
    liq_collateral_priority_t prios[1] = {{
        .asset_id = 55,
        .available_lots = 10,
        .min_lot = 1,
        .lot_size = 1,
        .reference_mode = LIQ_REF_PRICE_INDEX,
        .contract_num = liq_i128_from_i64(1),
        .contract_den = liq_i128_from_i64(1),
        .index_price_ticks = liq_u128_from_u64(100),
        .mark_price_ticks = liq_u128_from_u64(100),
        .tick_size = liq_u128_from_u64(1),
        .credited_collateral_per_lot = liq_i128_from_i64(0),
        .max_slippage_num = liq_u128_from_u64(10),
        .max_slippage_den = liq_u128_from_u64(100),
    }};
    liq_liquidity_level_t spot_bids[1] = {{.price_ticks = liq_u128_from_u64(100), .qty_lots = 10}};
    liq_book_instrument_t spot_instr[1] = {
        {.instrument_id = 55, .bids = spot_bids, .bids_len = 1, .asks = NULL, .asks_len = 0}};
    liq_book_snapshot_t spot_book = {
        .struct_size = (uint32_t)sizeof(liq_book_snapshot_t),
        .instruments = spot_instr,
        .instruments_len = 1,
    };
    liq_waterfall_summary_t wf;
    memset(&wf, 0, sizeof(wf));
    wf.struct_size = (uint32_t)sizeof(wf);
    assert(liq_plan_collateral_waterfall(scratch, 2, prios, 1, &spot_book, liq_i128_from_i64(250),
                                         liq_i128_from_i64(0), 4, liq_i128_from_i64(0),
                                         liq_i128_from_i64(1000), 1, intents, 16, &intents_len,
                                         &wf) == LIQ_STATUS_OK);
    assert(intents_len == 1 && intents[0].kind == LIQ_INTENT_SUBMIT_SPOT_COLLATERAL_SALE);
    assert_intent_unused_zero(&intents[0]);

    /* Variants 4 & 7: StartAuction & TransferToBackstop via liq_plan_closeout */
    liq_account_snapshot_t bankrupt_snap = make_snapshot(
        liq_i128_from_i64(-100), liq_i128_from_i64(-100), liq_i128_from_i64(0),
        liq_i128_from_i64(200), liq_i128_from_i64(100), 1);
    liq_position_snapshot_t pos = make_position(1, 5, 100, 100);
    liq_closeout_config_t auc_cfg;
    memset(&auc_cfg, 0, sizeof(auc_cfg));
    auc_cfg.struct_size = (uint32_t)sizeof(auc_cfg);
    auc_cfg.policy_kind = LIQ_CLOSEOUT_POLICY_START_DUTCH_AUCTION;
    auc_cfg.reference_mode = LIQ_REF_PRICE_INDEX;
    auc_cfg.max_slippage_num = liq_u128_from_u64(5);
    auc_cfg.max_slippage_den = liq_u128_from_u64(100);
    auc_cfg.max_levels = 4;
    auc_cfg.taker_fee_num = liq_i128_from_i64(1);
    auc_cfg.taker_fee_den = liq_i128_from_i64(1000);
    auc_cfg.max_search_evals = 16;
    auc_cfg.auction_id = 901;
    auc_cfg.duration_ns = 5000000ULL;
    auc_cfg.reserve_price_ticks = liq_u128_from_u64(100);
    liq_closeout_plan_t cplan;
    cplan.struct_size = (uint32_t)sizeof(cplan);
    assert(liq_plan_closeout(scratch, 1, 2, 1, 0, &bankrupt_snap, 0, 0, &pos, 1, NULL, 0,
                             &auc_cfg, model, &spot_book, intents, 16, &intents_len,
                             &cplan) == LIQ_STATUS_OK);
    assert(intents_len == 1 && intents[0].kind == LIQ_INTENT_START_AUCTION);
    assert_intent_unused_zero(&intents[0]);

    auc_cfg.policy_kind = LIQ_CLOSEOUT_POLICY_TRANSFER_TO_BACKSTOP;
    auc_cfg.backstop_pool_id = 77;
    assert(liq_plan_closeout(scratch, 2, 2, 1, 0, &bankrupt_snap, 0, 0, &pos, 1, NULL, 0,
                             &auc_cfg, model, &spot_book, intents, 16, &intents_len,
                             &cplan) == LIQ_STATUS_OK);
    assert(intents_len == 1 && intents[0].kind == LIQ_INTENT_TRANSFER_TO_BACKSTOP &&
           intents[0].backstop_pool_id == 77);

    /* Variants 5 & 6: SettleAuction & CancelAuction */
    liq_dutch_auction_config_t dcfg = {
        .struct_size = (uint32_t)sizeof(liq_dutch_auction_config_t),
        .start_discount_bps = 100,
        .max_discount_bps = 1000,
        .is_sell = 1,
        .auction_id = 901,
        .account = 2,
        .start_ts_ns = 1000,
        .duration_ns = 1000,
        .tick_size = liq_u128_from_u64(1),
    };
    uint32_t bps = 0;
    assert(liq_dutch_auction_discount_bps(&dcfg, 1500, &bps) == LIQ_STATUS_OK && bps == 550);
    liq_u128_t cprice = {0, 0};
    assert(liq_dutch_auction_clearing_price(&dcfg, liq_u128_from_u64(1000), 1500, &cprice) ==
           LIQ_STATUS_OK);
    assert(u128_eq(cprice, liq_u128_from_u64(945)));
    liq_intent_t settle_it, cancel_it;
    assert(liq_settle_auction_bid(&dcfg, 1, 88, liq_u128_from_u64(1000), 1500, &settle_it) ==
           LIQ_STATUS_OK);
    assert(settle_it.kind == LIQ_INTENT_SETTLE_AUCTION && settle_it.bidder_account == 88);
    assert(liq_cancel_auction_intent(&dcfg, 2, LIQ_AUCTION_CANCEL_EXPIRED, &cancel_it) ==
           LIQ_STATUS_OK);
    assert(cancel_it.kind == LIQ_INTENT_CANCEL_AUCTION &&
           cancel_it.cancel_reason == LIQ_AUCTION_CANCEL_EXPIRED);

    /* Variants 8, 9, 10, 11: InsuranceFund single-intent mutations */
    liq_insurance_fund_config_t fcfg = {
        .struct_size = (uint32_t)sizeof(liq_insurance_fund_config_t),
        .allow_penalty_inflows = 1,
    };
    liq_insurance_fund_t *fund = NULL;
    assert(liq_insurance_fund_create(liq_i128_from_i64(1000), &fcfg, 8, 0, &fund) ==
           LIQ_STATUS_OK);
    liq_intent_t f_intent;
    uint8_t has_it = 0;
    assert(liq_insurance_fund_set_earmark(fund, 5, liq_i128_from_i64(300), 1, &f_intent,
                                          &has_it) == LIQ_STATUS_OK);
    assert(has_it == 1 && f_intent.kind == LIQ_INTENT_SET_INSURANCE_EARMARK);
    assert(liq_insurance_fund_release_earmark(fund, 5, 2, &f_intent, &has_it) == LIQ_STATUS_OK);
    assert(has_it == 1 && f_intent.kind == LIQ_INTENT_RELEASE_INSURANCE_EARMARK);
    liq_insurance_draw_t fdraw = {.struct_size = (uint32_t)sizeof(liq_insurance_draw_t)};
    assert(liq_insurance_fund_apply_draw(fund, 5, liq_i128_from_i64(250), 3, &fdraw, &f_intent,
                                         &has_it) == LIQ_STATUS_OK);
    assert(has_it == 1 && f_intent.kind == LIQ_INTENT_DRAW_INSURANCE &&
           i128_eq(fdraw.drawn, liq_i128_from_i64(250)));
    assert(liq_insurance_fund_credit_inflow(fund, 5, liq_i128_from_i64(50),
                                            LIQ_INSURANCE_INFLOW_LIQUIDATION_PENALTY, 4,
                                            &f_intent, &has_it) == LIQ_STATUS_OK);
    assert(has_it == 1 && f_intent.kind == LIQ_INTENT_CREDIT_INSURANCE &&
           f_intent.inflow_source == LIQ_INSURANCE_INFLOW_LIQUIDATION_PENALTY);

    /* DecideResidual */
    liq_residual_decision_t dec;
    memset(&dec, 0, sizeof(dec));
    dec.struct_size = (uint32_t)sizeof(dec);
    assert(liq_decide_residual(LIQ_HEALTH_BANKRUPT, liq_i128_from_i64(900),
                               liq_i128_from_i64(400), 1, 0,
                               LIQ_WATERFALL_POLICY_XYNTHEX_ADR0014, &dec) == LIQ_STATUS_OK);
    assert(dec.kind == LIQ_RESIDUAL_RUN_ADL && i128_eq(dec.amount, liq_i128_from_i64(500)));

    /* Variants 12 & 13: ExecuteAdlClose & CcpAdlTopUp (Adr0014 + GenericProRata with Y = 1) */
    liq_adl_candidate_t cands[2] = {
        {
            .account_id = 101,
            .position_lots = -5,
            .in_liquidation = 0,
            .mark_value_quanta = liq_i128_from_i64(500),
            .basis_quanta = liq_i128_from_i64(400),
            .upnl_quanta = liq_i128_from_i64(100),
            .collateral_quanta = liq_i128_from_i64(500),
            .equity_quanta = liq_i128_from_i64(500),
            .margin_quanta = liq_i128_from_i64(50),
            .shortfall_x_quanta = liq_i128_from_i64(0),
        },
        {
            .account_id = 102,
            .position_lots = -5,
            .in_liquidation = 0,
            .mark_value_quanta = liq_i128_from_i64(500),
            .basis_quanta = liq_i128_from_i64(400),
            .upnl_quanta = liq_i128_from_i64(100),
            .collateral_quanta = liq_i128_from_i64(500),
            .equity_quanta = liq_i128_from_i64(500),
            .margin_quanta = liq_i128_from_i64(50),
            .shortfall_x_quanta = liq_i128_from_i64(0),
        },
    };
    liq_adl_instrument_input_t adl_instr[1] = {{
        .instrument_id = 1,
        .bankrupt_qty_lots = 10,
        .lot_size = 1,
        .is_option = 0,
        .mark_price_ticks = liq_u128_from_u64(100),
        .contract_num = liq_i128_from_i64(1),
        .contract_den = liq_i128_from_i64(1),
        .candidates = cands,
        .candidates_len = 2,
    }};
    liq_adl_policy_t adl_pol = {
        .struct_size = (uint32_t)sizeof(liq_adl_policy_t),
        .kind = LIQ_ADL_POLICY_ADR0014,
        .leftover_policy = 0,
        .max_shift_num = liq_i128_from_i64(1),
        .max_shift_den = liq_i128_from_i64(2),
    };
    liq_adl_plan_t adl_plan;
    memset(&adl_plan, 0, sizeof(adl_plan));
    adl_plan.struct_size = (uint32_t)sizeof(adl_plan);
    assert(liq_plan_adl(scratch, 701, 2, 5, 0, NULL, 0, liq_i128_from_i64(1), adl_instr, 1,
                        &adl_pol, intents, 16, &intents_len, &adl_plan) == LIQ_STATUS_OK);
    assert(intents_len >= 2);
    assert(intents[0].kind == LIQ_INTENT_EXECUTE_ADL_CLOSE);
    assert(adl_plan.record.has_max_shift_clamped == 0);

    liq_adl_policy_t pro_pol = {
        .struct_size = (uint32_t)sizeof(liq_adl_policy_t),
        .kind = LIQ_ADL_POLICY_GENERIC_PRO_RATA,
        .leftover_policy = LIQ_LEFTOVER_LARGEST_REMAINDER_BY_ACCOUNT_ID,
        .max_shift_num = liq_i128_from_i64(1),
        .max_shift_den = liq_i128_from_i64(2),
    };
    assert(liq_plan_adl(scratch, 702, 2, 5, 0, NULL, 0, liq_i128_from_i64(1), adl_instr, 1,
                        &pro_pol, intents, 16, &intents_len, &adl_plan) == LIQ_STATUS_OK);
    assert(adl_plan.record.has_max_shift_clamped == 1);
    assert(i128_eq(adl_plan.record.actual_assigned, liq_i128_from_i64(1)));

    /* Variants 14 & 15: ApplySocializedHaircut & CcpSocializedResidual */
    liq_profitable_account_t winners[2] = {
        {.account_id = 11, .profit_quanta = liq_i128_from_i64(100)},
        {.account_id = 12, .profit_quanta = liq_i128_from_i64(100)},
    };
    liq_socialized_loss_summary_t soc;
    memset(&soc, 0, sizeof(soc));
    soc.struct_size = (uint32_t)sizeof(soc);
    assert(liq_plan_socialized_loss(scratch, liq_i128_from_i64(51), winners, 2,
                                    LIQ_SOCIALIZED_CCP_ABSORBS, 1, intents, 16, &intents_len,
                                    &soc) == LIQ_STATUS_OK);
    assert(intents_len == 2 && intents[0].kind == LIQ_INTENT_APPLY_SOCIALIZED_HAIRCUT);

    /* When Y = 1 across 2 equal winners of profit 100 each, floored haircut is 0 -> CcpSocializedResidual */
    assert(liq_plan_socialized_loss(scratch, liq_i128_from_i64(1), winners, 2,
                                    LIQ_SOCIALIZED_CCP_ABSORBS, 1, intents, 16, &intents_len,
                                    &soc) == LIQ_STATUS_OK);
    assert(intents_len == 1 && intents[0].kind == LIQ_INTENT_CCP_SOCIALIZED_RESIDUAL);
    assert_intent_unused_zero(&intents[0]);

    /* CCP 4-stage default waterfall + copy_ccp_debits */
    liq_survivor_df_member_t surv[2] = {
        {.account_id = 201, .contribution_quanta = liq_i128_from_i64(100)},
        {.account_id = 202, .contribution_quanta = liq_i128_from_i64(200)},
    };
    liq_survivor_debit_t debits[2];
    size_t debits_len = 0;
    liq_ccp_waterfall_result_t ccp_res;
    memset(&ccp_res, 0, sizeof(ccp_res));
    ccp_res.struct_size = (uint32_t)sizeof(ccp_res);
    assert(liq_evaluate_ccp_waterfall(scratch, liq_i128_from_i64(500), liq_i128_from_i64(100),
                                      liq_i128_from_i64(50), liq_i128_from_i64(50), surv, 2, NULL,
                                      0, &debits_len, &ccp_res) == LIQ_STATUS_BUFFER_TOO_SMALL);
    assert(debits_len == 2);
    assert(liq_scratch_copy_ccp_debits(scratch, ccp_res.result_gen, debits, 2, &debits_len) ==
           LIQ_STATUS_OK);
    assert(debits_len == 2 && debits[0].account_id == 201 && debits[1].account_id == 202);
    assert(i128_eq(debits[0].debit_quanta, liq_i128_from_i64(100)) &&
           i128_eq(debits[1].debit_quanta, liq_i128_from_i64(200)));

    /* Prices + Option guard */
    liq_linear_position_params_t lpp = {
        .struct_size = (uint32_t)sizeof(liq_linear_position_params_t),
        .quantity_lots = 10,
        .lot_size = 1,
        .contract_num = liq_i128_from_i64(1),
        .contract_den = liq_i128_from_i64(1),
        .entry_price_ticks = liq_u128_from_u64(10000),
        .allocated_collateral = liq_i128_from_i64(10000),
        .maintenance_rate_num = liq_i128_from_i64(50),
        .fee_rate_num = liq_i128_from_i64(10),
        .rate_den = liq_i128_from_i64(10000),
        .tick_size = liq_u128_from_u64(1),
    };
    liq_price_result_t pres;
    memset(&pres, 0, sizeof(pres));
    pres.struct_size = (uint32_t)sizeof(pres);
    assert(liq_linear_liquidation_price(&lpp, &pres) == LIQ_STATUS_OK);
    assert(pres.kind == LIQ_PRICE_FOUND && u128_eq(pres.price_ticks, liq_u128_from_u64(9055)));
    assert(liq_linear_bankruptcy_price(&lpp, &pres) == LIQ_STATUS_OK);
    assert(pres.kind == LIQ_PRICE_FOUND && u128_eq(pres.price_ticks, liq_u128_from_u64(9010)));
    assert(liq_linear_liquidation_price_cross(&lpp, liq_i128_from_i64(10000), &pres) ==
           LIQ_STATUS_OK);
    assert(pres.kind == LIQ_PRICE_FOUND && u128_eq(pres.price_ticks, liq_u128_from_u64(9055)));

    liq_inverse_position_params_t ipp = {
        .struct_size = (uint32_t)sizeof(liq_inverse_position_params_t),
        .is_long = 0,
        .notional_units = liq_u128_from_u64(100000),
        .entry_price_ticks = liq_u128_from_u64(50000),
        .coin_collateral_num = liq_i128_from_i64(2),
        .coin_collateral_den = liq_i128_from_i64(1),
        .maintenance_rate_num = liq_i128_from_i64(50),
        .fee_rate_num = liq_i128_from_i64(10),
        .rate_den = liq_i128_from_i64(1000),
        .tick_size = liq_u128_from_u64(1),
    };
    assert(liq_inverse_liquidation_price(&ipp, &pres) == LIQ_STATUS_OK);
    assert(pres.kind == LIQ_PRICE_UNLIQUIDATABLE);
    assert(liq_inverse_bankruptcy_price(&ipp, &pres) == LIQ_STATUS_OK);
    assert(pres.kind == LIQ_PRICE_UNLIQUIDATABLE);

    liq_account_snapshot_t osnap = make_snapshot(
        liq_i128_from_i64(500), liq_i128_from_i64(500), liq_i128_from_i64(500),
        liq_i128_from_i64(100), liq_i128_from_i64(50), 1);
    liq_position_snapshot_t opos = make_position(99, -2, 20, 50000);
    liq_option_liq_params_t oparams = {
        .struct_size = (uint32_t)sizeof(liq_option_liq_params_t),
        .max_search_evals = 32,
        .instrument_id = 99,
        .is_call = 1,
        .index_lo_ticks = liq_u128_from_u64(40000),
        .index_hi_ticks = liq_u128_from_u64(80000),
        .tick_size = liq_u128_from_u64(10),
        .taker_fee_num = liq_i128_from_i64(1),
        .taker_fee_den = liq_i128_from_i64(1000),
    };
    assert(liq_option_liquidation_price(model, &osnap, &opos, 1, &oparams, &pres) ==
           LIQ_STATUS_OK);
    assert(pres.kind == LIQ_PRICE_UNSUPPORTED_NON_MONOTONE);

    /* StateTracker lifecycle + non-monotonic timestamp error detail */
    liq_state_tracker_t *tracker = NULL;
    liq_margin_call_config_t tracker_cfg = {0};
    tracker_cfg.struct_size = (uint32_t)sizeof(tracker_cfg);
    tracker_cfg.has_hard_mm_bps = 1;
    tracker_cfg.hard_mm_bps = 10001;
    assert(liq_state_tracker_create(&tracker_cfg, &tracker) == LIQ_STATUS_INVALID_PARAMETERS);
    tracker_cfg.hard_mm_bps = 10000;
    assert(liq_state_tracker_create(&tracker_cfg, &tracker) == LIQ_STATUS_OK);
    liq_state_tracker_destroy(tracker);
    tracker = NULL;
    assert(liq_state_tracker_create(NULL, &tracker) == LIQ_STATUS_OK);
    liq_phase_state_t ph;
    memset(&ph, 0, sizeof(ph));
    ph.struct_size = (uint32_t)sizeof(ph);
    assert(liq_state_tracker_on_snapshot(tracker, &osnap, 1000, &ph) == LIQ_STATUS_OK);
    assert(ph.kind == LIQ_PHASE_INACTIVE);
    assert(liq_state_tracker_on_snapshot(tracker, &osnap, 900, &ph) ==
           LIQ_STATUS_NON_MONOTONIC_TIMESTAMP);
    liq_error_detail_t detail;
    detail.struct_size = (uint32_t)sizeof(detail);
    assert(liq_last_error_detail(&detail) == LIQ_STATUS_OK);
    assert(detail.non_mono_prev_ns == 1000 && detail.non_mono_now_ns == 900);

    liq_state_tracker_destroy(tracker);
    liq_insurance_fund_destroy(fund);
    liq_linear_model_destroy(model);
    liq_scratch_destroy(scratch);
}

static void test_validation_guards(void) {
    /* Invalid struct_size */
    liq_account_snapshot_t bad_snap = make_snapshot(
        liq_i128_from_i64(0), liq_i128_from_i64(0), liq_i128_from_i64(0),
        liq_i128_from_i64(0), liq_i128_from_i64(0), 1);
    bad_snap.struct_size = 4;
    uint32_t h = 0;
    assert(liq_assess_health(&bad_snap, 0, 0, &h) == LIQ_STATUS_INVALID_STRUCT_SIZE);

    /* Invalid bool byte */
    bad_snap.struct_size = (uint32_t)sizeof(bad_snap);
    bad_snap.marks_known = 2;
    assert(liq_assess_health(&bad_snap, 0, 0, &h) == LIQ_STATUS_INVALID_ENUM);

    /* Invalid enum */
    bad_snap.marks_known = 1;
    assert(liq_assess_health(&bad_snap, 1, 99, &h) == LIQ_STATUS_INVALID_ENUM);

    /* Misaligned pointer */
    uint8_t raw_buf[64] = {0};
    liq_plan_header_t *misaligned = (liq_plan_header_t *)(raw_buf + 1);
    assert(liq_plan_header_validate(misaligned, 1, 1, 0, 0) == LIQ_STATUS_INVALID_ALIGNMENT);
}

int main(void) {
    test_versions_and_i128_edges();
    test_exact_rational_linear_model();
    test_two_phase_batch_closeout_copy_and_header_validation();
    test_all_remaining_intents_and_backstop();
    test_validation_guards();
    printf("test_abi (C11): ALL PASSED\n");
    return 0;
}
