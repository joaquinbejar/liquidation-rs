//! Pure stateless account health evaluation and stateful liquidation phase tracking.

mod assess;
mod tracker;

#[cfg(test)]
mod tests;

pub use assess::{assess_health, compute_insurance_draw};
pub use tracker::{LiquidationStateTracker, MarginCallConfig};
