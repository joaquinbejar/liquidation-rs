#include <array>
#include <cassert>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <limits>
#include <span>
#include <utility>

#include "liquidation.hpp"

int main() {
    using namespace liquidation;

    // 1. Version & 128-bit helpers
    const auto ver = abi_version();
    assert(ver.major == 0u && ver.minor == 1u && ver.feature_flags == 0u);
    assert(crate_version() != nullptr);

    int64_t back64 = 0;
    assert(I128::from_i64(0).to_i64(back64) && back64 == 0);
    assert(I128::from_i64(std::numeric_limits<int64_t>::min()).to_i64(back64) &&
           back64 == std::numeric_limits<int64_t>::min());
    assert(I128::from_i64(std::numeric_limits<int64_t>::max()).to_i64(back64) &&
           back64 == std::numeric_limits<int64_t>::max());
    assert(!I128::from_parts(0u, 1).to_i64(back64));
    assert(!I128::from_parts(0u, -2).to_i64(back64));

    // 2. Move-only RAII handles + exact rational LinearModel (1/3 rate)
    const ::liq_linear_instrument_entry_t entries[1] = {{
        .instrument_id = 10u,
        .rates =
            {
                .im_rate_num = I128::from_i64(2).raw,
                .mm_rate_num = I128::from_i64(1).raw,
                .rate_den = I128::from_i64(3).raw,
            },
    }};
    const ::liq_linear_instrument_rates_t defaults = {
        .im_rate_num = I128::from_i64(10).raw,
        .mm_rate_num = I128::from_i64(5).raw,
        .rate_den = I128::from_i64(100).raw,
    };

    auto model_res = LinearModel::create(entries, defaults);
    assert(model_res.is_ok());
    LinearModel moved_model = std::move(model_res.value());
    assert(!static_cast<bool>(model_res.value()));
    assert(static_cast<bool>(moved_model));

    ::liq_position_snapshot_t pos{};
    pos.instrument_id = 10u;
    pos.quantity_lots = 1;
    pos.lot_size = 1u;
    pos.mark_price_ticks = U128::from_u64(100u).raw;
    pos.index_price_ticks = U128::from_u64(100u).raw;
    pos.tick_size = U128::from_u64(1u).raw;
    pos.contract_num = I128::from_i64(1).raw;
    pos.contract_den = I128::from_i64(1).raw;

    const auto pm = moved_model.position_margin(pos);
    assert(pm.is_ok());
    assert(pm.value().initial_margin == I128::from_i64(67));
    assert(pm.value().maintenance_margin == I128::from_i64(34));

    // 3. Scratch RAII, two-phase batch + closeout + copy_intents + PlanHeader validation
    auto scratch_res = Scratch::create(8u, 32u, 8u);
    assert(scratch_res.is_ok());
    Scratch scratch = std::move(scratch_res.value());

    const uint64_t due[2] = {20u, 10u};
    std::array<::liq_intent_t, 4> intent_buf{};
    std::array<uint64_t, 4> due_buf{};
    const auto b_res = scratch.plan_batch(due, 1u, intent_buf, due_buf);
    assert(b_res.is_ok());
    assert(b_res.value().intents_len == 2u && b_res.value().due_len == 2u);
    assert(due_buf[0] == 10u && due_buf[1] == 20u);
    assert(intent_has_account(intent_buf[0]));

    ::liq_account_snapshot_t snap{};
    snap.struct_size = static_cast<uint32_t>(sizeof(snap));
    snap.marks_known = 1u;
    snap.cash = I128::from_i64(100).raw;
    snap.equity = I128::from_i64(50).raw;
    snap.collateral = I128::from_i64(50).raw;
    snap.initial_margin = I128::from_i64(200).raw;
    snap.maintenance_margin = I128::from_i64(100).raw;

    pos.instrument_id = 1u;
    pos.quantity_lots = 20;

    ::liq_closeout_config_t cfg{};
    cfg.struct_size = static_cast<uint32_t>(sizeof(cfg));
    cfg.policy_kind = LIQ_CLOSEOUT_POLICY_STEPPED_BOOK_SWEEP;
    cfg.ordering = LIQ_CLOSEOUT_ORDER_LARGEST_MAINTENANCE;
    cfg.target = LIQ_CLOSEOUT_TARGET_MAINTENANCE;
    cfg.reference_mode = LIQ_REF_PRICE_INDEX;
    cfg.max_slippage_num = U128::from_u64(5u).raw;
    cfg.max_slippage_den = U128::from_u64(100u).raw;
    cfg.max_levels = 4u;
    cfg.taker_fee_num = I128::from_i64(1).raw;
    cfg.taker_fee_den = I128::from_i64(1000).raw;
    cfg.max_search_evals = 32u;
    cfg.tif = LIQ_CLOSE_TIF_IOC;

    const ::liq_liquidity_level_t bids[1] = {{U128::from_u64(100u).raw, 20u}};
    const ::liq_book_instrument_t book_instrs[1] = {{1u, bids, 1u, nullptr, 0u}};
    const ::liq_book_snapshot_t book = {
        .struct_size = static_cast<uint32_t>(sizeof(::liq_book_snapshot_t)),
        ._pad0 = 0u,
        .instruments = book_instrs,
        .instruments_len = 1u,
    };

    // Preflight with empty span -> BufferTooSmall, then copy_intents
    const auto short_res = scratch.plan_closeout(
        99u, 10u, 7u, 0u, snap, std::span<const ::liq_position_snapshot_t>(&pos, 1u), {}, cfg,
        moved_model, book, {});
    assert(!short_res.is_ok() && short_res.status() == Status::BufferTooSmall);
    assert(short_res.value().intents_len == 1u);

    const auto copied =
        scratch.copy_intents(short_res.value().plan.result_gen, intent_buf);
    assert(copied.is_ok() && copied.value().intents_len == 1u);
    assert(intent_buf[0].kind == LIQ_INTENT_SUBMIT_CLOSE_ORDER);

    const auto dig = position_digest(std::span<const ::liq_position_snapshot_t>(&pos, 1u));
    assert(dig.is_ok());
    assert(validate_plan_header(copied.value().meta.header, 10u, 7u, 0u, dig.value()).is_ok());

    const auto stale =
        validate_plan_header(copied.value().meta.header, 10u, 8u, 0u, dig.value());
    assert(!stale.is_ok() && stale.status() == Status::StalePlan);
    assert(stale.detail().stale_expected_seq == 7u && stale.detail().stale_actual_seq == 8u);

    // 4. StateTracker & InsuranceFund RAII + Backstop helpers
    auto tracker_res = StateTracker::create();
    assert(tracker_res.is_ok());
    ::liq_margin_call_config_t tracker_cfg{};
    tracker_cfg.struct_size = static_cast<std::uint32_t>(sizeof(tracker_cfg));
    tracker_cfg.has_hard_mm_bps = 1u;
    tracker_cfg.hard_mm_bps = 10'000u;
    assert(StateTracker::create(tracker_cfg).is_ok());
    tracker_cfg.hard_mm_bps = 10'001u;
    assert(StateTracker::create(tracker_cfg).status() == Status::InvalidParameters);
    const auto ph_res = tracker_res.value().on_snapshot(snap, 1000u);
    assert(ph_res.is_ok() && ph_res.value().kind == LIQ_PHASE_ACTIVE);

    auto fund_res = InsuranceFund::create(I128::from_i64(500), 8u, 0u);
    assert(fund_res.is_ok());
    const auto em = fund_res.value().set_earmark(10u, I128::from_i64(200), 1u);
    assert(em.is_ok() && em.value().has_intent);
    const auto dr = fund_res.value().apply_draw(10u, I128::from_i64(150), 2u);
    assert(dr.is_ok() && dr.value().has_intent);
    assert(I128{dr.value().draw.drawn} == I128::from_i64(150));

    const auto dec = decide_residual(LIQ_HEALTH_BANKRUPT, I128::from_i64(600), I128::from_i64(200),
                                     true, false, LIQ_WATERFALL_POLICY_XYNTHEX_ADR0014);
    assert(dec.is_ok() && dec.value().kind == LIQ_RESIDUAL_RUN_ADL);

    std::printf("test_cpp (C++20 -fno-exceptions -fno-rtti): ALL PASSED\n");
    return 0;
}
