//! Deterministic, sans-I/O liquidation, insurance fund, and auto-deleveraging
//! (ADL) engine for exchanges and trading systems.
//!
//! `liquidation-rs` forbids `unsafe` code, performs no I/O, reads no wall
//! clocks, forbids binary floating-point arithmetic in core modules, and uses
//! exact wide integer arithmetic so identical inputs produce identical liquidation
//! plans, insurance draws, and ADL records across platforms.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod adl;
pub mod closeout;
pub mod default_waterfall;
pub mod health;
pub mod insurance;
pub mod math;
pub mod prices;
pub mod scratch;
pub mod traits;
pub mod types;
pub mod waterfall;

pub use adl::{
    AdlInstrumentInput, AdlPlan, AdlPolicy, AdlRankingPolicy, AdlRecord, Adr0014Ranking,
    CounterpartyCandidate, LeftoverQuantaPolicy, PlannedAdlMatch, ValidatedAdlCandidate,
    plan_adl_with_scratch,
};
pub use closeout::{
    CloseoutConfig, CloseoutPlan, CloseoutPolicy, plan_batch_with_scratch,
    plan_closeout_with_scratch,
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
    InversePositionParams, LinearPositionParams, LiquidationPriceResult, OptionLiqParams,
    inverse_bankruptcy_price, inverse_liquidation_price, linear_bankruptcy_price,
    linear_liquidation_price, linear_liquidation_price_cross,
    linear_liquidation_price_cross_ceteris_paribus, option_liquidation_price,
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
    PlanHeader, PositionSnapshot, ReferencePriceMode, SearchResult, TimestampNs, XynthexOutcome,
    position_digest,
};
pub use waterfall::{CollateralPriority, WaterfallSummary, plan_collateral_waterfall};
