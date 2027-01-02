//! Deterministic, sans-I/O liquidation, collateral waterfall, and auto-deleveraging (ADL) core.
//!
//! `liquidation-core` forbids `unsafe` code, performs no I/O, reads no wall
//! clocks, forbids binary floating-point arithmetic, and uses exact wide
//! integer arithmetic so identical inputs produce identical liquidation plans,
//! price outputs, and ADL records across platforms.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Auto-deleveraging (`AdlEngine`) ranking, allocation, and zero-sum CCP settlement.
pub mod adl;
/// Stage-1 batch cancellation and Stage-3 deterministic closeout planning.
pub mod closeout;
/// Pure stateless account health evaluation and stateful liquidation phase tracking.
pub mod health;
/// Self-contained exact wide integer arithmetic (`U256`, `I256`) and conservative tick rounding.
pub mod math;
/// Minimal, stable prelude re-exporting core types and functions.
pub mod prelude;
/// Exact fixed-point analytical liquidation and bankruptcy prices.
pub mod prices;
/// Reusable caller-owned scratch workspace enabling zero-allocation closeout and ADL planning.
pub mod scratch;
/// Host-provided read-only views and pure margin/monotonicity abstractions.
pub mod traits;
/// Core domain types, closed intent set, confirmed-ledger preconditions, and typed errors.
pub mod types;
/// Stage-2 multi-asset spot collateral waterfall.
pub mod waterfall;

pub use adl::{
    AdlInstrumentInput, AdlPlan, AdlPolicy, AdlRankingPolicy, AdlRecord, Adr0014Ranking,
    CounterpartyCandidate, LeftoverQuantaPolicy, PlannedAdlMatch, ValidatedAdlCandidate,
    plan_adl_with_scratch,
};
pub use closeout::{
    CloseoutConfig, CloseoutPlan, CloseoutPolicy, plan_batch_with_scratch,
    plan_closeout_for_phase_with_scratch, plan_closeout_with_scratch,
};
pub use health::{
    LiquidationStateTracker, MarginCallConfig, assess_health, compute_insurance_draw,
};
pub use math::{I256, RoundingMode, U256, ceil_to_tick, floor_to_tick, mul_div_i128};
pub use prices::{
    InversePositionParams, LinearPositionParams, LiquidationPriceResult, MaintenanceMarginTier,
    OptionLiqParams, TieredLinearPositionParams, inverse_bankruptcy_price,
    inverse_liquidation_price, linear_bankruptcy_price, linear_liquidation_price,
    linear_liquidation_price_cross, linear_liquidation_price_cross_ceteris_paribus,
    linear_liquidation_price_tiered, linear_liquidation_price_tiered_cross_ceteris_paribus,
    option_liquidation_price,
};
pub use scratch::{AdlRankingKey, LiquidationScratch, RankedCloseCandidate};
pub use traits::{
    BookLiquidityView, InstrumentMarginProfile, LinearInstrumentRates, LiquidityLevel, MarginModel,
    MonotonicityGuarantee, MonotonicityQuery, PerPositionLinearModel, PredicateContext,
    ProRataLegContext, SingleLegStepCertificate,
};
pub use types::{
    AccountHealth, AccountSnapshot, AuctionCancelReason, CloseOutcome, CloseTimeInForce,
    CloseoutOrdering, CloseoutOutcome, CloseoutTarget, DeficitResolution, InsuranceDraw,
    InsuranceInflowSource, LiquidationError, LiquidationIntent, LiquidationPhase, MarginMode,
    PlanHeader, PlanPreconditionField, PositionSnapshot, ReferencePriceMode, SearchResult,
    TimestampNs, XynthexOutcome, position_digest,
};
pub use waterfall::{CollateralPriority, WaterfallSummary, plan_collateral_waterfall};
