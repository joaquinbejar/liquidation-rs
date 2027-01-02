//! Python bindings for `liquidation-core`.

use std::collections::BTreeMap;

use liquidation_core::adl::{
    AdlInstrumentInput, AdlPlan, AdlPolicy, AdlRecord, Adr0014Ranking, CounterpartyCandidate,
    LeftoverQuantaPolicy, plan_adl_with_scratch,
};
use liquidation_core::closeout::{
    CloseoutConfig, CloseoutPlan, CloseoutPolicy, plan_batch_with_scratch,
    plan_closeout_for_phase_with_scratch, plan_closeout_with_scratch,
};
use liquidation_core::health::{
    LiquidationStateTracker, MarginCallConfig, assess_health, compute_insurance_draw,
};
use liquidation_core::math::{RoundingMode, mul_div_i128};
use liquidation_core::prices::{
    InversePositionParams, LinearPositionParams, LiquidationPriceResult, OptionLiqParams,
    inverse_bankruptcy_price, inverse_liquidation_price, linear_bankruptcy_price,
    linear_liquidation_price, linear_liquidation_price_cross,
    linear_liquidation_price_cross_ceteris_paribus, option_liquidation_price,
};
use liquidation_core::scratch::{AdlRankingKey, LiquidationScratch, RankedCloseCandidate};
use liquidation_core::traits::{
    BookLiquidityView, LinearInstrumentRates, LiquidityLevel, MarginModel, PerPositionLinearModel,
};
use liquidation_core::types::{
    AccountHealth, AccountSnapshot, AuctionCancelReason, CloseOutcome, CloseTimeInForce,
    CloseoutOrdering, CloseoutOutcome, CloseoutTarget, DeficitResolution, InsuranceDraw,
    InsuranceInflowSource, LiquidationError, LiquidationIntent, LiquidationPhase, MarginMode,
    PlanHeader, PositionSnapshot, ReferencePriceMode, TimestampNs, XynthexOutcome, position_digest,
};
use liquidation_core::waterfall::{
    CollateralPriority, WaterfallSummary, plan_collateral_waterfall,
};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PySequence};

use crate::errors::{InvalidParametersError, LiquidationRsError, liquidation_err_to_py};
use crate::intents::intents_to_py_list;

macro_rules! define_py_enum {
    (
        $py_name:ident,
        $rust_name:ty,
        $name_str:literal,
        [ $( $variant:ident = $disc:expr ),+ $(,)? ]
    ) => {
        #[pyclass(
            name = $name_str,
            module = "liquidation_rs._liquidation_rs",
            eq,
            eq_int,
            hash,
            frozen,
            from_py_object
        )]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $py_name {
            $( $variant = $disc, )+
        }

        impl From<$rust_name> for $py_name {
            #[inline]
            fn from(val: $rust_name) -> Self {
                match val {
                    $( <$rust_name>::$variant => Self::$variant, )+
                }
            }
        }

        impl From<$py_name> for $rust_name {
            #[inline]
            fn from(val: $py_name) -> Self {
                match val {
                    $( $py_name::$variant => <$rust_name>::$variant, )+
                }
            }
        }

        #[pymethods]
        impl $py_name {
            fn __repr__(&self) -> String {
                match self {
                    $( Self::$variant => format!("{}.{}", $name_str, stringify!($variant)), )+
                }
            }

            fn __str__(&self) -> &'static str {
                match self {
                    $( Self::$variant => stringify!($variant), )+
                }
            }
        }
    };
}

define_py_enum!(
    PyAccountHealth,
    AccountHealth,
    "AccountHealth",
    [Healthy = 0, ReduceOnly = 1, Bankrupt = 2]
);

define_py_enum!(
    PyMarginMode,
    MarginMode,
    "MarginMode",
    [Isolated = 0, Cross = 1, Portfolio = 2]
);

define_py_enum!(
    PyCloseoutTarget,
    CloseoutTarget,
    "CloseoutTarget",
    [Maintenance = 0, Initial = 1, Flat = 2]
);

define_py_enum!(
    PyCloseoutOrdering,
    CloseoutOrdering,
    "CloseoutOrdering",
    [
        LargestMaintenance = 0,
        CashFirst = 1,
        LowestSlippage = 2,
        HighestDeltaRisk = 3,
        ProRata = 4
    ]
);

define_py_enum!(
    PyDeficitResolution,
    DeficitResolution,
    "DeficitResolution",
    [InsuranceFund = 0, AutoDeleveraging = 1, SocializedLoss = 2]
);

define_py_enum!(
    PyReferencePriceMode,
    ReferencePriceMode,
    "ReferencePriceMode",
    [Index = 0, Mark = 1]
);

define_py_enum!(
    PyCloseTimeInForce,
    CloseTimeInForce,
    "CloseTimeInForce",
    [Ioc = 0, Fok = 1, Gtc = 2]
);

define_py_enum!(
    PyAuctionCancelReason,
    AuctionCancelReason,
    "AuctionCancelReason",
    [Expired = 0, AccountRecovered = 1, HostAborted = 2]
);

define_py_enum!(
    PyInsuranceInflowSource,
    InsuranceInflowSource,
    "InsuranceInflowSource",
    [
        LiquidationPenalty = 0,
        PositiveResidual = 1,
        ExternalTopUp = 2
    ]
);

define_py_enum!(
    PyXynthexOutcome,
    XynthexOutcome,
    "XynthexOutcome",
    [
        Recovered = 0,
        Open = 1,
        ClosedCovered = 2,
        ClosedByAdl = 3,
        Uncovered = 4,
        PlanUnavailable = 5
    ]
);

define_py_enum!(
    PyCloseoutOutcome,
    CloseoutOutcome,
    "CloseoutOutcome",
    [
        Recovered = 0,
        TargetMet = 1,
        PartialCloseout = 2,
        BudgetExhausted = 3,
        UnsupportedNonMonotone = 4,
        MarksUnknown = 5
    ]
);

define_py_enum!(
    PyCloseOutcome,
    CloseOutcome,
    "CloseOutcome",
    [Recovered = 0, FlatCovered = 1, FlatByAdl = 2, Uncovered = 3]
);

define_py_enum!(
    PyLeftoverQuantaPolicy,
    LeftoverQuantaPolicy,
    "LeftoverQuantaPolicy",
    [
        RemainUncovered = 0,
        CcpAbsorbs = 1,
        LargestRemainderByAccountId = 2
    ]
);

define_py_enum!(
    PyRoundingMode,
    RoundingMode,
    "RoundingMode",
    [Floor = 0, Up = 1, Down = 2, TowardZero = 3, HalfToEven = 4]
);

/// Discriminator enum for `LiquidationPhase`.
#[pyclass(
    name = "LiquidationPhaseKind",
    module = "liquidation_rs._liquidation_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyLiquidationPhaseKind {
    Inactive = 0,
    MarginCall = 1,
    Active = 2,
    AuctionPending = 3,
    DeficitResolution = 4,
    Closed = 5,
}

/// Discriminator enum for `CloseoutPolicy`.
#[pyclass(
    name = "CloseoutPolicyKind",
    module = "liquidation_rs._liquidation_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyCloseoutPolicyKind {
    SteppedBookSweep = 0,
    FullFlatten = 1,
    ProRataPortfolio = 2,
    StartDutchAuction = 3,
    TransferToBackstop = 4,
}

/// Discriminator enum for `LiquidationPriceResult`.
#[pyclass(
    name = "LiquidationPriceStatus",
    module = "liquidation_rs._liquidation_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyLiquidationPriceStatus {
    Found = 0,
    Unliquidatable = 1,
    InvalidParameters = 2,
    UnsupportedNonMonotone = 3,
    NoCrossingProven = 4,
    BudgetExhausted = 5,
}

/// Exact integer snapshot of an account's balances and margin requirements.
#[pyclass(
    name = "AccountSnapshot",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyAccountSnapshot {
    pub inner: AccountSnapshot,
}

#[pymethods]
impl PyAccountSnapshot {
    #[new]
    #[pyo3(signature = (cash, equity, collateral, initial_margin, maintenance_margin, marks_known = true))]
    fn new(
        cash: i128,
        equity: i128,
        collateral: i128,
        initial_margin: i128,
        maintenance_margin: i128,
        marks_known: bool,
    ) -> Self {
        Self {
            inner: AccountSnapshot {
                cash,
                equity,
                collateral,
                initial_margin,
                maintenance_margin,
                marks_known,
            },
        }
    }

    #[getter]
    fn cash(&self) -> i128 {
        self.inner.cash
    }

    #[getter]
    fn equity(&self) -> i128 {
        self.inner.equity
    }

    #[getter]
    fn collateral(&self) -> i128 {
        self.inner.collateral
    }

    #[getter]
    fn initial_margin(&self) -> i128 {
        self.inner.initial_margin
    }

    #[getter]
    fn maintenance_margin(&self) -> i128 {
        self.inner.maintenance_margin
    }

    #[getter]
    fn marks_known(&self) -> bool {
        self.inner.marks_known
    }

    fn __repr__(&self) -> String {
        format!(
            "AccountSnapshot(cash={}, equity={}, collateral={}, initial_margin={}, maintenance_margin={}, marks_known={})",
            self.inner.cash,
            self.inner.equity,
            self.inner.collateral,
            self.inner.initial_margin,
            self.inner.maintenance_margin,
            self.inner.marks_known
        )
    }
}

/// Snapshot of a single open derivative/perpetual/option position.
#[pyclass(
    name = "PositionSnapshot",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyPositionSnapshot {
    pub inner: PositionSnapshot,
}

#[pymethods]
impl PyPositionSnapshot {
    #[new]
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (
        instrument_id,
        quantity_lots,
        mark_price_ticks,
        index_price_ticks,
        tick_size,
        contract_num,
        contract_den,
        lot_size,
        initial_margin = 0,
        maintenance_margin = 0,
        estimated_cash_release_per_lot = 0,
        delta_notional = 0,
        estimated_slippage_bps = 0,
    ))]
    fn new(
        instrument_id: u64,
        quantity_lots: i64,
        mark_price_ticks: u128,
        index_price_ticks: u128,
        tick_size: u128,
        contract_num: i128,
        contract_den: i128,
        lot_size: u64,
        initial_margin: i128,
        maintenance_margin: i128,
        estimated_cash_release_per_lot: i128,
        delta_notional: i128,
        estimated_slippage_bps: u32,
    ) -> Self {
        Self {
            inner: PositionSnapshot {
                instrument_id,
                quantity_lots,
                mark_price_ticks,
                index_price_ticks,
                tick_size,
                contract_num,
                contract_den,
                lot_size,
                initial_margin,
                maintenance_margin,
                estimated_cash_release_per_lot,
                delta_notional,
                estimated_slippage_bps,
            },
        }
    }

    #[getter]
    fn instrument_id(&self) -> u64 {
        self.inner.instrument_id
    }

    #[getter]
    fn quantity_lots(&self) -> i64 {
        self.inner.quantity_lots
    }

    #[getter]
    fn mark_price_ticks(&self) -> u128 {
        self.inner.mark_price_ticks
    }

    #[getter]
    fn index_price_ticks(&self) -> u128 {
        self.inner.index_price_ticks
    }

    #[getter]
    fn tick_size(&self) -> u128 {
        self.inner.tick_size
    }

    #[getter]
    fn contract_num(&self) -> i128 {
        self.inner.contract_num
    }

    #[getter]
    fn contract_den(&self) -> i128 {
        self.inner.contract_den
    }

    #[getter]
    fn lot_size(&self) -> u64 {
        self.inner.lot_size
    }

    #[getter]
    fn initial_margin(&self) -> i128 {
        self.inner.initial_margin
    }

    #[getter]
    fn maintenance_margin(&self) -> i128 {
        self.inner.maintenance_margin
    }

    #[getter]
    fn estimated_cash_release_per_lot(&self) -> i128 {
        self.inner.estimated_cash_release_per_lot
    }

    #[getter]
    fn delta_notional(&self) -> i128 {
        self.inner.delta_notional
    }

    #[getter]
    fn estimated_slippage_bps(&self) -> u32 {
        self.inner.estimated_slippage_bps
    }

    fn __repr__(&self) -> String {
        format!(
            "PositionSnapshot(instrument_id={}, quantity_lots={}, mark_price_ticks={}, index_price_ticks={}, tick_size={}, contract_num={}, contract_den={}, lot_size={}, initial_margin={}, maintenance_margin={})",
            self.inner.instrument_id,
            self.inner.quantity_lots,
            self.inner.mark_price_ticks,
            self.inner.index_price_ticks,
            self.inner.tick_size,
            self.inner.contract_num,
            self.inner.contract_den,
            self.inner.lot_size,
            self.inner.initial_margin,
            self.inner.maintenance_margin
        )
    }
}

