//! Host-provided read-only views and pure margin/monotonicity abstractions.

mod linear;
mod liquidity;
mod margin;

pub use linear::{LinearInstrumentRates, PerPositionLinearModel};
pub use liquidity::{BookLiquidityView, LiquidityLevel};
pub use margin::{
    InstrumentMarginProfile, MarginModel, MonotonicityGuarantee, MonotonicityQuery,
    PredicateContext, ProRataLegContext, SingleLegStepCertificate,
};
