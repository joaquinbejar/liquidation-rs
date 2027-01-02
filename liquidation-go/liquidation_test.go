package liquidation_test

import (
	"errors"
	"math"
	"math/big"
	"runtime"
	"sync"
	"testing"

	liq "github.com/joaquinbejar/liquidation-rs/liquidation-go"
)

func makeSnap(cash, equity, collateral, im, mm int64, marksKnown bool) liq.AccountSnapshot {
	return liq.AccountSnapshot{
		MarksKnown:        marksKnown,
		Cash:              liq.FromInt64(cash),
		Equity:            liq.FromInt64(equity),
		Collateral:        liq.FromInt64(collateral),
		InitialMargin:     liq.FromInt64(im),
		MaintenanceMargin: liq.FromInt64(mm),
	}
}

func makePos(instrumentID uint64, qtyLots int64, markTicks, indexTicks uint64) liq.PositionSnapshot {
	return liq.PositionSnapshot{
		InstrumentID:               instrumentID,
		QuantityLots:               qtyLots,
		LotSize:                    1,
		EstimatedSlippageBps:       10,
		MarkPriceTicks:             liq.FromUint64(markTicks),
		IndexPriceTicks:            liq.FromUint64(indexTicks),
		TickSize:                   liq.FromUint64(1),
		ContractNum:                liq.FromInt64(1),
		ContractDen:                liq.FromInt64(1),
		InitialMargin:              liq.FromInt64(200),
		MaintenanceMargin:          liq.FromInt64(100),
		EstimatedCashReleasePerLot: liq.FromInt64(0),
		DeltaNotional:              liq.FromInt64(2000),
	}
}

func defaultCloseoutConfig() liq.CloseoutConfig {
	return liq.CloseoutConfig{
		PolicyKind:     liq.CloseoutPolicySteppedBookSweep,
		Ordering:       liq.CloseoutOrderLargestMaintenance,
		Target:         liq.CloseoutTargetMaintenance,
		ReferenceMode:  liq.RefPriceIndex,
		MaxSlippageNum: liq.FromUint64(5),
		MaxSlippageDen: liq.FromUint64(100),
		MaxLevels:      4,
		TakerFeeNum:    liq.FromInt64(1),
		TakerFeeDen:    liq.FromInt64(1000),
		MaxSearchEvals: 32,
		TIF:            liq.CloseTIFIOC,
	}
}

func TestABIVersionAndMetadata(t *testing.T) {
	v := liq.ABIVersion()
	if v.Major != 0 || v.Minor != 1 || v.FeatureFlags != 0 {
		t.Fatalf("unexpected ABI version: %+v", v)
	}
	if liq.CrateVersion() == "" {
		t.Fatal("expected non-empty CrateVersion")
	}
	if got := liq.StatusName(0); got != "LIQ_STATUS_OK" {
		t.Fatalf("unexpected StatusName(0): %q", got)
	}
}

func TestU128AndI128Boundaries(t *testing.T) {
	uCases := []struct {
		name string
		val  liq.U128
		want string
	}{
		{"zero", liq.FromUint64(0), "0"},
		{"one", liq.FromUint64(1), "1"},
		{"u64_max", liq.FromUint64(math.MaxUint64), "18446744073709551615"},
		{"two_64", liq.U128FromParts(0, 1), "18446744073709551616"},
		{"u128_max", liq.U128FromParts(math.MaxUint64, math.MaxUint64), "340282366920938463463374607431768211455"},
	}
	for _, tc := range uCases {
		bi := tc.val.ToBigInt()
		if bi.String() != tc.want {
			t.Fatalf("%s: ToBigInt=%s want=%s", tc.name, bi.String(), tc.want)
		}
		rt, err := liq.U128FromBigInt(bi)
		if err != nil || rt != tc.val {
			t.Fatalf("%s: roundtrip=%+v err=%v want=%+v", tc.name, rt, err, tc.val)
		}
		u64, ok := tc.val.Uint64()
		if tc.val.Hi == 0 && (!ok || u64 != tc.val.Lo) {
			t.Fatalf("%s: Uint64 mismatch", tc.name)
		}
		if tc.val.Hi != 0 && ok {
			t.Fatalf("%s: expected Uint64 false", tc.name)
		}
	}

	if _, err := liq.U128FromBigInt(big.NewInt(-1)); !errors.Is(err, liq.ErrInvalidParameters) {
		t.Fatalf("expected ErrInvalidParameters for -1, got %v", err)
	}
	overU128 := new(big.Int).Lsh(big.NewInt(1), 128)
	if _, err := liq.U128FromBigInt(overU128); !errors.Is(err, liq.ErrInvalidParameters) {
		t.Fatalf("expected ErrInvalidParameters for 2^128, got %v", err)
	}

	iCases := []struct {
		name string
		val  liq.I128
		want string
	}{
		{"zero", liq.FromInt64(0), "0"},
		{"plus_one", liq.FromInt64(1), "1"},
		{"minus_one", liq.FromInt64(-1), "-1"},
		{"i64_min", liq.FromInt64(math.MinInt64), "-9223372036854775808"},
		{"i64_max", liq.FromInt64(math.MaxInt64), "9223372036854775807"},
		{"plus_2_64", liq.I128FromParts(0, 1), "18446744073709551616"},
		{"minus_2_64", liq.I128FromParts(0, -1), "-18446744073709551616"},
		{"i128_min", liq.I128FromParts(0, math.MinInt64), "-170141183460469231731687303715884105728"},
		{"i128_max", liq.I128FromParts(math.MaxUint64, math.MaxInt64), "170141183460469231731687303715884105727"},
	}
	for _, tc := range iCases {
		bi := tc.val.ToBigInt()
		if bi.String() != tc.want {
			t.Fatalf("%s: ToBigInt=%s want=%s", tc.name, bi.String(), tc.want)
		}
		rt, err := liq.I128FromBigInt(bi)
		if err != nil || rt != tc.val {
			t.Fatalf("%s: roundtrip=%+v err=%v want=%+v", tc.name, rt, err, tc.val)
		}
	}

	underI128 := new(big.Int).Sub(liq.I128FromParts(0, math.MinInt64).ToBigInt(), big.NewInt(1))
	if _, err := liq.I128FromBigInt(underI128); !errors.Is(err, liq.ErrInvalidParameters) {
		t.Fatalf("expected ErrInvalidParameters for i128::MIN-1, got %v", err)
	}
	overI128 := new(big.Int).Add(liq.I128FromParts(math.MaxUint64, math.MaxInt64).ToBigInt(), big.NewInt(1))
	if _, err := liq.I128FromBigInt(overI128); !errors.Is(err, liq.ErrInvalidParameters) {
		t.Fatalf("expected ErrInvalidParameters for i128::MAX+1, got %v", err)
	}

	// FFI round-trips at 128-bit boundaries
	iMin := liq.I128FromParts(0, math.MinInt64)
	iMax := liq.I128FromParts(math.MaxUint64, math.MaxInt64)
	pos2_64 := liq.I128FromParts(0, 1)
	draw, err := liq.ComputeInsuranceDraw(iMax, pos2_64)
	if err != nil {
		t.Fatalf("ComputeInsuranceDraw failed: %v", err)
	}
	if draw.Drawn != pos2_64 || draw.RemainingShortfall != liq.I128FromParts(math.MaxUint64, math.MaxInt64-1) {
		t.Fatalf("unexpected 128-bit draw: %+v", draw)
	}
	drawMin, err := liq.ComputeInsuranceDraw(iMin, liq.FromInt64(1))
	if err != nil || !drawMin.Drawn.IsZero() || !drawMin.RemainingShortfall.IsZero() {
		t.Fatalf("unexpected i128::MIN draw: %+v err=%v", drawMin, err)
	}

	split, err := liq.SplitLiquidationPenalty(liq.U128FromParts(math.MaxUint64, math.MaxUint64), liq.PenaltySplitConfig{
		LiquidatorBps: 10000,
	})
	if err != nil || split.LiquidatorQuanta != liq.U128FromParts(math.MaxUint64, math.MaxUint64) {
		t.Fatalf("unexpected u128::MAX penalty split: %+v err=%v", split, err)
	}
}

