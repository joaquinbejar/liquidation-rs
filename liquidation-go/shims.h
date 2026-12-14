#ifndef LIQUIDATION_GO_SHIMS_H
#define LIQUIDATION_GO_SHIMS_H

#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include "liquidation.h"

/* Same-call error detail capture helper for handle-owned err_detail buffers. */
static inline void liq_shim_capture_err(liq_status_t st, liq_error_detail_t *err_detail) {
    if (st != LIQ_STATUS_OK && st != LIQ_STATUS_BUFFER_TOO_SMALL && err_detail != NULL) {
        err_detail->struct_size = (uint32_t)sizeof(*err_detail);
        (void)liq_last_error_detail(err_detail);
    }
}

/* ---- By-value result structs for stateless & LinearModel read-only queries ---- */

typedef struct {
    liq_status_t status;
    uint32_t health;
    liq_error_detail_t err_detail;
} liq_shim_health_res_t;

typedef struct {
    liq_status_t status;
    liq_insurance_draw_t draw;
    liq_error_detail_t err_detail;
} liq_shim_draw_res_t;

typedef struct {
    liq_status_t status;
    uint64_t digest;
    liq_error_detail_t err_detail;
} liq_shim_digest_res_t;

typedef struct {
    liq_status_t status;
    liq_error_detail_t err_detail;
} liq_shim_status_res_t;

typedef struct {
    liq_status_t status;
    liq_residual_decision_t decision;
    liq_error_detail_t err_detail;
} liq_shim_residual_res_t;

typedef struct {
    liq_status_t status;
    uint32_t bps;
    liq_error_detail_t err_detail;
} liq_shim_u32_res_t;

typedef struct {
    liq_status_t status;
    liq_u128_t price_ticks;
    liq_error_detail_t err_detail;
} liq_shim_u128_res_t;

typedef struct {
    liq_status_t status;
    liq_intent_t intent;
    liq_error_detail_t err_detail;
} liq_shim_intent_res_t;

typedef struct {
    liq_status_t status;
    liq_penalty_split_t split;
    liq_error_detail_t err_detail;
} liq_shim_penalty_split_res_t;

typedef struct {
    liq_status_t status;
    liq_price_result_t result;
    liq_error_detail_t err_detail;
} liq_shim_price_res_t;

typedef struct {
    liq_status_t status;
    liq_linear_model_t *model;
    liq_error_detail_t err_detail;
} liq_shim_model_create_res_t;

typedef struct {
    liq_status_t status;
    liq_linear_instrument_rates_t rates;
    liq_error_detail_t err_detail;
} liq_shim_rates_res_t;

typedef struct {
    liq_status_t status;
    liq_i128_t im;
    liq_i128_t mm;
    liq_error_detail_t err_detail;
} liq_shim_margin_res_t;

/* ---- By-value result structs for Scratch planning operations ---- */

typedef struct {
    liq_status_t status;
    size_t intents_len;
    size_t due_len;
    liq_batch_plan_t plan;
} liq_shim_batch_res_t;

typedef struct {
    liq_status_t status;
    size_t intents_len;
    liq_closeout_plan_t plan;
} liq_shim_closeout_res_t;

typedef struct {
    liq_status_t status;
    size_t intents_len;
    liq_waterfall_summary_t summary;
} liq_shim_waterfall_res_t;

typedef struct {
    liq_status_t status;
    size_t intents_len;
    liq_adl_plan_t plan;
} liq_shim_adl_res_t;

typedef struct {
    liq_status_t status;
    size_t intents_len;
    liq_socialized_loss_summary_t summary;
} liq_shim_socialized_res_t;

typedef struct {
    liq_status_t status;
    size_t debits_len;
    liq_ccp_waterfall_result_t result;
} liq_shim_ccp_res_t;

typedef struct {
    liq_status_t status;
    size_t intents_len;
    liq_plan_meta_t meta;
} liq_shim_copy_intents_res_t;

typedef struct {
    liq_status_t status;
    size_t len;
} liq_shim_copy_len_res_t;

/* ---- By-value result structs for StateTracker & InsuranceFund ---- */

