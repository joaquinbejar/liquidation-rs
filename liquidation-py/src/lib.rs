//! Native Python extension module (`liquidation_rs._liquidation_rs`) built with PyO3 + maturin.

#![deny(unsafe_code)]

mod analytics;
mod backstop;
mod core;
mod errors;
mod intents;

use pyo3::prelude::*;

/// Python extension module entry point.
#[pymodule]
fn _liquidation_rs(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    errors::register(m)?;
    intents::register(m)?;
    core::register(m)?;
    backstop::register(m)?;
    analytics::register(m)?;
    Ok(())
}