func TestCopyDoubleClose(t *testing.T) {
	// Zero values
	var zeroScratch liq.Scratch
	if !zeroScratch.IsClosed() || zeroScratch.Close() != nil {
		t.Fatal("zero Scratch Close should be no-op")
	}
	if _, err := zeroScratch.IsPoisoned(); !errors.Is(err, liq.ErrClosed) {
		t.Fatalf("expected ErrClosed on zero Scratch, got %v", err)
	}

	var zeroModel liq.LinearModel
	if !zeroModel.IsClosed() || zeroModel.Close() != nil {
		t.Fatal("zero LinearModel Close should be no-op")
	}
	if _, err := zeroModel.RatesFor(1); !errors.Is(err, liq.ErrClosed) {
		t.Fatalf("expected ErrClosed on zero LinearModel, got %v", err)
	}

	var zeroTracker liq.StateTracker
	if !zeroTracker.IsClosed() || zeroTracker.Close() != nil {
		t.Fatal("zero StateTracker Close should be no-op")
	}
	if _, err := zeroTracker.Phase(); !errors.Is(err, liq.ErrClosed) {
		t.Fatalf("expected ErrClosed on zero StateTracker, got %v", err)
	}

	var zeroFund liq.InsuranceFund
	if !zeroFund.IsClosed() || zeroFund.Close() != nil {
		t.Fatal("zero InsuranceFund Close should be no-op")
	}
	if _, err := zeroFund.Balance(); !errors.Is(err, liq.ErrClosed) {
		t.Fatalf("expected ErrClosed on zero InsuranceFund, got %v", err)
	}

	// Copy-then-double-close on Scratch
	s1, err := liq.NewScratch(4, 4, 4)
	if err != nil {
		t.Fatalf("NewScratch: %v", err)
	}
	// Intentional value copy to verify copy-safe double-close.
	s2 := s1
	if err := s1.Close(); err != nil {
		t.Fatalf("s1.Close: %v", err)
	}
	if err := s2.Close(); err != nil {
		t.Fatalf("s2.Close: %v", err)
	}
	if !s1.IsClosed() || !s2.IsClosed() {
		t.Fatal("expected both Scratch copies closed")
	}
	if err := s2.Clear(); !errors.Is(err, liq.ErrClosed) {
		t.Fatalf("expected ErrClosed on s2.Clear, got %v", err)
	}

	// Copy-then-double-close on LinearModel
	m1, err := liq.NewLinearModel(nil, liq.LinearInstrumentRates{
		IMRateNum: liq.FromInt64(10),
		MMRateNum: liq.FromInt64(5),
		RateDen:   liq.FromInt64(100),
	})
	if err != nil {
		t.Fatalf("NewLinearModel: %v", err)
	}
	// Intentional value copy to verify copy-safe double-close.
	m2 := m1
	if err := m1.Close(); err != nil {
		t.Fatalf("m1.Close: %v", err)
	}
	if err := m2.Close(); err != nil {
		t.Fatalf("m2.Close: %v", err)
	}
	if _, err := m2.RatesFor(1); !errors.Is(err, liq.ErrClosed) {
		t.Fatalf("expected ErrClosed on m2.RatesFor, got %v", err)
	}

	// Copy-then-double-close on StateTracker
	t1, err := liq.NewStateTracker(nil)
	if err != nil {
		t.Fatalf("NewStateTracker: %v", err)
	}
	// Intentional value copy to verify copy-safe double-close.
	t2 := t1
	if err := t1.Close(); err != nil {
		t.Fatalf("t1.Close: %v", err)
	}
	if err := t2.Close(); err != nil {
		t.Fatalf("t2.Close: %v", err)
	}
	if _, err := t2.Phase(); !errors.Is(err, liq.ErrClosed) {
		t.Fatalf("expected ErrClosed on t2.Phase, got %v", err)
	}

	// Copy-then-double-close on InsuranceFund
	f1, err := liq.NewInsuranceFund(liq.FromInt64(1000), nil, 4, 0)
	if err != nil {
		t.Fatalf("NewInsuranceFund: %v", err)
	}
	// Intentional value copy to verify copy-safe double-close.
	f2 := f1
	if err := f1.Close(); err != nil {
		t.Fatalf("f1.Close: %v", err)
	}
	if err := f2.Close(); err != nil {
		t.Fatalf("f2.Close: %v", err)
	}
	if _, err := f2.Balance(); !errors.Is(err, liq.ErrClosed) {
		t.Fatalf("expected ErrClosed on f2.Balance, got %v", err)
	}
}