/// Result of drawing from an insurance fund to cover an account shortfall.
#[pyclass(
    name = "InsuranceDraw",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyInsuranceDraw {
    pub inner: InsuranceDraw,
}

#[pymethods]
impl PyInsuranceDraw {
    #[new]
    fn new(drawn: i128, remaining_shortfall: i128) -> Self {
        Self {
            inner: InsuranceDraw {
                drawn,
                remaining_shortfall,
            },
        }
    }

    #[getter]
    fn drawn(&self) -> i128 {
        self.inner.drawn
    }

    #[getter]
    fn remaining_shortfall(&self) -> i128 {
        self.inner.remaining_shortfall
    }

    fn __repr__(&self) -> String {
        format!(
            "InsuranceDraw(drawn={}, remaining_shortfall={})",
            self.inner.drawn, self.inner.remaining_shortfall
        )
    }
}

/// Stateful operational phase of an account undergoing margin call or closeout.
#[pyclass(
    name = "LiquidationPhase",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyLiquidationPhase {
    pub inner: LiquidationPhase,
}

#[pymethods]
impl PyLiquidationPhase {
    #[classattr]
    #[pyo3(name = "Inactive")]
    fn inactive_const() -> Self {
        Self {
            inner: LiquidationPhase::Inactive,
        }
    }

    #[classattr]
    #[pyo3(name = "Active")]
    fn active_const() -> Self {
        Self {
            inner: LiquidationPhase::Active,
        }
    }

    #[classattr]
    #[pyo3(name = "DeficitResolution")]
    fn deficit_resolution_const() -> Self {
        Self {
            inner: LiquidationPhase::DeficitResolution,
        }
    }

    #[staticmethod]
    #[pyo3(name = "MarginCall")]
    fn margin_call(since: u64, deadline: u64) -> Self {
        Self {
            inner: LiquidationPhase::MarginCall {
                since: TimestampNs(since),
                deadline: TimestampNs(deadline),
            },
        }
    }

    #[staticmethod]
    #[pyo3(name = "AuctionPending")]
    fn auction_pending(auction_id: u64, deadline: u64) -> Self {
        Self {
            inner: LiquidationPhase::AuctionPending {
                auction_id,
                deadline: TimestampNs(deadline),
            },
        }
    }

    #[staticmethod]
    #[pyo3(name = "Closed")]
    fn closed(outcome: PyCloseOutcome) -> Self {
        Self {
            inner: LiquidationPhase::Closed(outcome.into()),
        }
    }

    #[getter]
    fn kind(&self) -> PyLiquidationPhaseKind {
        match self.inner {
            LiquidationPhase::Inactive => PyLiquidationPhaseKind::Inactive,
            LiquidationPhase::MarginCall { .. } => PyLiquidationPhaseKind::MarginCall,
            LiquidationPhase::Active => PyLiquidationPhaseKind::Active,
            LiquidationPhase::AuctionPending { .. } => PyLiquidationPhaseKind::AuctionPending,
            LiquidationPhase::DeficitResolution => PyLiquidationPhaseKind::DeficitResolution,
            LiquidationPhase::Closed(_) => PyLiquidationPhaseKind::Closed,
        }
    }

    #[getter]
    fn since(&self) -> Option<u64> {
        match self.inner {
            LiquidationPhase::MarginCall { since, .. } => Some(since.0),
            _ => None,
        }
    }

    #[getter]
    fn deadline(&self) -> Option<u64> {
        match self.inner {
            LiquidationPhase::MarginCall { deadline, .. }
            | LiquidationPhase::AuctionPending { deadline, .. } => Some(deadline.0),
            _ => None,
        }
    }

    #[getter]
    fn auction_id(&self) -> Option<u64> {
        match self.inner {
            LiquidationPhase::AuctionPending { auction_id, .. } => Some(auction_id),
            _ => None,
        }
    }

    #[getter]
    fn outcome(&self) -> Option<PyCloseOutcome> {
        match self.inner {
            LiquidationPhase::Closed(o) => Some(o.into()),
            _ => None,
        }
    }

    fn __repr__(&self) -> String {
        match self.inner {
            LiquidationPhase::Inactive => "LiquidationPhase.Inactive".to_string(),
            LiquidationPhase::MarginCall { since, deadline } => {
                format!(
                    "LiquidationPhase.MarginCall(since={}, deadline={})",
                    since.0, deadline.0
                )
            }
            LiquidationPhase::Active => "LiquidationPhase.Active".to_string(),
            LiquidationPhase::AuctionPending {
                auction_id,
                deadline,
            } => format!(
                "LiquidationPhase.AuctionPending(auction_id={}, deadline={})",
                auction_id, deadline.0
            ),
            LiquidationPhase::DeficitResolution => "LiquidationPhase.DeficitResolution".to_string(),
            LiquidationPhase::Closed(o) => format!("LiquidationPhase.Closed({o:?})"),
        }
    }
}

/// Configuration for `LiquidationStateTracker`.
#[pyclass(
    name = "MarginCallConfig",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyMarginCallConfig {
    pub inner: MarginCallConfig,
}

#[pymethods]
impl PyMarginCallConfig {
    #[new]
    #[pyo3(signature = (grace_duration_ns = None, cure_target = PyCloseoutTarget::Maintenance, hard_mm_bps = None))]
    fn new(
        grace_duration_ns: Option<u64>,
        cure_target: PyCloseoutTarget,
        hard_mm_bps: Option<u32>,
    ) -> Self {
        Self {
            inner: MarginCallConfig {
                grace_duration_ns,
                cure_target: cure_target.into(),
                hard_mm_bps,
            },
        }
    }

    #[getter]
    fn grace_duration_ns(&self) -> Option<u64> {
        self.inner.grace_duration_ns
    }

    #[getter]
    fn cure_target(&self) -> PyCloseoutTarget {
        self.inner.cure_target.into()
    }

    #[getter]
    fn hard_mm_bps(&self) -> Option<u32> {
        self.inner.hard_mm_bps
    }

    fn __repr__(&self) -> String {
        format!(
            "MarginCallConfig(grace_duration_ns={:?}, cure_target={:?}, hard_mm_bps={:?})",
            self.inner.grace_duration_ns, self.inner.cure_target, self.inner.hard_mm_bps
        )
    }
}

/// Stateful per-account liquidation phase machine consuming injected nanosecond timestamps.
#[pyclass(
    name = "LiquidationStateTracker",
    module = "liquidation_rs._liquidation_rs"
)]
#[derive(Debug, Clone)]
pub struct PyLiquidationStateTracker {
    pub inner: LiquidationStateTracker,
}

#[pymethods]
impl PyLiquidationStateTracker {
    #[new]
    #[pyo3(signature = (config = None))]
    fn new(config: Option<PyMarginCallConfig>) -> Self {
        Self {
            inner: LiquidationStateTracker::new(
                config.map_or_else(MarginCallConfig::default, |c| c.inner),
            ),
        }
    }

    #[getter]
    fn phase(&self) -> PyLiquidationPhase {
        PyLiquidationPhase {
            inner: self.inner.phase(),
        }
    }

    #[getter]
    fn last_health(&self) -> Option<PyAccountHealth> {
        self.inner.last_health().map(Into::into)
    }

    #[getter]
    fn cure_target(&self) -> PyCloseoutTarget {
        self.inner.cure_target().into()
    }

    fn on_snapshot(
        &mut self,
        py: Python<'_>,
        snapshot: &PyAccountSnapshot,
        now_ns: u64,
    ) -> PyResult<PyLiquidationPhase> {
        self.inner
            .on_snapshot(&snapshot.inner, TimestampNs(now_ns))
            .map(|phase| PyLiquidationPhase { inner: phase })
            .map_err(|e| liquidation_err_to_py(py, e))
    }

    fn on_snapshot_with_open_positions(
        &mut self,
        py: Python<'_>,
        snapshot: &PyAccountSnapshot,
        now_ns: u64,
        has_open_positions: bool,
    ) -> PyResult<PyLiquidationPhase> {
        self.inner
            .on_snapshot_with_open_positions(
                &snapshot.inner,
                TimestampNs(now_ns),
                has_open_positions,
            )
            .map(|phase| PyLiquidationPhase { inner: phase })
            .map_err(|e| liquidation_err_to_py(py, e))
    }

    fn on_auction_started(&mut self, auction_id: u64, deadline_ns: u64) {
        self.inner
            .on_auction_started(auction_id, TimestampNs(deadline_ns));
    }

    fn on_closeout_result(
        &mut self,
        outcome: PyCloseoutOutcome,
        has_open_positions_or_sellable: bool,
        has_deficit: bool,
    ) -> PyXynthexOutcome {
        self.inner
            .on_closeout_result(outcome.into(), has_open_positions_or_sellable, has_deficit)
            .into()
    }

    fn on_deficit_resolved(&mut self, outcome: PyCloseOutcome) -> PyXynthexOutcome {
        self.inner.on_deficit_resolved(outcome.into()).into()
    }
}

/// Parameters for a linear derivative contract.
#[pyclass(
    name = "LinearPositionParams",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyLinearPositionParams {
    pub inner: LinearPositionParams,
}

#[pymethods]
impl PyLinearPositionParams {
    #[new]
    #[allow(clippy::too_many_arguments)]
    fn new(
        quantity_lots: i64,
        lot_size: u64,
        contract_num: i128,
        contract_den: i128,
        entry_price_ticks: u128,
        allocated_collateral: i128,
        maintenance_rate_num: i128,
        fee_rate_num: i128,
        rate_den: i128,
        tick_size: u128,
    ) -> Self {
        Self {
            inner: LinearPositionParams {
                quantity_lots,
                lot_size,
                contract_num,
                contract_den,
                entry_price_ticks,
                allocated_collateral,
                maintenance_rate_num,
                fee_rate_num,
                rate_den,
                tick_size,
            },
        }
    }

