//! Deterministic, sans-I/O liquidation, insurance fund, and auto-deleveraging
//! (ADL) engine for exchanges and trading systems.
//!
//! `liquidation-rs` forbids `unsafe` code, performs no I/O, reads no wall
//! clocks, forbids binary floating-point arithmetic in core modules, and uses
//! exact wide integer arithmetic so identical inputs produce identical liquidation
//! plans, insurance draws, and ADL records across platforms.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub use liquidation_core::{
    adl, closeout, health, math, prices, scratch, traits, types, waterfall,
};

pub use liquidation_backstop::{auction, default_waterfall, insurance};

#[cfg(feature = "analytics")]
pub use liquidation_analytics as analytics;

pub mod prelude;

pub use adl::{
    AdlInstrumentInput, AdlPlan, AdlPolicy, AdlRankingPolicy, AdlRecord, Adr0014Ranking,
    CounterpartyCandidate, LeftoverQuantaPolicy, PlannedAdlMatch, ValidatedAdlCandidate,
    plan_adl_with_scratch,
};
#[cfg(feature = "analytics")]
pub use analytics::{
    AlmgrenChrissParams, AnalyticsError, BookDepthModel, CascadeConfig, CascadeReport,
    CascadeRoundSummary, OptimalSchedule, SimulatedAccount, TradeSlice,
    calibrate_temporary_impact_eta, compute_optimal_schedule, simulate_cascade,
};
pub use auction::{
    DutchAuctionConfig, PenaltySplit, PenaltySplitConfig, cancel_auction_intent,
    dutch_auction_clearing_price, dutch_auction_discount_bps, settle_auction_bid,
    split_liquidation_penalty,
};
pub use closeout::{
    CloseoutConfig, CloseoutPlan, CloseoutPolicy, plan_batch_with_scratch,
    plan_closeout_for_phase_with_scratch, plan_closeout_with_scratch,
};
pub use default_waterfall::{
    CcpWaterfallResult, CcpWaterfallStage, ProfitableAccount, SocializedLossSummary,
    SocializedResidualPolicy, SurvivorDfMember, evaluate_ccp_waterfall, plan_socialized_loss,
};
pub use health::{
    LiquidationStateTracker, MarginCallConfig, assess_health, compute_insurance_draw,
};
pub use insurance::{
    DefaultWaterfallPolicy, InsuranceFund, InsuranceFundConfig, ResidualDecision, decide_residual,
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
pub use scratch::{LiquidationScratch, RankedCloseCandidate};
pub use traits::{
    BookLiquidityView, InstrumentMarginProfile, LinearInstrumentRates, LiquidityLevel, MarginModel,
    MonotonicityGuarantee, MonotonicityQuery, PerPositionLinearModel, PredicateContext,
    ProRataLegContext,
};
pub use types::{
    AccountHealth, AccountSnapshot, AuctionCancelReason, CloseOutcome, CloseTimeInForce,
    CloseoutOrdering, CloseoutOutcome, CloseoutTarget, DeficitResolution, InsuranceDraw,
    InsuranceInflowSource, LiquidationError, LiquidationIntent, LiquidationPhase, MarginMode,
    PlanHeader, PlanPreconditionField, PositionSnapshot, ReferencePriceMode, SearchResult,
    TimestampNs, XynthexOutcome, position_digest,
};
pub use waterfall::{CollateralPriority, WaterfallSummary, plan_collateral_waterfall};