func TestExactRationalLinearModel(t *testing.T) {
	entries := []liq.LinearInstrumentEntry{
		{
			InstrumentID: 10,
			Rates: liq.LinearInstrumentRates{
				IMRateNum: liq.FromInt64(2),
				MMRateNum: liq.FromInt64(1),
				RateDen:   liq.FromInt64(3),
			},
		},
	}
	defaults := liq.LinearInstrumentRates{
		IMRateNum: liq.FromInt64(1),
		MMRateNum: liq.FromInt64(1),
		RateDen:   liq.FromInt64(20),
	}
	model, err := liq.NewLinearModel(entries, defaults)
	if err != nil {
		t.Fatalf("NewLinearModel: %v", err)
	}
	defer model.Close()

	r10, err := model.RatesFor(10)
	if err != nil || r10.RateDen != liq.FromInt64(3) || r10.MMRateNum != liq.FromInt64(1) {
		t.Fatalf("unexpected rates for 10: %+v err=%v", r10, err)
	}
	r999, err := model.RatesFor(999)
	if err != nil || r999.RateDen != liq.FromInt64(20) {
		t.Fatalf("unexpected fallback rates for 999: %+v err=%v", r999, err)
	}

	positions := []liq.PositionSnapshot{
		makePos(10, 1, 100, 100),
		makePos(999, -1, 100, 100),
	}
	single, err := model.PositionMargin(positions[0])
	if err != nil || single.InitialMargin != liq.FromInt64(67) || single.MaintenanceMargin != liq.FromInt64(34) {
		t.Fatalf("unexpected single margin: %+v err=%v", single, err)
	}
	pair, err := model.MarginFor(positions)
	if err != nil || pair.InitialMargin != liq.FromInt64(72) || pair.MaintenanceMargin != liq.FromInt64(39) {
		t.Fatalf("unexpected total margin: %+v err=%v", pair, err)
	}
}

func TestConcurrentSharedLinearModelUnderGC(t *testing.T) {
	model, err := liq.NewLinearModel(nil, liq.LinearInstrumentRates{
		IMRateNum: liq.FromInt64(10),
		MMRateNum: liq.FromInt64(5),
		RateDen:   liq.FromInt64(100),
	})
	if err != nil {
		t.Fatalf("NewLinearModel: %v", err)
	}
	defer model.Close()

	const workers = 8
	const iters = 30
	var wg sync.WaitGroup
	errCh := make(chan string, workers)

	for w := 0; w < workers; w++ {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			s, err := liq.NewScratch(4, 4, 4)
			if err != nil {
				errCh <- err.Error()
				return
			}
			defer s.Close()

			snap := makeSnap(100, 70, 70, 200, 100, true)
			pos := []liq.PositionSnapshot{makePos(1, 20, 100, 100)}
			cfg := defaultCloseoutConfig()
			goodBook := liq.BookSnapshot{
				Instruments: []liq.BookInstrument{
					{
						InstrumentID: 1,
						Bids:         []liq.LiquidityLevel{{PriceTicks: liq.FromUint64(100), QtyLots: 20}},
					},
				},
			}
			badInstrBook := liq.BookSnapshot{
				Instruments: []liq.BookInstrument{
					{InstrumentID: 5},
					{InstrumentID: 5},
				},
			}
			badBidsBook := liq.BookSnapshot{
				Instruments: []liq.BookInstrument{
					{
						InstrumentID: 1,
						Bids: []liq.LiquidityLevel{
							{PriceTicks: liq.FromUint64(98), QtyLots: 1},
							{PriceTicks: liq.FromUint64(100), QtyLots: 1},
						},
					},
				},
			}

			var savedErrs []error
			var savedMsgs []string

			for i := 0; i < iters; i++ {
				if _, err := model.MarginFor(pos); err != nil {
					errCh <- err.Error()
					return
				}
				if _, _, err := s.PlanCloseout(uint64(i+1), 10, 42, 0, snap, nil, pos, nil, cfg, model, goodBook); err != nil {
					errCh <- err.Error()
					return
				}

				// Trigger distinct errors across goroutines and reuse buffer afterwards.
				var targetBook liq.BookSnapshot
				if (id+i)%2 == 0 {
					targetBook = badInstrBook
				} else {
					targetBook = badBidsBook
				}
				_, _, gotErr := s.PlanCloseout(uint64(i+1000), 10, 42, 0, snap, nil, pos, nil, cfg, model, targetBook)
				if !errors.Is(gotErr, liq.ErrInvalidParameters) {
					errCh <- "expected ErrInvalidParameters"
					return
				}
				savedErrs = append(savedErrs, gotErr)
				savedMsgs = append(savedMsgs, gotErr.Error())

				// Reuse Scratch errDetail with a different error (ErrNoPendingResult).
				if _, _, npErr := s.CopyIntents(999999); !errors.Is(npErr, liq.ErrNoPendingResult) {
					errCh <- "expected ErrNoPendingResult"
					return
				}

				if i%5 == 0 {
					runtime.GC()
				}
			}

			// Verify previously returned errors were never mutated by subsequent buffer reuse.
			for i := range savedErrs {
				if savedErrs[i].Error() != savedMsgs[i] {
					errCh <- "error message mutated after buffer reuse"
					return
				}
			}
		}(w)
	}
	wg.Wait()
	close(errCh)
	for msg := range errCh {
		t.Fatal(msg)
	}
}

