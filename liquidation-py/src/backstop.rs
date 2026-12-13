//! Python bindings for `liquidation-backstop`.

use liquidation_backstop::auction::{
    DutchAuctionConfig, PenaltySplit, PenaltySplitConfig, cancel_auction_intent,
    dutch_auction_clearing_price, dutch_auction_discount_bps, settle_auction_bid,
    split_liquidation_penalty,
};
use liquidation_backstop::default_waterfall::{
    CcpWaterfallResult, CcpWaterfallStage, ProfitableAccount, SocializedLossSummary,
    SocializedResidualPolicy, SurvivorDfMember, evaluate_ccp_waterfall, plan_socialized_loss,
};
use liquidation_backstop::insurance::{
    DefaultWaterfallPolicy, InsuranceFund, InsuranceFundConfig, ResidualDecision, decide_residual,
};
use liquidation_core::types::TimestampNs;
use pyo3::prelude::*;

use crate::core::{
    PyAccountHealth, PyAuctionCancelReason, PyInsuranceDraw, PyInsuranceInflowSource,
};
use crate::errors::{InvalidParametersError, liquidation_err_to_py};
use crate::intents::{intent_to_py, intents_to_py_list};

/// Venue policy controlling insurance draw timing vs ADL.
#[pyclass(
    name = "DefaultWaterfallPolicy",
    module = "liquidation_rs._liquidation_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyDefaultWaterfallPolicy {
    XynthexAdr0014 = 0,
    DrawFirst = 1,
}

impl From<DefaultWaterfallPolicy> for PyDefaultWaterfallPolicy {
    #[inline]
    fn from(val: DefaultWaterfallPolicy) -> Self {
        match val {
            DefaultWaterfallPolicy::XynthexAdr0014 => Self::XynthexAdr0014,
            DefaultWaterfallPolicy::DrawFirst => Self::DrawFirst,
        }
    }
}

impl From<PyDefaultWaterfallPolicy> for DefaultWaterfallPolicy {
    #[inline]
    fn from(val: PyDefaultWaterfallPolicy) -> Self {
        match val {
            PyDefaultWaterfallPolicy::XynthexAdr0014 => Self::XynthexAdr0014,
            PyDefaultWaterfallPolicy::DrawFirst => Self::DrawFirst,
        }
    }
}

#[pymethods]
impl PyDefaultWaterfallPolicy {
    fn __repr__(&self) -> &'static str {
        match self {
            Self::XynthexAdr0014 => "DefaultWaterfallPolicy.XynthexAdr0014",
            Self::DrawFirst => "DefaultWaterfallPolicy.DrawFirst",
        }
    }
}

/// Discriminator enum for `ResidualDecision`.
#[pyclass(
    name = "ResidualDecisionKind",
    module = "liquidation_rs._liquidation_rs",
    eq,
    eq_int,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyResidualDecisionKind {
    Recovered = 0,
    OpenNoDraw = 1,
    Draw = 2,
    RunAdl = 3,
}

/// Residual policy for rounding quanta leftover after floored `plan_socialized_loss`.
#[pyclass(
    name = "SocializedResidualPolicy",
    module = "liquidation_rs._liquidation_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PySocializedResidualPolicy {
    RemainUncovered = 0,
    CcpAbsorbs = 1,
}

impl From<SocializedResidualPolicy> for PySocializedResidualPolicy {
    #[inline]
    fn from(val: SocializedResidualPolicy) -> Self {
        match val {
            SocializedResidualPolicy::RemainUncovered => Self::RemainUncovered,
            SocializedResidualPolicy::CcpAbsorbs => Self::CcpAbsorbs,
        }
    }
}

impl From<PySocializedResidualPolicy> for SocializedResidualPolicy {
    #[inline]
    fn from(val: PySocializedResidualPolicy) -> Self {
        match val {
            PySocializedResidualPolicy::RemainUncovered => Self::RemainUncovered,
            PySocializedResidualPolicy::CcpAbsorbs => Self::CcpAbsorbs,
        }
    }
}

