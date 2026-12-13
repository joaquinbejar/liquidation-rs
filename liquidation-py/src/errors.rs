//! Python exception hierarchy and Rust-to-Python error translation.

use liquidation_analytics::AnalyticsError;
use liquidation_core::types::{LiquidationError, PlanPreconditionField};
use pyo3::create_exception;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;

create_exception!(
    liquidation_rs._liquidation_rs,
    LiquidationRsError,
    PyException,
    "Base exception for all liquidation-rs errors."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    DivisionByZeroError,
    LiquidationRsError,
    "Division by zero in exact integer or rational arithmetic."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    ArithmeticOverflowError,
    LiquidationRsError,
    "Checked integer arithmetic overflowed representable bounds."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    InvalidParametersError,
    LiquidationRsError,
    "Invalid configuration or input parameters."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    NonMonotonicTimestampError,
    LiquidationRsError,
    "Timestamp decreased strictly below previously observed monotonic timestamp."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    StalePlanError,
    LiquidationRsError,
    "Plan confirmed_seq precondition no longer matches confirmed ledger state."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    PlanPreconditionMismatchError,
    LiquidationRsError,
    "Confirmed-ledger plan precondition mismatch."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    MarginModelError,
    LiquidationRsError,
    "Failure returned by a MarginModel implementation."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    UnsupportedNonMonotoneError,
    LiquidationRsError,
    "Non-monotone predicate does not permit bisection or step budget exceeded."
);

create_exception!(
    liquidation_rs._liquidation_rs,
    AnalyticsErrorPy,
    LiquidationRsError,
    "Base exception for liquidation-analytics errors."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    InvalidImpactParamsError,
    AnalyticsErrorPy,
    "Invalid market impact parameters."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    InvalidHorizonError,
    AnalyticsErrorPy,
    "Invalid execution horizon or size."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    InvalidDepthInputError,
    AnalyticsErrorPy,
    "Invalid order book depth input."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    InvalidCascadeConfigError,
    AnalyticsErrorPy,
    "Invalid cascade simulation configuration."
);
create_exception!(
    liquidation_rs._liquidation_rs,
    NonFiniteResultError,
    AnalyticsErrorPy,
    "Intermediate or final analytics result was non-finite."
);

/// Closed enumeration of `PlanHeader` precondition fields checked by `PlanHeader.validate`.
#[pyclass(
    name = "PlanPreconditionField",
    module = "liquidation_rs._liquidation_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyPlanPreconditionField {
    /// Target account identifier (`PlanHeader.account_id`).
    AccountId = 0,
    /// Open resting order count (`PlanHeader.expected_open_orders`).
    OpenOrders = 1,
    /// Deterministic open-position digest (`PlanHeader.expected_position_digest`).
    PositionDigest = 2,
}

impl From<PlanPreconditionField> for PyPlanPreconditionField {
    #[inline]
    fn from(field: PlanPreconditionField) -> Self {
        match field {
            PlanPreconditionField::AccountId => Self::AccountId,
            PlanPreconditionField::OpenOrders => Self::OpenOrders,
            PlanPreconditionField::PositionDigest => Self::PositionDigest,
        }
    }
}

#[pymethods]
impl PyPlanPreconditionField {
    fn __repr__(&self) -> &'static str {
        match self {
            Self::AccountId => "PlanPreconditionField.AccountId",
            Self::OpenOrders => "PlanPreconditionField.OpenOrders",
            Self::PositionDigest => "PlanPreconditionField.PositionDigest",
        }
    }

    fn __str__(&self) -> &'static str {
        match self {
            Self::AccountId => "AccountId",
            Self::OpenOrders => "OpenOrders",
            Self::PositionDigest => "PositionDigest",
        }
    }
}

/// Converts a `LiquidationError` into the matching `LiquidationRsError` subclass.
pub fn liquidation_err_to_py(py: Python<'_>, err: LiquidationError) -> PyErr {
    let msg = err.to_string();
    match err {
        LiquidationError::DivisionByZero => PyErr::new::<DivisionByZeroError, _>(msg),
        LiquidationError::ArithmeticOverflow => PyErr::new::<ArithmeticOverflowError, _>(msg),
        LiquidationError::InvalidParameters(_) => PyErr::new::<InvalidParametersError, _>(msg),
        LiquidationError::NonMonotonicTimestamp {
            previous_ns,
            now_ns,
        } => {
            let py_err = PyErr::new::<NonMonotonicTimestampError, _>(msg);
            let exc = py_err.value(py);
            if let Err(e) = exc.setattr("previous_ns", previous_ns) {
                return e;
            }
            if let Err(e) = exc.setattr("now_ns", now_ns) {
                return e;
            }
            py_err
        }
        LiquidationError::StalePlan {
            expected_seq,
            actual_seq,
        } => {
            let py_err = PyErr::new::<StalePlanError, _>(msg);
            let exc = py_err.value(py);
            if let Err(e) = exc.setattr("expected_seq", expected_seq) {
                return e;
            }
            if let Err(e) = exc.setattr("actual_seq", actual_seq) {
                return e;
            }
            py_err
        }
        LiquidationError::PlanPreconditionMismatch {
            field,
            expected,
            actual,
        } => {
            let py_err = PyErr::new::<PlanPreconditionMismatchError, _>(msg);
            let exc = py_err.value(py);
            if let Err(e) = exc.setattr("field", PyPlanPreconditionField::from(field)) {
                return e;
            }
            if let Err(e) = exc.setattr("expected", expected) {
                return e;
            }
            if let Err(e) = exc.setattr("actual", actual) {
                return e;
            }
            py_err
        }
        LiquidationError::MarginModel(_) => PyErr::new::<MarginModelError, _>(msg),
        LiquidationError::UnsupportedNonMonotone => {
            PyErr::new::<UnsupportedNonMonotoneError, _>(msg)
        }
        _ => PyErr::new::<LiquidationRsError, _>(msg),
    }
}