func TestTwoPhaseBatchCloseoutAndHeaderValidation(t *testing.T) {
	// Start intentionally tiny to force BUFFER_TOO_SMALL -> CopyIntents / CopyBatchQueue retry.
	s, err := liq.NewScratch(1, 1, 1)
	if err != nil {
		t.Fatalf("NewScratch: %v", err)
	}
	defer s.Close()

	// 1. Empty batch (needed == 0)
	bplan, intents, due, err := s.PlanBatch(nil, 1)
	if err != nil {
		t.Fatalf("empty PlanBatch: %v", err)
	}
	if len(intents) != 0 || len(due) != 0 || bplan.ResultGen != 1 {
		t.Fatalf("unexpected empty batch result: plan=%+v intents=%d due=%d", bplan, len(intents), len(due))
	}
	cpIntents, meta, err := s.CopyIntents(bplan.ResultGen)
	if err != nil || len(cpIntents) != 0 || meta.PlanKind != liq.PendingBatch {
		t.Fatalf("unexpected CopyIntents for empty batch: len=%d meta=%+v err=%v", len(cpIntents), meta, err)
	}

	// 2. startIntentID = MaxUint64 with [7, 7] succeeds
	bplan, intents, due, err = s.PlanBatch([]uint64{7, 7}, math.MaxUint64)
	if err != nil {
		t.Fatalf("PlanBatch [7,7] at MaxUint64: %v", err)
	}
	if len(intents) != 1 || intents[0].Kind != liq.IntentCancelRestingOrders ||
		intents[0].IntentID != math.MaxUint64 || intents[0].Account != 7 || !intents[0].HasAccount ||
		len(due) != 1 || due[0] != 7 {
		t.Fatalf("unexpected [7,7] result: intents=%+v due=%+v", intents, due)
	}

	// 3. startIntentID = MaxUint64 with [7, 8] overflows
	_, _, _, err = s.PlanBatch([]uint64{7, 8}, math.MaxUint64)
	if !errors.Is(err, liq.ErrArithmeticOverflow) {
		t.Fatalf("expected ErrArithmeticOverflow, got %v", err)
	}
	if _, _, err := s.CopyIntents(bplan.ResultGen); !errors.Is(err, liq.ErrNoPendingResult) {
		t.Fatalf("expected ErrNoPendingResult after failed plan, got %v", err)
	}

	// 4. [30, 10, 20] triggers BUFFER_TOO_SMALL retry for both intents and due queue
	bplan, intents, due, err = s.PlanBatch([]uint64{30, 10, 20}, 100)
	if err != nil {
		t.Fatalf("PlanBatch [30,10,20]: %v", err)
	}
	if len(intents) != 3 || intents[0].Account != 10 || intents[1].Account != 20 || intents[2].Account != 30 {
		t.Fatalf("unexpected batch intents: %+v", intents)
	}
	if intents[0].IntentID != 100 || intents[1].IntentID != 101 || intents[2].IntentID != 102 {
		t.Fatalf("unexpected batch intent IDs: %+v", intents)
	}
	if len(due) != 3 || due[0] != 10 || due[1] != 20 || due[2] != 30 {
		t.Fatalf("unexpected due queue: %+v", due)
	}
	cpDue, err := s.CopyBatchQueue(bplan.ResultGen)
	if err != nil || len(cpDue) != 3 || cpDue[0] != 10 {
		t.Fatalf("CopyBatchQueue: %+v err=%v", cpDue, err)
	}
	if _, err := s.CopyBatchQueue(bplan.ResultGen + 999); !errors.Is(err, liq.ErrNoPendingResult) {
		t.Fatalf("expected ErrNoPendingResult for stale result_gen, got %v", err)
	}

	// 5. PlanCloseout with tiny Scratch forcing BUFFER_TOO_SMALL -> CopyIntents retry
	model, err := liq.NewLinearModel(nil, liq.LinearInstrumentRates{
		IMRateNum: liq.FromInt64(10),
		MMRateNum: liq.FromInt64(5),
		RateDen:   liq.FromInt64(100),
	})
	if err != nil {
		t.Fatalf("NewLinearModel: %v", err)
	}
	defer model.Close()

	sSmall, err := liq.NewScratch(1, 1, 1)
	if err != nil {
		t.Fatalf("NewScratch small: %v", err)
	}
	defer sSmall.Close()

	pos := []liq.PositionSnapshot{makePos(1, 20, 100, 100)}
	snap := makeSnap(100, 70, 70, 200, 100, true)
	cfg := defaultCloseoutConfig()
	book1x3 := liq.BookSnapshot{
		Instruments: []liq.BookInstrument{
			{
				InstrumentID: 1,
				Bids: []liq.LiquidityLevel{
					{PriceTicks: liq.FromUint64(100), QtyLots: 3},
					{PriceTicks: liq.FromUint64(99), QtyLots: 3},
					{PriceTicks: liq.FromUint64(98), QtyLots: 3},
				},
			},
		},
	}
	cplan, cIntents, err := sSmall.PlanCloseout(502, 10, 42, 0, snap, nil, pos, nil, cfg, model, book1x3)
	if err != nil {
		t.Fatalf("PlanCloseout 1x3: %v", err)
	}
	if len(cIntents) != 3 || sSmall.IntentsCap() < 3 {
		t.Fatalf("expected 3 intents and grown cap >= 3, got len=%d cap=%d", len(cIntents), sSmall.IntentsCap())
	}
	owned := liq.CloneIntents(cIntents)

	// Header validation: ok, StalePlan, AccountId, OpenOrders, PositionDigest
	digest, err := liq.PositionDigest(pos)
	if err != nil || cplan.Header.ExpectedPositionDigest != digest {
		t.Fatalf("PositionDigest mismatch: got=%d header=%d err=%v", digest, cplan.Header.ExpectedPositionDigest, err)
	}
	if err := cplan.Header.Validate(10, 42, 0, digest); err != nil {
		t.Fatalf("Header.Validate ok failed: %v", err)
	}
	err = cplan.Header.Validate(10, 43, 0, digest)
	if !errors.Is(err, liq.ErrStalePlan) {
		t.Fatalf("expected ErrStalePlan, got %v", err)
	}
	var staleErr *liq.StalePlanError
	if !errors.As(err, &staleErr) || staleErr.ExpectedSeq != 42 || staleErr.ActualSeq != 43 {
		t.Fatalf("unexpected StalePlanError: %+v", staleErr)
	}

	err = cplan.Header.Validate(10, 42, 2, digest)
	if !errors.Is(err, liq.ErrPlanPreconditionMismatch) {
		t.Fatalf("expected ErrPlanPreconditionMismatch, got %v", err)
	}
	var preErr *liq.PlanPreconditionMismatchError
	if !errors.As(err, &preErr) || preErr.Field != liq.PreconditionOpenOrders || preErr.Expected != 0 || preErr.Actual != 2 {
		t.Fatalf("unexpected PlanPreconditionMismatchError: %+v", preErr)
	}

	// PlanCloseoutForPhase: Active + Flat closes healthy account
	healthySnap := makeSnap(500, 500, 500, 200, 100, true)
	flatCfg := cfg
	flatCfg.Target = liq.CloseoutTargetFlat
	book3x1 := liq.BookSnapshot{
		Instruments: []liq.BookInstrument{
			{
				InstrumentID: 1,
				Bids:         []liq.LiquidityLevel{{PriceTicks: liq.FromUint64(100), QtyLots: 20}},
			},
		},
	}
	pPlan, pIntents, err := sSmall.PlanCloseoutForPhase(
		503, 10, 43, 0, healthySnap, nil,
		liq.PhaseState{Kind: liq.PhaseActive},
		pos, nil, flatCfg, model, book3x1,
	)
	if err != nil {
		t.Fatalf("PlanCloseoutForPhase: %v", err)
	}
	if pPlan.Outcome != liq.CloseoutOutcomeTargetMet || len(pIntents) != 1 || pIntents[0].QtyLots != 20 {
		t.Fatalf("unexpected phase closeout: plan=%+v intents=%+v", pPlan, pIntents)
	}
	planAGen := pPlan.ResultGen

	// Needed == 0 path (healthy account, non-active phase)
	recPlan, recIntents, err := sSmall.PlanCloseout(504, 10, 43, 0, healthySnap, nil, pos, nil, cfg, model, book3x1)
	if err != nil || recPlan.Outcome != liq.CloseoutOutcomeRecovered || len(recIntents) != 0 {
		t.Fatalf("expected Recovered with 0 intents: plan=%+v intents=%d err=%v", recPlan, len(recIntents), err)
	}

	// Failed Plan B invalidates pending result
	badBook := liq.BookSnapshot{Instruments: []liq.BookInstrument{{InstrumentID: 5}, {InstrumentID: 5}}}
	if _, _, err := sSmall.PlanCloseout(505, 10, 44, 0, snap, nil, pos, nil, cfg, model, badBook); !errors.Is(err, liq.ErrInvalidParameters) {
		t.Fatalf("expected ErrInvalidParameters on duplicate book instrument, got %v", err)
	}
	if _, _, err := sSmall.CopyIntents(planAGen); !errors.Is(err, liq.ErrNoPendingResult) {
		t.Fatalf("expected ErrNoPendingResult after invalidation, got %v", err)
	}

	// Cloned intents remain intact even after Clear()
	_ = sSmall.Clear()
	if len(owned) != 3 || owned[0].Kind != liq.IntentSubmitCloseOrder {
		t.Fatalf("cloned intents corrupted: %+v", owned)
	}
}