    #[getter]
    fn quantity_lots(&self) -> i64 {
        self.inner.quantity_lots
    }
    #[getter]
    fn lot_size(&self) -> u64 {
        self.inner.lot_size
    }
    #[getter]
    fn contract_num(&self) -> i128 {
        self.inner.contract_num
    }
    #[getter]
    fn contract_den(&self) -> i128 {
        self.inner.contract_den
    }
    #[getter]
    fn entry_price_ticks(&self) -> u128 {
        self.inner.entry_price_ticks
    }
    #[getter]
    fn allocated_collateral(&self) -> i128 {
        self.inner.allocated_collateral
    }
    #[getter]
    fn maintenance_rate_num(&self) -> i128 {
        self.inner.maintenance_rate_num
    }
    #[getter]
    fn fee_rate_num(&self) -> i128 {
        self.inner.fee_rate_num
    }
    #[getter]
    fn rate_den(&self) -> i128 {
        self.inner.rate_den
    }
    #[getter]
    fn tick_size(&self) -> u128 {
        self.inner.tick_size
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Parameters for an inverse derivative contract.
#[pyclass(
    name = "InversePositionParams",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyInversePositionParams {
    pub inner: InversePositionParams,
}

#[pymethods]
impl PyInversePositionParams {
    #[new]
    #[allow(clippy::too_many_arguments)]
    fn new(
        notional_units: u128,
        entry_price_ticks: u128,
        is_long: bool,
        coin_collateral_num: i128,
        coin_collateral_den: i128,
        maintenance_rate_num: i128,
        fee_rate_num: i128,
        rate_den: i128,
        tick_size: u128,
    ) -> Self {
        Self {
            inner: InversePositionParams {
                notional_units,
                entry_price_ticks,
                is_long,
                coin_collateral_num,
                coin_collateral_den,
                maintenance_rate_num,
                fee_rate_num,
                rate_den,
                tick_size,
            },
        }
    }

    #[getter]
    fn notional_units(&self) -> u128 {
        self.inner.notional_units
    }
    #[getter]
    fn entry_price_ticks(&self) -> u128 {
        self.inner.entry_price_ticks
    }
    #[getter]
    fn is_long(&self) -> bool {
        self.inner.is_long
    }
    #[getter]
    fn coin_collateral_num(&self) -> i128 {
        self.inner.coin_collateral_num
    }
    #[getter]
    fn coin_collateral_den(&self) -> i128 {
        self.inner.coin_collateral_den
    }
    #[getter]
    fn maintenance_rate_num(&self) -> i128 {
        self.inner.maintenance_rate_num
    }
    #[getter]
    fn fee_rate_num(&self) -> i128 {
        self.inner.fee_rate_num
    }
    #[getter]
    fn rate_den(&self) -> i128 {
        self.inner.rate_den
    }
    #[getter]
    fn tick_size(&self) -> u128 {
        self.inner.tick_size
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Parameters for restricted single-leg short option liquidation price bisection.
#[pyclass(
    name = "OptionLiqParams",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyOptionLiqParams {
    pub inner: OptionLiqParams,
}

#[pymethods]
impl PyOptionLiqParams {
    #[new]
    #[allow(clippy::too_many_arguments)]
    fn new(
        instrument_id: u64,
        is_call: bool,
        index_lo_ticks: u128,
        index_hi_ticks: u128,
        tick_size: u128,
        taker_fee_num: i128,
        taker_fee_den: i128,
        max_search_evals: u32,
    ) -> Self {
        Self {
            inner: OptionLiqParams {
                instrument_id,
                is_call,
                index_lo_ticks,
                index_hi_ticks,
                tick_size,
                taker_fee_num,
                taker_fee_den,
                max_search_evals,
            },
        }
    }

    #[getter]
    fn instrument_id(&self) -> u64 {
        self.inner.instrument_id
    }
    #[getter]
    fn is_call(&self) -> bool {
        self.inner.is_call
    }
    #[getter]
    fn index_lo_ticks(&self) -> u128 {
        self.inner.index_lo_ticks
    }
    #[getter]
    fn index_hi_ticks(&self) -> u128 {
        self.inner.index_hi_ticks
    }
    #[getter]
    fn tick_size(&self) -> u128 {
        self.inner.tick_size
    }
    #[getter]
    fn taker_fee_num(&self) -> i128 {
        self.inner.taker_fee_num
    }
    #[getter]
    fn taker_fee_den(&self) -> i128 {
        self.inner.taker_fee_den
    }
    #[getter]
    fn max_search_evals(&self) -> u32 {
        self.inner.max_search_evals
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Result of an analytical or bounded option liquidation/bankruptcy price calculation.
#[pyclass(
    name = "LiquidationPriceResult",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyLiquidationPriceResult {
    inner: LiquidationPriceResult,
}

impl From<LiquidationPriceResult> for PyLiquidationPriceResult {
    fn from(inner: LiquidationPriceResult) -> Self {
        Self { inner }
    }
}

#[pymethods]
impl PyLiquidationPriceResult {
    #[staticmethod]
    #[pyo3(name = "Found")]
    fn found(price_ticks: u128) -> Self {
        Self {
            inner: LiquidationPriceResult::Found(price_ticks),
        }
    }

    #[classattr]
    #[pyo3(name = "Unliquidatable")]
    fn unliquidatable_const() -> Self {
        Self {
            inner: LiquidationPriceResult::Unliquidatable,
        }
    }

    #[classattr]
    #[pyo3(name = "UnsupportedNonMonotone")]
    fn unsupported_non_monotone_const() -> Self {
        Self {
            inner: LiquidationPriceResult::UnsupportedNonMonotone,
        }
    }

    #[classattr]
    #[pyo3(name = "NoCrossingProven")]
    fn no_crossing_proven_const() -> Self {
        Self {
            inner: LiquidationPriceResult::NoCrossingProven,
        }
    }

    #[classattr]
    #[pyo3(name = "BudgetExhausted")]
    fn budget_exhausted_const() -> Self {
        Self {
            inner: LiquidationPriceResult::BudgetExhausted,
        }
    }

    #[getter]
    fn status(&self) -> PyLiquidationPriceStatus {
        match self.inner {
            LiquidationPriceResult::Found(_) => PyLiquidationPriceStatus::Found,
            LiquidationPriceResult::Unliquidatable => PyLiquidationPriceStatus::Unliquidatable,
            LiquidationPriceResult::InvalidParameters(_) => {
                PyLiquidationPriceStatus::InvalidParameters
            }
            LiquidationPriceResult::UnsupportedNonMonotone => {
                PyLiquidationPriceStatus::UnsupportedNonMonotone
            }
            LiquidationPriceResult::NoCrossingProven => PyLiquidationPriceStatus::NoCrossingProven,
            LiquidationPriceResult::BudgetExhausted => PyLiquidationPriceStatus::BudgetExhausted,
        }
    }

    #[getter]
    fn price_ticks(&self) -> Option<u128> {
        match self.inner {
            LiquidationPriceResult::Found(p) => Some(p),
            _ => None,
        }
    }

    #[getter]
    fn error_message(&self) -> Option<&'static str> {
        match self.inner {
            LiquidationPriceResult::InvalidParameters(msg) => Some(msg),
            _ => None,
        }
    }

    #[getter]
    fn is_found(&self) -> bool {
        matches!(self.inner, LiquidationPriceResult::Found(_))
    }

    #[getter]
    fn is_unliquidatable(&self) -> bool {
        matches!(self.inner, LiquidationPriceResult::Unliquidatable)
    }

    #[getter]
    fn is_invalid_parameters(&self) -> bool {
        matches!(self.inner, LiquidationPriceResult::InvalidParameters(_))
    }

    #[getter]
    fn is_unsupported_non_monotone(&self) -> bool {
        matches!(self.inner, LiquidationPriceResult::UnsupportedNonMonotone)
    }

    #[getter]
    fn is_no_crossing_proven(&self) -> bool {
        matches!(self.inner, LiquidationPriceResult::NoCrossingProven)
    }

    #[getter]
    fn is_budget_exhausted(&self) -> bool {
        matches!(self.inner, LiquidationPriceResult::BudgetExhausted)
    }

    fn unwrap(&self) -> PyResult<u128> {
        match self.inner {
            LiquidationPriceResult::Found(p) => Ok(p),
            other => Err(PyErr::new::<LiquidationRsError, _>(format!(
                "liquidation price not found: {other:?}"
            ))),
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Single aggregate depth level on the opposite side of an instrument's order book.
#[pyclass(
    name = "LiquidityLevel",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyLiquidityLevel {
    pub inner: LiquidityLevel,
}

#[pymethods]
impl PyLiquidityLevel {
    #[new]
    fn new(price_ticks: u128, qty_lots: u64) -> Self {
        Self {
            inner: LiquidityLevel {
                price_ticks,
                qty_lots,
            },
        }
    }

    #[getter]
    fn price_ticks(&self) -> u128 {
        self.inner.price_ticks
    }

    #[getter]
    fn qty_lots(&self) -> u64 {
        self.inner.qty_lots
    }

    fn __repr__(&self) -> String {
        format!(
            "LiquidityLevel(price_ticks={}, qty_lots={})",
            self.inner.price_ticks, self.inner.qty_lots
        )
    }
}

/// Read-only order-book depth snapshot implementing `BookLiquidityView`.
#[pyclass(
    name = "BookLiquidity",
    module = "liquidation_rs._liquidation_rs",
    frozen
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyBookLiquidity {
    sides: BTreeMap<(u64, bool), Vec<LiquidityLevel>>,
}

impl BookLiquidityView for PyBookLiquidity {
    fn opposite_levels(&self, instrument_id: u64, is_sell_close: bool) -> &[LiquidityLevel] {
        self.sides
            .get(&(instrument_id, is_sell_close))
            .map_or(&[], Vec::as_slice)
    }
}

fn extract_levels_seq(
    seq: &Bound<'_, PyAny>,
    is_sell_close: bool,
) -> PyResult<Vec<LiquidityLevel>> {
    let list = seq.cast::<PySequence>()?;
    let len = list.len()?;
    let mut out = Vec::new();
    out.try_reserve(len).map_err(|_| {
        PyErr::new::<InvalidParametersError, _>("book level sequence length exceeds capacity")
    })?;
    let mut prev_price: Option<u128> = None;
    for i in 0..len {
        let item = list.get_item(i)?;
        let lvl = item.extract::<PyLiquidityLevel>()?.inner;
        if let Some(prev) = prev_price {
            if is_sell_close && lvl.price_ticks > prev {
                return Err(PyErr::new::<InvalidParametersError, _>(
                    "book bid levels (is_sell_close=True) must be in best-first (descending price_ticks) order",
                ));
            }
            if !is_sell_close && lvl.price_ticks < prev {
                return Err(PyErr::new::<InvalidParametersError, _>(
                    "book ask levels (is_sell_close=False) must be in best-first (ascending price_ticks) order",
                ));
            }
        }
        prev_price = Some(lvl.price_ticks);
        out.push(lvl);
    }
    Ok(out)
}

#[pymethods]
impl PyBookLiquidity {
    #[new]
    #[pyo3(signature = (levels = None))]
    fn new(levels: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let mut sides = BTreeMap::new();
        if let Some(dict) = levels {
            for (k, v) in dict.iter() {
                let key = k.extract::<(u64, bool)>()?;
                let lvls = extract_levels_seq(&v, key.1)?;
                if sides.insert(key, lvls).is_some() {
                    return Err(PyErr::new::<InvalidParametersError, _>(
                        "duplicate (instrument_id, is_sell_close) entry in book snapshot",
                    ));
                }
            }
        }
        Ok(Self { sides })
    }

    #[staticmethod]
    #[pyo3(signature = (sell_levels = None, buy_levels = None))]
    fn from_sides(
        sell_levels: Option<&Bound<'_, PyDict>>,
        buy_levels: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let mut sides = BTreeMap::new();
        if let Some(dict) = sell_levels {
            for (k, v) in dict.iter() {
                let id = k.extract::<u64>()?;
                let lvls = extract_levels_seq(&v, true)?;
                if sides.insert((id, true), lvls).is_some() {
                    return Err(PyErr::new::<InvalidParametersError, _>(
                        "duplicate instrument_id in sell_levels",
                    ));
                }
            }
        }
        if let Some(dict) = buy_levels {
            for (k, v) in dict.iter() {
                let id = k.extract::<u64>()?;
                let lvls = extract_levels_seq(&v, false)?;
                if sides.insert((id, false), lvls).is_some() {
                    return Err(PyErr::new::<InvalidParametersError, _>(
                        "duplicate instrument_id in buy_levels",
                    ));
                }
            }
        }
        Ok(Self { sides })
    }

    fn levels(&self, instrument_id: u64, is_sell_close: bool) -> Vec<PyLiquidityLevel> {
        self.opposite_levels(instrument_id, is_sell_close)
            .iter()
            .copied()
            .map(|inner| PyLiquidityLevel { inner })
            .collect()
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.sides == o.sides
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!("BookLiquidity(sides={})", self.sides.len())
    }
}

fn extract_book(obj: &Bound<'_, PyAny>) -> PyResult<PyBookLiquidity> {
    if let Ok(book) = obj.extract::<PyRef<'_, PyBookLiquidity>>() {
        return Ok(book.clone());
    }
    let dict = obj.cast::<PyDict>()?;
    PyBookLiquidity::new(Some(dict))
}

/// Fixed-point linear IM/MM rate schedule for a single instrument.
#[pyclass(
    name = "LinearInstrumentRates",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyLinearInstrumentRates {
    pub inner: LinearInstrumentRates,
}

#[pymethods]
impl PyLinearInstrumentRates {
    #[new]
    fn new(im_rate_num: i128, mm_rate_num: i128, rate_den: i128) -> Self {
        Self {
            inner: LinearInstrumentRates {
                im_rate_num,
                mm_rate_num,
                rate_den,
            },
        }
    }

    #[getter]
    fn im_rate_num(&self) -> i128 {
        self.inner.im_rate_num
    }

    #[getter]
    fn mm_rate_num(&self) -> i128 {
        self.inner.mm_rate_num
    }

    #[getter]
    fn rate_den(&self) -> i128 {
        self.inner.rate_den
    }

    fn __repr__(&self) -> String {
        format!(
            "LinearInstrumentRates(im_rate_num={}, mm_rate_num={}, rate_den={})",
            self.inner.im_rate_num, self.inner.mm_rate_num, self.inner.rate_den
        )
    }
}

/// Additive per-position linear margin model with exact rational rates.
#[pyclass(
    name = "PerPositionLinearModel",
    module = "liquidation_rs._liquidation_rs",
    frozen
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyPerPositionLinearModel {
    pub inner: PerPositionLinearModel,
}

#[pymethods]
impl PyPerPositionLinearModel {
    #[new]
    fn new(
        py: Python<'_>,
        entries: &Bound<'_, PyAny>,
        default_rates: &PyLinearInstrumentRates,
    ) -> PyResult<Self> {
        let mut parsed: Vec<(u64, LinearInstrumentRates)> = Vec::new();
        if let Ok(dict) = entries.cast::<PyDict>() {
            for (k, v) in dict.iter() {
                let id = k.extract::<u64>()?;
                let rates = v.extract::<PyLinearInstrumentRates>()?;
                parsed.push((id, rates.inner));
            }
        } else {
            let seq = entries.cast::<PySequence>()?;
            let len = seq.len()?;
            parsed.try_reserve(len).map_err(|_| {
                PyErr::new::<InvalidParametersError, _>(
                    "linear model entries length exceeds capacity",
                )
            })?;
            for i in 0..len {
                let item = seq.get_item(i)?;
                let (id, rates) = item.extract::<(u64, PyLinearInstrumentRates)>()?;
                parsed.push((id, rates.inner));
            }
        }
        let inner = PerPositionLinearModel::new(parsed, default_rates.inner)
            .map_err(|e| liquidation_err_to_py(py, e))?;
        Ok(Self { inner })
    }

    fn rates_for(&self, instrument_id: u64) -> PyLinearInstrumentRates {
        PyLinearInstrumentRates {
            inner: self.inner.rates_for(instrument_id),
        }
    }

    fn position_margin(&self, py: Python<'_>, pos: &PyPositionSnapshot) -> PyResult<(i128, i128)> {
        self.inner
            .position_margin(&pos.inner)
            .map_err(|e| liquidation_err_to_py(py, e))
    }

    fn position_maintenance_margin(
        &self,
        py: Python<'_>,
        pos: &PyPositionSnapshot,
    ) -> PyResult<i128> {
        self.inner
            .position_maintenance_margin(&pos.inner)
            .map_err(|e| liquidation_err_to_py(py, e))
    }

    fn margin_for(
        &self,
        py: Python<'_>,
        positions: Vec<PyPositionSnapshot>,
    ) -> PyResult<(i128, i128)> {
        let rust_pos: Vec<PositionSnapshot> = positions.into_iter().map(|p| p.inner).collect();
        self.inner
            .margin_for(&rust_pos)
            .map_err(|e| liquidation_err_to_py(py, e))
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            self.inner == o.inner
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        "PerPositionLinearModel(...)".to_string()
    }
}

/// Confirmed-ledger preconditions attached to every emitted plan.
#[pyclass(
    name = "PlanHeader",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyPlanHeader {
    pub inner: PlanHeader,
}

#[pymethods]
impl PyPlanHeader {
    #[new]
    fn new(
        plan_id: u64,
        account_id: u64,
        expected_confirmed_seq: u64,
        expected_open_orders: u32,
        expected_position_digest: u64,
    ) -> Self {
        Self {
            inner: PlanHeader {
                plan_id,
                account_id,
                expected_confirmed_seq,
                expected_open_orders,
                expected_position_digest,
            },
        }
    }

    #[getter]
    fn plan_id(&self) -> u64 {
        self.inner.plan_id
    }
    #[getter]
    fn account_id(&self) -> u64 {
        self.inner.account_id
    }
    #[getter]
    fn expected_confirmed_seq(&self) -> u64 {
        self.inner.expected_confirmed_seq
    }
    #[getter]
    fn expected_open_orders(&self) -> u32 {
        self.inner.expected_open_orders
    }
    #[getter]
    fn expected_position_digest(&self) -> u64 {
        self.inner.expected_position_digest
    }

    fn validate_confirmed_seq(&self, py: Python<'_>, actual_confirmed_seq: u64) -> PyResult<()> {
        self.inner
            .validate_confirmed_seq(actual_confirmed_seq)
            .map_err(|e| liquidation_err_to_py(py, e))
    }

    fn validate(
        &self,
        py: Python<'_>,
        actual_account_id: u64,
        actual_confirmed_seq: u64,
        actual_open_orders: u32,
        actual_position_digest: u64,
    ) -> PyResult<()> {
        self.inner
            .validate(
                actual_account_id,
                actual_confirmed_seq,
                actual_open_orders,
                actual_position_digest,
            )
            .map_err(|e| liquidation_err_to_py(py, e))
    }

    fn __repr__(&self) -> String {
        format!(
            "PlanHeader(plan_id={}, account_id={}, expected_confirmed_seq={}, expected_open_orders={}, expected_position_digest={})",
            self.inner.plan_id,
            self.inner.account_id,
            self.inner.expected_confirmed_seq,
            self.inner.expected_open_orders,
            self.inner.expected_position_digest
        )
    }
}

/// Single collateral asset configuration in priority liquidation order.
#[pyclass(
    name = "CollateralPriority",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyCollateralPriority {
    pub inner: CollateralPriority,
}

#[pymethods]
impl PyCollateralPriority {
    #[new]
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (
        asset_id,
        available_lots,
        min_lot,
        lot_size,
        contract_num,
        contract_den,
        index_price_ticks,
        mark_price_ticks,
        tick_size,
        credited_collateral_per_lot = 0,
        max_slippage_num = 0,
        max_slippage_den = 1,
        reference_mode = PyReferencePriceMode::Index,
    ))]
    fn new(
        asset_id: u64,
        available_lots: u64,
        min_lot: u64,
        lot_size: u64,
        contract_num: i128,
        contract_den: i128,
        index_price_ticks: u128,
        mark_price_ticks: u128,
        tick_size: u128,
        credited_collateral_per_lot: i128,
        max_slippage_num: u128,
        max_slippage_den: u128,
        reference_mode: PyReferencePriceMode,
    ) -> Self {
        Self {
            inner: CollateralPriority {
                asset_id,
                available_lots,
                min_lot,
                lot_size,
                contract_num,
                contract_den,
                index_price_ticks,
                mark_price_ticks,
                tick_size,
                credited_collateral_per_lot,
                max_slippage_num,
                max_slippage_den,
                reference_mode: reference_mode.into(),
            },
        }
    }

    #[getter]
    fn asset_id(&self) -> u64 {
        self.inner.asset_id
    }
    #[getter]
    fn available_lots(&self) -> u64 {
        self.inner.available_lots
    }
    #[getter]
    fn min_lot(&self) -> u64 {
        self.inner.min_lot
    }
    #[getter]
    fn lot_size(&self) -> u64 {
        self.inner.lot_size
    }
    #[getter]
    fn contract_num(&self) -> i128 {
        self.inner.contract_num
    }
    #[getter]
    fn contract_den(&self) -> i128 {
        self.inner.contract_den
    }
    #[getter]
    fn index_price_ticks(&self) -> u128 {
        self.inner.index_price_ticks
    }
    #[getter]
    fn mark_price_ticks(&self) -> u128 {
        self.inner.mark_price_ticks
    }
    #[getter]
    fn tick_size(&self) -> u128 {
        self.inner.tick_size
    }
    #[getter]
    fn credited_collateral_per_lot(&self) -> i128 {
        self.inner.credited_collateral_per_lot
    }
    #[getter]
    fn max_slippage_num(&self) -> u128 {
        self.inner.max_slippage_num
    }
    #[getter]
    fn max_slippage_den(&self) -> u128 {
        self.inner.max_slippage_den
    }
    #[getter]
    fn reference_mode(&self) -> PyReferencePriceMode {
        self.inner.reference_mode.into()
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Output summary of running Stage-2 `plan_collateral_waterfall`.
#[pyclass(
    name = "WaterfallSummary",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyWaterfallSummary {
    pub inner: WaterfallSummary,
}

#[pymethods]
impl PyWaterfallSummary {
    #[getter]
    fn net_cash_proceeds(&self) -> i128 {
        self.inner.net_cash_proceeds
    }
    #[getter]
    fn net_collateral_gain(&self) -> i128 {
        self.inner.net_collateral_gain
    }
    #[getter]
    fn intents_emitted(&self) -> usize {
        self.inner.intents_emitted
    }

    fn __repr__(&self) -> String {
        format!(
            "WaterfallSummary(net_cash_proceeds={}, net_collateral_gain={}, intents_emitted={})",
            self.inner.net_cash_proceeds,
            self.inner.net_collateral_gain,
            self.inner.intents_emitted
        )
    }
}

/// Closeout execution policy selected for Stage 3.
#[pyclass(
    name = "CloseoutPolicy",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyCloseoutPolicy {
    pub inner: CloseoutPolicy,
}

#[pymethods]
impl PyCloseoutPolicy {
    #[staticmethod]
    fn stepped_book_sweep(ordering: PyCloseoutOrdering, target: PyCloseoutTarget) -> Self {
        Self {
            inner: CloseoutPolicy::SteppedBookSweep {
                ordering: ordering.into(),
                target: target.into(),
            },
        }
    }

    #[staticmethod]
    fn full_flatten() -> Self {
        Self {
            inner: CloseoutPolicy::FullFlatten,
        }
    }

    #[staticmethod]
    #[pyo3(signature = (target, non_monotone_grid_steps = 0))]
    fn pro_rata_portfolio(target: PyCloseoutTarget, non_monotone_grid_steps: u32) -> Self {
        Self {
            inner: CloseoutPolicy::ProRataPortfolio {
                target: target.into(),
                non_monotone_grid_steps,
            },
        }
    }

    #[staticmethod]
    fn start_dutch_auction(auction_id: u64, reserve_price_ticks: u128, duration_ns: u64) -> Self {
        Self {
            inner: CloseoutPolicy::StartDutchAuction {
                auction_id,
                reserve_price_ticks,
                duration_ns,
            },
        }
    }

    #[staticmethod]
    fn transfer_to_backstop(backstop_pool_id: u64) -> Self {
        Self {
            inner: CloseoutPolicy::TransferToBackstop { backstop_pool_id },
        }
    }

    #[getter]
    fn kind(&self) -> PyCloseoutPolicyKind {
        match self.inner {
            CloseoutPolicy::SteppedBookSweep { .. } => PyCloseoutPolicyKind::SteppedBookSweep,
            CloseoutPolicy::FullFlatten => PyCloseoutPolicyKind::FullFlatten,
            CloseoutPolicy::ProRataPortfolio { .. } => PyCloseoutPolicyKind::ProRataPortfolio,
            CloseoutPolicy::StartDutchAuction { .. } => PyCloseoutPolicyKind::StartDutchAuction,
            CloseoutPolicy::TransferToBackstop { .. } => PyCloseoutPolicyKind::TransferToBackstop,
        }
    }

    #[getter]
    fn ordering(&self) -> Option<PyCloseoutOrdering> {
        match self.inner {
            CloseoutPolicy::SteppedBookSweep { ordering, .. } => Some(ordering.into()),
            _ => None,
        }
    }

    #[getter]
    fn target(&self) -> Option<PyCloseoutTarget> {
        match self.inner {
            CloseoutPolicy::SteppedBookSweep { target, .. }
            | CloseoutPolicy::ProRataPortfolio { target, .. } => Some(target.into()),
            CloseoutPolicy::FullFlatten => Some(PyCloseoutTarget::Flat),
            _ => None,
        }
    }

    #[getter]
    fn non_monotone_grid_steps(&self) -> Option<u32> {
        match self.inner {
            CloseoutPolicy::ProRataPortfolio {
                non_monotone_grid_steps,
                ..
            } => Some(non_monotone_grid_steps),
            _ => None,
        }
    }

    #[getter]
    fn auction_id(&self) -> Option<u64> {
        match self.inner {
            CloseoutPolicy::StartDutchAuction { auction_id, .. } => Some(auction_id),
            _ => None,
        }
    }

    #[getter]
    fn reserve_price_ticks(&self) -> Option<u128> {
        match self.inner {
            CloseoutPolicy::StartDutchAuction {
                reserve_price_ticks,
                ..
            } => Some(reserve_price_ticks),
            _ => None,
        }
    }

    #[getter]
    fn duration_ns(&self) -> Option<u64> {
        match self.inner {
            CloseoutPolicy::StartDutchAuction { duration_ns, .. } => Some(duration_ns),
            _ => None,
        }
    }

    #[getter]
    fn backstop_pool_id(&self) -> Option<u64> {
        match self.inner {
            CloseoutPolicy::TransferToBackstop { backstop_pool_id } => Some(backstop_pool_id),
            _ => None,
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Configuration for Stage-2 collateral waterfall and Stage-3 closeout planning.
#[pyclass(
    name = "CloseoutConfig",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyCloseoutConfig {
    pub inner: CloseoutConfig,
}

#[pymethods]
impl PyCloseoutConfig {
    #[new]
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (
        policy,
        reference_mode = PyReferencePriceMode::Index,
        max_slippage_num = 50,
        max_slippage_den = 10_000,
        max_levels = 32,
        taker_fee_num = 0,
        taker_fee_den = 10_000,
        max_search_evals = 64,
        allow_non_monotone_fallback = false,
        tif = PyCloseTimeInForce::Ioc,
    ))]
    fn new(
        policy: &PyCloseoutPolicy,
        reference_mode: PyReferencePriceMode,
        max_slippage_num: u128,
        max_slippage_den: u128,
        max_levels: usize,
        taker_fee_num: i128,
        taker_fee_den: i128,
        max_search_evals: u32,
        allow_non_monotone_fallback: bool,
        tif: PyCloseTimeInForce,
    ) -> Self {
        Self {
            inner: CloseoutConfig {
                policy: policy.inner,
                reference_mode: reference_mode.into(),
                max_slippage_num,
                max_slippage_den,
                max_levels,
                taker_fee_num,
                taker_fee_den,
                max_search_evals,
                allow_non_monotone_fallback,
                tif: tif.into(),
            },
        }
    }

    #[getter]
    fn policy(&self) -> PyCloseoutPolicy {
        PyCloseoutPolicy {
            inner: self.inner.policy,
        }
    }
    #[getter]
    fn reference_mode(&self) -> PyReferencePriceMode {
        self.inner.reference_mode.into()
    }
    #[getter]
    fn max_slippage_num(&self) -> u128 {
        self.inner.max_slippage_num
    }
    #[getter]
    fn max_slippage_den(&self) -> u128 {
        self.inner.max_slippage_den
    }
    #[getter]
    fn max_levels(&self) -> usize {
        self.inner.max_levels
    }
    #[getter]
    fn taker_fee_num(&self) -> i128 {
        self.inner.taker_fee_num
    }
    #[getter]
    fn taker_fee_den(&self) -> i128 {
        self.inner.taker_fee_den
    }
    #[getter]
    fn max_search_evals(&self) -> u32 {
        self.inner.max_search_evals
    }
    #[getter]
    fn allow_non_monotone_fallback(&self) -> bool {
        self.inner.allow_non_monotone_fallback
    }
    #[getter]
    fn tif(&self) -> PyCloseTimeInForce {
        self.inner.tif.into()
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Output summary, preconditions, and emitted intents returned by `plan_closeout`.
#[pyclass(
    name = "CloseoutPlan",
    module = "liquidation_rs._liquidation_rs",
    frozen
)]
#[derive(Debug)]
pub struct PyCloseoutPlan {
    inner: CloseoutPlan,
    intents: Vec<Py<PyAny>>,
}

#[pymethods]
impl PyCloseoutPlan {
    #[getter]
    fn header(&self) -> PyPlanHeader {
        PyPlanHeader {
            inner: self.inner.header,
        }
    }
    #[getter]
    fn outcome(&self) -> PyCloseoutOutcome {
        self.inner.outcome.into()
    }
    #[getter]
    fn intents_count(&self) -> usize {
        self.inner.intents_count
    }
    #[getter]
    fn projected_cash(&self) -> i128 {
        self.inner.projected_cash
    }
    #[getter]
    fn projected_collateral(&self) -> i128 {
        self.inner.projected_collateral
    }
    #[getter]
    fn projected_deficit(&self) -> i128 {
        self.inner.projected_deficit
    }
    #[getter]
    fn projected_remaining_positions(&self) -> usize {
        self.inner.projected_remaining_positions
    }
    #[getter]
    fn evals_used(&self) -> u32 {
        self.inner.evals_used
    }
    #[getter]
    fn intents(&self, py: Python<'_>) -> Vec<Py<PyAny>> {
        self.intents.iter().map(|obj| obj.clone_ref(py)).collect()
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

const MAX_SCRATCH_CAPACITY: usize = 1 << 22;
const MAX_SCRATCH_BYTES: usize = 1 << 30;

fn checked_vec_bytes(cap: usize, elem_bytes: usize, label: &str) -> PyResult<usize> {
    let bytes = cap.checked_mul(elem_bytes).ok_or_else(|| {
        PyErr::new::<InvalidParametersError, _>(format!("{label} byte capacity overflow"))
    })?;
    if bytes > isize::MAX as usize {
        return Err(PyErr::new::<InvalidParametersError, _>(format!(
            "{label} exceeds addressable memory"
        )));
    }
    Ok(bytes)
}

fn validate_scratch_capacities(
    positions_cap: usize,
    intents_cap: usize,
    accounts_cap: usize,
) -> PyResult<()> {
    if positions_cap > MAX_SCRATCH_CAPACITY {
        return Err(PyErr::new::<InvalidParametersError, _>(format!(
            "positions_cap ({positions_cap}) exceeds maximum allowed capacity ({MAX_SCRATCH_CAPACITY})"
        )));
    }
    if intents_cap > MAX_SCRATCH_CAPACITY {
        return Err(PyErr::new::<InvalidParametersError, _>(format!(
            "intents_cap ({intents_cap}) exceeds maximum allowed capacity ({MAX_SCRATCH_CAPACITY})"
        )));
    }
    if accounts_cap > MAX_SCRATCH_CAPACITY {
        return Err(PyErr::new::<InvalidParametersError, _>(format!(
            "accounts_cap ({accounts_cap}) exceeds maximum allowed capacity ({MAX_SCRATCH_CAPACITY})"
        )));
    }

    let pro_rata_levels_cap = positions_cap.checked_mul(4).ok_or_else(|| {
        PyErr::new::<InvalidParametersError, _>(
            "positions_cap derived pro_rata_levels_buf capacity overflow",
        )
    })?;

    // Validate derived buffer byte sizes for all `LiquidationScratch::with_capacity` allocations.
    let mut total_bytes: usize = 0;
    let terms = [
        checked_vec_bytes(
            positions_cap,
            core::mem::size_of::<PositionSnapshot>(),
            "positions_cap (positions_buf)",
        )?,
        checked_vec_bytes(
            positions_cap,
            core::mem::size_of::<RankedCloseCandidate>(),
            "positions_cap (ranked_buf)",
        )?,
        checked_vec_bytes(
            positions_cap,
            core::mem::size_of::<i64>(),
            "positions_cap (saved_qty_buf)",
        )?,
        checked_vec_bytes(
            pro_rata_levels_cap,
            core::mem::size_of::<LiquidityLevel>(),
            "positions_cap (pro_rata_levels_buf)",
        )?,
        // Conservative upper bound for internal `pro_rata_legs_buf`, `pro_rata_contexts_buf`,
        // and `depth_cursors_buf` (`<= 256` bytes per position slot).
        checked_vec_bytes(positions_cap, 256, "positions_cap (internal buffers)")?,
        checked_vec_bytes(
            intents_cap,
            core::mem::size_of::<LiquidationIntent>(),
            "intents_cap (intents_buf)",
        )?,
        checked_vec_bytes(
            accounts_cap,
            core::mem::size_of::<u64>(),
            "accounts_cap (due_accounts_buf)",
        )?,
        checked_vec_bytes(
            accounts_cap,
            core::mem::size_of::<usize>(),
            "accounts_cap (adl_order_buf)",
        )?,
        checked_vec_bytes(
            accounts_cap,
            core::mem::size_of::<AdlRankingKey>(),
            "accounts_cap (adl_keys_buf)",
        )?,
        // Conservative upper bound for internal `adl_candidates` and `adl_matches_buf`.
        checked_vec_bytes(accounts_cap, 384, "accounts_cap (internal ADL buffers)")?,
    ];

    for term in terms {
        total_bytes = total_bytes.checked_add(term).ok_or_else(|| {
            PyErr::new::<InvalidParametersError, _>("total scratch capacity byte overflow")
        })?;
    }
    if total_bytes > MAX_SCRATCH_BYTES {
        return Err(PyErr::new::<InvalidParametersError, _>(format!(
            "total scratch allocation ({total_bytes} bytes) exceeds maximum ({MAX_SCRATCH_BYTES} bytes)"
        )));
    }
    Ok(())
}

/// Reusable scratch workspace across batch, closeout, and ADL planning calls.
#[pyclass(name = "LiquidationScratch", module = "liquidation_rs._liquidation_rs")]
#[derive(Debug, Clone)]
pub struct PyLiquidationScratch {
    pub inner: LiquidationScratch,
}

#[pymethods]
impl PyLiquidationScratch {
    #[new]
    fn new() -> Self {
        Self {
            inner: LiquidationScratch::default(),
        }
    }

    #[staticmethod]
    fn with_capacity(
        positions_cap: usize,
        intents_cap: usize,
        accounts_cap: usize,
    ) -> PyResult<Self> {
        validate_scratch_capacities(positions_cap, intents_cap, accounts_cap)?;
        Ok(Self {
            inner: LiquidationScratch::with_capacity(positions_cap, intents_cap, accounts_cap),
        })
    }

    fn clear(&mut self) {
        self.inner.clear();
    }

    #[getter]
    fn intents_count(&self) -> usize {
        self.inner.intents_buf.len()
    }

    fn intents(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        intents_to_py_list(py, &self.inner.intents_buf)
    }

    fn due_accounts(&self) -> Vec<u64> {
        self.inner.due_accounts_buf.clone()
    }

    fn pro_rata_levels_len(&self) -> usize {
        self.inner.pro_rata_levels_len()
    }

    fn pro_rata_levels_capacity(&self) -> usize {
        self.inner.pro_rata_levels_capacity()
    }
}

/// Parameterized ADL allocation and cash-flow computation policy.
#[pyclass(
    name = "AdlPolicy",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyAdlPolicy {
    pub inner: AdlPolicy,
}

#[pymethods]
impl PyAdlPolicy {
    #[staticmethod]
    fn adr0014(py: Python<'_>, max_shift_num: i128, max_shift_den: i128) -> PyResult<Self> {
        if max_shift_den <= 0 || max_shift_num < 0 || max_shift_num >= max_shift_den {
            return Err(liquidation_err_to_py(
                py,
                LiquidationError::InvalidParameters("Adr0014 requires 0 <= max_shift < 1"),
            ));
        }
        Ok(Self {
            inner: AdlPolicy::Adr0014 {
                max_shift_num,
                max_shift_den,
            },
        })
    }

    #[staticmethod]
    #[pyo3(signature = (max_shift_num, max_shift_den, leftover_policy = PyLeftoverQuantaPolicy::RemainUncovered))]
    fn generic_pro_rata(
        py: Python<'_>,
        max_shift_num: i128,
        max_shift_den: i128,
        leftover_policy: PyLeftoverQuantaPolicy,
    ) -> PyResult<Self> {
        if max_shift_den <= 0 || max_shift_num < 0 {
            return Err(liquidation_err_to_py(
                py,
                LiquidationError::InvalidParameters(
                    "GenericProRata max_shift must be non-negative with positive denominator",
                ),
            ));
        }
        Ok(Self {
            inner: AdlPolicy::GenericProRata {
                max_shift_num,
                max_shift_den,
                leftover_policy: leftover_policy.into(),
            },
        })
    }

    #[getter]
    fn is_adr0014(&self) -> bool {
        matches!(self.inner, AdlPolicy::Adr0014 { .. })
    }

    #[getter]
    fn is_generic_pro_rata(&self) -> bool {
        matches!(self.inner, AdlPolicy::GenericProRata { .. })
    }

    #[getter]
    fn max_shift_num(&self) -> i128 {
        match self.inner {
            AdlPolicy::Adr0014 { max_shift_num, .. }
            | AdlPolicy::GenericProRata { max_shift_num, .. } => max_shift_num,
        }
    }

    #[getter]
    fn max_shift_den(&self) -> i128 {
        match self.inner {
            AdlPolicy::Adr0014 { max_shift_den, .. }
            | AdlPolicy::GenericProRata { max_shift_den, .. } => max_shift_den,
        }
    }

    #[getter]
    fn leftover_policy(&self) -> Option<PyLeftoverQuantaPolicy> {
        match self.inner {
            AdlPolicy::Adr0014 { .. } => None,
            AdlPolicy::GenericProRata {
                leftover_policy, ..
            } => Some(leftover_policy.into()),
        }
    }

    fn __repr__(&self) -> String {
        match self.inner {
            AdlPolicy::Adr0014 {
                max_shift_num,
                max_shift_den,
            } => format!("AdlPolicy.adr0014({max_shift_num}, {max_shift_den})"),
            AdlPolicy::GenericProRata {
                max_shift_num,
                max_shift_den,
                leftover_policy,
            } => format!(
                "AdlPolicy.generic_pro_rata({max_shift_num}, {max_shift_den}, {leftover_policy:?})"
            ),
        }
    }
}

/// Exact Xynthex ADR 0014 ADL ranking rule.
#[pyclass(
    name = "Adr0014Ranking",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyAdr0014Ranking;

#[pymethods]
impl PyAdr0014Ranking {
    #[new]
    fn new() -> Self {
        Self
    }

    fn __repr__(&self) -> &'static str {
        "Adr0014Ranking()"
    }
}

/// Opposite-side counterparty candidate snapshotted at ADL start.
#[pyclass(
    name = "CounterpartyCandidate",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyCounterpartyCandidate {
    pub inner: CounterpartyCandidate,
}

#[pymethods]
impl PyCounterpartyCandidate {
    #[new]
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (
        account_id,
        position_lots,
        mark_value_quanta,
        basis_quanta,
        upnl_quanta,
        collateral_quanta,
        equity_quanta = 0,
        margin_quanta = 0,
        in_liquidation = false,
        shortfall_x_quanta = 0,
    ))]
    fn new(
        account_id: u64,
        position_lots: i64,
        mark_value_quanta: i128,
        basis_quanta: i128,
        upnl_quanta: i128,
        collateral_quanta: i128,
        equity_quanta: i128,
        margin_quanta: i128,
        in_liquidation: bool,
        shortfall_x_quanta: i128,
    ) -> Self {
        Self {
            inner: CounterpartyCandidate {
                account_id,
                position_lots,
                mark_value_quanta,
                basis_quanta,
                upnl_quanta,
                collateral_quanta,
                equity_quanta,
                margin_quanta,
                in_liquidation,
                shortfall_x_quanta,
            },
        }
    }

    #[getter]
    fn account_id(&self) -> u64 {
        self.inner.account_id
    }
    #[getter]
    fn position_lots(&self) -> i64 {
        self.inner.position_lots
    }
    #[getter]
    fn mark_value_quanta(&self) -> i128 {
        self.inner.mark_value_quanta
    }
    #[getter]
    fn basis_quanta(&self) -> i128 {
        self.inner.basis_quanta
    }
    #[getter]
    fn upnl_quanta(&self) -> i128 {
        self.inner.upnl_quanta
    }
    #[getter]
    fn collateral_quanta(&self) -> i128 {
        self.inner.collateral_quanta
    }
    #[getter]
    fn equity_quanta(&self) -> i128 {
        self.inner.equity_quanta
    }
    #[getter]
    fn margin_quanta(&self) -> i128 {
        self.inner.margin_quanta
    }
    #[getter]
    fn in_liquidation(&self) -> bool {
        self.inner.in_liquidation
    }
    #[getter]
    fn shortfall_x_quanta(&self) -> i128 {
        self.inner.shortfall_x_quanta
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Per-instrument ADL input bundle supplied for the bankrupt account.
#[pyclass(
    name = "AdlInstrumentInput",
    module = "liquidation_rs._liquidation_rs",
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyAdlInstrumentInput {
    pub instrument_id: u64,
    pub bankrupt_qty_lots: i64,
    pub mark_price_ticks: u128,
    pub lot_size: u64,
    pub contract_num: i128,
    pub contract_den: i128,
    pub is_option: bool,
    pub candidates: Vec<CounterpartyCandidate>,
}

#[pymethods]
impl PyAdlInstrumentInput {
    #[new]
    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (
        instrument_id,
        bankrupt_qty_lots,
        mark_price_ticks,
        lot_size,
        contract_num,
        contract_den,
        is_option = false,
        candidates = Vec::new(),
    ))]
    fn new(
        instrument_id: u64,
        bankrupt_qty_lots: i64,
        mark_price_ticks: u128,
        lot_size: u64,
        contract_num: i128,
        contract_den: i128,
        is_option: bool,
        candidates: Vec<PyCounterpartyCandidate>,
    ) -> Self {
        Self {
            instrument_id,
            bankrupt_qty_lots,
            mark_price_ticks,
            lot_size,
            contract_num,
            contract_den,
            is_option,
            candidates: candidates.into_iter().map(|c| c.inner).collect(),
        }
    }

    #[getter]
    fn instrument_id(&self) -> u64 {
        self.instrument_id
    }
    #[getter]
    fn bankrupt_qty_lots(&self) -> i64 {
        self.bankrupt_qty_lots
    }
    #[getter]
    fn mark_price_ticks(&self) -> u128 {
        self.mark_price_ticks
    }
    #[getter]
    fn lot_size(&self) -> u64 {
        self.lot_size
    }
    #[getter]
    fn contract_num(&self) -> i128 {
        self.contract_num
    }
    #[getter]
    fn contract_den(&self) -> i128 {
        self.contract_den
    }
    #[getter]
    fn is_option(&self) -> bool {
        self.is_option
    }
    #[getter]
    fn candidates(&self) -> Vec<PyCounterpartyCandidate> {
        self.candidates
            .iter()
            .copied()
            .map(|inner| PyCounterpartyCandidate { inner })
            .collect()
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        if let Ok(o) = other.extract::<PyRef<'_, Self>>() {
            *self == *o
        } else {
            false
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "AdlInstrumentInput(instrument_id={}, bankrupt_qty_lots={}, mark_price_ticks={}, candidates={})",
            self.instrument_id,
            self.bankrupt_qty_lots,
            self.mark_price_ticks,
            self.candidates.len()
        )
    }
}

/// Accounting & reconciliation metrics emitted alongside ADL intents.
#[pyclass(
    name = "AdlRecord",
    module = "liquidation_rs._liquidation_rs",
    eq,
    hash,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyAdlRecord {
    pub inner: AdlRecord,
}

#[pymethods]
impl PyAdlRecord {
    #[getter]
    fn y_requested(&self) -> i128 {
        self.inner.y_requested
    }
    #[getter]
    fn y_s(&self) -> i128 {
        self.inner.y_s
    }
    #[getter]
    fn y_prime(&self) -> i128 {
        self.inner.y_prime
    }
    #[getter]
    fn n_all(&self) -> i128 {
        self.inner.n_all
    }
    #[getter]
    fn n_shifted(&self) -> i128 {
        self.inner.n_shifted
    }
    #[getter]
    fn theoretical_unallocated(&self) -> i128 {
        self.inner.theoretical_unallocated
    }
    #[getter]
    fn expected_confirmed_residual(&self) -> i128 {
        self.inner.expected_confirmed_residual
    }
    /// Total shift recorded as assigned.
    ///
    /// Under `Adr0014` it is the sum of the counterparty-side shifts of the flows not closed at mark and
    /// does NOT include `ccp_top_up`. Under `GenericProRata` it is the sum of the flow shifts plus
    /// `ccp_top_up`, which only `LeftoverQuantaPolicy.CcpAbsorbs` can make non-zero.
    ///
    /// Do not add `ccp_top_up` to it: under `GenericProRata` that counts the top-up twice. The amount
    /// covered, CCP top-up included, is `y_requested - remaining_uncovered` under every policy.
    #[getter]
    fn actual_assigned(&self) -> i128 {
        self.inner.actual_assigned
    }
    /// Part of `y_requested` left uncovered after the flows and after `ccp_top_up`.
    ///
    /// Always equal to `expected_confirmed_residual`. Under `Adr0014` it derives from the bankrupt-side
    /// cash and can differ from `y_requested - actual_assigned`. Under `GenericProRata` it is
    /// `y_requested - actual_assigned`. Do not subtract `ccp_top_up` from it.
    #[getter]
    fn remaining_uncovered(&self) -> i128 {
        self.inner.remaining_uncovered
    }
    #[getter]
    fn ccp_rounding_residual(&self) -> i128 {
        self.inner.ccp_rounding_residual
    }
    /// Amount of the emitted `CcpAdlTopUp` intent (`0` when none is emitted).
    ///
    /// Under `Adr0014` it is paid only when `y_prime == y_requested` and is not included in
    /// `actual_assigned`. Under `GenericProRata` it is non-zero only with
    /// `LeftoverQuantaPolicy.CcpAbsorbs`, also when `y_prime < y_requested`, and is already included in
    /// `actual_assigned`.
    #[getter]
    fn ccp_top_up(&self) -> i128 {
        self.inner.ccp_top_up
    }
    #[getter]
    fn max_shift_clamped(&self) -> Option<bool> {
        self.inner.max_shift_clamped
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

/// Confirmed-ledger ADL execution plan returned by `plan_adl`.
#[pyclass(name = "AdlPlan", module = "liquidation_rs._liquidation_rs", frozen)]
#[derive(Debug)]
pub struct PyAdlPlan {
    inner: AdlPlan,
    intents: Vec<Py<PyAny>>,
}

#[pymethods]
impl PyAdlPlan {
    #[getter]
    fn header(&self) -> PyPlanHeader {
        PyPlanHeader {
            inner: self.inner.header,
        }
    }
    #[getter]
    fn record(&self) -> PyAdlRecord {
        PyAdlRecord {
            inner: self.inner.record,
        }
    }
    #[getter]
    fn intents_count(&self) -> usize {
        self.inner.intents_count
    }
    #[getter]
    fn intents(&self, py: Python<'_>) -> Vec<Py<PyAny>> {
        self.intents.iter().map(|obj| obj.clone_ref(py)).collect()
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyfunction]
#[pyo3(name = "assess_health", signature = (snapshot, previous = None))]
fn py_assess_health(
    snapshot: &PyAccountSnapshot,
    previous: Option<PyAccountHealth>,
) -> PyAccountHealth {
    assess_health(&snapshot.inner, previous.map(Into::into)).into()
}

#[pyfunction]
#[pyo3(name = "compute_insurance_draw")]
fn py_compute_insurance_draw(shortfall: i128, available_fund: i128) -> PyInsuranceDraw {
    PyInsuranceDraw {
        inner: compute_insurance_draw(shortfall, available_fund),
    }
}

#[pyfunction]
#[pyo3(name = "position_digest")]
fn py_position_digest(positions: Vec<PyPositionSnapshot>) -> u64 {
    let rust_pos: Vec<PositionSnapshot> = positions.into_iter().map(|p| p.inner).collect();
    position_digest(&rust_pos)
}

#[pyfunction]
#[pyo3(name = "mul_div_i128", signature = (a, b, d, mode = PyRoundingMode::Floor))]
fn py_mul_div_i128(
    py: Python<'_>,
    a: i128,
    b: i128,
    d: i128,
    mode: PyRoundingMode,
) -> PyResult<i128> {
    mul_div_i128(a, b, d, mode.into()).map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "linear_liquidation_price")]
fn py_linear_liquidation_price(
    py: Python<'_>,
    params: &PyLinearPositionParams,
) -> PyResult<PyLiquidationPriceResult> {
    linear_liquidation_price(&params.inner)
        .map(Into::into)
        .map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "linear_bankruptcy_price")]
fn py_linear_bankruptcy_price(
    py: Python<'_>,
    params: &PyLinearPositionParams,
) -> PyResult<PyLiquidationPriceResult> {
    linear_bankruptcy_price(&params.inner)
        .map(Into::into)
        .map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "linear_liquidation_price_cross")]
fn py_linear_liquidation_price_cross(
    py: Python<'_>,
    params: &PyLinearPositionParams,
    available_cross_buffer: i128,
) -> PyResult<PyLiquidationPriceResult> {
    linear_liquidation_price_cross(params.inner, available_cross_buffer)
        .map(Into::into)
        .map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "linear_liquidation_price_cross_ceteris_paribus")]
fn py_linear_liquidation_price_cross_ceteris_paribus(
    py: Python<'_>,
    params: &PyLinearPositionParams,
    account_collateral: i128,
    other_positions_mm: i128,
) -> PyResult<PyLiquidationPriceResult> {
    linear_liquidation_price_cross_ceteris_paribus(
        params.inner,
        account_collateral,
        other_positions_mm,
    )
    .map(Into::into)
    .map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "inverse_liquidation_price")]
fn py_inverse_liquidation_price(
    py: Python<'_>,
    params: &PyInversePositionParams,
) -> PyResult<PyLiquidationPriceResult> {
    inverse_liquidation_price(&params.inner)
        .map(Into::into)
        .map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "inverse_bankruptcy_price")]
fn py_inverse_bankruptcy_price(
    py: Python<'_>,
    params: &PyInversePositionParams,
) -> PyResult<PyLiquidationPriceResult> {
    inverse_bankruptcy_price(&params.inner)
        .map(Into::into)
        .map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "option_liquidation_price")]
fn py_option_liquidation_price(
    py: Python<'_>,
    model: &PyPerPositionLinearModel,
    snapshot: &PyAccountSnapshot,
    positions: Vec<PyPositionSnapshot>,
    params: &PyOptionLiqParams,
    is_underwater_at_index: Py<PyAny>,
) -> PyResult<PyLiquidationPriceResult> {
    let rust_pos: Vec<PositionSnapshot> = positions.into_iter().map(|p| p.inner).collect();
    let mut py_callback_err: Option<PyErr> = None;
    let res = option_liquidation_price(
        &model.inner,
        &snapshot.inner,
        &rust_pos,
        &params.inner,
        |idx| {
            let call_res = is_underwater_at_index.call1(py, (idx,));
            match call_res {
                Ok(val) => match val.extract::<bool>(py) {
                    Ok(b) => Ok(b),
                    Err(e) => {
                        let msg = e.to_string();
                        py_callback_err = Some(e);
                        Err(LiquidationError::MarginModel(msg))
                    }
                },
                Err(e) => {
                    let msg = e.to_string();
                    py_callback_err = Some(e);
                    Err(LiquidationError::MarginModel(msg))
                }
            }
        },
    );
    if let Some(err) = py_callback_err {
        return Err(err);
    }
    res.map(Into::into)
        .map_err(|e| liquidation_err_to_py(py, e))
}

#[pyfunction]
#[pyo3(name = "plan_batch", signature = (due_accounts, start_intent_id = 1, scratch = None))]
fn py_plan_batch(
    py: Python<'_>,
    due_accounts: Vec<u64>,
    start_intent_id: u64,
    scratch: Option<&Bound<'_, PyLiquidationScratch>>,
) -> PyResult<(Vec<u64>, Vec<Py<PyAny>>)> {
    let mut local_scratch;
    let mut borrow_guard;
    let scratch_ref: &mut LiquidationScratch = match scratch {
        Some(bound) => {
            borrow_guard = bound.borrow_mut();
            &mut borrow_guard.inner
        }
        None => {
            local_scratch = LiquidationScratch::default();
            &mut local_scratch
        }
    };
    let ordered = plan_batch_with_scratch(&due_accounts, start_intent_id, scratch_ref)
        .map_err(|e| liquidation_err_to_py(py, e))?;
    let due_out = ordered.to_vec();
    let intents_out = intents_to_py_list(py, &scratch_ref.intents_buf)?;
    Ok((due_out, intents_out))
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(
    name = "plan_collateral_waterfall",
    signature = (
        account_id,
        priorities,
        book,
        initial_mm_shortfall,
        initial_cash_shortfall,
        max_levels,
        taker_fee_num,
        taker_fee_den,
        next_intent_id = 1,
    )
)]
fn py_plan_collateral_waterfall(
    py: Python<'_>,
    account_id: u64,
    priorities: Vec<PyCollateralPriority>,
    book: &Bound<'_, PyAny>,
    initial_mm_shortfall: i128,
    initial_cash_shortfall: i128,
    max_levels: usize,
    taker_fee_num: i128,
    taker_fee_den: i128,
    next_intent_id: u64,
) -> PyResult<(PyWaterfallSummary, u64, Vec<Py<PyAny>>)> {
    let rust_priorities: Vec<CollateralPriority> =
        priorities.into_iter().map(|p| p.inner).collect();
    let rust_book = extract_book(book)?;
    let mut next_id = next_intent_id;
    let mut intents_buf = Vec::new();
    let summary = plan_collateral_waterfall(
        account_id,
        &rust_priorities,
        &rust_book,
        initial_mm_shortfall,
        initial_cash_shortfall,
        max_levels,
        taker_fee_num,
        taker_fee_den,
        &mut next_id,
        &mut intents_buf,
    )
    .map_err(|e| liquidation_err_to_py(py, e))?;
    let py_intents = intents_to_py_list(py, &intents_buf)?;
    Ok((PyWaterfallSummary { inner: summary }, next_id, py_intents))
}

#[allow(clippy::too_many_arguments)]
fn run_plan_closeout_common(
    py: Python<'_>,
    plan_id: u64,
    account_id: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    snapshot: &PyAccountSnapshot,
    previous_health: Option<PyAccountHealth>,
    phase: Option<PyLiquidationPhase>,
    positions: Vec<PyPositionSnapshot>,
    collateral_priorities: Vec<PyCollateralPriority>,
    config: &PyCloseoutConfig,
    model: &PyPerPositionLinearModel,
    book: &Bound<'_, PyAny>,
    scratch: Option<&Bound<'_, PyLiquidationScratch>>,
) -> PyResult<PyCloseoutPlan> {
    let rust_pos: Vec<PositionSnapshot> = positions.into_iter().map(|p| p.inner).collect();
    let rust_priorities: Vec<CollateralPriority> =
        collateral_priorities.into_iter().map(|p| p.inner).collect();
    let rust_book = extract_book(book)?;

    let mut local_scratch;
    let mut borrow_guard;
    let scratch_ref: &mut LiquidationScratch = match scratch {
        Some(bound) => {
            borrow_guard = bound.borrow_mut();
            &mut borrow_guard.inner
        }
        None => {
            local_scratch = LiquidationScratch::default();
            &mut local_scratch
        }
    };

    let plan = match phase {
        Some(ph) => plan_closeout_for_phase_with_scratch(
            plan_id,
            account_id,
            confirmed_seq,
            open_orders_count,
            &snapshot.inner,
            previous_health.map(Into::into),
            ph.inner,
            &rust_pos,
            &rust_priorities,
            &config.inner,
            &model.inner,
            &rust_book,
            scratch_ref,
        ),
        None => plan_closeout_with_scratch(
            plan_id,
            account_id,
            confirmed_seq,
            open_orders_count,
            &snapshot.inner,
            previous_health.map(Into::into),
            &rust_pos,
            &rust_priorities,
            &config.inner,
            &model.inner,
            &rust_book,
            scratch_ref,
        ),
    }
    .map_err(|e| liquidation_err_to_py(py, e))?;

    let py_intents = intents_to_py_list(py, &scratch_ref.intents_buf)?;
    Ok(PyCloseoutPlan {
        inner: plan,
        intents: py_intents,
    })
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(
    name = "plan_closeout",
    signature = (
        plan_id,
        account_id,
        confirmed_seq,
        open_orders_count,
        snapshot,
        previous_health,
        positions,
        collateral_priorities,
        config,
        model,
        book,
        scratch = None,
    )
)]
fn py_plan_closeout(
    py: Python<'_>,
    plan_id: u64,
    account_id: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    snapshot: &PyAccountSnapshot,
    previous_health: Option<PyAccountHealth>,
    positions: Vec<PyPositionSnapshot>,
    collateral_priorities: Vec<PyCollateralPriority>,
    config: &PyCloseoutConfig,
    model: &PyPerPositionLinearModel,
    book: &Bound<'_, PyAny>,
    scratch: Option<&Bound<'_, PyLiquidationScratch>>,
) -> PyResult<PyCloseoutPlan> {
    run_plan_closeout_common(
        py,
        plan_id,
        account_id,
        confirmed_seq,
        open_orders_count,
        snapshot,
        previous_health,
        None,
        positions,
        collateral_priorities,
        config,
        model,
        book,
        scratch,
    )
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(
    name = "plan_closeout_for_phase",
    signature = (
        plan_id,
        account_id,
        confirmed_seq,
        open_orders_count,
        snapshot,
        previous_health,
        phase,
        positions,
        collateral_priorities,
        config,
        model,
        book,
        scratch = None,
    )
)]
fn py_plan_closeout_for_phase(
    py: Python<'_>,
    plan_id: u64,
    account_id: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    snapshot: &PyAccountSnapshot,
    previous_health: Option<PyAccountHealth>,
    phase: PyLiquidationPhase,
    positions: Vec<PyPositionSnapshot>,
    collateral_priorities: Vec<PyCollateralPriority>,
    config: &PyCloseoutConfig,
    model: &PyPerPositionLinearModel,
    book: &Bound<'_, PyAny>,
    scratch: Option<&Bound<'_, PyLiquidationScratch>>,
) -> PyResult<PyCloseoutPlan> {
    run_plan_closeout_common(
        py,
        plan_id,
        account_id,
        confirmed_seq,
        open_orders_count,
        snapshot,
        previous_health,
        Some(phase),
        positions,
        collateral_priorities,
        config,
        model,
        book,
        scratch,
    )
}

#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(
    name = "plan_adl",
    signature = (
        plan_id,
        bankrupt_account,
        confirmed_seq,
        open_orders_count,
        positions_for_digest,
        y_requested,
        instruments,
        policy,
        ranking = None,
        scratch = None,
    )
)]
fn py_plan_adl(
    py: Python<'_>,
    plan_id: u64,
    bankrupt_account: u64,
    confirmed_seq: u64,
    open_orders_count: u32,
    positions_for_digest: Vec<PyPositionSnapshot>,
    y_requested: i128,
    instruments: Vec<PyAdlInstrumentInput>,
    policy: &PyAdlPolicy,
    ranking: Option<&PyAdr0014Ranking>,
    scratch: Option<&Bound<'_, PyLiquidationScratch>>,
) -> PyResult<PyAdlPlan> {
    let rust_pos: Vec<PositionSnapshot> =
        positions_for_digest.into_iter().map(|p| p.inner).collect();
    let rust_instruments: Vec<AdlInstrumentInput<'_>> = instruments
        .iter()
        .map(|instr| AdlInstrumentInput {
            instrument_id: instr.instrument_id,
            bankrupt_qty_lots: instr.bankrupt_qty_lots,
            mark_price_ticks: instr.mark_price_ticks,
            lot_size: instr.lot_size,
            contract_num: instr.contract_num,
            contract_den: instr.contract_den,
            is_option: instr.is_option,
            candidates: &instr.candidates,
        })
        .collect();
    let _ = ranking;
    let rust_ranking = Adr0014Ranking;

    let mut local_scratch;
    let mut borrow_guard;
    let scratch_ref: &mut LiquidationScratch = match scratch {
        Some(bound) => {
            borrow_guard = bound.borrow_mut();
            &mut borrow_guard.inner
        }
        None => {
            local_scratch = LiquidationScratch::default();
            &mut local_scratch
        }
    };

    let plan = plan_adl_with_scratch(
        plan_id,
        bankrupt_account,
        confirmed_seq,
        open_orders_count,
        &rust_pos,
        y_requested,
        &rust_instruments,
        policy.inner,
        &rust_ranking,
        scratch_ref,
    )
    .map_err(|e| liquidation_err_to_py(py, e))?;

    let py_intents = intents_to_py_list(py, &scratch_ref.intents_buf)?;
    Ok(PyAdlPlan {
        inner: plan,
        intents: py_intents,
    })
}

