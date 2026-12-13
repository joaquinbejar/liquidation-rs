#ifndef LIQUIDATION_HPP
#define LIQUIDATION_HPP

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <span>
#include <type_traits>
#include <utility>

#include "liquidation.h"

namespace liquidation {

// ---- ABI Layout Canaries (ADR 0006) ----
static_assert(sizeof(::liq_u128_t) == 16 && alignof(::liq_u128_t) == 8,
              "liq_u128_t layout mismatch");
static_assert(sizeof(::liq_i128_t) == 16 && alignof(::liq_i128_t) == 8,
              "liq_i128_t layout mismatch");
static_assert(sizeof(::liq_intent_t) == 152 && alignof(::liq_intent_t) == 8,
              "liq_intent_t layout mismatch");
static_assert(offsetof(::liq_intent_t, price_ticks) == 88, "price_ticks offset mismatch");
static_assert(offsetof(::liq_intent_t, amount) == 104, "amount offset mismatch");
static_assert(offsetof(::liq_intent_t, amount2) == 120, "amount2 offset mismatch");
static_assert(offsetof(::liq_intent_t, tif) == 136, "tif offset mismatch");
static_assert(sizeof(::liq_plan_header_t) == 40 && alignof(::liq_plan_header_t) == 8,
              "liq_plan_header_t layout mismatch");
static_assert(sizeof(::liq_linear_instrument_rates_t) == 48 &&
                  alignof(::liq_linear_instrument_rates_t) == 8,
              "liq_linear_instrument_rates_t layout mismatch");

// ---- Portable 128-bit Integer Helpers (unsigned bit-assembly only, no __int128) ----

struct U128 final {
    ::liq_u128_t raw{0u, 0u};

    constexpr U128() noexcept = default;
    constexpr explicit U128(::liq_u128_t v) noexcept : raw(v) {}
    constexpr U128(uint64_t lo, uint64_t hi) noexcept : raw{lo, hi} {}

    [[nodiscard]] static constexpr U128 from_u64(uint64_t v) noexcept { return U128{v, 0u}; }
    [[nodiscard]] static constexpr U128 from_parts(uint64_t lo, uint64_t hi) noexcept {
        return U128{lo, hi};
    }

    [[nodiscard]] constexpr bool to_u64(uint64_t &out) const noexcept {
        if (raw.hi != 0u) {
            return false;
        }
        out = raw.lo;
        return true;
    }

    [[nodiscard]] constexpr bool operator==(const U128 &other) const noexcept {
        return raw.lo == other.raw.lo && raw.hi == other.raw.hi;
    }
    [[nodiscard]] constexpr bool operator!=(const U128 &other) const noexcept {
        return !(*this == other);
    }
};

struct I128 final {
    ::liq_i128_t raw{0u, 0};

    constexpr I128() noexcept = default;
    constexpr explicit I128(::liq_i128_t v) noexcept : raw(v) {}
    constexpr I128(uint64_t lo, int64_t hi) noexcept : raw{lo, hi} {}

    [[nodiscard]] static constexpr I128 from_i64(int64_t v) noexcept {
        const uint64_t lo = static_cast<uint64_t>(v);
        const int64_t hi = (v < 0) ? int64_t{-1} : int64_t{0};
        return I128{lo, hi};
    }

    [[nodiscard]] static constexpr I128 from_parts(uint64_t lo, int64_t hi) noexcept {
        return I128{lo, hi};
    }

    [[nodiscard]] constexpr bool is_negative() const noexcept { return raw.hi < 0; }

    [[nodiscard]] constexpr bool to_i64(int64_t &out) const noexcept {
        const uint64_t sign_bit = uint64_t{1} << 63;
        if (raw.hi == 0 && raw.lo < sign_bit) {
            out = static_cast<int64_t>(raw.lo);
            return true;
        }
        if (raw.hi == int64_t{-1} && raw.lo >= sign_bit) {
            // Two's-complement conversion without signed overflow UB.
            const uint64_t abs_minus_one = ~raw.lo;
            out = -static_cast<int64_t>(abs_minus_one) - 1;
            return true;
        }
        return false;
    }

