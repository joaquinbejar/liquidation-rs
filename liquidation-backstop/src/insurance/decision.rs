use liquidation_core::types::AccountHealth;

/// Venue policy controlling whether the insurance fund waits until positions close (`XynthexAdr0014`)
/// or draws immediately on any shortfall (`DrawFirst`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DefaultWaterfallPolicy {
    /// Exact Xynthex ADR 0014 §4 step 5 policy (default):
    /// - With open positions and `X <= free_insurance`: `OpenNoDraw` (neither drawn nor ADL).
    /// - With open positions and `X > free_insurance`: ADL for `Y = X - free_insurance`, earmark if sellable
    ///   collateral exists, or draw after ADL when not sellable and `N_all > 0`.
    #[default]
    XynthexAdr0014,
    /// Generic CEX/DeFi waterfall: draws `min(shortfall_x, free_insurance)` immediately on any
    /// confirmed shortfall and routes the remaining `shortfall_x - d` directly to ADL/socialized loss.
    DrawFirst,
}

/// Pure output decision produced by [`decide_residual`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ResidualDecision {
    /// Account returned to [`AccountHealth::Healthy`]; release any earmark.
    Recovered,
    /// Leave open without drawing insurance or running ADL (either `X <= free_insurance` with open
    /// positions, or `!has_positions && has_sellable_collateral`).
    OpenNoDraw,
    /// Account is flat (no open positions and no sellable collateral under `XynthexAdr0014`,
    /// or residual under `DrawFirst` with no positions): draw `amount` directly from the fund.
    Draw {
        /// Quanta to draw from `free_insurance`.
        amount: i128,
    },
    /// Run ADL to shift deficit `y`, followed by insurance settlement for `insurance_draw_after_adl`
    /// (`SetInsuranceEarmark` if `postpone_draw_if_sellable`, or `DrawInsurance` if `N_all > 0`).
    RunAdl {
        /// Net deficit `Y` shifted onto ADL.
        y: i128,
        /// Whether sellable non-credited collateral (`XYZ`) requires earmarking instead of immediate draw.
        postpone_draw_if_sellable: bool,
        /// Confirmed draw amount budgeted after ADL closes.
        insurance_draw_after_adl: i128,
    },
}

/// Pure residual decision function evaluated strictly from confirmed post-closeout state (ADR 0005 §1).
#[must_use]
pub fn decide_residual(
    health: AccountHealth,
    shortfall_x: i128,
    free_insurance: i128,
    has_positions: bool,
    has_sellable_collateral: bool,
    policy: DefaultWaterfallPolicy,
) -> ResidualDecision {
    if health == AccountHealth::Healthy {
        return ResidualDecision::Recovered;
    }
    let shortfall = shortfall_x.max(0);
    let free = free_insurance.max(0);

    match policy {
        DefaultWaterfallPolicy::XynthexAdr0014 => {
            if has_positions {
                if shortfall > free {
                    ResidualDecision::RunAdl {
                        y: shortfall - free,
                        postpone_draw_if_sellable: has_sellable_collateral,
                        insurance_draw_after_adl: free,
                    }
                } else {
                    ResidualDecision::OpenNoDraw
                }
            } else if shortfall > 0 {
                if has_sellable_collateral {
                    ResidualDecision::OpenNoDraw
                } else {
                    ResidualDecision::Draw {
                        amount: shortfall.min(free),
                    }
                }
            } else {
                ResidualDecision::OpenNoDraw
            }
        }
        DefaultWaterfallPolicy::DrawFirst => {
            if shortfall == 0 {
                return ResidualDecision::OpenNoDraw;
            }
            let immediate_draw = shortfall.min(free);
            let remaining = shortfall - immediate_draw;
            if has_positions && remaining > 0 {
                ResidualDecision::RunAdl {
                    y: remaining,
                    postpone_draw_if_sellable: has_sellable_collateral,
                    insurance_draw_after_adl: immediate_draw,
                }
            } else {
                ResidualDecision::Draw {
                    amount: immediate_draw,
                }
            }
        }
    }
}
