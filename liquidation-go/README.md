# `liquidation-go`

Idiomatic, zero-dependency Go bindings over CGo for `liquidation-ffi` (C11 ABI `0.1`, covering `liquidation-core` and `liquidation-backstop`).

## Supported API Surface

- **Stateless helpers:** `AssessHealth`, `ComputeInsuranceDraw`, `PositionDigest`, `PlanHeader.Validate`, `DecideResidual`, `DutchAuctionConfig` (`DiscountBps`, `ClearingPrice`, `SettleBid`, `CancelIntent`), `SplitLiquidationPenalty`, `LinearLiquidationPrice`, `LinearBankruptcyPrice`, `LinearLiquidationPriceCross`, `LinearLiquidationPriceCrossCeterisParibus`, `InverseLiquidationPrice`, `InverseBankruptcyPrice`.
- **Handles (copy-safe, zero-value closed, idempotent `Close()`):**
  - `LinearModel`: immutable exact rational margin schedule (`RatesFor`, `PositionMargin`, `MarginFor`, `OptionLiquidationPrice`), safe for concurrent read-only sharing across goroutines until `Close()`.
  - `Scratch`: reusable C-allocated staging buffers for `PlanBatch`, `PlanCloseout`, `PlanCloseoutForPhase`, `PlanCollateralWaterfall`, `PlanADL`, `PlanSocializedLoss`, `EvaluateCcpWaterfall`, plus `CopyIntents`, `CopyBatchQueue`, `CopyCcpDebits`, and `CloneIntents`.
  - `StateTracker`: stateful liquidation phase machine (`Phase`, `LastHealth`, `CureTarget`, `OnSnapshot`, `OnSnapshotWithOpenPositions`, `OnAuctionStarted`, `OnCloseoutResult`, `OnDeficitResolved`).
  - `InsuranceFund`: single-intent insurance fund mutations (`Balance`, `HashSeed`, `EarmarkOf`, `FreeBalanceFor`, `SetEarmark`, `ReleaseEarmark`, `ApplyDraw`, `CreditInflow`).
- **128-bit integers & intents:** Zero-allocation `U128` / `I128` (`math/big` conversions included) and flat decoding of all 15 `IntentKind` variants (`HasAccount` distinguishes `IntentCcpSocializedResidual` from account `0`).

## Prerequisites & Running Tests

`liquidation-go` links via `#cgo pkg-config: liquidation_ffi` (`liquidation-ffi/liquidation_ffi.pc.in`). From the repository root:

```bash
make go-test
make go-bench
```

Or manually against a built `liquidation-ffi`:

```bash
cargo build --locked -p liquidation-ffi
ln -sf libliquidation_ffi.dylib target/debug/libliquidation_ffi.0.1.dylib # or .so.0.1 on Linux
ver="$(cargo pkgid -p liquidation-ffi | sed -E 's/.*[#@]//')"
mkdir -p target/pkgconfig
sed -e "s|@PREFIX@|$(pwd)|g" \
    -e "s|@LIBDIR@|$(pwd)/target/debug|g" \
    -e "s|@INCLUDEDIR@|$(pwd)/liquidation-ffi/include|g" \
    -e "s|@VERSION@|${ver}|g" \
    -e "s|@LIBS_PRIVATE@||g" \
    liquidation-ffi/liquidation_ffi.pc.in > target/pkgconfig/liquidation_ffi.pc

cd liquidation-go
PKG_CONFIG_PATH="$(pwd)/../target/pkgconfig" \
CGO_LDFLAGS="-Wl,-rpath,$(pwd)/../target/debug" \
GOEXPERIMENT=cgocheck2 \
go test -v -race ./...
```

## Quickstart

```go
package main

import (
	"fmt"

	liq "github.com/joaquinbejar/liquidation-rs/liquidation-go"
)

func main() {
	snap := liq.AccountSnapshot{
		MarksKnown:        true,
		Cash:              liq.FromInt64(100),
		Equity:            liq.FromInt64(70),
		Collateral:        liq.FromInt64(70),
		InitialMargin:     liq.FromInt64(200),
		MaintenanceMargin: liq.FromInt64(100),
	}
	health, err := liq.AssessHealth(snap, nil)
	if err != nil {
		panic(err)
	}
	fmt.Println("health:", health)
}
```