func TestAllFifteenIntentsBackstopAndPrices(t *testing.T) {
	s, err := liq.NewScratch(8, 16, 16)
	if err != nil {
		t.Fatalf("NewScratch: %v", err)
	}
	defer s.Close()

	model, err := liq.NewLinearModel(nil, liq.LinearInstrumentRates{
		IMRateNum: liq.FromInt64(10),
		MMRateNum: liq.FromInt64(5),
		RateDen:   liq.FromInt64(100),
	})
	if err != nil {
		t.Fatalf("NewLinearModel: %v", err)
	}
	defer model.Close()

	seen := make(map[liq.IntentKind]bool)

	// 1. CancelRestingOrders
	_, batchIntents, _, err := s.PlanBatch([]uint64{42}, 1)
	if err != nil || len(batchIntents) != 1 || batchIntents[0].Kind != liq.IntentCancelRestingOrders {
		t.Fatalf("variant 1 failed: %+v err=%v", batchIntents, err)
	}
	seen[batchIntents[0].Kind] = true

	// 2. SubmitSpotCollateralSale
	prios := []liq.CollateralPriority{
		{
			AssetID:                  55,
			AvailableLots:            10,
			MinLot:                   1,
			LotSize:                  1,
			ReferenceMode:            liq.RefPriceIndex,
			ContractNum:              liq.FromInt64(1),
			ContractDen:              liq.FromInt64(1),
			IndexPriceTicks:          liq.FromUint64(100),
			MarkPriceTicks:           liq.FromUint64(100),
			TickSize:                 liq.FromUint64(1),
			CreditedCollateralPerLot: liq.FromInt64(0),
			MaxSlippageNum:           liq.FromUint64(10),
			MaxSlippageDen:           liq.FromUint64(100),
		},
	}
	spotBook := liq.BookSnapshot{
		Instruments: []liq.BookInstrument{
			{InstrumentID: 55, Bids: []liq.LiquidityLevel{{PriceTicks: liq.FromUint64(100), QtyLots: 10}}},
		},
	}
	wf, wfIntents, err := s.PlanCollateralWaterfall(2, prios, spotBook, liq.FromInt64(250), liq.FromInt64(0), 4, liq.FromInt64(0), liq.FromInt64(1000), 1)
	if err != nil || len(wfIntents) != 1 || wfIntents[0].Kind != liq.IntentSubmitSpotCollateralSale || wf.IntentsEmitted != 1 {
		t.Fatalf("variant 2 failed: wf=%+v intents=%+v err=%v", wf, wfIntents, err)
	}
	seen[wfIntents[0].Kind] = true

	// 3. SubmitCloseOrder, 4. StartAuction, 7. TransferToBackstop
	bankruptSnap := makeSnap(-100, -100, 0, 200, 100, true)
	pos := []liq.PositionSnapshot{makePos(1, 5, 100, 100)}
	closeBook := liq.BookSnapshot{
		Instruments: []liq.BookInstrument{
			{InstrumentID: 1, Bids: []liq.LiquidityLevel{{PriceTicks: liq.FromUint64(100), QtyLots: 10}}},
		},
	}
	cfg := defaultCloseoutConfig()
	_, cIntents, err := s.PlanCloseout(1, 2, 1, 0, makeSnap(100, 20, 20, 50, 25, true), nil, pos, nil, cfg, model, closeBook)
	if err != nil || len(cIntents) != 1 || cIntents[0].Kind != liq.IntentSubmitCloseOrder {
		t.Fatalf("variant 3 failed: %+v err=%v", cIntents, err)
	}
	seen[cIntents[0].Kind] = true

	cfg.PolicyKind = liq.CloseoutPolicyStartDutchAuction
	cfg.AuctionID = 901
	cfg.DurationNs = 5_000_000
	cfg.ReservePriceTicks = liq.FromUint64(100)
	_, aucIntents, err := s.PlanCloseout(2, 2, 1, 0, bankruptSnap, nil, pos, nil, cfg, model, spotBook)
	if err != nil || len(aucIntents) != 1 || aucIntents[0].Kind != liq.IntentStartAuction {
		t.Fatalf("variant 4 failed: %+v err=%v", aucIntents, err)
	}
	seen[aucIntents[0].Kind] = true

	cfg.PolicyKind = liq.CloseoutPolicyTransferToBackstop
	cfg.BackstopPoolID = 77
	_, bsIntents, err := s.PlanCloseout(3, 2, 1, 0, bankruptSnap, nil, pos, nil, cfg, model, spotBook)
	if err != nil || len(bsIntents) != 1 || bsIntents[0].Kind != liq.IntentTransferToBackstop || bsIntents[0].BackstopPoolID != 77 {
		t.Fatalf("variant 7 failed: %+v err=%v", bsIntents, err)
	}
	seen[bsIntents[0].Kind] = true

	// 5. SettleAuction, 6. CancelAuction
	dcfg := liq.DutchAuctionConfig{
		StartDiscountBps: 100,
		MaxDiscountBps:   1000,
		IsSell:           true,
		AuctionID:        901,
		Account:          2,
		StartTsNs:        1000,
		DurationNs:       1000,
		TickSize:         liq.FromUint64(1),
	}
	if bps, err := dcfg.DiscountBps(1500); err != nil || bps != 550 {
		t.Fatalf("DiscountBps: %d err=%v", bps, err)
	}
	if px, err := dcfg.ClearingPrice(liq.FromUint64(1000), 1500); err != nil || px != liq.FromUint64(945) {
		t.Fatalf("ClearingPrice: %+v err=%v", px, err)
	}
	settleIt, err := dcfg.SettleBid(1, 88, liq.FromUint64(1000), 1500)
	if err != nil || settleIt.Kind != liq.IntentSettleAuction || settleIt.BidderAccount != 88 {
		t.Fatalf("variant 5 failed: %+v err=%v", settleIt, err)
	}
	seen[settleIt.Kind] = true

	cancelIt, err := dcfg.CancelIntent(2, liq.AuctionCancelExpired)
	if err != nil || cancelIt.Kind != liq.IntentCancelAuction || cancelIt.CancelReason != liq.AuctionCancelExpired {
		t.Fatalf("variant 6 failed: %+v err=%v", cancelIt, err)
	}
	seen[cancelIt.Kind] = true

	// 8, 9, 10, 11. InsuranceFund single-intent mutations
	fund, err := liq.NewInsuranceFund(liq.FromInt64(1000), &liq.InsuranceFundConfig{AllowPenaltyInflows: true}, 8, 42)
	if err != nil {
		t.Fatalf("NewInsuranceFund: %v", err)
	}
	defer fund.Close()
	if seed, err := fund.HashSeed(); err != nil || seed != 42 {
		t.Fatalf("HashSeed: %d err=%v", seed, err)
	}
	if poisoned, err := fund.IsPoisoned(); err != nil || poisoned {
		t.Fatalf("IsPoisoned: %v err=%v", poisoned, err)
	}
	it, ok, err := fund.SetEarmark(5, liq.FromInt64(300), 1)
	if err != nil || !ok || it.Kind != liq.IntentSetInsuranceEarmark {
		t.Fatalf("variant 8 failed: %+v ok=%v err=%v", it, ok, err)
	}
	seen[it.Kind] = true
	if ear, err := fund.EarmarkOf(5); err != nil || ear != liq.FromInt64(300) {
		t.Fatalf("EarmarkOf: %v err=%v", ear, err)
	}
	if free, err := fund.FreeBalanceFor(9); err != nil || free != liq.FromInt64(700) {
		t.Fatalf("FreeBalanceFor: %v err=%v", free, err)
	}

	it, ok, err = fund.ReleaseEarmark(5, 2)
	if err != nil || !ok || it.Kind != liq.IntentReleaseInsuranceEarmark {
		t.Fatalf("variant 9 failed: %+v ok=%v err=%v", it, ok, err)
	}
	seen[it.Kind] = true

	draw, it, ok, err := fund.ApplyDraw(5, liq.FromInt64(250), 3)
	if err != nil || !ok || it.Kind != liq.IntentDrawInsurance || draw.Drawn != liq.FromInt64(250) {
		t.Fatalf("variant 10 failed: draw=%+v it=%+v ok=%v err=%v", draw, it, ok, err)
	}
	seen[it.Kind] = true

	it, ok, err = fund.CreditInflow(5, liq.FromInt64(50), liq.InsuranceInflowLiquidationPenalty, 4)
	if err != nil || !ok || it.Kind != liq.IntentCreditInsurance || it.InflowSource != liq.InsuranceInflowLiquidationPenalty {
		t.Fatalf("variant 11 failed: %+v ok=%v err=%v", it, ok, err)
	}
	seen[it.Kind] = true
	if bal, err := fund.Balance(); err != nil || bal != liq.FromInt64(800) {
		t.Fatalf("Balance: %v err=%v", bal, err)
	}

	// DecideResidual
	dec, err := liq.DecideResidual(liq.HealthBankrupt, liq.FromInt64(900), liq.FromInt64(400), true, false, liq.WaterfallPolicyXynthexADR0014)
	if err != nil || dec.Kind != liq.ResidualRunADL || dec.Amount != liq.FromInt64(500) {
		t.Fatalf("DecideResidual: %+v err=%v", dec, err)
	}

	// 12, 13. PlanADL (Adr0014 & GenericProRata with Y = 1)
	adlInstr := []liq.ADLInstrumentInput{
		{
			InstrumentID:    1,
			BankruptQtyLots: 10,
			LotSize:         1,
			MarkPriceTicks:  liq.FromUint64(100),
			ContractNum:     liq.FromInt64(1),
			ContractDen:     liq.FromInt64(1),
			Candidates: []liq.ADLCandidate{
				{
					AccountID:        101,
					PositionLots:     -5,
					MarkValueQuanta:  liq.FromInt64(500),
					BasisQuanta:      liq.FromInt64(400),
					UpnlQuanta:       liq.FromInt64(100),
					CollateralQuanta: liq.FromInt64(500),
					EquityQuanta:     liq.FromInt64(500),
					MarginQuanta:     liq.FromInt64(50),
				},
				{
					AccountID:        102,
					PositionLots:     -5,
					MarkValueQuanta:  liq.FromInt64(500),
					BasisQuanta:      liq.FromInt64(400),
					UpnlQuanta:       liq.FromInt64(100),
					CollateralQuanta: liq.FromInt64(500),
					EquityQuanta:     liq.FromInt64(500),
					MarginQuanta:     liq.FromInt64(50),
				},
			},
		},
	}
	adlPlan, adlIntents, err := s.PlanADL(701, 2, 5, 0, nil, liq.FromInt64(1), adlInstr, liq.ADLPolicy{
		Kind:        liq.ADLPolicyADR0014,
		MaxShiftNum: liq.FromInt64(1),
		MaxShiftDen: liq.FromInt64(2),
	})
	if err != nil || len(adlIntents) < 2 || adlPlan.Record.HasMaxShiftClamped {
		t.Fatalf("PlanADL Adr0014 failed: plan=%+v intents=%+v err=%v", adlPlan, adlIntents, err)
	}
	for _, aIt := range adlIntents {
		seen[aIt.Kind] = true
	}

	proPlan, proIntents, err := s.PlanADL(702, 2, 5, 0, nil, liq.FromInt64(1), adlInstr, liq.ADLPolicy{
		Kind:           liq.ADLPolicyGenericProRata,
		LeftoverPolicy: liq.LeftoverLargestRemainderByAccountID,
		MaxShiftNum:    liq.FromInt64(1),
		MaxShiftDen:    liq.FromInt64(2),
	})
	if err != nil || !proPlan.Record.HasMaxShiftClamped || proPlan.Record.ActualAssigned != liq.FromInt64(1) {
		t.Fatalf("PlanADL GenericProRata failed: plan=%+v intents=%+v err=%v", proPlan, proIntents, err)
	}
	for _, aIt := range proIntents {
		seen[aIt.Kind] = true
	}

	ccpAdlPlan, ccpAdlIntents, err := s.PlanADL(703, 2, 5, 0, nil, liq.FromInt64(1), adlInstr, liq.ADLPolicy{
		Kind:           liq.ADLPolicyGenericProRata,
		LeftoverPolicy: liq.LeftoverCcpAbsorbs,
		MaxShiftNum:    liq.FromInt64(1),
		MaxShiftDen:    liq.FromInt64(2),
	})
	if err != nil || ccpAdlPlan.Record.CcpTopUp != liq.FromInt64(1) || ccpAdlPlan.Record.ActualAssigned != liq.FromInt64(0) {
		t.Fatalf("PlanADL GenericProRata CcpAbsorbs failed: plan=%+v intents=%+v err=%v", ccpAdlPlan, ccpAdlIntents, err)
	}
	for _, aIt := range ccpAdlIntents {
		seen[aIt.Kind] = true
	}

	// 14, 15. PlanSocializedLoss
	winners := []liq.ProfitableAccount{
		{AccountID: 11, ProfitQuanta: liq.FromInt64(100)},
		{AccountID: 12, ProfitQuanta: liq.FromInt64(100)},
	}
	socSum, socIntents, err := s.PlanSocializedLoss(liq.FromInt64(51), winners, liq.SocializedCcpAbsorbs, 1)
	if err != nil || len(socIntents) != 2 || socSum.ActualCollected != liq.FromInt64(50) {
		t.Fatalf("variant 14 failed: sum=%+v intents=%+v err=%v", socSum, socIntents, err)
	}
	for _, si := range socIntents {
		seen[si.Kind] = true
		if !si.HasAccount {
			t.Fatal("expected HasAccount=true on ApplySocializedHaircut")
		}
	}

	// Y = 1 -> CcpSocializedResidual (HasAccount MUST be false!)
	socResSum, socResIntents, err := s.PlanSocializedLoss(liq.FromInt64(1), winners, liq.SocializedCcpAbsorbs, 1)
	if err != nil || len(socResIntents) != 1 || socResIntents[0].Kind != liq.IntentCcpSocializedResidual {
		t.Fatalf("variant 15 failed: sum=%+v intents=%+v err=%v", socResSum, socResIntents, err)
	}
	if socResIntents[0].HasAccount || socResIntents[0].Account != 0 {
		t.Fatalf("CcpSocializedResidual must have HasAccount=false and Account=0, got %+v", socResIntents[0])
	}
	seen[socResIntents[0].Kind] = true

	if len(seen) != 15 {
		t.Fatalf("expected all 15 IntentKind variants covered, got %d: %+v", len(seen), seen)
	}

	// EvaluateCcpWaterfall + CopyCcpDebits
	surv := []liq.SurvivorDFMember{
		{AccountID: 201, ContributionQuanta: liq.FromInt64(100)},
		{AccountID: 202, ContributionQuanta: liq.FromInt64(200)},
	}
	ccpRes, debits, err := s.EvaluateCcpWaterfall(
		liq.FromInt64(500), liq.FromInt64(100), liq.FromInt64(50), liq.FromInt64(50), surv,
	)
	if err != nil || len(debits) != 2 || debits[0].AccountID != 201 || debits[0].DebitQuanta != liq.FromInt64(100) ||
		debits[1].AccountID != 202 || debits[1].DebitQuanta != liq.FromInt64(200) {
		t.Fatalf("EvaluateCcpWaterfall failed: res=%+v debits=%+v err=%v", ccpRes, debits, err)
	}
	cpDebits, err := s.CopyCcpDebits(ccpRes.ResultGen)
	if err != nil || len(cpDebits) != 2 {
		t.Fatalf("CopyCcpDebits failed: %+v err=%v", cpDebits, err)
	}

	// Prices + Option guard
	lpp := liq.LinearPositionParams{
		QuantityLots:        10,
		LotSize:             1,
		ContractNum:         liq.FromInt64(1),
		ContractDen:         liq.FromInt64(1),
		EntryPriceTicks:     liq.FromUint64(10000),
		AllocatedCollateral: liq.FromInt64(10000),
		MaintenanceRateNum:  liq.FromInt64(50),
		FeeRateNum:          liq.FromInt64(10),
		RateDen:             liq.FromInt64(10000),
		TickSize:            liq.FromUint64(1),
	}
	if pr, err := liq.LinearLiquidationPrice(lpp); err != nil || pr.Kind != liq.PriceFound || pr.PriceTicks != liq.FromUint64(9055) {
		t.Fatalf("LinearLiquidationPrice: %+v err=%v", pr, err)
	}
	if pr, err := liq.LinearBankruptcyPrice(lpp); err != nil || pr.Kind != liq.PriceFound || pr.PriceTicks != liq.FromUint64(9010) {
		t.Fatalf("LinearBankruptcyPrice: %+v err=%v", pr, err)
	}
	if pr, err := liq.LinearLiquidationPriceCross(lpp, liq.FromInt64(10000)); err != nil || pr.Kind != liq.PriceFound || pr.PriceTicks != liq.FromUint64(9055) {
		t.Fatalf("LinearLiquidationPriceCross: %+v err=%v", pr, err)
	}
	if pr, err := liq.LinearLiquidationPriceCrossCeterisParibus(lpp, liq.FromInt64(10000), liq.FromInt64(0)); err != nil || pr.Kind != liq.PriceFound || pr.PriceTicks != liq.FromUint64(9055) {
		t.Fatalf("LinearLiquidationPriceCrossCeterisParibus: %+v err=%v", pr, err)
	}

	ipp := liq.InversePositionParams{
		IsLong:             false,
		NotionalUnits:      liq.FromUint64(100000),
		EntryPriceTicks:    liq.FromUint64(50000),
		CoinCollateralNum:  liq.FromInt64(2),
		CoinCollateralDen:  liq.FromInt64(1),
		MaintenanceRateNum: liq.FromInt64(50),
		FeeRateNum:         liq.FromInt64(10),
		RateDen:            liq.FromInt64(1000),
		TickSize:           liq.FromUint64(1),
	}
	if pr, err := liq.InverseLiquidationPrice(ipp); err != nil || pr.Kind != liq.PriceUnliquidatable {
		t.Fatalf("InverseLiquidationPrice: %+v err=%v", pr, err)
	}
	if pr, err := liq.InverseBankruptcyPrice(ipp); err != nil || pr.Kind != liq.PriceUnliquidatable {
		t.Fatalf("InverseBankruptcyPrice: %+v err=%v", pr, err)
	}

	osnap := makeSnap(500, 500, 500, 100, 50, true)
	opos := []liq.PositionSnapshot{makePos(99, -2, 20, 50000)}
	oparams := liq.OptionLiqParams{
		MaxSearchEvals: 32,
		InstrumentID:   99,
		IsCall:         true,
		IndexLoTicks:   liq.FromUint64(40000),
		IndexHiTicks:   liq.FromUint64(80000),
		TickSize:       liq.FromUint64(10),
		TakerFeeNum:    liq.FromInt64(1),
		TakerFeeDen:    liq.FromInt64(1000),
	}
	if pr, err := model.OptionLiquidationPrice(osnap, opos, oparams); err != nil || pr.Kind != liq.PriceUnsupportedNonMonotone {
		t.Fatalf("OptionLiquidationPrice: %+v err=%v", pr, err)
	}

	// HardMMBps is checked at creation
	for bps, want := range map[uint32]error{10_000: nil, 10_001: liq.ErrInvalidParameters} {
		tr, err := liq.NewStateTracker(&liq.MarginCallConfig{
			CureTarget: liq.CloseoutTargetMaintenance,
			HardMMBps:  &bps,
		})
		if !errors.Is(err, want) {
			t.Fatalf("NewStateTracker with %d bps: got %v, want %v", bps, err, want)
		}
		if err == nil {
			tr.Close()
		}
	}

	// StateTracker lifecycle + NonMonotonicTimestampError
	grace := uint64(1000)
	tracker, err := liq.NewStateTracker(&liq.MarginCallConfig{
		CureTarget:      liq.CloseoutTargetMaintenance,
		GraceDurationNs: &grace,
	})
	if err != nil {
		t.Fatalf("NewStateTracker: %v", err)
	}
	defer tracker.Close()

	if ct, err := tracker.CureTarget(); err != nil || ct != liq.CloseoutTargetMaintenance {
		t.Fatalf("CureTarget: %v err=%v", ct, err)
	}
	if _, has, err := tracker.LastHealth(); err != nil || has {
		t.Fatalf("expected no last health initially, has=%v err=%v", has, err)
	}
	ph, err := tracker.OnSnapshotWithOpenPositions(osnap, 1000, true)
	if err != nil || ph.Kind != liq.PhaseInactive {
		t.Fatalf("OnSnapshotWithOpenPositions: %+v err=%v", ph, err)
	}
	if h, has, err := tracker.LastHealth(); err != nil || !has || h != liq.HealthHealthy {
		t.Fatalf("LastHealth: %v has=%v err=%v", h, has, err)
	}
	_, err = tracker.OnSnapshot(osnap, 900)
	if !errors.Is(err, liq.ErrNonMonotonicTimestamp) {
		t.Fatalf("expected ErrNonMonotonicTimestamp, got %v", err)
	}
	var monoErr *liq.NonMonotonicTimestampError
	if !errors.As(err, &monoErr) || monoErr.PreviousNs != 1000 || monoErr.NowNs != 900 {
		t.Fatalf("unexpected NonMonotonicTimestampError: %+v", monoErr)
	}

	roSnap := makeSnap(70, 70, 70, 200, 100, true)
	ph, err = tracker.OnSnapshot(roSnap, 1100)
	if err != nil || ph.Kind != liq.PhaseMarginCall {
		t.Fatalf("expected MarginCall phase, got %+v err=%v", ph, err)
	}
	ph, err = tracker.OnSnapshot(roSnap, 2500)
	if err != nil || ph.Kind != liq.PhaseActive {
		t.Fatalf("expected Active phase after grace, got %+v err=%v", ph, err)
	}
	if err := tracker.OnAuctionStarted(901, 5000); err != nil {
		t.Fatalf("OnAuctionStarted: %v", err)
	}
	if ph, err := tracker.Phase(); err != nil || ph.Kind != liq.PhaseAuctionPending || ph.AuctionID != 901 {
		t.Fatalf("Phase: %+v err=%v", ph, err)
	}
	outX, err := tracker.OnCloseoutResult(liq.CloseoutOutcomeTargetMet, false, true)
	if err != nil || outX != liq.XynthexOutcomeUncovered {
		t.Fatalf("OnCloseoutResult: %v err=%v", outX, err)
	}
	if ph, err := tracker.Phase(); err != nil || ph.Kind != liq.PhaseDeficitResolution {
		t.Fatalf("expected DeficitResolution phase, got %+v err=%v", ph, err)
	}
	outX, err = tracker.OnDeficitResolved(liq.CloseOutcomeFlatCovered)
	if err != nil || outX != liq.XynthexOutcomeClosedCovered {
		t.Fatalf("OnDeficitResolved: %v err=%v", outX, err)
	}
}

