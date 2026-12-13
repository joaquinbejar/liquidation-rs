//! Python bindings for `liquidation-analytics` with GIL release (`py.detach`).

use liquidation_analytics::{
    AlmgrenChrissParams, BookDepthModel, CascadeConfig, CascadeReport, CascadeRoundSummary,
    MAX_SCHEDULE_STEPS, OptimalSchedule, SimulatedAccount, TradeSlice,
    calibrate_temporary_impact_eta, compute_optimal_schedule, simulate_cascade,
};
use liquidation_core::traits::LiquidityLevel;
use pyo3::prelude::*;

use crate::core::PyLiquidityLevel;
use crate::errors::analytics_err_to_py;

/// Inputs for discrete-time Almgren-Chriss optimal execution.
#[pyclass(
    name = "AlmgrenChrissParams",
    module = "liquidation_rs._liquidation_rs",
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PyAlmgrenChrissParams {
    pub inner: AlmgrenChrissParams,
}

#[pymethods]
impl PyAlmgrenChrissParams {
    #[new]
    #[allow(clippy::too_many_arguments)]
    fn new(
        total_shares: f64,
        total_horizon_secs: f64,
        steps: usize,
        permanent_impact_gamma: f64,
        temporary_impact_eta: f64,
        half_spread_epsilon: f64,
        volatility_sigma: f64,
        risk_aversion_lambda: f64,
    ) -> Self {
        Self {
            inner: AlmgrenChrissParams {
                total_shares,
                total_horizon_secs,
                steps,
                permanent_impact_gamma,
                temporary_impact_eta,
                half_spread_epsilon,
                volatility_sigma,
                risk_aversion_lambda,
            },
        }
    }

