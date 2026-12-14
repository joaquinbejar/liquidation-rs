//! Frozen `LiquidationIntent` base class and 15 structural-matchable subclasses.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use liquidation_core::types::LiquidationIntent;
use pyo3::prelude::*;
use pyo3::types::PyTuple;

use crate::core::{PyAuctionCancelReason, PyCloseTimeInForce, PyInsuranceInflowSource};

/// Discriminator enum matching the 15 `LiquidationIntent` variants.
#[pyclass(
    name = "IntentKind",
    module = "liquidation_rs._liquidation_rs",
    eq,
    eq_int,
    hash,
    frozen,
    from_py_object
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PyIntentKind {
    CancelRestingOrders = 0,
    SubmitSpotCollateralSale = 1,
    SubmitCloseOrder = 2,
    StartAuction = 3,
    SettleAuction = 4,
    CancelAuction = 5,
    TransferToBackstop = 6,
    SetInsuranceEarmark = 7,
    ReleaseInsuranceEarmark = 8,
    DrawInsurance = 9,
    CreditInsurance = 10,
    ExecuteAdlClose = 11,
    CcpAdlTopUp = 12,
    ApplySocializedHaircut = 13,
    CcpSocializedResidual = 14,
}

#[pymethods]
impl PyIntentKind {
    fn __repr__(&self) -> &'static str {
        match self {
            Self::CancelRestingOrders => "IntentKind.CancelRestingOrders",
            Self::SubmitSpotCollateralSale => "IntentKind.SubmitSpotCollateralSale",
            Self::SubmitCloseOrder => "IntentKind.SubmitCloseOrder",
            Self::StartAuction => "IntentKind.StartAuction",
            Self::SettleAuction => "IntentKind.SettleAuction",
            Self::CancelAuction => "IntentKind.CancelAuction",
            Self::TransferToBackstop => "IntentKind.TransferToBackstop",
            Self::SetInsuranceEarmark => "IntentKind.SetInsuranceEarmark",
            Self::ReleaseInsuranceEarmark => "IntentKind.ReleaseInsuranceEarmark",
            Self::DrawInsurance => "IntentKind.DrawInsurance",
            Self::CreditInsurance => "IntentKind.CreditInsurance",
            Self::ExecuteAdlClose => "IntentKind.ExecuteAdlClose",
            Self::CcpAdlTopUp => "IntentKind.CcpAdlTopUp",
            Self::ApplySocializedHaircut => "IntentKind.ApplySocializedHaircut",
            Self::CcpSocializedResidual => "IntentKind.CcpSocializedResidual",
        }
    }

    fn __str__(&self) -> &'static str {
        match self {
            Self::CancelRestingOrders => "CancelRestingOrders",
            Self::SubmitSpotCollateralSale => "SubmitSpotCollateralSale",
            Self::SubmitCloseOrder => "SubmitCloseOrder",
            Self::StartAuction => "StartAuction",
            Self::SettleAuction => "SettleAuction",
            Self::CancelAuction => "CancelAuction",
            Self::TransferToBackstop => "TransferToBackstop",
            Self::SetInsuranceEarmark => "SetInsuranceEarmark",
            Self::ReleaseInsuranceEarmark => "ReleaseInsuranceEarmark",
            Self::DrawInsurance => "DrawInsurance",
            Self::CreditInsurance => "CreditInsurance",
            Self::ExecuteAdlClose => "ExecuteAdlClose",
            Self::CcpAdlTopUp => "CcpAdlTopUp",
            Self::ApplySocializedHaircut => "ApplySocializedHaircut",
            Self::CcpSocializedResidual => "CcpSocializedResidual",
        }
    }
}

/// Frozen base class shared by all 15 `LiquidationIntent` subclasses.
#[pyclass(
    name = "LiquidationIntent",
    module = "liquidation_rs._liquidation_rs",
    subclass,
    frozen
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PyLiquidationIntent {
    #[pyo3(get)]
    pub kind: PyIntentKind,
    #[pyo3(get)]
    pub intent_id: u64,
}

fn hash_intent<T: Hash>(kind: PyIntentKind, intent_id: u64, inner: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    kind.hash(&mut hasher);
    intent_id.hash(&mut hasher);
    inner.hash(&mut hasher);
    hasher.finish()
}