func TestZeroAllocsWarmedOKPaths(t *testing.T) {
	snap := makeSnap(100, 70, 70, 200, 100, true)
	prev := liq.HealthReduceOnly

	allocsHealthNil := testing.AllocsPerRun(100, func() {
		h, err := liq.AssessHealth(snap, nil)
		if err != nil || h != liq.HealthReduceOnly {
			t.Fatalf("AssessHealth(nil): %v err=%v", h, err)
		}
	})
	if allocsHealthNil != 0 {
		t.Fatalf("expected 0 allocs for AssessHealth(nil), got %v", allocsHealthNil)
	}

	allocsHealthPrev := testing.AllocsPerRun(100, func() {
		h, err := liq.AssessHealth(snap, &prev)
		if err != nil || h != liq.HealthReduceOnly {
			t.Fatalf("AssessHealth(&prev): %v err=%v", h, err)
		}
	})
	if allocsHealthPrev != 0 {
		t.Fatalf("expected 0 allocs for AssessHealth(&prev), got %v", allocsHealthPrev)
	}

	s, err := liq.NewScratch(8, 16, 8)
	if err != nil {
		t.Fatalf("NewScratch: %v", err)
	}
	defer s.Close()

	model, err := liq.NewLinearModel(nil, liq.LinearInstrumentRates{
		IMRateNum: liq.FromInt64(10),
		MMRateNum: liq.FromInt64(5),
		RateDen:   liq.FromInt64(100),
	})
	if err != nil {
		t.Fatalf("NewLinearModel: %v", err)
	}
	defer model.Close()

	pos := []liq.PositionSnapshot{makePos(1, 20, 100, 100)}
	cfg := defaultCloseoutConfig()
	book := liq.BookSnapshot{
		Instruments: []liq.BookInstrument{
			{
				InstrumentID: 1,
				Bids:         []liq.LiquidityLevel{{PriceTicks: liq.FromUint64(100), QtyLots: 20}},
			},
		},
	}

	// Warmup once so C staging buffers and Go intent slice capacity are already sized.
	if _, _, err := s.PlanCloseout(1, 10, 1, 0, snap, nil, pos, nil, cfg, model, book); err != nil {
		t.Fatalf("warmup PlanCloseout: %v", err)
	}

	allocsPlan := testing.AllocsPerRun(100, func() {
		plan, intents, err := s.PlanCloseout(2, 10, 1, 0, snap, nil, pos, nil, cfg, model, book)
		if err != nil || plan.Outcome != liq.CloseoutOutcomeTargetMet || len(intents) != 1 {
			t.Fatalf("PlanCloseout: %+v intents=%d err=%v", plan, len(intents), err)
		}
	})
	if allocsPlan != 0 {
		t.Fatalf("expected 0 allocs for warmed PlanCloseout, got %v", allocsPlan)
	}
}