#[pymethods]
impl PySocializedResidualPolicy {
    fn __repr__(&self) -> &'static str {
        match self {
            Self::RemainUncovered => "SocializedResidualPolicy.RemainUncovered",
            Self::CcpAbsorbs => "SocializedResidualPolicy.CcpAbsorbs",
        }
    }
}

/// Stage in the standard TradFi 4-stage CCP default waterfall.
#[pyclass(
    name = "CcpWaterfallStage",
    module = "liquidation_rs._liquidation_rs",
    eq,
    eq_int,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyCcpWaterfallStage {
    DefaulterIm = 0,
    DefaulterDf = 1,
    CcpSitg = 2,
    SurvivorsDfProRata = 3,
}

impl From<CcpWaterfallStage> for PyCcpWaterfallStage {
    #[inline]
    fn from(val: CcpWaterfallStage) -> Self {
        match val {
            CcpWaterfallStage::DefaulterIm => Self::DefaulterIm,
            CcpWaterfallStage::DefaulterDf => Self::DefaulterDf,
            CcpWaterfallStage::CcpSitg => Self::CcpSitg,
            CcpWaterfallStage::SurvivorsDfProRata => Self::SurvivorsDfProRata,
        }
    }
}

/// Configuration for `InsuranceFund`.
#[pyclass(
    name = "InsuranceFundConfig",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyInsuranceFundConfig {
    pub inner: InsuranceFundConfig,
}

#[pymethods]
impl PyInsuranceFundConfig {
    #[new]
    #[pyo3(signature = (allow_penalty_inflows = false))]
    fn new(allow_penalty_inflows: bool) -> Self {
        Self {
            inner: InsuranceFundConfig {
                allow_penalty_inflows,
            },
        }
    }

    #[getter]
    fn allow_penalty_inflows(&self) -> bool {
        self.inner.allow_penalty_inflows
    }

    fn __repr__(&self) -> String {
        format!(
            "InsuranceFundConfig(allow_penalty_inflows={})",
            self.inner.allow_penalty_inflows
        )
    }
}

const MAX_INSURANCE_CAPACITY: usize = 1 << 22;

fn validate_insurance_capacity(capacity: usize) -> PyResult<()> {
    if capacity > MAX_INSURANCE_CAPACITY {
        return Err(PyErr::new::<InvalidParametersError, _>(format!(
            "insurance fund capacity ({capacity}) exceeds maximum allowed ({MAX_INSURANCE_CAPACITY})"
        )));
    }
    if capacity > 0 {
        let est_bytes = capacity.checked_mul(256).ok_or_else(|| {
            PyErr::new::<InvalidParametersError, _>("insurance fund capacity byte overflow")
        })?;
        let mut probe: Vec<u8> = Vec::new();
        probe.try_reserve_exact(est_bytes).map_err(|_| {
            PyErr::new::<InvalidParametersError, _>(
                "insurance fund capacity exceeds available allocator memory",
            )
        })?;
    }
    Ok(())
}

/// Deterministic insurance fund ledger supporting concurrent per-account earmarks.
#[pyclass(name = "InsuranceFund", module = "liquidation_rs._liquidation_rs")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyInsuranceFund {
    pub inner: InsuranceFund,
}

#[pymethods]
impl PyInsuranceFund {
    #[new]
    #[pyo3(signature = (initial_balance, config = None, capacity = 0, hash_seed = 0))]
    fn new(
        py: Python<'_>,
        initial_balance: i128,
        config: Option<PyInsuranceFundConfig>,
        capacity: usize,
        hash_seed: u64,
    ) -> PyResult<Self> {
        validate_insurance_capacity(capacity)?;
        let cfg = config.map_or_else(InsuranceFundConfig::default, |c| c.inner);
        let inner =
            InsuranceFund::with_config_capacity_and_seed(initial_balance, cfg, capacity, hash_seed)
                .map_err(|e| liquidation_err_to_py(py, e))?;
        Ok(Self { inner })
    }

    #[staticmethod]
    fn with_capacity(py: Python<'_>, initial_balance: i128, capacity: usize) -> PyResult<Self> {
        validate_insurance_capacity(capacity)?;
        let inner = InsuranceFund::with_capacity(initial_balance, capacity)
            .map_err(|e| liquidation_err_to_py(py, e))?;
        Ok(Self { inner })
    }