macro_rules! define_intent_subclass {
    (
        $struct_name:ident,
        $py_name:literal,
        $kind_variant:ident,
        [ $( ($field:ident : $ftype:ty, $field_str:literal) ),+ $(,)? ]
    ) => {
        #[pyclass(
            name = $py_name,
            module = "liquidation_rs._liquidation_rs",
            extends = PyLiquidationIntent,
            frozen
        )]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub struct $struct_name {
            $(
                #[pyo3(get)]
                pub $field: $ftype,
            )+
        }

        #[pymethods]
        impl $struct_name {
            #[new]
            #[allow(clippy::too_many_arguments)]
            fn new(intent_id: u64, $( $field: $ftype ),+) -> PyClassInitializer<Self> {
                PyClassInitializer::from(PyLiquidationIntent {
                    kind: PyIntentKind::$kind_variant,
                    intent_id,
                })
                .add_subclass(Self { $( $field ),+ })
            }

            #[classattr]
            #[pyo3(name = "__match_args__")]
            fn match_args(py: Python<'_>) -> PyResult<Py<PyTuple>> {
                Ok(PyTuple::new(py, ["intent_id", $( $field_str ),+])?.unbind())
            }

            fn __eq__(slf: PyRef<'_, Self>, other: &Bound<'_, PyAny>) -> bool {
                if let Ok(other_ref) = other.extract::<PyRef<'_, Self>>() {
                    slf.as_super().intent_id == other_ref.as_super().intent_id
                        && *slf == *other_ref
                } else {
                    false
                }
            }

            fn __hash__(slf: PyRef<'_, Self>) -> u64 {
                hash_intent(slf.as_super().kind, slf.as_super().intent_id, &*slf)
            }

            fn __repr__(slf: PyRef<'_, Self>) -> String {
                let mut parts = vec![format!("intent_id={}", slf.as_super().intent_id)];
                $(
                    parts.push(format!("{}={:?}", $field_str, slf.$field));
                )+
                format!("{}({})", $py_name, parts.join(", "))
            }
        }
    };
}

define_intent_subclass!(
    PyCancelRestingOrders,
    "CancelRestingOrders",
    CancelRestingOrders,
    [(account: u64, "account")]
);

define_intent_subclass!(
    PySubmitSpotCollateralSale,
    "SubmitSpotCollateralSale",
    SubmitSpotCollateralSale,
    [
        (account: u64, "account"),
        (asset: u64, "asset"),
        (qty_lots: u64, "qty_lots"),
        (limit_ticks: u128, "limit_ticks"),
    ]
);

define_intent_subclass!(
    PySubmitCloseOrder,
    "SubmitCloseOrder",
    SubmitCloseOrder,
    [
        (account: u64, "account"),
        (instrument_id: u64, "instrument_id"),
        (is_sell: bool, "is_sell"),
        (qty_lots: u64, "qty_lots"),
        (limit_ticks: u128, "limit_ticks"),
        (tif: PyCloseTimeInForce, "tif"),
        (reduce_only: bool, "reduce_only"),
    ]
);

define_intent_subclass!(
    PyStartAuction,
    "StartAuction",
    StartAuction,
    [
        (account: u64, "account"),
        (auction_id: u64, "auction_id"),
        (reserve_price_ticks: u128, "reserve_price_ticks"),
        (duration_ns: u64, "duration_ns"),
    ]
);

define_intent_subclass!(
    PySettleAuction,
    "SettleAuction",
    SettleAuction,
    [
        (account: u64, "account"),
        (auction_id: u64, "auction_id"),
        (bidder_account: u64, "bidder_account"),
        (clearing_price_ticks: u128, "clearing_price_ticks"),
    ]
);

define_intent_subclass!(
    PyCancelAuction,
    "CancelAuction",
    CancelAuction,
    [
        (account: u64, "account"),
        (auction_id: u64, "auction_id"),
        (reason: PyAuctionCancelReason, "reason"),
    ]
);

define_intent_subclass!(
    PyTransferToBackstop,
    "TransferToBackstop",
    TransferToBackstop,
    [
        (account: u64, "account"),
        (backstop_pool_id: u64, "backstop_pool_id"),
    ]
);

define_intent_subclass!(
    PySetInsuranceEarmark,
    "SetInsuranceEarmark",
    SetInsuranceEarmark,
    [(account: u64, "account"), (amount: i128, "amount")]
);

define_intent_subclass!(
    PyReleaseInsuranceEarmark,
    "ReleaseInsuranceEarmark",
    ReleaseInsuranceEarmark,
    [(account: u64, "account")]
);

