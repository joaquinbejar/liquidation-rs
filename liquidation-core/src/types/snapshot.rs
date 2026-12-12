use super::LiquidationError;

/// Injected logical timestamp in nanoseconds (zero wall-clock access).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimestampNs(pub u64);

impl TimestampNs {
    /// Converts `millis` to nanoseconds, returning [`LiquidationError::ArithmeticOverflow`] on overflow.
    #[inline]
    pub const fn from_millis(millis: u64) -> Result<Self, LiquidationError> {
        match millis.checked_mul(1_000_000) {
            Some(ns) => Ok(Self(ns)),
            None => Err(LiquidationError::ArithmeticOverflow),
        }
    }
}

/// Account margining mode governing liquidation scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MarginMode {
    /// Margin and liquidation are isolated per position.
    Isolated,
    /// Collateral is shared across linear positions in the account.
    Cross,
    /// Risk-offset portfolio margin across correlated instruments.
    Portfolio,
}

/// Pure, stateless liquidation health state of an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AccountHealth {
    /// Account meets maintenance margin, has known marks, and non-negative cash and equity.
    Healthy,
    /// Collateral is below maintenance margin (or marks are unknown); only risk-reducing actions are permitted.
    ReduceOnly,
    /// Cash or equity is negative, or the account remains under maintenance after prior bankruptcy.
    Bankrupt,
}

/// Exact integer snapshot of an account's balances and margin requirements.
///
/// `v0.2.0` extends `v0.1.0` with [`AccountSnapshot::marks_known`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AccountSnapshot {
    /// Cash balance in quote quanta (signed; negative indicates debt).
    pub cash: i128,
    /// Total account equity in quote quanta.
    pub equity: i128,
    /// Collateral available for margin checks in quote quanta.
    pub collateral: i128,
    /// Total initial margin requirement in quote quanta.
    pub initial_margin: i128,
    /// Total maintenance margin requirement in quote quanta.
    pub maintenance_margin: i128,
    /// Whether all open position marks, equity, and collateral valuations are fresh/known.
    /// When `false`, [`crate::assess_health`] never returns [`AccountHealth::Healthy`].
    pub marks_known: bool,
}

impl AccountSnapshot {
    /// Constructs a snapshot with known/valid marks (`marks_known = true`).
    #[inline]
    #[must_use]
    pub const fn new(
        cash: i128,
        equity: i128,
        collateral: i128,
        initial_margin: i128,
        maintenance_margin: i128,
    ) -> Self {
        Self {
            cash,
            equity,
            collateral,
            initial_margin,
            maintenance_margin,
            marks_known: true,
        }
    }
}

/// Snapshot of a single open derivative/perpetual/option position for liquidation planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PositionSnapshot {
    /// Unique instrument identifier.
    pub instrument_id: u64,
    /// Signed net position in lots (`> 0` long, `< 0` short).
    pub quantity_lots: i64,
    /// Current mark price in integer ticks.
    pub mark_price_ticks: u128,
    /// Current index price in integer ticks.
    pub index_price_ticks: u128,
    /// Tick size of the instrument price grid (`>= 1`).
    pub tick_size: u128,
    /// Contract multiplier converting `lots * lot_size * price_ticks` to cash quanta per tick unit.
    ///
    /// Specifically, value change per lot for `delta_price_ticks` ticks is
    /// `delta_price_ticks * lot_size * contract_num / contract_den`.
    pub contract_num: i128,
    /// Contract value denominator (`>= 1`).
    pub contract_den: i128,
    /// Contract lot step (`>= 1`).
    pub lot_size: u64,
    /// Initial margin attributed to this position (used by additive/isolated modes).
    pub initial_margin: i128,
    /// Maintenance margin attributed to this position (used for [`super::CloseoutOrdering::LargestMaintenance`]).
    pub maintenance_margin: i128,
    /// Estimated cash released per closed lot at reference price (`CashFirst` ordering hint).
    pub estimated_cash_release_per_lot: i128,
    /// Unsigned delta notional magnitude in quote quanta (`HighestDeltaRisk` ordering hint).
    pub delta_notional: i128,
    /// Estimated slippage in basis points (`LowestSlippage` ordering hint).
    pub estimated_slippage_bps: u32,
}

/// Computes a deterministic 64-bit word-wise digest of open position identifiers and quantities for [`super::PlanHeader`].
#[must_use]
pub fn position_digest(positions: &[PositionSnapshot]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;

    let mut hash = OFFSET_BASIS;
    for pos in positions {
        hash = (hash.rotate_left(5) ^ pos.instrument_id).wrapping_mul(PRIME);
        hash ^= hash >> 32;
        hash = (hash.rotate_left(5) ^ (pos.quantity_lots as u64)).wrapping_mul(PRIME);
        hash ^= hash >> 32;
    }
    // Avalanche upper bits across the full 64-bit word.
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash
}