    #[staticmethod]
    fn with_config_and_capacity(
        py: Python<'_>,
        initial_balance: i128,
        config: PyInsuranceFundConfig,
        capacity: usize,
    ) -> PyResult<Self> {
        validate_insurance_capacity(capacity)?;
        let inner =
            InsuranceFund::with_config_and_capacity(initial_balance, config.inner, capacity)
                .map_err(|e| liquidation_err_to_py(py, e))?;
        Ok(Self { inner })
    }

    #[staticmethod]
    fn with_hash_seed(
        py: Python<'_>,
        initial_balance: i128,
        capacity: usize,
        hash_seed: u64,
    ) -> PyResult<Self> {
        validate_insurance_capacity(capacity)?;
        let inner = InsuranceFund::with_hash_seed(initial_balance, capacity, hash_seed)
            .map_err(|e| liquidation_err_to_py(py, e))?;
        Ok(Self { inner })
    }

    #[staticmethod]
    fn with_config_capacity_and_seed(
        py: Python<'_>,
        initial_balance: i128,
        config: PyInsuranceFundConfig,
        capacity: usize,
        hash_seed: u64,
    ) -> PyResult<Self> {
        validate_insurance_capacity(capacity)?;
        let inner = InsuranceFund::with_config_capacity_and_seed(
            initial_balance,
            config.inner,
            capacity,
            hash_seed,
        )
        .map_err(|e| liquidation_err_to_py(py, e))?;
        Ok(Self { inner })
    }

    #[getter]
    fn balance(&self) -> i128 {
        self.inner.balance()
    }

    #[getter]
    fn hash_seed(&self) -> u64 {
        self.inner.hash_seed()
    }

    fn earmark_of(&self, account: u64) -> i128 {
        self.inner.earmark_of(account)
    }

    fn free_balance_for(&self, account: u64) -> i128 {
        self.inner.free_balance_for(account)
    }

    fn set_earmark(
        &mut self,
        py: Python<'_>,
        account: u64,
        amount: i128,
        intent_id: u64,
    ) -> PyResult<Py<PyAny>> {
        let intent = self
            .inner
            .set_earmark(account, amount, intent_id)
            .map_err(|e| liquidation_err_to_py(py, e))?;
        intent_to_py(py, intent)
    }

    fn release_earmark(
        &mut self,
        py: Python<'_>,
        account: u64,
        intent_id: u64,
    ) -> PyResult<Option<Py<PyAny>>> {
        match self.inner.release_earmark(account, intent_id) {
            Some(intent) => Ok(Some(intent_to_py(py, intent)?)),
            None => Ok(None),
        }
    }

    fn apply_draw(
        &mut self,
        py: Python<'_>,
        account: u64,
        shortfall: i128,
        intent_id: u64,
    ) -> PyResult<(PyInsuranceDraw, Option<Py<PyAny>>)> {
        let (draw, intent_opt) = self.inner.apply_draw(account, shortfall, intent_id);
        let py_intent = match intent_opt {
            Some(intent) => Some(intent_to_py(py, intent)?),
            None => None,
        };
        Ok((PyInsuranceDraw { inner: draw }, py_intent))
    }

    fn credit_inflow(
        &mut self,
        py: Python<'_>,
        account: u64,
        amount: i128,
        source: PyInsuranceInflowSource,
        intent_id: u64,
    ) -> PyResult<Option<Py<PyAny>>> {
        let intent_opt = self
            .inner
            .credit_inflow(account, amount, source.into(), intent_id)
            .map_err(|e| liquidation_err_to_py(py, e))?;
        match intent_opt {
            Some(intent) => Ok(Some(intent_to_py(py, intent)?)),
            None => Ok(None),
        }
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.inner == o.inner
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "InsuranceFund(balance={}, hash_seed={})",
            self.inner.balance(),
            self.inner.hash_seed()
        )
    }
}

/// Pure output decision produced by `decide_residual`.
#[pyclass(
    name = "ResidualDecision",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyResidualDecision {
    pub inner: ResidualDecision,
}

