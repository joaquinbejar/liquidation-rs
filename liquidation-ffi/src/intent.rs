//! Closed 15-variant flat `liq_intent_t` (152 bytes, 8-byte aligned) and exhaustive converters.

use liquidation_core::types::LiquidationIntent;

#[cfg(test)]
use crate::error::{FfiError, LIQ_STATUS_INVALID_ENUM};
#[cfg(test)]
use crate::guard::check_bool;
#[cfg(test)]
use crate::types::{
    auction_cancel_reason_from_c, close_tif_from_c, insurance_inflow_source_from_c,
};
use crate::types::{
    auction_cancel_reason_to_c, close_tif_to_c, insurance_inflow_source_to_c, liq_i128_t,
    liq_u128_t,
};

/// Flag bit indicating `liq_intent_t.account` is populated (`1u << 0`).
///
/// Unset for `LIQ_INTENT_CCP_SOCIALIZED_RESIDUAL` (distinguishing it from account `0`).
pub const LIQ_INTENT_FLAG_HAS_ACCOUNT: u32 = 1u32 << 0;

/// Closed 15-variant [`LiquidationIntent`] kind discriminant (`1..=15`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum liq_intent_kind_t {
    /// Phase-1 mass cancel of all resting orders for `account`.
    LIQ_INTENT_CANCEL_RESTING_ORDERS = 1,
    /// Stage-2 non-credited collateral sale.
    LIQ_INTENT_SUBMIT_SPOT_COLLATERAL_SALE = 2,
    /// Stage-3 forced derivative/position closeout order.
    LIQ_INTENT_SUBMIT_CLOSE_ORDER = 3,
    /// Stage-3 Dutch auction launch.
    LIQ_INTENT_START_AUCTION = 4,
    /// Complete an accepted Dutch auction.
    LIQ_INTENT_SETTLE_AUCTION = 5,
    /// Abort or expire an unfilled Dutch auction.
    LIQ_INTENT_CANCEL_AUCTION = 6,
    /// Hand a distressed portfolio to a protocol backstop pool.
    LIQ_INTENT_TRANSFER_TO_BACKSTOP = 7,
    /// Reserve part of the free insurance fund balance for `account`.
    LIQ_INTENT_SET_INSURANCE_EARMARK = 8,
    /// Release `account`'s insurance earmark upon draw or recovery.
    LIQ_INTENT_RELEASE_INSURANCE_EARMARK = 9,
    /// Debit insurance fund and credit `account`.
    LIQ_INTENT_DRAW_INSURANCE = 10,
    /// Optional penalty/residual insurance inflow.
    LIQ_INTENT_CREDIT_INSURANCE = 11,
    /// Atomic CCP-settled auto-deleveraging (ADL) closeout leg.
    LIQ_INTENT_EXECUTE_ADL_CLOSE = 12,
    /// Up to 1 quantum/position CCP rounding top-up: under `LIQ_ADL_POLICY_ADR0014` when ADL is fully
    /// allocated (`Y' == Y`), under `LIQ_ADL_POLICY_GENERIC_PRO_RATA` when `LIQ_LEFTOVER_CCP_ABSORBS`
    /// pays the leftover of `Y'`.
    LIQ_INTENT_CCP_ADL_TOP_UP = 13,
    /// Socialized loss debit applied to a profitable survivor account.
    LIQ_INTENT_APPLY_SOCIALIZED_HAIRCUT = 14,
    /// CCP-absorbed socialized-loss rounding residual (no `LIQ_INTENT_FLAG_HAS_ACCOUNT`).
    LIQ_INTENT_CCP_SOCIALIZED_RESIDUAL = 15,
}

