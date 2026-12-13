# liquidation-rs (Python Bindings)

Deterministic, sans-I/O liquidation, backstop, and analytics engine for Python,
backed directly by `liquidation-core`, `liquidation-backstop`, and `liquidation-analytics`
via PyO3 (`abi3-py310`) and maturin.

## Installation

```bash
pip install liquidation-rs
```

Or from source inside a virtual environment:

```bash
maturin develop --release --manifest-path liquidation-py/Cargo.toml
```

## Features

- Exact arbitrary-precision Python `int` parity with 128-bit and 256-bit integer core math
- Health assessment, `LiquidationStateTracker`, linear/inverse/cross/option liquidation & bankruptcy prices
- `PerPositionLinearModel`, `LiquidationScratch`, `PlanHeader`, `plan_batch`, `plan_closeout`, `plan_closeout_for_phase`, `plan_collateral_waterfall`, `plan_adl`
- 15 frozen `LiquidationIntent` subclasses supporting Python 3.10+ structural `match` statements
- `InsuranceFund`, `decide_residual`, Dutch auction helpers, `plan_socialized_loss`, `evaluate_ccp_waterfall`
- GIL-releasing `compute_optimal_schedule`, `calibrate_temporary_impact_eta`, and `simulate_cascade`