#[pymethods]
impl PyResidualDecision {
    #[classattr]
    #[pyo3(name = "Recovered")]
    fn recovered_const() -> Self {
        Self {
            inner: ResidualDecision::Recovered,
        }
    }

    #[classattr]
    #[pyo3(name = "OpenNoDraw")]
    fn open_no_draw_const() -> Self {
        Self {
            inner: ResidualDecision::OpenNoDraw,
        }
    }

    #[staticmethod]
    #[pyo3(name = "Draw")]
    fn draw(amount: i128) -> Self {
        Self {
            inner: ResidualDecision::Draw { amount },
        }
    }

    #[staticmethod]
    #[pyo3(name = "RunAdl")]
    fn run_adl(y: i128, postpone_draw_if_sellable: bool, insurance_draw_after_adl: i128) -> Self {
        Self {
            inner: ResidualDecision::RunAdl {
                y,
                postpone_draw_if_sellable,
                insurance_draw_after_adl,
            },
        }
    }

    #[getter]
    fn kind(&self) -> PyResidualDecisionKind {
        match self.inner {
            ResidualDecision::Recovered => PyResidualDecisionKind::Recovered,
            ResidualDecision::OpenNoDraw => PyResidualDecisionKind::OpenNoDraw,
            ResidualDecision::Draw { .. } => PyResidualDecisionKind::Draw,
            ResidualDecision::RunAdl { .. } => PyResidualDecisionKind::RunAdl,
        }
    }

    #[getter]
    fn amount(&self) -> Option<i128> {
        match self.inner {
            ResidualDecision::Draw { amount } => Some(amount),
            _ => None,
        }
    }

    #[getter]
    fn y(&self) -> Option<i128> {
        match self.inner {
            ResidualDecision::RunAdl { y, .. } => Some(y),
            _ => None,
        }
    }

    #[getter]
    fn postpone_draw_if_sellable(&self) -> Option<bool> {
        match self.inner {
            ResidualDecision::RunAdl {
                postpone_draw_if_sellable,
                ..
            } => Some(postpone_draw_if_sellable),
            _ => None,
        }
    }

