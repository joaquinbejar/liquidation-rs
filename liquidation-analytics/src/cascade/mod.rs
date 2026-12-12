//! Multi-round deterministic liquidation cascade and reflexivity simulator.
//!
//! Models exogenous price shocks triggering sequential maintenance-margin
//! breaches, forced closeouts against simulated opposite-side order-book depth
//! with configurable per-round replenishment `rho`, permanent impact reflexivity,
//! and insurance-fund exhaustion spilling into ADL shortfall.

mod sim;
mod types;
mod watch;

#[cfg(test)]
mod tests;

pub use sim::simulate_cascade;
pub use types::{
    BookDepthModel, CascadeConfig, CascadeReport, CascadeRoundSummary, SimulatedAccount,
};