/// Flat, fixed-size 152-byte C ABI representation of all 15 [`LiquidationIntent`] variants.
///
/// Unused and padding bytes are explicitly zeroed on every emit.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct liq_intent_t {
    /// Variant kind (`liq_intent_kind_t`, `1..=15`), offset 0.
    pub kind: u32,
    /// Flags bitmask (`LIQ_INTENT_FLAG_HAS_ACCOUNT`), offset 4.
    pub flags: u32,
    /// Deterministic per-plan intent id, offset 8.
    pub intent_id: u64,
    /// Target account (`account` or `bankrupt_account`) when `HAS_ACCOUNT` is set, offset 16.
    pub account: u64,
    /// Selected counterparty (`ExecuteAdlClose`), offset 24.
    pub counterparty: u64,
    /// Instrument identifier (`SubmitCloseOrder`, `ExecuteAdlClose`), offset 32.
    pub instrument_id: u64,
    /// Spot asset identifier (`SubmitSpotCollateralSale`), offset 40.
    pub asset: u64,
    /// Auction identifier (`StartAuction`, `SettleAuction`, `CancelAuction`), offset 48.
    pub auction_id: u64,
    /// Winning bidder account (`SettleAuction`), offset 56.
    pub bidder_account: u64,
    /// Backstop pool identifier (`TransferToBackstop`), offset 64.
    pub backstop_pool_id: u64,
    /// Quantity in whole lots (`SubmitSpotCollateralSale`, `SubmitCloseOrder`, `ExecuteAdlClose`), offset 72.
    pub qty_lots: u64,
    /// Duration in nanoseconds (`StartAuction`), offset 80.
    pub duration_ns: u64,
    /// Price in ticks (`limit_ticks` / `reserve_price_ticks` / `clearing_price_ticks`), offset 88.
    pub price_ticks: liq_u128_t,
    /// Signed primary quanta (`amount` / `bankrupt_cash_quanta`), offset 104.
    pub amount: liq_i128_t,
    /// Signed secondary quanta (`counterparty_cash_quanta` / `ccp_residual`), offset 120.
    pub amount2: liq_i128_t,
    /// Time-in-force (`liq_close_tif_t`, `SubmitCloseOrder`), offset 136.
    pub tif: u32,
    /// Auction cancellation reason (`liq_auction_cancel_reason_t`, `CancelAuction`), offset 140.
    pub cancel_reason: u32,
    /// Insurance inflow source (`liq_insurance_inflow_source_t`, `CreditInsurance`), offset 144.
    pub inflow_source: u32,
    /// `1` for sell close, `0` for buy close (`SubmitCloseOrder`), offset 148.
    pub is_sell: u8,
    /// `1` for reduce-only (`SubmitCloseOrder`), offset 149.
    pub reduce_only: u8,
    /// `1` if executed at mark (`ExecuteAdlClose`), offset 150.
    pub at_mark: u8,
    /// Explicit zero padding, offset 151.
    pub _pad: [u8; 1],
}

const _: () = {
    assert!(core::mem::size_of::<liq_intent_t>() == 152);
    assert!(core::mem::align_of::<liq_intent_t>() == 8);
    assert!(core::mem::offset_of!(liq_intent_t, price_ticks) == 88);
    assert!(core::mem::offset_of!(liq_intent_t, amount) == 104);
    assert!(core::mem::offset_of!(liq_intent_t, amount2) == 120);
    assert!(core::mem::offset_of!(liq_intent_t, tif) == 136);
};

impl liq_intent_t {
    /// Zeroed intent template.
    #[inline]
    #[must_use]
    pub const fn zeroed() -> Self {
        Self {
            kind: 0,
            flags: 0,
            intent_id: 0,
            account: 0,
            counterparty: 0,
            instrument_id: 0,
            asset: 0,
            auction_id: 0,
            bidder_account: 0,
            backstop_pool_id: 0,
            qty_lots: 0,
            duration_ns: 0,
            price_ticks: liq_u128_t { lo: 0, hi: 0 },
            amount: liq_i128_t { lo: 0, hi: 0 },
            amount2: liq_i128_t { lo: 0, hi: 0 },
            tif: 0,
            cancel_reason: 0,
            inflow_source: 0,
            is_sell: 0,
            reduce_only: 0,
            at_mark: 0,
            _pad: [0; 1],
        }
    }