typedef struct {
    liq_status_t status;
    liq_phase_state_t phase;
} liq_shim_phase_res_t;

typedef struct {
    liq_status_t status;
    uint8_t has_health;
    uint32_t health;
} liq_shim_last_health_res_t;

typedef struct {
    liq_status_t status;
    uint32_t value;
} liq_shim_enum_res_t;

typedef struct {
    liq_status_t status;
    uint8_t flag;
} liq_shim_bool_res_t;

typedef struct {
    liq_status_t status;
    liq_i128_t value;
} liq_shim_i128_res_t;

typedef struct {
    liq_status_t status;
    uint64_t value;
} liq_shim_u64_res_t;

typedef struct {
    liq_status_t status;
    uint8_t has_intent;
    liq_intent_t intent;
} liq_shim_opt_intent_res_t;

typedef struct {
    liq_status_t status;
    uint8_t has_intent;
    liq_insurance_draw_t draw;
    liq_intent_t intent;
} liq_shim_fund_draw_res_t;

/* ---- Inline Stateless Shims ---- */

static inline liq_shim_health_res_t liq_shim_assess_health(
    liq_account_snapshot_t snap,
    uint8_t has_previous,
    uint32_t previous
) {
    liq_shim_health_res_t res;
    memset(&res, 0, sizeof(res));
    snap.struct_size = (uint32_t)sizeof(snap);
    res.status = liq_assess_health(&snap, has_previous, previous, &res.health);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_draw_res_t liq_shim_compute_insurance_draw(
    liq_i128_t shortfall,
    liq_i128_t available_fund
) {
    liq_shim_draw_res_t res;
    memset(&res, 0, sizeof(res));
    res.draw.struct_size = (uint32_t)sizeof(res.draw);
    res.status = liq_compute_insurance_draw(shortfall, available_fund, &res.draw);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_digest_res_t liq_shim_position_digest(
    const liq_position_snapshot_t *positions,
    size_t positions_len
) {
    liq_shim_digest_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_position_digest(positions, positions_len, &res.digest);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_status_res_t liq_shim_plan_header_validate(
    liq_plan_header_t header,
    uint64_t actual_account_id,
    uint64_t actual_confirmed_seq,
    uint32_t actual_open_orders,
    uint64_t actual_position_digest
) {
    liq_shim_status_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_plan_header_validate(
        &header,
        actual_account_id,
        actual_confirmed_seq,
        actual_open_orders,
        actual_position_digest
    );
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_residual_res_t liq_shim_decide_residual(
    uint32_t health,
    liq_i128_t shortfall_x,
    liq_i128_t free_insurance,
    uint8_t has_positions,
    uint8_t has_sellable_collateral,
    uint32_t policy
) {
    liq_shim_residual_res_t res;
    memset(&res, 0, sizeof(res));
    res.decision.struct_size = (uint32_t)sizeof(res.decision);
    res.status = liq_decide_residual(
        health,
        shortfall_x,
        free_insurance,
        has_positions,
        has_sellable_collateral,
        policy,
        &res.decision
    );
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_u32_res_t liq_shim_dutch_auction_discount_bps(
    liq_dutch_auction_config_t cfg,
    uint64_t now_ts_ns
) {
    liq_shim_u32_res_t res;
    memset(&res, 0, sizeof(res));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    res.status = liq_dutch_auction_discount_bps(&cfg, now_ts_ns, &res.bps);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_u128_res_t liq_shim_dutch_auction_clearing_price(
    liq_dutch_auction_config_t cfg,
    liq_u128_t mark_price_ticks,
    uint64_t now_ts_ns
) {
    liq_shim_u128_res_t res;
    memset(&res, 0, sizeof(res));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    res.status = liq_dutch_auction_clearing_price(&cfg, mark_price_ticks, now_ts_ns, &res.price_ticks);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_intent_res_t liq_shim_settle_auction_bid(
    liq_dutch_auction_config_t cfg,
    uint64_t intent_id,
    uint64_t bidder_account,
    liq_u128_t mark_price_ticks,
    uint64_t now_ts_ns
) {
    liq_shim_intent_res_t res;
    memset(&res, 0, sizeof(res));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    res.status = liq_settle_auction_bid(&cfg, intent_id, bidder_account, mark_price_ticks, now_ts_ns, &res.intent);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_intent_res_t liq_shim_cancel_auction_intent(
    liq_dutch_auction_config_t cfg,
    uint64_t intent_id,
    uint32_t reason
) {
    liq_shim_intent_res_t res;
    memset(&res, 0, sizeof(res));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    res.status = liq_cancel_auction_intent(&cfg, intent_id, reason, &res.intent);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_penalty_split_res_t liq_shim_split_liquidation_penalty(
    liq_u128_t total_penalty_quanta,
    liq_penalty_split_config_t cfg
) {
    liq_shim_penalty_split_res_t res;
    memset(&res, 0, sizeof(res));
    cfg.struct_size = (uint32_t)sizeof(cfg);
    res.split.struct_size = (uint32_t)sizeof(res.split);
    res.status = liq_split_liquidation_penalty(total_penalty_quanta, &cfg, &res.split);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_price_res_t liq_shim_linear_liquidation_price(liq_linear_position_params_t p) {
    liq_shim_price_res_t res;
    memset(&res, 0, sizeof(res));
    p.struct_size = (uint32_t)sizeof(p);
    res.result.struct_size = (uint32_t)sizeof(res.result);
    res.status = liq_linear_liquidation_price(&p, &res.result);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_price_res_t liq_shim_linear_bankruptcy_price(liq_linear_position_params_t p) {
    liq_shim_price_res_t res;
    memset(&res, 0, sizeof(res));
    p.struct_size = (uint32_t)sizeof(p);
    res.result.struct_size = (uint32_t)sizeof(res.result);
    res.status = liq_linear_bankruptcy_price(&p, &res.result);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_price_res_t liq_shim_linear_liquidation_price_cross(
    liq_linear_position_params_t p,
    liq_i128_t available_cross_buffer
) {
    liq_shim_price_res_t res;
    memset(&res, 0, sizeof(res));
    p.struct_size = (uint32_t)sizeof(p);
    res.result.struct_size = (uint32_t)sizeof(res.result);
    res.status = liq_linear_liquidation_price_cross(&p, available_cross_buffer, &res.result);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_price_res_t liq_shim_linear_liquidation_price_cross_ceteris_paribus(
    liq_linear_position_params_t p,
    liq_i128_t account_collateral,
    liq_i128_t other_positions_mm
) {
    liq_shim_price_res_t res;
    memset(&res, 0, sizeof(res));
    p.struct_size = (uint32_t)sizeof(p);
    res.result.struct_size = (uint32_t)sizeof(res.result);
    res.status = liq_linear_liquidation_price_cross_ceteris_paribus(
        &p,
        account_collateral,
        other_positions_mm,
        &res.result
    );
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_price_res_t liq_shim_inverse_liquidation_price(liq_inverse_position_params_t p) {
    liq_shim_price_res_t res;
    memset(&res, 0, sizeof(res));
    p.struct_size = (uint32_t)sizeof(p);
    res.result.struct_size = (uint32_t)sizeof(res.result);
    res.status = liq_inverse_liquidation_price(&p, &res.result);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_price_res_t liq_shim_inverse_bankruptcy_price(liq_inverse_position_params_t p) {
    liq_shim_price_res_t res;
    memset(&res, 0, sizeof(res));
    p.struct_size = (uint32_t)sizeof(p);
    res.result.struct_size = (uint32_t)sizeof(res.result);
    res.status = liq_inverse_bankruptcy_price(&p, &res.result);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

/* ---- Inline LinearModel Shims (immutable, zero mutable error buffer) ---- */

static inline liq_shim_model_create_res_t liq_shim_linear_model_create(
    const liq_linear_instrument_entry_t *entries,
    size_t entries_len,
    liq_linear_instrument_rates_t default_rates
) {
    liq_shim_model_create_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_linear_model_create(entries, entries_len, &default_rates, &res.model);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_rates_res_t liq_shim_linear_model_rates_for(
    const liq_linear_model_t *model,
    uint64_t instrument_id
) {
    liq_shim_rates_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_linear_model_rates_for(model, instrument_id, &res.rates);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_margin_res_t liq_shim_linear_model_position_margin(
    const liq_linear_model_t *model,
    liq_position_snapshot_t pos
) {
    liq_shim_margin_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_linear_model_position_margin(model, &pos, &res.im, &res.mm);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_margin_res_t liq_shim_linear_model_margin_for(
    const liq_linear_model_t *model,
    const liq_position_snapshot_t *positions,
    size_t positions_len
) {
    liq_shim_margin_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_linear_model_margin_for(model, positions, positions_len, &res.im, &res.mm);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

static inline liq_shim_price_res_t liq_shim_option_liquidation_price(
    const liq_linear_model_t *model,
    liq_account_snapshot_t snapshot,
    const liq_position_snapshot_t *positions,
    size_t positions_len,
    liq_option_liq_params_t params
) {
    liq_shim_price_res_t res;
    memset(&res, 0, sizeof(res));
    snapshot.struct_size = (uint32_t)sizeof(snapshot);
    params.struct_size = (uint32_t)sizeof(params);
    res.result.struct_size = (uint32_t)sizeof(res.result);
    res.status = liq_option_liquidation_price(model, &snapshot, positions, positions_len, &params, &res.result);
    liq_shim_capture_err(res.status, &res.err_detail);
    return res;
}

/* ---- Inline Scratch Shims ---- */

static inline liq_status_t liq_shim_scratch_create(
    size_t positions_cap,
    size_t intents_cap,
    size_t accounts_cap,
    liq_scratch_t **out_scratch,
    liq_error_detail_t *err_detail
) {
    liq_status_t st = liq_scratch_create(positions_cap, intents_cap, accounts_cap, out_scratch);
    liq_shim_capture_err(st, err_detail);
    return st;
}

static inline liq_shim_bool_res_t liq_shim_scratch_is_poisoned(
    const liq_scratch_t *scratch,
    liq_error_detail_t *err_detail
) {
    liq_shim_bool_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_scratch_is_poisoned(scratch, &res.flag);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_status_t liq_shim_scratch_clear(
    liq_scratch_t *scratch,
    liq_error_detail_t *err_detail
) {
    liq_status_t st = liq_scratch_clear(scratch);
    liq_shim_capture_err(st, err_detail);
    return st;
}

static inline liq_shim_batch_res_t liq_shim_plan_batch(
    liq_scratch_t *scratch,
    const uint64_t *due_accounts,
    size_t due_accounts_len,
    uint64_t start_intent_id,
    liq_intent_t *out_intents,
    size_t intents_cap,
    uint64_t *out_due_accounts,
    size_t due_cap,
    liq_error_detail_t *err_detail
) {
    liq_shim_batch_res_t res;
    memset(&res, 0, sizeof(res));
    res.plan.struct_size = (uint32_t)sizeof(res.plan);
    res.status = liq_plan_batch(
        scratch,
        due_accounts,
        due_accounts_len,
        start_intent_id,
        out_intents,
        intents_cap,
        &res.intents_len,
        out_due_accounts,
        due_cap,
        &res.due_len,
        &res.plan
    );
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_closeout_res_t liq_shim_plan_closeout(
    liq_scratch_t *scratch,
    uint64_t plan_id,
    uint64_t account_id,
    uint64_t confirmed_seq,
    uint32_t open_orders_count,
    liq_account_snapshot_t snapshot,
    uint8_t has_previous_health,
    uint32_t previous_health,
    const liq_position_snapshot_t *positions,
    size_t positions_len,
    const liq_collateral_priority_t *priorities,
    size_t priorities_len,
    liq_closeout_config_t config,
    const liq_linear_model_t *model,
    const liq_book_instrument_t *book_instruments,
    size_t book_instruments_len,
    liq_intent_t *out_intents,
    size_t intents_cap,
    liq_error_detail_t *err_detail
) {
    liq_shim_closeout_res_t res;
    memset(&res, 0, sizeof(res));
    snapshot.struct_size = (uint32_t)sizeof(snapshot);
    config.struct_size = (uint32_t)sizeof(config);
    liq_book_snapshot_t book;
    book.struct_size = (uint32_t)sizeof(book);
    book._pad0 = 0;
    book.instruments = book_instruments;
    book.instruments_len = book_instruments_len;
    res.plan.struct_size = (uint32_t)sizeof(res.plan);
    res.status = liq_plan_closeout(
        scratch,
        plan_id,
        account_id,
        confirmed_seq,
        open_orders_count,
        &snapshot,
        has_previous_health,
        previous_health,
        positions,
        positions_len,
        priorities,
        priorities_len,
        &config,
        model,
        &book,
        out_intents,
        intents_cap,
        &res.intents_len,
        &res.plan
    );
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_closeout_res_t liq_shim_plan_closeout_for_phase(
    liq_scratch_t *scratch,
    uint64_t plan_id,
    uint64_t account_id,
    uint64_t confirmed_seq,
    uint32_t open_orders_count,
    liq_account_snapshot_t snapshot,
    uint8_t has_previous_health,
    uint32_t previous_health,
    liq_phase_state_t phase,
    const liq_position_snapshot_t *positions,
    size_t positions_len,
    const liq_collateral_priority_t *priorities,
    size_t priorities_len,
    liq_closeout_config_t config,
    const liq_linear_model_t *model,
    const liq_book_instrument_t *book_instruments,
    size_t book_instruments_len,
    liq_intent_t *out_intents,
    size_t intents_cap,
    liq_error_detail_t *err_detail
) {
    liq_shim_closeout_res_t res;
    memset(&res, 0, sizeof(res));
    snapshot.struct_size = (uint32_t)sizeof(snapshot);
    phase.struct_size = (uint32_t)sizeof(phase);
    config.struct_size = (uint32_t)sizeof(config);
    liq_book_snapshot_t book;
    book.struct_size = (uint32_t)sizeof(book);
    book._pad0 = 0;
    book.instruments = book_instruments;
    book.instruments_len = book_instruments_len;
    res.plan.struct_size = (uint32_t)sizeof(res.plan);
    res.status = liq_plan_closeout_for_phase(
        scratch,
        plan_id,
        account_id,
        confirmed_seq,
        open_orders_count,
        &snapshot,
        has_previous_health,
        previous_health,
        &phase,
        positions,
        positions_len,
        priorities,
        priorities_len,
        &config,
        model,
        &book,
        out_intents,
        intents_cap,
        &res.intents_len,
        &res.plan
    );
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_waterfall_res_t liq_shim_plan_collateral_waterfall(
    liq_scratch_t *scratch,
    uint64_t account_id,
    const liq_collateral_priority_t *priorities,
    size_t priorities_len,
    const liq_book_instrument_t *book_instruments,
    size_t book_instruments_len,
    liq_i128_t initial_mm_shortfall,
    liq_i128_t initial_cash_shortfall,
    size_t max_levels,
    liq_i128_t taker_fee_num,
    liq_i128_t taker_fee_den,
    uint64_t start_intent_id,
    liq_intent_t *out_intents,
    size_t intents_cap,
    liq_error_detail_t *err_detail
) {
    liq_shim_waterfall_res_t res;
    memset(&res, 0, sizeof(res));
    liq_book_snapshot_t book;
    book.struct_size = (uint32_t)sizeof(book);
    book._pad0 = 0;
    book.instruments = book_instruments;
    book.instruments_len = book_instruments_len;
    res.summary.struct_size = (uint32_t)sizeof(res.summary);
    res.status = liq_plan_collateral_waterfall(
        scratch,
        account_id,
        priorities,
        priorities_len,
        &book,
        initial_mm_shortfall,
        initial_cash_shortfall,
        max_levels,
        taker_fee_num,
        taker_fee_den,
        start_intent_id,
        out_intents,
        intents_cap,
        &res.intents_len,
        &res.summary
    );
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_adl_res_t liq_shim_plan_adl(
    liq_scratch_t *scratch,
    uint64_t plan_id,
    uint64_t bankrupt_account,
    uint64_t confirmed_seq,
    uint32_t open_orders_count,
    const liq_position_snapshot_t *positions_for_digest,
    size_t positions_for_digest_len,
    liq_i128_t y_requested,
    const liq_adl_instrument_input_t *instruments,
    size_t instruments_len,
    liq_adl_policy_t policy,
    liq_intent_t *out_intents,
    size_t intents_cap,
    liq_error_detail_t *err_detail
) {
    liq_shim_adl_res_t res;
    memset(&res, 0, sizeof(res));
    policy.struct_size = (uint32_t)sizeof(policy);
    res.plan.struct_size = (uint32_t)sizeof(res.plan);
    res.status = liq_plan_adl(
        scratch,
        plan_id,
        bankrupt_account,
        confirmed_seq,
        open_orders_count,
        positions_for_digest,
        positions_for_digest_len,
        y_requested,
        instruments,
        instruments_len,
        &policy,
        out_intents,
        intents_cap,
        &res.intents_len,
        &res.plan
    );
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_socialized_res_t liq_shim_plan_socialized_loss(
    liq_scratch_t *scratch,
    liq_i128_t y_deficit,
    const liq_profitable_account_t *winners,
    size_t winners_len,
    uint32_t residual_policy,
    uint64_t start_intent_id,
    liq_intent_t *out_intents,
    size_t intents_cap,
    liq_error_detail_t *err_detail
) {
    liq_shim_socialized_res_t res;
    memset(&res, 0, sizeof(res));
    res.summary.struct_size = (uint32_t)sizeof(res.summary);
    res.status = liq_plan_socialized_loss(
        scratch,
        y_deficit,
        winners,
        winners_len,
        residual_policy,
        start_intent_id,
        out_intents,
        intents_cap,
        &res.intents_len,
        &res.summary
    );
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_ccp_res_t liq_shim_evaluate_ccp_waterfall(
    liq_scratch_t *scratch,
    liq_i128_t deficit,
    liq_i128_t defaulter_im,
    liq_i128_t defaulter_df,
    liq_i128_t ccp_sitg,
    const liq_survivor_df_member_t *survivors,
    size_t survivors_len,
    liq_survivor_debit_t *out_debits,
    size_t debits_cap,
    liq_error_detail_t *err_detail
) {
    liq_shim_ccp_res_t res;
    memset(&res, 0, sizeof(res));
    res.result.struct_size = (uint32_t)sizeof(res.result);
    res.status = liq_evaluate_ccp_waterfall(
        scratch,
        deficit,
        defaulter_im,
        defaulter_df,
        ccp_sitg,
        survivors,
        survivors_len,
        out_debits,
        debits_cap,
        &res.debits_len,
        &res.result
    );
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_copy_intents_res_t liq_shim_scratch_copy_intents(
    const liq_scratch_t *scratch,
    uint64_t expected_result_gen,
    liq_intent_t *out_intents,
    size_t intents_cap,
    uint8_t want_meta,
    liq_error_detail_t *err_detail
) {
    liq_shim_copy_intents_res_t res;
    memset(&res, 0, sizeof(res));
    res.meta.struct_size = (uint32_t)sizeof(res.meta);
    res.status = liq_scratch_copy_intents(
        scratch,
        expected_result_gen,
        out_intents,
        intents_cap,
        &res.intents_len,
        want_meta ? &res.meta : NULL
    );
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_copy_len_res_t liq_shim_scratch_copy_batch_queue(
    const liq_scratch_t *scratch,
    uint64_t expected_result_gen,
    uint64_t *out_due_accounts,
    size_t due_cap,
    liq_error_detail_t *err_detail
) {
    liq_shim_copy_len_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_scratch_copy_batch_queue(
        scratch,
        expected_result_gen,
        out_due_accounts,
        due_cap,
        &res.len
    );
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_copy_len_res_t liq_shim_scratch_copy_ccp_debits(
    const liq_scratch_t *scratch,
    uint64_t expected_result_gen,
    liq_survivor_debit_t *out_debits,
    size_t debits_cap,
    liq_error_detail_t *err_detail
) {
    liq_shim_copy_len_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_scratch_copy_ccp_debits(
        scratch,
        expected_result_gen,
        out_debits,
        debits_cap,
        &res.len
    );
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

/* ---- Inline StateTracker Shims ---- */

static inline liq_status_t liq_shim_state_tracker_create(
    uint8_t has_cfg,
    liq_margin_call_config_t cfg,
    liq_state_tracker_t **out_tracker,
    liq_error_detail_t *err_detail
) {
    cfg.struct_size = (uint32_t)sizeof(cfg);
    liq_status_t st = liq_state_tracker_create(has_cfg ? &cfg : NULL, out_tracker);
    liq_shim_capture_err(st, err_detail);
    return st;
}

static inline liq_shim_phase_res_t liq_shim_state_tracker_phase(
    const liq_state_tracker_t *tracker,
    liq_error_detail_t *err_detail
) {
    liq_shim_phase_res_t res;
    memset(&res, 0, sizeof(res));
    res.phase.struct_size = (uint32_t)sizeof(res.phase);
    res.status = liq_state_tracker_phase(tracker, &res.phase);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_last_health_res_t liq_shim_state_tracker_last_health(
    const liq_state_tracker_t *tracker,
    liq_error_detail_t *err_detail
) {
    liq_shim_last_health_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_state_tracker_last_health(tracker, &res.has_health, &res.health);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_enum_res_t liq_shim_state_tracker_cure_target(
    const liq_state_tracker_t *tracker,
    liq_error_detail_t *err_detail
) {
    liq_shim_enum_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_state_tracker_cure_target(tracker, &res.value);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_phase_res_t liq_shim_state_tracker_on_snapshot(
    liq_state_tracker_t *tracker,
    liq_account_snapshot_t snapshot,
    uint64_t now_ns,
    liq_error_detail_t *err_detail
) {
    liq_shim_phase_res_t res;
    memset(&res, 0, sizeof(res));
    snapshot.struct_size = (uint32_t)sizeof(snapshot);
    res.phase.struct_size = (uint32_t)sizeof(res.phase);
    res.status = liq_state_tracker_on_snapshot(tracker, &snapshot, now_ns, &res.phase);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_phase_res_t liq_shim_state_tracker_on_snapshot_with_open_positions(
    liq_state_tracker_t *tracker,
    liq_account_snapshot_t snapshot,
    uint64_t now_ns,
    uint8_t has_open_positions,
    liq_error_detail_t *err_detail
) {
    liq_shim_phase_res_t res;
    memset(&res, 0, sizeof(res));
    snapshot.struct_size = (uint32_t)sizeof(snapshot);
    res.phase.struct_size = (uint32_t)sizeof(res.phase);
    res.status = liq_state_tracker_on_snapshot_with_open_positions(
        tracker, &snapshot, now_ns, has_open_positions, &res.phase);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_status_t liq_shim_state_tracker_on_auction_started(
    liq_state_tracker_t *tracker,
    uint64_t auction_id,
    uint64_t deadline_ns,
    liq_error_detail_t *err_detail
) {
    liq_status_t st = liq_state_tracker_on_auction_started(tracker, auction_id, deadline_ns);
    liq_shim_capture_err(st, err_detail);
    return st;
}

static inline liq_shim_enum_res_t liq_shim_state_tracker_on_closeout_result(
    liq_state_tracker_t *tracker,
    uint32_t outcome,
    uint8_t has_open_positions_or_sellable,
    uint8_t has_deficit,
    liq_error_detail_t *err_detail
) {
    liq_shim_enum_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_state_tracker_on_closeout_result(
        tracker, outcome, has_open_positions_or_sellable, has_deficit, &res.value);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_enum_res_t liq_shim_state_tracker_on_deficit_resolved(
    liq_state_tracker_t *tracker,
    uint32_t outcome,
    liq_error_detail_t *err_detail
) {
    liq_shim_enum_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_state_tracker_on_deficit_resolved(tracker, outcome, &res.value);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

/* ---- Inline InsuranceFund Shims ---- */

static inline liq_status_t liq_shim_insurance_fund_create(
    liq_i128_t initial_balance,
    uint8_t has_cfg,
    liq_insurance_fund_config_t cfg,
    size_t capacity,
    uint64_t hash_seed,
    liq_insurance_fund_t **out_fund,
    liq_error_detail_t *err_detail
) {
    cfg.struct_size = (uint32_t)sizeof(cfg);
    liq_status_t st = liq_insurance_fund_create(
        initial_balance, has_cfg ? &cfg : NULL, capacity, hash_seed, out_fund);
    liq_shim_capture_err(st, err_detail);
    return st;
}

static inline liq_shim_bool_res_t liq_shim_insurance_fund_is_poisoned(
    const liq_insurance_fund_t *fund,
    liq_error_detail_t *err_detail
) {
    liq_shim_bool_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_insurance_fund_is_poisoned(fund, &res.flag);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_i128_res_t liq_shim_insurance_fund_balance(
    const liq_insurance_fund_t *fund,
    liq_error_detail_t *err_detail
) {
    liq_shim_i128_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_insurance_fund_balance(fund, &res.value);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_u64_res_t liq_shim_insurance_fund_hash_seed(
    const liq_insurance_fund_t *fund,
    liq_error_detail_t *err_detail
) {
    liq_shim_u64_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_insurance_fund_hash_seed(fund, &res.value);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_i128_res_t liq_shim_insurance_fund_earmark_of(
    const liq_insurance_fund_t *fund,
    uint64_t account,
    liq_error_detail_t *err_detail
) {
    liq_shim_i128_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_insurance_fund_earmark_of(fund, account, &res.value);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_i128_res_t liq_shim_insurance_fund_free_balance_for(
    const liq_insurance_fund_t *fund,
    uint64_t account,
    liq_error_detail_t *err_detail
) {
    liq_shim_i128_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_insurance_fund_free_balance_for(fund, account, &res.value);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_opt_intent_res_t liq_shim_insurance_fund_set_earmark(
    liq_insurance_fund_t *fund,
    uint64_t account,
    liq_i128_t amount,
    uint64_t intent_id,
    liq_error_detail_t *err_detail
) {
    liq_shim_opt_intent_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_insurance_fund_set_earmark(
        fund, account, amount, intent_id, &res.intent, &res.has_intent);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_opt_intent_res_t liq_shim_insurance_fund_release_earmark(
    liq_insurance_fund_t *fund,
    uint64_t account,
    uint64_t intent_id,
    liq_error_detail_t *err_detail
) {
    liq_shim_opt_intent_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_insurance_fund_release_earmark(
        fund, account, intent_id, &res.intent, &res.has_intent);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_fund_draw_res_t liq_shim_insurance_fund_apply_draw(
    liq_insurance_fund_t *fund,
    uint64_t account,
    liq_i128_t shortfall,
    uint64_t intent_id,
    liq_error_detail_t *err_detail
) {
    liq_shim_fund_draw_res_t res;
    memset(&res, 0, sizeof(res));
    res.draw.struct_size = (uint32_t)sizeof(res.draw);
    res.status = liq_insurance_fund_apply_draw(
        fund, account, shortfall, intent_id, &res.draw, &res.intent, &res.has_intent);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

static inline liq_shim_opt_intent_res_t liq_shim_insurance_fund_credit_inflow(
    liq_insurance_fund_t *fund,
    uint64_t account,
    liq_i128_t amount,
    uint32_t source,
    uint64_t intent_id,
    liq_error_detail_t *err_detail
) {
    liq_shim_opt_intent_res_t res;
    memset(&res, 0, sizeof(res));
    res.status = liq_insurance_fund_credit_inflow(
        fund, account, amount, source, intent_id, &res.intent, &res.has_intent);
    liq_shim_capture_err(res.status, err_detail);
    return res;
}

#endif /* LIQUIDATION_GO_SHIMS_H */
