//! Minimal prelude for `liquidation-core`.

pub use crate::adl::{
    AdlInstrumentInput, AdlPlan, AdlPolicy, AdlRankingPolicy, AdlRecord, Adr0014Ranking,
    CounterpartyCandidate, LeftoverQuantaPolicy, PlannedAdlMatch, ValidatedAdlCandidate,
    plan_adl_with_scratch,
};
pub use crate::closeout::{
    CloseoutConfig, CloseoutPlan, CloseoutPolicy, plan_batch_with_scratch,
    plan_closeout_for_phase_with_scratch, plan_closeout_with_scratch,
};
pub use crate::health::{
    LiquidationStateTracker, MarginCallConfig, assess_health, compute_insurance_draw,
};
pub use crate::math::{I256, RoundingMode, U256, ceil_to_tick, floor_to_tick, mul_div_i128};
pub use crate::prices::{
    InversePositionParams, LinearPositionParams, LiquidationPriceResult, MaintenanceMarginTier,
    OptionLiqParams, TieredLinearPositionParams, inverse_bankruptcy_price,
    inverse_liquidation_price, linear_bankruptcy_price, linear_liquidation_price,
    linear_liquidation_price_cross, linear_liquidation_price_cross_ceteris_paribus,
    linear_liquidation_price_tiered, linear_liquidation_price_tiered_cross_ceteris_paribus,
    option_liquidation_price,
};
pub use crate::scratch::{AdlRankingKey, LiquidationScratch, RankedCloseCandidate};
pub use crate::traits::{
    BookLiquidityView, InstrumentMarginProfile, LinearInstrumentRates, LiquidityLevel, MarginModel,
    MonotonicityGuarantee, MonotonicityQuery, PerPositionLinearModel, PredicateContext,
    ProRataLegContext, SingleLegStepCertificate,
};
pub use crate::types::{
    AccountHealth, AccountSnapshot, AuctionCancelReason, CloseOutcome, CloseTimeInForce,
    CloseoutOrdering, CloseoutOutcome, CloseoutTarget, DeficitResolution, InsuranceDraw,
    InsuranceInflowSource, LiquidationError, LiquidationIntent, LiquidationPhase, MarginMode,
    PlanHeader, PlanPreconditionField, PositionSnapshot, ReferencePriceMode, SearchResult,
    TimestampNs, XynthexOutcome, position_digest,
};
pub use crate::waterfall::{CollateralPriority, WaterfallSummary, plan_collateral_waterfall};