/// Converts an `AnalyticsError` into the matching Python exception.
///
/// Crucially, `AnalyticsError::Core(inner)` unwraps `inner` and raises the exact
/// matching core exception subclass rather than a generic `AnalyticsError`.
pub fn analytics_err_to_py(py: Python<'_>, err: AnalyticsError) -> PyErr {
    let msg = err.to_string();
    match err {
        AnalyticsError::InvalidImpactParams(_) => PyErr::new::<InvalidImpactParamsError, _>(msg),
        AnalyticsError::InvalidHorizon(_) => PyErr::new::<InvalidHorizonError, _>(msg),
        AnalyticsError::InvalidDepthInput(_) => PyErr::new::<InvalidDepthInputError, _>(msg),
        AnalyticsError::InvalidCascadeConfig(_) => PyErr::new::<InvalidCascadeConfigError, _>(msg),
        AnalyticsError::NonFiniteResult(_) => PyErr::new::<NonFiniteResultError, _>(msg),
        AnalyticsError::Core(inner) => liquidation_err_to_py(py, inner),
    }
}

/// Internal test helper verifying `AnalyticsError::Core(inner)` unwrapping from Python.
#[pyfunction]
#[pyo3(signature = (kind))]
pub fn _test_raise_analytics_core(py: Python<'_>, kind: &str) -> PyResult<()> {
    let core_err = match kind {
        "division_by_zero" => LiquidationError::DivisionByZero,
        "arithmetic_overflow" => LiquidationError::ArithmeticOverflow,
        "invalid_parameters" => LiquidationError::InvalidParameters("synthetic core invalid"),
        "non_monotonic_timestamp" => LiquidationError::NonMonotonicTimestamp {
            previous_ns: 200,
            now_ns: 100,
        },
        "stale_plan" => LiquidationError::StalePlan {
            expected_seq: 10,
            actual_seq: 11,
        },
        "precondition_mismatch" => LiquidationError::PlanPreconditionMismatch {
            field: PlanPreconditionField::PositionDigest,
            expected: 111,
            actual: 222,
        },
        "margin_model" => LiquidationError::MarginModel("synthetic margin error".to_string()),
        "unsupported_non_monotone" => LiquidationError::UnsupportedNonMonotone,
        _ => {
            return Err(PyErr::new::<InvalidParametersError, _>(
                "unknown synthetic core error kind",
            ));
        }
    };
    Err(analytics_err_to_py(py, AnalyticsError::Core(core_err)))
}

/// Registers the full exception hierarchy and `PlanPreconditionField` on the Python module.
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add("LiquidationRsError", py.get_type::<LiquidationRsError>())?;
    m.add("DivisionByZeroError", py.get_type::<DivisionByZeroError>())?;
    m.add(
        "ArithmeticOverflowError",
        py.get_type::<ArithmeticOverflowError>(),
    )?;
    m.add(
        "InvalidParametersError",
        py.get_type::<InvalidParametersError>(),
    )?;
    m.add(
        "NonMonotonicTimestampError",
        py.get_type::<NonMonotonicTimestampError>(),
    )?;
    m.add("StalePlanError", py.get_type::<StalePlanError>())?;
    m.add(
        "PlanPreconditionMismatchError",
        py.get_type::<PlanPreconditionMismatchError>(),
    )?;
    m.add("MarginModelError", py.get_type::<MarginModelError>())?;
    m.add(
        "UnsupportedNonMonotoneError",
        py.get_type::<UnsupportedNonMonotoneError>(),
    )?;
    m.add("AnalyticsError", py.get_type::<AnalyticsErrorPy>())?;
    m.add(
        "InvalidImpactParamsError",
        py.get_type::<InvalidImpactParamsError>(),
    )?;
    m.add("InvalidHorizonError", py.get_type::<InvalidHorizonError>())?;
    m.add(
        "InvalidDepthInputError",
        py.get_type::<InvalidDepthInputError>(),
    )?;
    m.add(
        "InvalidCascadeConfigError",
        py.get_type::<InvalidCascadeConfigError>(),
    )?;
    m.add(
        "NonFiniteResultError",
        py.get_type::<NonFiniteResultError>(),
    )?;
    m.add_class::<PyPlanPreconditionField>()?;
    m.add_function(wrap_pyfunction!(_test_raise_analytics_core, m)?)?;
    Ok(())
}