/// Registers all `liquidation-core` classes and functions on the Python module.
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    // Enums
    m.add_class::<PyAccountHealth>()?;
    m.add_class::<PyMarginMode>()?;
    m.add_class::<PyCloseoutTarget>()?;
    m.add_class::<PyCloseoutOrdering>()?;
    m.add_class::<PyDeficitResolution>()?;
    m.add_class::<PyReferencePriceMode>()?;
    m.add_class::<PyCloseTimeInForce>()?;
    m.add_class::<PyAuctionCancelReason>()?;
    m.add_class::<PyInsuranceInflowSource>()?;
    m.add_class::<PyXynthexOutcome>()?;
    m.add_class::<PyCloseoutOutcome>()?;
    m.add_class::<PyCloseOutcome>()?;
    m.add_class::<PyLeftoverQuantaPolicy>()?;
    m.add_class::<PyRoundingMode>()?;
    m.add_class::<PyLiquidationPhaseKind>()?;
    m.add_class::<PyCloseoutPolicyKind>()?;
    m.add_class::<PyLiquidationPriceStatus>()?;

    // Structs & complex classes
    m.add_class::<PyAccountSnapshot>()?;
    m.add_class::<PyPositionSnapshot>()?;
    m.add_class::<PyInsuranceDraw>()?;
    m.add_class::<PyLiquidationPhase>()?;
    m.add_class::<PyMarginCallConfig>()?;
    m.add_class::<PyLiquidationStateTracker>()?;
    m.add_class::<PyLinearPositionParams>()?;
    m.add_class::<PyInversePositionParams>()?;
    m.add_class::<PyOptionLiqParams>()?;
    m.add_class::<PyLiquidationPriceResult>()?;
    m.add_class::<PyLiquidityLevel>()?;
    m.add_class::<PyBookLiquidity>()?;
    m.add_class::<PyLinearInstrumentRates>()?;
    m.add_class::<PyPerPositionLinearModel>()?;
    m.add_class::<PyPlanHeader>()?;
    m.add_class::<PyCollateralPriority>()?;
    m.add_class::<PyWaterfallSummary>()?;
    m.add_class::<PyCloseoutPolicy>()?;
    m.add_class::<PyCloseoutConfig>()?;
    m.add_class::<PyCloseoutPlan>()?;
    m.add_class::<PyLiquidationScratch>()?;
    m.add_class::<PyAdlPolicy>()?;
    m.add_class::<PyAdr0014Ranking>()?;
    m.add_class::<PyCounterpartyCandidate>()?;
    m.add_class::<PyAdlInstrumentInput>()?;
    m.add_class::<PyAdlRecord>()?;
    m.add_class::<PyAdlPlan>()?;

    // Functions
    m.add_function(wrap_pyfunction!(py_assess_health, m)?)?;
    m.add_function(wrap_pyfunction!(py_compute_insurance_draw, m)?)?;
    m.add_function(wrap_pyfunction!(py_position_digest, m)?)?;
    m.add_function(wrap_pyfunction!(py_mul_div_i128, m)?)?;
    m.add_function(wrap_pyfunction!(py_linear_liquidation_price, m)?)?;
    m.add_function(wrap_pyfunction!(py_linear_bankruptcy_price, m)?)?;
    m.add_function(wrap_pyfunction!(py_linear_liquidation_price_cross, m)?)?;
    m.add_function(wrap_pyfunction!(
        py_linear_liquidation_price_cross_ceteris_paribus,
        m
    )?)?;
    m.add_function(wrap_pyfunction!(py_inverse_liquidation_price, m)?)?;
    m.add_function(wrap_pyfunction!(py_inverse_bankruptcy_price, m)?)?;
    m.add_function(wrap_pyfunction!(py_option_liquidation_price, m)?)?;
    m.add_function(wrap_pyfunction!(py_plan_batch, m)?)?;
    m.add_function(wrap_pyfunction!(py_plan_collateral_waterfall, m)?)?;
    m.add_function(wrap_pyfunction!(py_plan_closeout, m)?)?;
    m.add_function(wrap_pyfunction!(py_plan_closeout_for_phase, m)?)?;
    m.add_function(wrap_pyfunction!(py_plan_adl, m)?)?;

    Ok(())
}
