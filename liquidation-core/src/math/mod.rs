//! Self-contained exact wide integer arithmetic (`U256`, `I256`) and conservative tick rounding.
//!
//! Zero external bignum dependencies and zero binary floats.

mod i256;
mod rounding;
mod u256;

#[cfg(test)]
mod tests;

pub use i256::I256;
pub use rounding::{RoundingMode, ceil_to_tick, floor_to_tick, mul_div_i128};
pub use u256::U256;