    [[nodiscard]] constexpr bool operator==(const I128 &other) const noexcept {
        return raw.lo == other.raw.lo && raw.hi == other.raw.hi;
    }
    [[nodiscard]] constexpr bool operator!=(const I128 &other) const noexcept {
        return !(*this == other);
    }
};

// ---- Status & Result<T> (-fno-exceptions -fno-rtti clean) ----

enum class Status : int32_t {
    Ok = LIQ_STATUS_OK,
    NullPointer = LIQ_STATUS_NULL_POINTER,
    InvalidStructSize = LIQ_STATUS_INVALID_STRUCT_SIZE,
    BufferTooSmall = LIQ_STATUS_BUFFER_TOO_SMALL,
    InvalidEnum = LIQ_STATUS_INVALID_ENUM,
    InvalidAlignment = LIQ_STATUS_INVALID_ALIGNMENT,
    DivisionByZero = LIQ_STATUS_DIVISION_BY_ZERO,
    ArithmeticOverflow = LIQ_STATUS_ARITHMETIC_OVERFLOW,
    InvalidParameters = LIQ_STATUS_INVALID_PARAMETERS,
    NonMonotonicTimestamp = LIQ_STATUS_NON_MONOTONIC_TIMESTAMP,
    StalePlan = LIQ_STATUS_STALE_PLAN,
    MarginModelError = LIQ_STATUS_MARGIN_MODEL_ERROR,
    UnsupportedNonMonotone = LIQ_STATUS_UNSUPPORTED_NON_MONOTONE,
    PlanPreconditionMismatch = LIQ_STATUS_PLAN_PRECONDITION_MISMATCH,
    NoPendingResult = LIQ_STATUS_NO_PENDING_RESULT,
    Poisoned = LIQ_STATUS_POISONED,
    InternalPanic = LIQ_STATUS_INTERNAL_PANIC,
};

[[nodiscard]] inline ::liq_error_detail_t last_error_detail() noexcept {
    ::liq_error_detail_t detail{};
    detail.struct_size = static_cast<uint32_t>(sizeof(detail));
    (void)::liq_last_error_detail(&detail);
    return detail;
}

[[nodiscard]] inline const char *last_error_message() noexcept {
    return ::liq_last_error_message();
}

template <typename T>
class Result final {
public:
    [[nodiscard]] static Result ok(T value) noexcept {
        return Result(Status::Ok, std::move(value), ::liq_error_detail_t{});
    }

    [[nodiscard]] static Result err(::liq_status_t st) noexcept {
        return Result(static_cast<Status>(st), T{}, last_error_detail());
    }

    [[nodiscard]] static Result err_with_value(::liq_status_t st, T value) noexcept {
        return Result(static_cast<Status>(st), std::move(value), last_error_detail());
    }

    [[nodiscard]] bool is_ok() const noexcept { return status_ == Status::Ok; }
    [[nodiscard]] explicit operator bool() const noexcept { return is_ok(); }
    [[nodiscard]] Status status() const noexcept { return status_; }
    [[nodiscard]] ::liq_status_t raw_status() const noexcept {
        return static_cast<::liq_status_t>(status_);
    }
    [[nodiscard]] const ::liq_error_detail_t &detail() const noexcept { return detail_; }
    [[nodiscard]] const T &value() const noexcept { return value_; }
    [[nodiscard]] T &value() noexcept { return value_; }
    [[nodiscard]] T take() noexcept { return std::move(value_); }

private:
    Result(Status status, T value, ::liq_error_detail_t detail) noexcept
        : status_(status), value_(std::move(value)), detail_(detail) {}

    Status status_;
    T value_;
    ::liq_error_detail_t detail_;
};

template <>
class Result<void> final {
public:
    [[nodiscard]] static Result ok() noexcept {
        return Result(Status::Ok, ::liq_error_detail_t{});
    }

    [[nodiscard]] static Result err(::liq_status_t st) noexcept {
        return Result(static_cast<Status>(st), last_error_detail());
    }

    [[nodiscard]] bool is_ok() const noexcept { return status_ == Status::Ok; }
    [[nodiscard]] explicit operator bool() const noexcept { return is_ok(); }
    [[nodiscard]] Status status() const noexcept { return status_; }
    [[nodiscard]] ::liq_status_t raw_status() const noexcept {
        return static_cast<::liq_status_t>(status_);
    }
    [[nodiscard]] const ::liq_error_detail_t &detail() const noexcept { return detail_; }

private:
    Result(Status status, ::liq_error_detail_t detail) noexcept
        : status_(status), detail_(detail) {}

    Status status_;
    ::liq_error_detail_t detail_;
};

// ---- Versioning & Stateless Helpers ----

[[nodiscard]] inline ::liq_abi_version_t abi_version() noexcept { return ::liq_abi_version(); }

[[nodiscard]] inline const char *crate_version() noexcept { return ::liq_crate_version(); }

[[nodiscard]] inline bool intent_has_account(const ::liq_intent_t &intent) noexcept {
    return ::liq_intent_has_account(&intent);
}

[[nodiscard]] inline Result<::liq_account_health_t> assess_health(
    const ::liq_account_snapshot_t &snapshot) noexcept {
    uint32_t out = 0u;
    const auto st = ::liq_assess_health(&snapshot, 0u, 0u, &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_account_health_t>::err(st);
    }
    return Result<::liq_account_health_t>::ok(static_cast<::liq_account_health_t>(out));
}

[[nodiscard]] inline Result<::liq_account_health_t> assess_health(
    const ::liq_account_snapshot_t &snapshot,
    ::liq_account_health_t previous) noexcept {
    uint32_t out = 0u;
    const auto st = ::liq_assess_health(&snapshot, 1u, static_cast<uint32_t>(previous), &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_account_health_t>::err(st);
    }
    return Result<::liq_account_health_t>::ok(static_cast<::liq_account_health_t>(out));
}

[[nodiscard]] inline Result<::liq_insurance_draw_t> compute_insurance_draw(
    I128 shortfall,
    I128 available_fund) noexcept {
    ::liq_insurance_draw_t out{};
    out.struct_size = static_cast<uint32_t>(sizeof(out));
    const auto st = ::liq_compute_insurance_draw(shortfall.raw, available_fund.raw, &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_insurance_draw_t>::err(st);
    }
    return Result<::liq_insurance_draw_t>::ok(out);
}

[[nodiscard]] inline Result<uint64_t> position_digest(
    std::span<const ::liq_position_snapshot_t> positions) noexcept {
    uint64_t digest = 0u;
    const auto st = ::liq_position_digest(positions.data(), positions.size(), &digest);
    if (st != LIQ_STATUS_OK) {
        return Result<uint64_t>::err(st);
    }
    return Result<uint64_t>::ok(digest);
}

[[nodiscard]] inline Result<void> validate_plan_header(
    const ::liq_plan_header_t &header,
    uint64_t actual_account_id,
    uint64_t actual_confirmed_seq,
    uint32_t actual_open_orders,
    uint64_t actual_position_digest) noexcept {
    const auto st = ::liq_plan_header_validate(&header, actual_account_id, actual_confirmed_seq,
                                               actual_open_orders, actual_position_digest);
    if (st != LIQ_STATUS_OK) {
        return Result<void>::err(st);
    }
    return Result<void>::ok();
}

// ---- Move-Only RAII Handles ----

class LinearModel final {
public:
    LinearModel() noexcept = default;
    explicit LinearModel(::liq_linear_model_t *ptr) noexcept : ptr_(ptr) {}
    ~LinearModel() noexcept { reset(); }