    /// Converts a Rust [`LiquidationIntent`] into the flat 152-byte [`liq_intent_t`]
    /// with all unused and padding bytes explicitly zeroed.
    #[must_use]
    pub fn from_core(intent: &LiquidationIntent) -> Self {
        let mut out = Self::zeroed();
        match *intent {
            LiquidationIntent::CancelRestingOrders { intent_id, account } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_CANCEL_RESTING_ORDERS as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
            }
            LiquidationIntent::SubmitSpotCollateralSale {
                intent_id,
                account,
                asset,
                qty_lots,
                limit_ticks,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_SUBMIT_SPOT_COLLATERAL_SALE as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
                out.asset = asset;
                out.qty_lots = qty_lots;
                out.price_ticks = limit_ticks.into();
            }
            LiquidationIntent::SubmitCloseOrder {
                intent_id,
                account,
                instrument_id,
                is_sell,
                qty_lots,
                limit_ticks,
                tif,
                reduce_only,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_SUBMIT_CLOSE_ORDER as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
                out.instrument_id = instrument_id;
                out.is_sell = u8::from(is_sell);
                out.qty_lots = qty_lots;
                out.price_ticks = limit_ticks.into();
                out.tif = close_tif_to_c(tif);
                out.reduce_only = u8::from(reduce_only);
            }
            LiquidationIntent::StartAuction {
                intent_id,
                account,
                auction_id,
                reserve_price_ticks,
                duration_ns,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_START_AUCTION as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
                out.auction_id = auction_id;
                out.price_ticks = reserve_price_ticks.into();
                out.duration_ns = duration_ns;
            }
            LiquidationIntent::SettleAuction {
                intent_id,
                account,
                auction_id,
                bidder_account,
                clearing_price_ticks,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_SETTLE_AUCTION as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
                out.auction_id = auction_id;
                out.bidder_account = bidder_account;
                out.price_ticks = clearing_price_ticks.into();
            }
            LiquidationIntent::CancelAuction {
                intent_id,
                account,
                auction_id,
                reason,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_CANCEL_AUCTION as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
                out.auction_id = auction_id;
                out.cancel_reason = auction_cancel_reason_to_c(reason);
            }
            LiquidationIntent::TransferToBackstop {
                intent_id,
                account,
                backstop_pool_id,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_TRANSFER_TO_BACKSTOP as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
                out.backstop_pool_id = backstop_pool_id;
            }
            LiquidationIntent::SetInsuranceEarmark {
                intent_id,
                account,
                amount,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_SET_INSURANCE_EARMARK as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
                out.amount = amount.into();
            }
            LiquidationIntent::ReleaseInsuranceEarmark { intent_id, account } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_RELEASE_INSURANCE_EARMARK as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
            }
            LiquidationIntent::DrawInsurance {
                intent_id,
                account,
                amount,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_DRAW_INSURANCE as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
                out.amount = amount.into();
            }
            LiquidationIntent::CreditInsurance {
                intent_id,
                account,
                amount,
                source,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_CREDIT_INSURANCE as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
                out.amount = amount.into();
                out.inflow_source = insurance_inflow_source_to_c(source);
            }
            LiquidationIntent::ExecuteAdlClose {
                intent_id,
                bankrupt_account,
                counterparty,
                instrument_id,
                qty_lots,
                bankrupt_cash_quanta,
                counterparty_cash_quanta,
                at_mark,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_EXECUTE_ADL_CLOSE as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = bankrupt_account;
                out.counterparty = counterparty;
                out.instrument_id = instrument_id;
                out.qty_lots = qty_lots;
                out.amount = bankrupt_cash_quanta.into();
                out.amount2 = counterparty_cash_quanta.into();
                out.at_mark = u8::from(at_mark);
            }
            LiquidationIntent::CcpAdlTopUp {
                intent_id,
                bankrupt_account,
                amount,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_CCP_ADL_TOP_UP as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = bankrupt_account;
                out.amount = amount.into();
            }
            LiquidationIntent::ApplySocializedHaircut {
                intent_id,
                account,
                amount,
                ccp_residual,
            } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_APPLY_SOCIALIZED_HAIRCUT as u32;
                out.flags = LIQ_INTENT_FLAG_HAS_ACCOUNT;
                out.intent_id = intent_id;
                out.account = account;
                out.amount = amount.into();
                out.amount2 = ccp_residual.into();
            }
            LiquidationIntent::CcpSocializedResidual { intent_id, amount } => {
                out.kind = liq_intent_kind_t::LIQ_INTENT_CCP_SOCIALIZED_RESIDUAL as u32;
                out.flags = 0;
                out.intent_id = intent_id;
                out.amount = amount.into();
            }
        }
        out
    }

    /// Converts a flat [`liq_intent_t`] back into [`LiquidationIntent`], validating `kind`,
    /// `flags`, nested enum discriminants, and boolean bytes.
    #[cfg(test)]
    pub(crate) fn decode(&self) -> Result<LiquidationIntent, FfiError> {
        let has_account = (self.flags & LIQ_INTENT_FLAG_HAS_ACCOUNT) != 0;
        if (self.flags & !LIQ_INTENT_FLAG_HAS_ACCOUNT) != 0 {
            return Err(FfiError::simple(
                LIQ_STATUS_INVALID_ENUM,
                "unknown liq_intent_t flag bits",
            ));
        }
        let require_has_account = |expected: bool| -> Result<(), FfiError> {
            if has_account != expected {
                return Err(FfiError::simple(
                    LIQ_STATUS_INVALID_ENUM,
                    "LIQ_INTENT_FLAG_HAS_ACCOUNT mismatch for intent kind",
                ));
            }
            Ok(())
        };

        match self.kind {
            x if x == liq_intent_kind_t::LIQ_INTENT_CANCEL_RESTING_ORDERS as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::CancelRestingOrders {
                    intent_id: self.intent_id,
                    account: self.account,
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_SUBMIT_SPOT_COLLATERAL_SALE as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::SubmitSpotCollateralSale {
                    intent_id: self.intent_id,
                    account: self.account,
                    asset: self.asset,
                    qty_lots: self.qty_lots,
                    limit_ticks: self.price_ticks.into(),
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_SUBMIT_CLOSE_ORDER as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::SubmitCloseOrder {
                    intent_id: self.intent_id,
                    account: self.account,
                    instrument_id: self.instrument_id,
                    is_sell: check_bool(self.is_sell)?,
                    qty_lots: self.qty_lots,
                    limit_ticks: self.price_ticks.into(),
                    tif: close_tif_from_c(self.tif)?,
                    reduce_only: check_bool(self.reduce_only)?,
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_START_AUCTION as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::StartAuction {
                    intent_id: self.intent_id,
                    account: self.account,
                    auction_id: self.auction_id,
                    reserve_price_ticks: self.price_ticks.into(),
                    duration_ns: self.duration_ns,
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_SETTLE_AUCTION as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::SettleAuction {
                    intent_id: self.intent_id,
                    account: self.account,
                    auction_id: self.auction_id,
                    bidder_account: self.bidder_account,
                    clearing_price_ticks: self.price_ticks.into(),
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_CANCEL_AUCTION as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::CancelAuction {
                    intent_id: self.intent_id,
                    account: self.account,
                    auction_id: self.auction_id,
                    reason: auction_cancel_reason_from_c(self.cancel_reason)?,
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_TRANSFER_TO_BACKSTOP as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::TransferToBackstop {
                    intent_id: self.intent_id,
                    account: self.account,
                    backstop_pool_id: self.backstop_pool_id,
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_SET_INSURANCE_EARMARK as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::SetInsuranceEarmark {
                    intent_id: self.intent_id,
                    account: self.account,
                    amount: self.amount.into(),
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_RELEASE_INSURANCE_EARMARK as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::ReleaseInsuranceEarmark {
                    intent_id: self.intent_id,
                    account: self.account,
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_DRAW_INSURANCE as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::DrawInsurance {
                    intent_id: self.intent_id,
                    account: self.account,
                    amount: self.amount.into(),
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_CREDIT_INSURANCE as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::CreditInsurance {
                    intent_id: self.intent_id,
                    account: self.account,
                    amount: self.amount.into(),
                    source: insurance_inflow_source_from_c(self.inflow_source)?,
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_EXECUTE_ADL_CLOSE as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::ExecuteAdlClose {
                    intent_id: self.intent_id,
                    bankrupt_account: self.account,
                    counterparty: self.counterparty,
                    instrument_id: self.instrument_id,
                    qty_lots: self.qty_lots,
                    bankrupt_cash_quanta: self.amount.into(),
                    counterparty_cash_quanta: self.amount2.into(),
                    at_mark: check_bool(self.at_mark)?,
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_CCP_ADL_TOP_UP as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::CcpAdlTopUp {
                    intent_id: self.intent_id,
                    bankrupt_account: self.account,
                    amount: self.amount.into(),
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_APPLY_SOCIALIZED_HAIRCUT as u32 => {
                require_has_account(true)?;
                Ok(LiquidationIntent::ApplySocializedHaircut {
                    intent_id: self.intent_id,
                    account: self.account,
                    amount: self.amount.into(),
                    ccp_residual: self.amount2.into(),
                })
            }
            x if x == liq_intent_kind_t::LIQ_INTENT_CCP_SOCIALIZED_RESIDUAL as u32 => {
                require_has_account(false)?;
                Ok(LiquidationIntent::CcpSocializedResidual {
                    intent_id: self.intent_id,
                    amount: self.amount.into(),
                })
            }
            _ => Err(FfiError::simple(
                LIQ_STATUS_INVALID_ENUM,
                "invalid liq_intent_kind_t discriminant",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use liquidation_core::types::{AuctionCancelReason, CloseTimeInForce, InsuranceInflowSource};

    #[test]
    fn round_trip_all_15_intent_variants_and_zeroed_reserved_bytes() {
        let variants = [
            LiquidationIntent::CancelRestingOrders {
                intent_id: 1,
                account: 0,
            },
            LiquidationIntent::SubmitSpotCollateralSale {
                intent_id: 2,
                account: 42,
                asset: 77,
                qty_lots: 123,
                limit_ticks: u128::MAX - 5,
            },
            LiquidationIntent::SubmitCloseOrder {
                intent_id: 3,
                account: 99,
                instrument_id: 500,
                is_sell: true,
                qty_lots: 50,
                limit_ticks: 10_001,
                tif: CloseTimeInForce::Fok,
                reduce_only: true,
            },
            LiquidationIntent::StartAuction {
                intent_id: 4,
                account: 10,
                auction_id: 9001,
                reserve_price_ticks: 55_000,
                duration_ns: 60_000_000_000,
            },
            LiquidationIntent::SettleAuction {
                intent_id: 5,
                account: 10,
                auction_id: 9001,
                bidder_account: 777,
                clearing_price_ticks: 51_250,
            },
            LiquidationIntent::CancelAuction {
                intent_id: 6,
                account: 10,
                auction_id: 9001,
                reason: AuctionCancelReason::AccountRecovered,
            },
            LiquidationIntent::TransferToBackstop {
                intent_id: 7,
                account: 12,
                backstop_pool_id: 3,
            },
            LiquidationIntent::SetInsuranceEarmark {
                intent_id: 8,
                account: 13,
                amount: 999_999,
            },
            LiquidationIntent::ReleaseInsuranceEarmark {
                intent_id: 9,
                account: 13,
            },
            LiquidationIntent::DrawInsurance {
                intent_id: 10,
                account: 14,
                amount: 1_234_567,
            },
            LiquidationIntent::CreditInsurance {
                intent_id: 11,
                account: 15,
                amount: 42_000,
                source: InsuranceInflowSource::ExternalTopUp,
            },
            LiquidationIntent::ExecuteAdlClose {
                intent_id: 12,
                bankrupt_account: 20,
                counterparty: 21,
                instrument_id: 88,
                qty_lots: 9,
                bankrupt_cash_quanta: -123_456_789_012_345_678_901_i128,
                counterparty_cash_quanta: 123_456_789_012_345_678_901_i128,
                at_mark: true,
            },
            LiquidationIntent::CcpAdlTopUp {
                intent_id: 13,
                bankrupt_account: 20,
                amount: 1,
            },
            LiquidationIntent::ApplySocializedHaircut {
                intent_id: 14,
                account: 30,
                amount: 500,
                ccp_residual: 2,
            },
            LiquidationIntent::CcpSocializedResidual {
                intent_id: 15,
                amount: 7,
            },
        ];

        for (idx, expected) in variants.iter().enumerate() {
            let c_val = liq_intent_t::from_core(expected);
            assert_eq!(c_val.kind, (idx + 1) as u32);
            assert_eq!(c_val._pad, [0u8; 1]);
            if matches!(expected, LiquidationIntent::CcpSocializedResidual { .. }) {
                assert_eq!(c_val.flags & LIQ_INTENT_FLAG_HAS_ACCOUNT, 0);
                assert_eq!(c_val.account, 0);
            } else {
                assert_ne!(c_val.flags & LIQ_INTENT_FLAG_HAS_ACCOUNT, 0);
            }
            let back = c_val.decode().expect("round-trip decode should succeed");
            assert_eq!(back, *expected);
        }

        // Verify raw byte-level zeroing of unused fields & padding for CancelRestingOrders.
        let cancel_c = liq_intent_t::from_core(&variants[0]);
        // SAFETY: `liq_intent_t` is `#[repr(C)]` POD of 152 bytes with explicit padding.
        let bytes: [u8; 152] = unsafe { core::mem::transmute(cancel_c) };
        assert_eq!(&bytes[16..152], &[0u8; 136]);
    }
}