define_intent_subclass!(
    PyDrawInsurance,
    "DrawInsurance",
    DrawInsurance,
    [(account: u64, "account"), (amount: i128, "amount")]
);

define_intent_subclass!(
    PyCreditInsurance,
    "CreditInsurance",
    CreditInsurance,
    [
        (account: u64, "account"),
        (amount: i128, "amount"),
        (source: PyInsuranceInflowSource, "source"),
    ]
);

define_intent_subclass!(
    PyExecuteAdlClose,
    "ExecuteAdlClose",
    ExecuteAdlClose,
    [
        (bankrupt_account: u64, "bankrupt_account"),
        (counterparty: u64, "counterparty"),
        (instrument_id: u64, "instrument_id"),
        (qty_lots: u64, "qty_lots"),
        (bankrupt_cash_quanta: i128, "bankrupt_cash_quanta"),
        (counterparty_cash_quanta: i128, "counterparty_cash_quanta"),
        (at_mark: bool, "at_mark"),
    ]
);

define_intent_subclass!(
    PyCcpAdlTopUp,
    "CcpAdlTopUp",
    CcpAdlTopUp,
    [
        (bankrupt_account: u64, "bankrupt_account"),
        (amount: i128, "amount"),
    ]
);

define_intent_subclass!(
    PyApplySocializedHaircut,
    "ApplySocializedHaircut",
    ApplySocializedHaircut,
    [
        (account: u64, "account"),
        (amount: i128, "amount"),
        (ccp_residual: i128, "ccp_residual"),
    ]
);

define_intent_subclass!(
    PyCcpSocializedResidual,
    "CcpSocializedResidual",
    CcpSocializedResidual,
    [(amount: i128, "amount")]
);