    LinearModel(const LinearModel &) = delete;
    LinearModel &operator=(const LinearModel &) = delete;

    LinearModel(LinearModel &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    LinearModel &operator=(LinearModel &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<LinearModel> create(
        std::span<const ::liq_linear_instrument_entry_t> entries,
        const ::liq_linear_instrument_rates_t &default_rates) noexcept {
        ::liq_linear_model_t *raw = nullptr;
        const auto st =
            ::liq_linear_model_create(entries.data(), entries.size(), &default_rates, &raw);
        if (st != LIQ_STATUS_OK) {
            return Result<LinearModel>::err(st);
        }
        return Result<LinearModel>::ok(LinearModel(raw));
    }

    void reset(::liq_linear_model_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::liq_linear_model_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] ::liq_linear_model_t *raw() noexcept { return ptr_; }
    [[nodiscard]] const ::liq_linear_model_t *raw() const noexcept { return ptr_; }
    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

    [[nodiscard]] Result<::liq_linear_instrument_rates_t> rates_for(
        uint64_t instrument_id) const noexcept {
        ::liq_linear_instrument_rates_t out{};
        const auto st = ::liq_linear_model_rates_for(ptr_, instrument_id, &out);
        if (st != LIQ_STATUS_OK) {
            return Result<::liq_linear_instrument_rates_t>::err(st);
        }
        return Result<::liq_linear_instrument_rates_t>::ok(out);
    }

    struct MarginPair final {
        I128 initial_margin;
        I128 maintenance_margin;
    };

    [[nodiscard]] Result<MarginPair> margin_for(
        std::span<const ::liq_position_snapshot_t> positions) const noexcept {
        ::liq_i128_t im{}, mm{};
        const auto st =
            ::liq_linear_model_margin_for(ptr_, positions.data(), positions.size(), &im, &mm);
        if (st != LIQ_STATUS_OK) {
            return Result<MarginPair>::err(st);
        }
        return Result<MarginPair>::ok(MarginPair{I128{im}, I128{mm}});
    }

    [[nodiscard]] Result<MarginPair> position_margin(
        const ::liq_position_snapshot_t &pos) const noexcept {
        ::liq_i128_t im{}, mm{};
        const auto st = ::liq_linear_model_position_margin(ptr_, &pos, &im, &mm);
        if (st != LIQ_STATUS_OK) {
            return Result<MarginPair>::err(st);
        }
        return Result<MarginPair>::ok(MarginPair{I128{im}, I128{mm}});
    }

private:
    ::liq_linear_model_t *ptr_{nullptr};
};

class Scratch final {
public:
    Scratch() noexcept = default;
    explicit Scratch(::liq_scratch_t *ptr) noexcept : ptr_(ptr) {}
    ~Scratch() noexcept { reset(); }

    Scratch(const Scratch &) = delete;
    Scratch &operator=(const Scratch &) = delete;

    Scratch(Scratch &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    Scratch &operator=(Scratch &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<Scratch> create(size_t positions_cap,
                                                size_t intents_cap,
                                                size_t accounts_cap) noexcept {
        ::liq_scratch_t *raw = nullptr;
        const auto st = ::liq_scratch_create(positions_cap, intents_cap, accounts_cap, &raw);
        if (st != LIQ_STATUS_OK) {
            return Result<Scratch>::err(st);
        }
        return Result<Scratch>::ok(Scratch(raw));
    }

    void reset(::liq_scratch_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::liq_scratch_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] ::liq_scratch_t *raw() noexcept { return ptr_; }
    [[nodiscard]] const ::liq_scratch_t *raw() const noexcept { return ptr_; }
    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

    [[nodiscard]] Result<bool> is_poisoned() const noexcept {
        uint8_t p = 0u;
        const auto st = ::liq_scratch_is_poisoned(ptr_, &p);
        if (st != LIQ_STATUS_OK) {
            return Result<bool>::err(st);
        }
        return Result<bool>::ok(p != 0u);
    }

    [[nodiscard]] Result<void> clear() noexcept {
        const auto st = ::liq_scratch_clear(ptr_);
        if (st != LIQ_STATUS_OK) {
            return Result<void>::err(st);
        }
        return Result<void>::ok();
    }

    struct BatchOutput final {
        ::liq_batch_plan_t plan{};
        size_t intents_len{0};
        size_t due_len{0};
    };

    [[nodiscard]] Result<BatchOutput> plan_batch(std::span<const uint64_t> due_accounts,
                                                 uint64_t start_intent_id,
                                                 std::span<::liq_intent_t> out_intents,
                                                 std::span<uint64_t> out_due_accounts) noexcept {
        BatchOutput out{};
        out.plan.struct_size = static_cast<uint32_t>(sizeof(out.plan));
        const auto st = ::liq_plan_batch(
            ptr_, due_accounts.data(), due_accounts.size(), start_intent_id, out_intents.data(),
            out_intents.size(), &out.intents_len, out_due_accounts.data(), out_due_accounts.size(),
            &out.due_len, &out.plan);
        if (st != LIQ_STATUS_OK) {
            return Result<BatchOutput>::err_with_value(st, out);
        }
        return Result<BatchOutput>::ok(out);
    }

    struct CloseoutOutput final {
        ::liq_closeout_plan_t plan{};
        size_t intents_len{0};
    };

    [[nodiscard]] Result<CloseoutOutput> plan_closeout(
        uint64_t plan_id,
        uint64_t account_id,
        uint64_t confirmed_seq,
        uint32_t open_orders_count,
        const ::liq_account_snapshot_t &snapshot,
        std::span<const ::liq_position_snapshot_t> positions,
        std::span<const ::liq_collateral_priority_t> priorities,
        const ::liq_closeout_config_t &config,
        const LinearModel &model,
        const ::liq_book_snapshot_t &book,
        std::span<::liq_intent_t> out_intents) noexcept {
        CloseoutOutput out{};
        out.plan.struct_size = static_cast<uint32_t>(sizeof(out.plan));
        const auto st = ::liq_plan_closeout(
            ptr_, plan_id, account_id, confirmed_seq, open_orders_count, &snapshot, 0u, 0u,
            positions.data(), positions.size(), priorities.data(), priorities.size(), &config,
            model.raw(), &book, out_intents.data(), out_intents.size(), &out.intents_len,
            &out.plan);
        if (st != LIQ_STATUS_OK) {
            return Result<CloseoutOutput>::err_with_value(st, out);
        }
        return Result<CloseoutOutput>::ok(out);
    }

    [[nodiscard]] Result<CloseoutOutput> plan_closeout_for_phase(
        uint64_t plan_id,
        uint64_t account_id,
        uint64_t confirmed_seq,
        uint32_t open_orders_count,
        const ::liq_account_snapshot_t &snapshot,
        const ::liq_phase_state_t &phase,
        std::span<const ::liq_position_snapshot_t> positions,
        std::span<const ::liq_collateral_priority_t> priorities,
        const ::liq_closeout_config_t &config,
        const LinearModel &model,
        const ::liq_book_snapshot_t &book,
        std::span<::liq_intent_t> out_intents) noexcept {
        CloseoutOutput out{};
        out.plan.struct_size = static_cast<uint32_t>(sizeof(out.plan));
        const auto st = ::liq_plan_closeout_for_phase(
            ptr_, plan_id, account_id, confirmed_seq, open_orders_count, &snapshot, 0u, 0u, &phase,
            positions.data(), positions.size(), priorities.data(), priorities.size(), &config,
            model.raw(), &book, out_intents.data(), out_intents.size(), &out.intents_len,
            &out.plan);
        if (st != LIQ_STATUS_OK) {
            return Result<CloseoutOutput>::err_with_value(st, out);
        }
        return Result<CloseoutOutput>::ok(out);
    }

    struct CopyIntentsOutput final {
        ::liq_plan_meta_t meta{};
        size_t intents_len{0};
    };

    [[nodiscard]] Result<CopyIntentsOutput> copy_intents(
        uint64_t expected_result_gen,
        std::span<::liq_intent_t> out_intents) const noexcept {
        CopyIntentsOutput out{};
        out.meta.struct_size = static_cast<uint32_t>(sizeof(out.meta));
        const auto st = ::liq_scratch_copy_intents(ptr_, expected_result_gen, out_intents.data(),
                                                   out_intents.size(), &out.intents_len, &out.meta);
        if (st != LIQ_STATUS_OK) {
            return Result<CopyIntentsOutput>::err_with_value(st, out);
        }
        return Result<CopyIntentsOutput>::ok(out);
    }

    [[nodiscard]] Result<size_t> copy_batch_queue(
        uint64_t expected_result_gen,
        std::span<uint64_t> out_due_accounts) const noexcept {
        size_t len = 0u;
        const auto st = ::liq_scratch_copy_batch_queue(
            ptr_, expected_result_gen, out_due_accounts.data(), out_due_accounts.size(), &len);
        if (st != LIQ_STATUS_OK) {
            return Result<size_t>::err_with_value(st, len);
        }
        return Result<size_t>::ok(len);
    }

    struct WaterfallOutput final {
        ::liq_waterfall_summary_t summary{};
        size_t intents_len{0};
    };

    [[nodiscard]] Result<WaterfallOutput> plan_collateral_waterfall(
        uint64_t account_id,
        std::span<const ::liq_collateral_priority_t> priorities,
        const ::liq_book_snapshot_t &book,
        I128 initial_mm_shortfall,
        I128 initial_cash_shortfall,
        size_t max_levels,
        I128 taker_fee_num,
        I128 taker_fee_den,
        uint64_t start_intent_id,
        std::span<::liq_intent_t> out_intents) noexcept {
        WaterfallOutput out{};
        out.summary.struct_size = static_cast<uint32_t>(sizeof(out.summary));
        const auto st = ::liq_plan_collateral_waterfall(
            ptr_, account_id, priorities.data(), priorities.size(), &book, initial_mm_shortfall.raw,
            initial_cash_shortfall.raw, max_levels, taker_fee_num.raw, taker_fee_den.raw,
            start_intent_id, out_intents.data(), out_intents.size(), &out.intents_len,
            &out.summary);
        if (st != LIQ_STATUS_OK) {
            return Result<WaterfallOutput>::err_with_value(st, out);
        }
        return Result<WaterfallOutput>::ok(out);
    }

    struct AdlOutput final {
        ::liq_adl_plan_t plan{};
        size_t intents_len{0};
    };

    [[nodiscard]] Result<AdlOutput> plan_adl(
        uint64_t plan_id,
        uint64_t bankrupt_account,
        uint64_t confirmed_seq,
        uint32_t open_orders_count,
        std::span<const ::liq_position_snapshot_t> positions_for_digest,
        I128 y_requested,
        std::span<const ::liq_adl_instrument_input_t> instruments,
        const ::liq_adl_policy_t &policy,
        std::span<::liq_intent_t> out_intents) noexcept {
        AdlOutput out{};
        out.plan.struct_size = static_cast<uint32_t>(sizeof(out.plan));
        const auto st = ::liq_plan_adl(
            ptr_, plan_id, bankrupt_account, confirmed_seq, open_orders_count,
            positions_for_digest.data(), positions_for_digest.size(), y_requested.raw,
            instruments.data(), instruments.size(), &policy, out_intents.data(), out_intents.size(),
            &out.intents_len, &out.plan);
        if (st != LIQ_STATUS_OK) {
            return Result<AdlOutput>::err_with_value(st, out);
        }
        return Result<AdlOutput>::ok(out);
    }

    struct SocializedOutput final {
        ::liq_socialized_loss_summary_t summary{};
        size_t intents_len{0};
    };

    [[nodiscard]] Result<SocializedOutput> plan_socialized_loss(
        I128 y_deficit,
        std::span<const ::liq_profitable_account_t> winners,
        ::liq_socialized_residual_policy_t residual_policy,
        uint64_t start_intent_id,
        std::span<::liq_intent_t> out_intents) noexcept {
        SocializedOutput out{};
        out.summary.struct_size = static_cast<uint32_t>(sizeof(out.summary));
        const auto st = ::liq_plan_socialized_loss(
            ptr_, y_deficit.raw, winners.data(), winners.size(),
            static_cast<uint32_t>(residual_policy), start_intent_id, out_intents.data(),
            out_intents.size(), &out.intents_len, &out.summary);
        if (st != LIQ_STATUS_OK) {
            return Result<SocializedOutput>::err_with_value(st, out);
        }
        return Result<SocializedOutput>::ok(out);
    }

    struct CcpOutput final {
        ::liq_ccp_waterfall_result_t result{};
        size_t debits_len{0};
    };

    [[nodiscard]] Result<CcpOutput> evaluate_ccp_waterfall(
        I128 deficit,
        I128 defaulter_im,
        I128 defaulter_df,
        I128 ccp_sitg,
        std::span<const ::liq_survivor_df_member_t> survivors,
        std::span<::liq_survivor_debit_t> out_debits) noexcept {
        CcpOutput out{};
        out.result.struct_size = static_cast<uint32_t>(sizeof(out.result));
        const auto st = ::liq_evaluate_ccp_waterfall(
            ptr_, deficit.raw, defaulter_im.raw, defaulter_df.raw, ccp_sitg.raw, survivors.data(),
            survivors.size(), out_debits.data(), out_debits.size(), &out.debits_len, &out.result);
        if (st != LIQ_STATUS_OK) {
            return Result<CcpOutput>::err_with_value(st, out);
        }
        return Result<CcpOutput>::ok(out);
    }

    [[nodiscard]] Result<size_t> copy_ccp_debits(
        uint64_t expected_result_gen,
        std::span<::liq_survivor_debit_t> out_debits) const noexcept {
        size_t len = 0u;
        const auto st = ::liq_scratch_copy_ccp_debits(
            ptr_, expected_result_gen, out_debits.data(), out_debits.size(), &len);
        if (st != LIQ_STATUS_OK) {
            return Result<size_t>::err_with_value(st, len);
        }
        return Result<size_t>::ok(len);
    }

private:
    ::liq_scratch_t *ptr_{nullptr};
};

class StateTracker final {
public:
    StateTracker() noexcept = default;
    explicit StateTracker(::liq_state_tracker_t *ptr) noexcept : ptr_(ptr) {}
    ~StateTracker() noexcept { reset(); }

    StateTracker(const StateTracker &) = delete;
    StateTracker &operator=(const StateTracker &) = delete;

    StateTracker(StateTracker &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    StateTracker &operator=(StateTracker &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<StateTracker> create() noexcept {
        ::liq_state_tracker_t *raw = nullptr;
        const auto st = ::liq_state_tracker_create(nullptr, &raw);
        if (st != LIQ_STATUS_OK) {
            return Result<StateTracker>::err(st);
        }
        return Result<StateTracker>::ok(StateTracker(raw));
    }

    [[nodiscard]] static Result<StateTracker> create(
        const ::liq_margin_call_config_t &config) noexcept {
        ::liq_state_tracker_t *raw = nullptr;
        const auto st = ::liq_state_tracker_create(&config, &raw);
        if (st != LIQ_STATUS_OK) {
            return Result<StateTracker>::err(st);
        }
        return Result<StateTracker>::ok(StateTracker(raw));
    }

    void reset(::liq_state_tracker_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::liq_state_tracker_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] ::liq_state_tracker_t *raw() noexcept { return ptr_; }
    [[nodiscard]] const ::liq_state_tracker_t *raw() const noexcept { return ptr_; }
    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

    [[nodiscard]] Result<::liq_phase_state_t> phase() const noexcept {
        ::liq_phase_state_t out{};
        out.struct_size = static_cast<uint32_t>(sizeof(out));
        const auto st = ::liq_state_tracker_phase(ptr_, &out);
        if (st != LIQ_STATUS_OK) {
            return Result<::liq_phase_state_t>::err(st);
        }
        return Result<::liq_phase_state_t>::ok(out);
    }

    [[nodiscard]] Result<::liq_phase_state_t> on_snapshot(
        const ::liq_account_snapshot_t &snapshot,
        uint64_t now_ns) noexcept {
        ::liq_phase_state_t out{};
        out.struct_size = static_cast<uint32_t>(sizeof(out));
        const auto st = ::liq_state_tracker_on_snapshot(ptr_, &snapshot, now_ns, &out);
        if (st != LIQ_STATUS_OK) {
            return Result<::liq_phase_state_t>::err(st);
        }
        return Result<::liq_phase_state_t>::ok(out);
    }

    [[nodiscard]] Result<::liq_phase_state_t> on_snapshot_with_open_positions(
        const ::liq_account_snapshot_t &snapshot,
        uint64_t now_ns,
        bool has_open_positions) noexcept {
        ::liq_phase_state_t out{};
        out.struct_size = static_cast<uint32_t>(sizeof(out));
        const auto st = ::liq_state_tracker_on_snapshot_with_open_positions(
            ptr_, &snapshot, now_ns, has_open_positions ? 1u : 0u, &out);
        if (st != LIQ_STATUS_OK) {
            return Result<::liq_phase_state_t>::err(st);
        }
        return Result<::liq_phase_state_t>::ok(out);
    }

    [[nodiscard]] Result<void> on_auction_started(uint64_t auction_id,
                                                  uint64_t deadline_ns) noexcept {
        const auto st = ::liq_state_tracker_on_auction_started(ptr_, auction_id, deadline_ns);
        if (st != LIQ_STATUS_OK) {
            return Result<void>::err(st);
        }
        return Result<void>::ok();
    }

    [[nodiscard]] Result<::liq_xynthex_outcome_t> on_closeout_result(
        ::liq_closeout_outcome_t outcome,
        bool has_open_positions_or_sellable,
        bool has_deficit) noexcept {
        uint32_t out = 0u;
        const auto st = ::liq_state_tracker_on_closeout_result(
            ptr_, static_cast<uint32_t>(outcome), has_open_positions_or_sellable ? 1u : 0u,
            has_deficit ? 1u : 0u, &out);
        if (st != LIQ_STATUS_OK) {
            return Result<::liq_xynthex_outcome_t>::err(st);
        }
        return Result<::liq_xynthex_outcome_t>::ok(static_cast<::liq_xynthex_outcome_t>(out));
    }

    [[nodiscard]] Result<::liq_xynthex_outcome_t> on_deficit_resolved(
        ::liq_close_outcome_t outcome) noexcept {
        uint32_t out = 0u;
        const auto st =
            ::liq_state_tracker_on_deficit_resolved(ptr_, static_cast<uint32_t>(outcome), &out);
        if (st != LIQ_STATUS_OK) {
            return Result<::liq_xynthex_outcome_t>::err(st);
        }
        return Result<::liq_xynthex_outcome_t>::ok(static_cast<::liq_xynthex_outcome_t>(out));
    }

private:
    ::liq_state_tracker_t *ptr_{nullptr};
};

class InsuranceFund final {
public:
    InsuranceFund() noexcept = default;
    explicit InsuranceFund(::liq_insurance_fund_t *ptr) noexcept : ptr_(ptr) {}
    ~InsuranceFund() noexcept { reset(); }

    InsuranceFund(const InsuranceFund &) = delete;
    InsuranceFund &operator=(const InsuranceFund &) = delete;

    InsuranceFund(InsuranceFund &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    InsuranceFund &operator=(InsuranceFund &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<InsuranceFund> create(I128 initial_balance,
                                                      size_t capacity = 0,
                                                      uint64_t hash_seed = 0) noexcept {
        ::liq_insurance_fund_t *raw = nullptr;
        const auto st =
            ::liq_insurance_fund_create(initial_balance.raw, nullptr, capacity, hash_seed, &raw);
        if (st != LIQ_STATUS_OK) {
            return Result<InsuranceFund>::err(st);
        }
        return Result<InsuranceFund>::ok(InsuranceFund(raw));
    }

    [[nodiscard]] static Result<InsuranceFund> create(
        I128 initial_balance,
        const ::liq_insurance_fund_config_t &config,
        size_t capacity = 0,
        uint64_t hash_seed = 0) noexcept {
        ::liq_insurance_fund_t *raw = nullptr;
        const auto st =
            ::liq_insurance_fund_create(initial_balance.raw, &config, capacity, hash_seed, &raw);
        if (st != LIQ_STATUS_OK) {
            return Result<InsuranceFund>::err(st);
        }
        return Result<InsuranceFund>::ok(InsuranceFund(raw));
    }

    void reset(::liq_insurance_fund_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::liq_insurance_fund_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] ::liq_insurance_fund_t *raw() noexcept { return ptr_; }
    [[nodiscard]] const ::liq_insurance_fund_t *raw() const noexcept { return ptr_; }
    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

    [[nodiscard]] Result<I128> balance() const noexcept {
        ::liq_i128_t bal{};
        const auto st = ::liq_insurance_fund_balance(ptr_, &bal);
        if (st != LIQ_STATUS_OK) {
            return Result<I128>::err(st);
        }
        return Result<I128>::ok(I128{bal});
    }

    [[nodiscard]] Result<I128> earmark_of(uint64_t account) const noexcept {
        ::liq_i128_t em{};
        const auto st = ::liq_insurance_fund_earmark_of(ptr_, account, &em);
        if (st != LIQ_STATUS_OK) {
            return Result<I128>::err(st);
        }
        return Result<I128>::ok(I128{em});
    }

    [[nodiscard]] Result<I128> free_balance_for(uint64_t account) const noexcept {
        ::liq_i128_t fb{};
        const auto st = ::liq_insurance_fund_free_balance_for(ptr_, account, &fb);
        if (st != LIQ_STATUS_OK) {
            return Result<I128>::err(st);
        }
        return Result<I128>::ok(I128{fb});
    }

    struct OptionalIntent final {
        ::liq_intent_t intent{};
        bool has_intent{false};
    };

    [[nodiscard]] Result<OptionalIntent> set_earmark(uint64_t account,
                                                     I128 amount,
                                                     uint64_t intent_id) noexcept {
        OptionalIntent out{};
        uint8_t has = 0u;
        const auto st = ::liq_insurance_fund_set_earmark(ptr_, account, amount.raw, intent_id,
                                                         &out.intent, &has);
        if (st != LIQ_STATUS_OK) {
            return Result<OptionalIntent>::err(st);
        }
        out.has_intent = (has != 0u);
        return Result<OptionalIntent>::ok(out);
    }

    [[nodiscard]] Result<OptionalIntent> release_earmark(uint64_t account,
                                                         uint64_t intent_id) noexcept {
        OptionalIntent out{};
        uint8_t has = 0u;
        const auto st =
            ::liq_insurance_fund_release_earmark(ptr_, account, intent_id, &out.intent, &has);
        if (st != LIQ_STATUS_OK) {
            return Result<OptionalIntent>::err(st);
        }
        out.has_intent = (has != 0u);
        return Result<OptionalIntent>::ok(out);
    }

    struct DrawOutput final {
        ::liq_insurance_draw_t draw{};
        ::liq_intent_t intent{};
        bool has_intent{false};
    };

    [[nodiscard]] Result<DrawOutput> apply_draw(uint64_t account,
                                                I128 shortfall,
                                                uint64_t intent_id) noexcept {
        DrawOutput out{};
        out.draw.struct_size = static_cast<uint32_t>(sizeof(out.draw));
        uint8_t has = 0u;
        const auto st = ::liq_insurance_fund_apply_draw(ptr_, account, shortfall.raw, intent_id,
                                                        &out.draw, &out.intent, &has);
        if (st != LIQ_STATUS_OK) {
            return Result<DrawOutput>::err(st);
        }
        out.has_intent = (has != 0u);
        return Result<DrawOutput>::ok(out);
    }

    [[nodiscard]] Result<OptionalIntent> credit_inflow(
        uint64_t account,
        I128 amount,
        ::liq_insurance_inflow_source_t source,
        uint64_t intent_id) noexcept {
        OptionalIntent out{};
        uint8_t has = 0u;
        const auto st = ::liq_insurance_fund_credit_inflow(
            ptr_, account, amount.raw, static_cast<uint32_t>(source), intent_id, &out.intent, &has);
        if (st != LIQ_STATUS_OK) {
            return Result<OptionalIntent>::err(st);
        }
        out.has_intent = (has != 0u);
        return Result<OptionalIntent>::ok(out);
    }

private:
    ::liq_insurance_fund_t *ptr_{nullptr};
};

// ---- Price & Backstop Free Functions ----

[[nodiscard]] inline Result<::liq_price_result_t> linear_liquidation_price(
    const ::liq_linear_position_params_t &params) noexcept {
    ::liq_price_result_t out{};
    out.struct_size = static_cast<uint32_t>(sizeof(out));
    const auto st = ::liq_linear_liquidation_price(&params, &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_price_result_t>::err(st);
    }
    return Result<::liq_price_result_t>::ok(out);
}

[[nodiscard]] inline Result<::liq_price_result_t> linear_bankruptcy_price(
    const ::liq_linear_position_params_t &params) noexcept {
    ::liq_price_result_t out{};
    out.struct_size = static_cast<uint32_t>(sizeof(out));
    const auto st = ::liq_linear_bankruptcy_price(&params, &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_price_result_t>::err(st);
    }
    return Result<::liq_price_result_t>::ok(out);
}

[[nodiscard]] inline Result<::liq_price_result_t> linear_liquidation_price_cross(
    const ::liq_linear_position_params_t &params,
    I128 available_cross_buffer) noexcept {
    ::liq_price_result_t out{};
    out.struct_size = static_cast<uint32_t>(sizeof(out));
    const auto st =
        ::liq_linear_liquidation_price_cross(&params, available_cross_buffer.raw, &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_price_result_t>::err(st);
    }
    return Result<::liq_price_result_t>::ok(out);
}

[[nodiscard]] inline Result<::liq_price_result_t> inverse_liquidation_price(
    const ::liq_inverse_position_params_t &params) noexcept {
    ::liq_price_result_t out{};
    out.struct_size = static_cast<uint32_t>(sizeof(out));
    const auto st = ::liq_inverse_liquidation_price(&params, &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_price_result_t>::err(st);
    }
    return Result<::liq_price_result_t>::ok(out);
}

[[nodiscard]] inline Result<::liq_price_result_t> inverse_bankruptcy_price(
    const ::liq_inverse_position_params_t &params) noexcept {
    ::liq_price_result_t out{};
    out.struct_size = static_cast<uint32_t>(sizeof(out));
    const auto st = ::liq_inverse_bankruptcy_price(&params, &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_price_result_t>::err(st);
    }
    return Result<::liq_price_result_t>::ok(out);
}

[[nodiscard]] inline Result<::liq_price_result_t> option_liquidation_price(
    const LinearModel &model,
    const ::liq_account_snapshot_t &snapshot,
    std::span<const ::liq_position_snapshot_t> positions,
    const ::liq_option_liq_params_t &params) noexcept {
    ::liq_price_result_t out{};
    out.struct_size = static_cast<uint32_t>(sizeof(out));
    const auto st = ::liq_option_liquidation_price(model.raw(), &snapshot, positions.data(),
                                                   positions.size(), &params, &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_price_result_t>::err(st);
    }
    return Result<::liq_price_result_t>::ok(out);
}

[[nodiscard]] inline Result<::liq_residual_decision_t> decide_residual(
    ::liq_account_health_t health,
    I128 shortfall_x,
    I128 free_insurance,
    bool has_positions,
    bool has_sellable_collateral,
    ::liq_waterfall_policy_t policy) noexcept {
    ::liq_residual_decision_t out{};
    out.struct_size = static_cast<uint32_t>(sizeof(out));
    const auto st = ::liq_decide_residual(
        static_cast<uint32_t>(health), shortfall_x.raw, free_insurance.raw,
        has_positions ? 1u : 0u, has_sellable_collateral ? 1u : 0u, static_cast<uint32_t>(policy),
        &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_residual_decision_t>::err(st);
    }
    return Result<::liq_residual_decision_t>::ok(out);
}

[[nodiscard]] inline Result<U128> dutch_auction_clearing_price(
    const ::liq_dutch_auction_config_t &config,
    U128 mark_price_ticks,
    uint64_t now_ts_ns) noexcept {
    ::liq_u128_t out{};
    const auto st =
        ::liq_dutch_auction_clearing_price(&config, mark_price_ticks.raw, now_ts_ns, &out);
    if (st != LIQ_STATUS_OK) {
        return Result<U128>::err(st);
    }
    return Result<U128>::ok(U128{out});
}

[[nodiscard]] inline Result<::liq_penalty_split_t> split_liquidation_penalty(
    U128 total_penalty_quanta,
    const ::liq_penalty_split_config_t &config) noexcept {
    ::liq_penalty_split_t out{};
    out.struct_size = static_cast<uint32_t>(sizeof(out));
    const auto st = ::liq_split_liquidation_penalty(total_penalty_quanta.raw, &config, &out);
    if (st != LIQ_STATUS_OK) {
        return Result<::liq_penalty_split_t>::err(st);
    }
    return Result<::liq_penalty_split_t>::ok(out);
}

}  // namespace liquidation

#endif  // LIQUIDATION_HPP