    #[getter]
    fn total_shares(&self) -> f64 {
        self.inner.total_shares
    }
    #[getter]
    fn total_horizon_secs(&self) -> f64 {
        self.inner.total_horizon_secs
    }
    #[getter]
    fn steps(&self) -> usize {
        self.inner.steps
    }
    #[getter]
    fn permanent_impact_gamma(&self) -> f64 {
        self.inner.permanent_impact_gamma
    }
    #[getter]
    fn temporary_impact_eta(&self) -> f64 {
        self.inner.temporary_impact_eta
    }
    #[getter]
    fn half_spread_epsilon(&self) -> f64 {
        self.inner.half_spread_epsilon
    }
    #[getter]
    fn volatility_sigma(&self) -> f64 {
        self.inner.volatility_sigma
    }
    #[getter]
    fn risk_aversion_lambda(&self) -> f64 {
        self.inner.risk_aversion_lambda
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.inner == o.inner
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// One scheduled execution slice of an Almgren-Chriss trajectory.
#[pyclass(name = "TradeSlice", module = "liquidation_rs._liquidation_rs", frozen)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PyTradeSlice {
    pub inner: TradeSlice,
}

#[pymethods]
impl PyTradeSlice {
    #[getter]
    fn step_index(&self) -> usize {
        self.inner.step_index
    }
    #[getter]
    fn t_offset(&self) -> f64 {
        self.inner.t_offset
    }
    #[getter]
    fn qty(&self) -> f64 {
        self.inner.qty
    }
    #[getter]
    fn remaining_qty(&self) -> f64 {
        self.inner.remaining_qty
    }
    #[getter]
    fn expected_impact_cost(&self) -> f64 {
        self.inner.expected_impact_cost
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.inner == o.inner
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Complete deterministic Almgren-Chriss execution schedule.
#[pyclass(
    name = "OptimalSchedule",
    module = "liquidation_rs._liquidation_rs",
    frozen
)]
#[derive(Debug, Clone, PartialEq)]
pub struct PyOptimalSchedule {
    pub inner: OptimalSchedule,
}

#[pymethods]
impl PyOptimalSchedule {
    #[getter]
    fn slices(&self) -> Vec<PyTradeSlice> {
        self.inner
            .slices
            .iter()
            .copied()
            .map(|inner| PyTradeSlice { inner })
            .collect()
    }
    #[getter]
    fn tau_secs(&self) -> f64 {
        self.inner.tau_secs
    }
    #[getter]
    fn eta_tilde(&self) -> f64 {
        self.inner.eta_tilde
    }
    #[getter]
    fn kappa(&self) -> f64 {
        self.inner.kappa
    }
    #[getter]
    fn half_life(&self) -> Option<f64> {
        self.inner.half_life
    }
    #[getter]
    fn expected_shortfall(&self) -> f64 {
        self.inner.expected_shortfall
    }
    #[getter]
    fn shortfall_variance(&self) -> f64 {
        self.inner.shortfall_variance
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.inner == o.inner
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Simulated leveraged account in a stress-test population.
#[pyclass(
    name = "SimulatedAccount",
    module = "liquidation_rs._liquidation_rs",
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PySimulatedAccount {
    pub inner: SimulatedAccount,
}

#[pymethods]
impl PySimulatedAccount {
    #[new]
    fn new(
        account_id: u64,
        initial_cash: f64,
        position_qty: f64,
        entry_price: f64,
        initial_margin_rate: f64,
        maintenance_margin_rate: f64,
    ) -> Self {
        Self {
            inner: SimulatedAccount {
                account_id,
                initial_cash,
                position_qty,
                entry_price,
                initial_margin_rate,
                maintenance_margin_rate,
            },
        }
    }

    #[getter]
    fn account_id(&self) -> u64 {
        self.inner.account_id
    }
    #[getter]
    fn initial_cash(&self) -> f64 {
        self.inner.initial_cash
    }
    #[getter]
    fn position_qty(&self) -> f64 {
        self.inner.position_qty
    }
    #[getter]
    fn entry_price(&self) -> f64 {
        self.inner.entry_price
    }
    #[getter]
    fn initial_margin_rate(&self) -> f64 {
        self.inner.initial_margin_rate
    }
    #[getter]
    fn maintenance_margin_rate(&self) -> f64 {
        self.inner.maintenance_margin_rate
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.inner == o.inner
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Deterministic order-book depth curve with partial round-by-round recovery.
#[pyclass(
    name = "BookDepthModel",
    module = "liquidation_rs._liquidation_rs",
    frozen
)]
#[derive(Debug, Clone, PartialEq)]
pub struct PyBookDepthModel {
    pub inner: BookDepthModel,
}

#[pymethods]
impl PyBookDepthModel {
    #[new]
    fn new(
        bid_levels: Vec<PyLiquidityLevel>,
        ask_levels: Vec<PyLiquidityLevel>,
        tick_scale: f64,
        lot_scale: f64,
        replenishment_rate: f64,
    ) -> Self {
        Self {
            inner: BookDepthModel {
                bid_levels: bid_levels.into_iter().map(|l| l.inner).collect(),
                ask_levels: ask_levels.into_iter().map(|l| l.inner).collect(),
                tick_scale,
                lot_scale,
                replenishment_rate,
            },
        }
    }

    #[getter]
    fn bid_levels(&self) -> Vec<PyLiquidityLevel> {
        self.inner
            .bid_levels
            .iter()
            .copied()
            .map(|inner| PyLiquidityLevel { inner })
            .collect()
    }
    #[getter]
    fn ask_levels(&self) -> Vec<PyLiquidityLevel> {
        self.inner
            .ask_levels
            .iter()
            .copied()
            .map(|inner| PyLiquidityLevel { inner })
            .collect()
    }
    #[getter]
    fn tick_scale(&self) -> f64 {
        self.inner.tick_scale
    }
    #[getter]
    fn lot_scale(&self) -> f64 {
        self.inner.lot_scale
    }
    #[getter]
    fn replenishment_rate(&self) -> f64 {
        self.inner.replenishment_rate
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.inner == o.inner
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Stress-test parameters for `simulate_cascade`.
#[pyclass(
    name = "CascadeConfig",
    module = "liquidation_rs._liquidation_rs",
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PyCascadeConfig {
    pub inner: CascadeConfig,
}

#[pymethods]
impl PyCascadeConfig {
    #[new]
    fn new(
        initial_mark_price: f64,
        initial_shock_pct: f64,
        permanent_impact_gamma: f64,
        max_unfilled_slippage_pct: f64,
        closeout_fee_rate: f64,
        initial_insurance_fund: f64,
        max_rounds: usize,
    ) -> Self {
        Self {
            inner: CascadeConfig {
                initial_mark_price,
                initial_shock_pct,
                permanent_impact_gamma,
                max_unfilled_slippage_pct,
                closeout_fee_rate,
                initial_insurance_fund,
                max_rounds,
            },
        }
    }

    #[getter]
    fn initial_mark_price(&self) -> f64 {
        self.inner.initial_mark_price
    }
    #[getter]
    fn initial_shock_pct(&self) -> f64 {
        self.inner.initial_shock_pct
    }
    #[getter]
    fn permanent_impact_gamma(&self) -> f64 {
        self.inner.permanent_impact_gamma
    }
    #[getter]
    fn max_unfilled_slippage_pct(&self) -> f64 {
        self.inner.max_unfilled_slippage_pct
    }
    #[getter]
    fn closeout_fee_rate(&self) -> f64 {
        self.inner.closeout_fee_rate
    }
    #[getter]
    fn initial_insurance_fund(&self) -> f64 {
        self.inner.initial_insurance_fund
    }
    #[getter]
    fn max_rounds(&self) -> usize {
        self.inner.max_rounds
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.inner == o.inner
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Telemetry for one discrete round of liquidation contagion.
#[pyclass(
    name = "CascadeRoundSummary",
    module = "liquidation_rs._liquidation_rs",
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PyCascadeRoundSummary {
    pub inner: CascadeRoundSummary,
}

#[pymethods]
impl PyCascadeRoundSummary {
    #[getter]
    fn round(&self) -> usize {
        self.inner.round
    }
    #[getter]
    fn mark_price(&self) -> f64 {
        self.inner.mark_price
    }
    #[getter]
    fn newly_liquidated(&self) -> usize {
        self.inner.newly_liquidated
    }
    #[getter]
    fn closeout_notional(&self) -> f64 {
        self.inner.closeout_notional
    }
    #[getter]
    fn signed_net_flow(&self) -> f64 {
        self.inner.signed_net_flow
    }
    #[getter]
    fn insurance_draw(&self) -> f64 {
        self.inner.insurance_draw
    }
    #[getter]
    fn adl_shortfall(&self) -> f64 {
        self.inner.adl_shortfall
    }
    #[getter]
    fn endogenous_price_delta(&self) -> f64 {
        self.inner.endogenous_price_delta
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.inner == o.inner
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Summary report returned by `simulate_cascade`.
#[pyclass(
    name = "CascadeReport",
    module = "liquidation_rs._liquidation_rs",
    frozen
)]
#[derive(Debug, Clone, PartialEq)]
pub struct PyCascadeReport {
    pub inner: CascadeReport,
}

#[pymethods]
impl PyCascadeReport {
    #[getter]
    fn terminal_price(&self) -> f64 {
        self.inner.terminal_price
    }
    #[getter]
    fn total_endogenous_slippage_pct(&self) -> f64 {
        self.inner.total_endogenous_slippage_pct
    }
    #[getter]
    fn accounts_liquidated(&self) -> usize {
        self.inner.accounts_liquidated
    }
    #[getter]
    fn total_closeout_notional(&self) -> f64 {
        self.inner.total_closeout_notional
    }
    #[getter]
    fn peak_insurance_draw(&self) -> f64 {
        self.inner.peak_insurance_draw
    }
    #[getter]
    fn remaining_insurance_fund(&self) -> f64 {
        self.inner.remaining_insurance_fund
    }
    #[getter]
    fn insurance_exhausted(&self) -> bool {
        self.inner.insurance_exhausted
    }
    #[getter]
    fn total_adl_shortfall(&self) -> f64 {
        self.inner.total_adl_shortfall
    }
    #[getter]
    fn rounds_to_converge(&self) -> usize {
        self.inner.rounds_to_converge
    }
    #[getter]
    fn per_round_trace(&self) -> Vec<PyCascadeRoundSummary> {
        self.inner
            .per_round_trace
            .iter()
            .copied()
            .map(|inner| PyCascadeRoundSummary { inner })
            .collect()
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.inner == o.inner
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyfunction]
#[pyo3(name = "compute_optimal_schedule")]
fn py_compute_optimal_schedule(
    py: Python<'_>,
    params: &PyAlmgrenChrissParams,
) -> PyResult<PyOptimalSchedule> {
    let rust_params = params.inner;
    let res = py.detach(|| compute_optimal_schedule(&rust_params));
    res.map(|inner| PyOptimalSchedule { inner })
        .map_err(|e| analytics_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "calibrate_temporary_impact_eta")]
fn py_calibrate_temporary_impact_eta(
    py: Python<'_>,
    levels: Vec<PyLiquidityLevel>,
    reference_price: f64,
    is_sell: bool,
) -> PyResult<f64> {
    let rust_levels: Vec<LiquidityLevel> = levels.into_iter().map(|l| l.inner).collect();
    let res = py.detach(|| calibrate_temporary_impact_eta(&rust_levels, reference_price, is_sell));
    res.map_err(|e| analytics_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "simulate_cascade")]
fn py_simulate_cascade(
    py: Python<'_>,
    accounts: Vec<PySimulatedAccount>,
    book: &PyBookDepthModel,
    config: &PyCascadeConfig,
) -> PyResult<PyCascadeReport> {
    let rust_accounts: Vec<SimulatedAccount> = accounts.into_iter().map(|a| a.inner).collect();
    let rust_book = book.inner.clone();
    let rust_config = config.inner;
    let res = py.detach(|| simulate_cascade(&rust_accounts, &rust_book, &rust_config));
    res.map(|inner| PyCascadeReport { inner })
        .map_err(|e| analytics_err_to_py(py, e))
}

/// Registers all `liquidation-analytics` classes, constants, and functions on the Python module.
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("MAX_SCHEDULE_STEPS", MAX_SCHEDULE_STEPS)?;
    m.add_class::<PyAlmgrenChrissParams>()?;
    m.add_class::<PyTradeSlice>()?;
    m.add_class::<PyOptimalSchedule>()?;
    m.add_class::<PySimulatedAccount>()?;
    m.add_class::<PyBookDepthModel>()?;
    m.add_class::<PyCascadeConfig>()?;
    m.add_class::<PyCascadeRoundSummary>()?;
    m.add_class::<PyCascadeReport>()?;

    m.add_function(wrap_pyfunction!(py_compute_optimal_schedule, m)?)?;
    m.add_function(wrap_pyfunction!(py_calibrate_temporary_impact_eta, m)?)?;
    m.add_function(wrap_pyfunction!(py_simulate_cascade, m)?)?;
    Ok(())
}