fn wrap_sub<T>(py: Python<'_>, kind: PyIntentKind, intent_id: u64, sub: T) -> PyResult<Py<PyAny>>
where
    T: pyo3::PyClass<BaseType = PyLiquidationIntent>,
{
    let init = PyClassInitializer::from(PyLiquidationIntent { kind, intent_id }).add_subclass(sub);
    Ok(Py::new(py, init)?.into_any())
}

/// Converts a core `LiquidationIntent` into its corresponding frozen Python subclass instance.
pub fn intent_to_py(py: Python<'_>, intent: LiquidationIntent) -> PyResult<Py<PyAny>> {
    match intent {
        LiquidationIntent::CancelRestingOrders { intent_id, account } => wrap_sub(
            py,
            PyIntentKind::CancelRestingOrders,
            intent_id,
            PyCancelRestingOrders { account },
        ),
        LiquidationIntent::SubmitSpotCollateralSale {
            intent_id,
            account,
            asset,
            qty_lots,
            limit_ticks,
        } => wrap_sub(
            py,
            PyIntentKind::SubmitSpotCollateralSale,
            intent_id,
            PySubmitSpotCollateralSale {
                account,
                asset,
                qty_lots,
                limit_ticks,
            },
        ),
        LiquidationIntent::SubmitCloseOrder {
            intent_id,
            account,
            instrument_id,
            is_sell,
            qty_lots,
            limit_ticks,
            tif,
            reduce_only,
        } => wrap_sub(
            py,
            PyIntentKind::SubmitCloseOrder,
            intent_id,
            PySubmitCloseOrder {
                account,
                instrument_id,
                is_sell,
                qty_lots,
                limit_ticks,
                tif: tif.into(),
                reduce_only,
            },
        ),
        LiquidationIntent::StartAuction {
            intent_id,
            account,
            auction_id,
            reserve_price_ticks,
            duration_ns,
        } => wrap_sub(
            py,
            PyIntentKind::StartAuction,
            intent_id,
            PyStartAuction {
                account,
                auction_id,
                reserve_price_ticks,
                duration_ns,
            },
        ),
        LiquidationIntent::SettleAuction {
            intent_id,
            account,
            auction_id,
            bidder_account,
            clearing_price_ticks,
        } => wrap_sub(
            py,
            PyIntentKind::SettleAuction,
            intent_id,
            PySettleAuction {
                account,
                auction_id,
                bidder_account,
                clearing_price_ticks,
            },
        ),
        LiquidationIntent::CancelAuction {
            intent_id,
            account,
            auction_id,
            reason,
        } => wrap_sub(
            py,
            PyIntentKind::CancelAuction,
            intent_id,
            PyCancelAuction {
                account,
                auction_id,
                reason: reason.into(),
            },
        ),
        LiquidationIntent::TransferToBackstop {
            intent_id,
            account,
            backstop_pool_id,
        } => wrap_sub(
            py,
            PyIntentKind::TransferToBackstop,
            intent_id,
            PyTransferToBackstop {
                account,
                backstop_pool_id,
            },
        ),
        LiquidationIntent::SetInsuranceEarmark {
            intent_id,
            account,
            amount,
        } => wrap_sub(
            py,
            PyIntentKind::SetInsuranceEarmark,
            intent_id,
            PySetInsuranceEarmark { account, amount },
        ),
        LiquidationIntent::ReleaseInsuranceEarmark { intent_id, account } => wrap_sub(
            py,
            PyIntentKind::ReleaseInsuranceEarmark,
            intent_id,
            PyReleaseInsuranceEarmark { account },
        ),
        LiquidationIntent::DrawInsurance {
            intent_id,
            account,
            amount,
        } => wrap_sub(
            py,
            PyIntentKind::DrawInsurance,
            intent_id,
            PyDrawInsurance { account, amount },
        ),
        LiquidationIntent::CreditInsurance {
            intent_id,
            account,
            amount,
            source,
        } => wrap_sub(
            py,
            PyIntentKind::CreditInsurance,
            intent_id,
            PyCreditInsurance {
                account,
                amount,
                source: source.into(),
            },
        ),
        LiquidationIntent::ExecuteAdlClose {
            intent_id,
            bankrupt_account,
            counterparty,
            instrument_id,
            qty_lots,
            bankrupt_cash_quanta,
            counterparty_cash_quanta,
            at_mark,
        } => wrap_sub(
            py,
            PyIntentKind::ExecuteAdlClose,
            intent_id,
            PyExecuteAdlClose {
                bankrupt_account,
                counterparty,
                instrument_id,
                qty_lots,
                bankrupt_cash_quanta,
                counterparty_cash_quanta,
                at_mark,
            },
        ),
        LiquidationIntent::CcpAdlTopUp {
            intent_id,
            bankrupt_account,
            amount,
        } => wrap_sub(
            py,
            PyIntentKind::CcpAdlTopUp,
            intent_id,
            PyCcpAdlTopUp {
                bankrupt_account,
                amount,
            },
        ),
        LiquidationIntent::ApplySocializedHaircut {
            intent_id,
            account,
            amount,
            ccp_residual,
        } => wrap_sub(
            py,
            PyIntentKind::ApplySocializedHaircut,
            intent_id,
            PyApplySocializedHaircut {
                account,
                amount,
                ccp_residual,
            },
        ),
        LiquidationIntent::CcpSocializedResidual { intent_id, amount } => wrap_sub(
            py,
            PyIntentKind::CcpSocializedResidual,
            intent_id,
            PyCcpSocializedResidual { amount },
        ),
    }
}

/// Converts a slice of `LiquidationIntent` into a Python `list` of subclass instances.
pub fn intents_to_py_list(
    py: Python<'_>,
    intents: &[LiquidationIntent],
) -> PyResult<Vec<Py<PyAny>>> {
    intents
        .iter()
        .map(|&intent| intent_to_py(py, intent))
        .collect()
}

/// Registers `IntentKind`, `LiquidationIntent`, and all 15 subclasses on the Python module.
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyIntentKind>()?;
    m.add_class::<PyLiquidationIntent>()?;
    m.add_class::<PyCancelRestingOrders>()?;
    m.add_class::<PySubmitSpotCollateralSale>()?;
    m.add_class::<PySubmitCloseOrder>()?;
    m.add_class::<PyStartAuction>()?;
    m.add_class::<PySettleAuction>()?;
    m.add_class::<PyCancelAuction>()?;
    m.add_class::<PyTransferToBackstop>()?;
    m.add_class::<PySetInsuranceEarmark>()?;
    m.add_class::<PyReleaseInsuranceEarmark>()?;
    m.add_class::<PyDrawInsurance>()?;
    m.add_class::<PyCreditInsurance>()?;
    m.add_class::<PyExecuteAdlClose>()?;
    m.add_class::<PyCcpAdlTopUp>()?;
    m.add_class::<PyApplySocializedHaircut>()?;
    m.add_class::<PyCcpSocializedResidual>()?;
    Ok(())
}