    #[getter]
    fn insurance_draw_after_adl(&self) -> Option<i128> {
        match self.inner {
            ResidualDecision::RunAdl {
                insurance_draw_after_adl,
                ..
            } => Some(insurance_draw_after_adl),
            _ => None,
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Stateless configuration for a deterministic Dutch liquidation auction.
#[pyclass(
    name = "DutchAuctionConfig",
    module = "liquidation_rs._liquidation_rs",
    eq,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PyDutchAuctionConfig {
    pub inner: DutchAuctionConfig,
}

#[pymethods]
impl PyDutchAuctionConfig {
    #[new]
    #[allow(clippy::too_many_arguments)]
    fn new(
        auction_id: u64,
        account: u64,
        start_ts_ns: u64,
        duration_ns: u64,
        start_discount_bps: u32,
        max_discount_bps: u32,
        tick_size: u128,
        is_sell: bool,
    ) -> Self {
        Self {
            inner: DutchAuctionConfig {
                auction_id,
                account,
                start_ts: TimestampNs(start_ts_ns),
                duration_ns,
                start_discount_bps,
                max_discount_bps,
                tick_size,
                is_sell,
            },
        }
    }

    #[getter]
    fn auction_id(&self) -> u64 {
        self.inner.auction_id
    }
    #[getter]
    fn account(&self) -> u64 {
        self.inner.account
    }
    #[getter]
    fn start_ts_ns(&self) -> u64 {
        self.inner.start_ts.0
    }
    #[getter]
    fn duration_ns(&self) -> u64 {
        self.inner.duration_ns
    }
    #[getter]
    fn start_discount_bps(&self) -> u32 {
        self.inner.start_discount_bps
    }
    #[getter]
    fn max_discount_bps(&self) -> u32 {
        self.inner.max_discount_bps
    }
    #[getter]
    fn tick_size(&self) -> u128 {
        self.inner.tick_size
    }
    #[getter]
    fn is_sell(&self) -> bool {
        self.inner.is_sell
    }

    fn validate(&self, py: Python<'_>) -> PyResult<()> {
        self.inner
            .validate()
            .map_err(|e| liquidation_err_to_py(py, e))
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Basis-point split policy for liquidation penalties.
#[pyclass(
    name = "PenaltySplitConfig",
    module = "liquidation_rs._liquidation_rs",
    eq,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PyPenaltySplitConfig {
    pub inner: PenaltySplitConfig,
}

#[pymethods]
impl PyPenaltySplitConfig {
    #[new]
    fn new(
        liquidator_bps: u32,
        insurance_bps: u32,
        venue_bps: u32,
        insurance_inflows_enabled: bool,
    ) -> Self {
        Self {
            inner: PenaltySplitConfig {
                liquidator_bps,
                insurance_bps,
                venue_bps,
                insurance_inflows_enabled,
            },
        }
    }

    #[getter]
    fn liquidator_bps(&self) -> u32 {
        self.inner.liquidator_bps
    }
    #[getter]
    fn insurance_bps(&self) -> u32 {
        self.inner.insurance_bps
    }
    #[getter]
    fn venue_bps(&self) -> u32 {
        self.inner.venue_bps
    }
    #[getter]
    fn insurance_inflows_enabled(&self) -> bool {
        self.inner.insurance_inflows_enabled
    }

    fn validate(&self, py: Python<'_>) -> PyResult<()> {
        self.inner
            .validate()
            .map_err(|e| liquidation_err_to_py(py, e))
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Exact conserved allocation of a liquidation penalty in quanta.
#[pyclass(
    name = "PenaltySplit",
    module = "liquidation_rs._liquidation_rs",
    eq,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PyPenaltySplit {
    pub inner: PenaltySplit,
}

#[pymethods]
impl PyPenaltySplit {
    #[getter]
    fn total_penalty_quanta(&self) -> u128 {
        self.inner.total_penalty_quanta
    }
    #[getter]
    fn liquidator_quanta(&self) -> u128 {
        self.inner.liquidator_quanta
    }
    #[getter]
    fn insurance_quanta(&self) -> u128 {
        self.inner.insurance_quanta
    }
    #[getter]
    fn venue_quanta(&self) -> u128 {
        self.inner.venue_quanta
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Profitable account eligible to absorb a floored socialized loss haircut.
#[pyclass(
    name = "ProfitableAccount",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyProfitableAccount {
    pub inner: ProfitableAccount,
}

#[pymethods]
impl PyProfitableAccount {
    #[new]
    fn new(account_id: u64, profit_quanta: i128) -> Self {
        Self {
            inner: ProfitableAccount {
                account_id,
                profit_quanta,
            },
        }
    }

    #[getter]
    fn account_id(&self) -> u64 {
        self.inner.account_id
    }
    #[getter]
    fn profit_quanta(&self) -> i128 {
        self.inner.profit_quanta
    }

    fn __repr__(&self) -> String {
        format!(
            "ProfitableAccount(account_id={}, profit_quanta={})",
            self.inner.account_id, self.inner.profit_quanta
        )
    }
}

/// Accounting summary produced by `plan_socialized_loss`.
#[pyclass(
    name = "SocializedLossSummary",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PySocializedLossSummary {
    pub inner: SocializedLossSummary,
}

#[pymethods]
impl PySocializedLossSummary {
    #[getter]
    fn y_requested(&self) -> i128 {
        self.inner.y_requested
    }
    #[getter]
    fn actual_collected(&self) -> i128 {
        self.inner.actual_collected
    }
    #[getter]
    fn rounding_residual(&self) -> i128 {
        self.inner.rounding_residual
    }
    #[getter]
    fn ccp_absorbed(&self) -> i128 {
        self.inner.ccp_absorbed
    }
    #[getter]
    fn remaining_uncovered(&self) -> i128 {
        self.inner.remaining_uncovered
    }
    #[getter]
    fn intents_emitted(&self) -> usize {
        self.inner.intents_emitted
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Clearing member contribution available in `SurvivorsDfProRata`.
#[pyclass(
    name = "SurvivorDfMember",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PySurvivorDfMember {
    pub inner: SurvivorDfMember,
}

#[pymethods]
impl PySurvivorDfMember {
    #[new]
    fn new(account_id: u64, contribution_quanta: i128) -> Self {
        Self {
            inner: SurvivorDfMember {
                account_id,
                contribution_quanta,
            },
        }
    }

    #[getter]
    fn account_id(&self) -> u64 {
        self.inner.account_id
    }
    #[getter]
    fn contribution_quanta(&self) -> i128 {
        self.inner.contribution_quanta
    }

    fn __repr__(&self) -> String {
        format!(
            "SurvivorDfMember(account_id={}, contribution_quanta={})",
            self.inner.account_id, self.inner.contribution_quanta
        )
    }
}

/// Output result of evaluating the 4-stage TradFi `evaluate_ccp_waterfall`.
#[pyclass(
    name = "CcpWaterfallResult",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PyCcpWaterfallResult {
    pub inner: CcpWaterfallResult,
}

#[pymethods]
impl PyCcpWaterfallResult {
    #[getter]
    fn defaulter_im_drawn(&self) -> i128 {
        self.inner.defaulter_im_drawn
    }
    #[getter]
    fn defaulter_df_drawn(&self) -> i128 {
        self.inner.defaulter_df_drawn
    }
    #[getter]
    fn ccp_sitg_drawn(&self) -> i128 {
        self.inner.ccp_sitg_drawn
    }
    #[getter]
    fn survivors_df_drawn(&self) -> i128 {
        self.inner.survivors_df_drawn
    }
    #[getter]
    fn remaining_uncovered(&self) -> i128 {
        self.inner.remaining_uncovered
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyfunction]
#[pyo3(
    name = "decide_residual",
    signature = (
        health,
        shortfall_x,
        free_insurance,
        has_positions,
        has_sellable_collateral,
        policy = PyDefaultWaterfallPolicy::XynthexAdr0014,
    )
)]
fn py_decide_residual(
    health: PyAccountHealth,
    shortfall_x: i128,
    free_insurance: i128,
    has_positions: bool,
    has_sellable_collateral: bool,
    policy: PyDefaultWaterfallPolicy,
) -> PyResidualDecision {
    PyResidualDecision {
        inner: decide_residual(
            health.into(),
            shortfall_x,
            free_insurance,
            has_positions,
            has_sellable_collateral,
            policy.into(),
        ),
    }
}

#[pyfunction]
#[pyo3(name = "dutch_auction_discount_bps")]
fn py_dutch_auction_discount_bps(
    py: Python<'_>,
    config: &PyDutchAuctionConfig,
    now_ts_ns: u64,
) -> PyResult<u32> {
    dutch_auction_discount_bps(&config.inner, TimestampNs(now_ts_ns))
        .map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "dutch_auction_clearing_price")]
fn py_dutch_auction_clearing_price(
    py: Python<'_>,
    config: &PyDutchAuctionConfig,
    mark_price_ticks: u128,
    now_ts_ns: u64,
) -> PyResult<u128> {
    dutch_auction_clearing_price(&config.inner, mark_price_ticks, TimestampNs(now_ts_ns))
        .map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "settle_auction_bid")]
fn py_settle_auction_bid(
    py: Python<'_>,
    config: &PyDutchAuctionConfig,
    intent_id: u64,
    bidder_account: u64,
    mark_price_ticks: u128,
    now_ts_ns: u64,
) -> PyResult<Py<PyAny>> {
    let intent = settle_auction_bid(
        &config.inner,
        intent_id,
        bidder_account,
        mark_price_ticks,
        TimestampNs(now_ts_ns),
    )
    .map_err(|e| liquidation_err_to_py(py, e))?;
    intent_to_py(py, intent)
}

#[pyfunction]
#[pyo3(name = "cancel_auction_intent")]
fn py_cancel_auction_intent(
    py: Python<'_>,
    config: &PyDutchAuctionConfig,
    intent_id: u64,
    reason: PyAuctionCancelReason,
) -> PyResult<Py<PyAny>> {
    let intent = cancel_auction_intent(&config.inner, intent_id, reason.into())
        .map_err(|e| liquidation_err_to_py(py, e))?;
    intent_to_py(py, intent)
}

#[pyfunction]
#[pyo3(name = "split_liquidation_penalty")]
fn py_split_liquidation_penalty(
    py: Python<'_>,
    total_penalty_quanta: u128,
    config: &PyPenaltySplitConfig,
) -> PyResult<PyPenaltySplit> {
    split_liquidation_penalty(total_penalty_quanta, &config.inner)
        .map(|inner| PyPenaltySplit { inner })
        .map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(
    name = "plan_socialized_loss",
    signature = (
        y_deficit,
        winners,
        residual_policy = PySocializedResidualPolicy::RemainUncovered,
        next_intent_id = 1,
    )
)]
fn py_plan_socialized_loss(
    py: Python<'_>,
    y_deficit: i128,
    winners: Vec<PyProfitableAccount>,
    residual_policy: PySocializedResidualPolicy,
    next_intent_id: u64,
) -> PyResult<(PySocializedLossSummary, u64, Vec<Py<PyAny>>)> {
    let rust_winners: Vec<ProfitableAccount> = winners.into_iter().map(|w| w.inner).collect();
    let mut next_id = next_intent_id;
    let mut sorted_scratch = Vec::new();
    let mut intents_out = Vec::new();
    let summary = plan_socialized_loss(
        y_deficit,
        &rust_winners,
        residual_policy.into(),
        &mut next_id,
        &mut sorted_scratch,
        &mut intents_out,
    )
    .map_err(|e| liquidation_err_to_py(py, e))?;
    let py_intents = intents_to_py_list(py, &intents_out)?;
    Ok((
        PySocializedLossSummary { inner: summary },
        next_id,
        py_intents,
    ))
}

#[pyfunction]
#[pyo3(name = "evaluate_ccp_waterfall")]
fn py_evaluate_ccp_waterfall(
    py: Python<'_>,
    deficit: i128,
    defaulter_im: i128,
    defaulter_df: i128,
    ccp_sitg: i128,
    survivors: Vec<PySurvivorDfMember>,
) -> PyResult<(PyCcpWaterfallResult, Vec<(u64, i128)>)> {
    let rust_survivors: Vec<SurvivorDfMember> = survivors.into_iter().map(|s| s.inner).collect();
    let mut sorted_scratch = Vec::new();
    let mut debits_out = Vec::new();
    let res = evaluate_ccp_waterfall(
        deficit,
        defaulter_im,
        defaulter_df,
        ccp_sitg,
        &rust_survivors,
        &mut sorted_scratch,
        &mut debits_out,
    )
    .map_err(|e| liquidation_err_to_py(py, e))?;
    Ok((PyCcpWaterfallResult { inner: res }, debits_out))
}

/// Registers all `liquidation-backstop` classes and functions on the Python module.
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyDefaultWaterfallPolicy>()?;
    m.add_class::<PyResidualDecisionKind>()?;
    m.add_class::<PySocializedResidualPolicy>()?;
    m.add_class::<PyCcpWaterfallStage>()?;
    m.add_class::<PyInsuranceFundConfig>()?;
    m.add_class::<PyInsuranceFund>()?;
    m.add_class::<PyResidualDecision>()?;
    m.add_class::<PyDutchAuctionConfig>()?;
    m.add_class::<PyPenaltySplitConfig>()?;
    m.add_class::<PyPenaltySplit>()?;
    m.add_class::<PyProfitableAccount>()?;
    m.add_class::<PySocializedLossSummary>()?;
    m.add_class::<PySurvivorDfMember>()?;
    m.add_class::<PyCcpWaterfallResult>()?;

    m.add_function(wrap_pyfunction!(py_decide_residual, m)?)?;
    m.add_function(wrap_pyfunction!(py_dutch_auction_discount_bps, m)?)?;
    m.add_function(wrap_pyfunction!(py_dutch_auction_clearing_price, m)?)?;
    m.add_function(wrap_pyfunction!(py_settle_auction_bid, m)?)?;
    m.add_function(wrap_pyfunction!(py_cancel_auction_intent, m)?)?;
    m.add_function(wrap_pyfunction!(py_split_liquidation_penalty, m)?)?;
    m.add_function(wrap_pyfunction!(py_plan_socialized_loss, m)?)?;
    m.add_function(wrap_pyfunction!(py_evaluate_ccp_waterfall, m)?)?;
    Ok(())
}
