package liquidation_test

import (
	"testing"

	liq "github.com/joaquinbejar/liquidation-rs/liquidation-go"
)

func BenchmarkAssessHealth(b *testing.B) {
	snap := makeSnap(100, 70, 70, 200, 100, true)
	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, err := liq.AssessHealth(snap, nil); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkLinearLiquidationPrice(b *testing.B) {
	p := liq.LinearPositionParams{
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
	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, err := liq.LinearLiquidationPrice(p); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkLinearModelMarginFor(b *testing.B) {
	model, err := liq.NewLinearModel(nil, liq.LinearInstrumentRates{
		IMRateNum: liq.FromInt64(10),
		MMRateNum: liq.FromInt64(5),
		RateDen:   liq.FromInt64(100),
	})
	if err != nil {
		b.Fatal(err)
	}
	defer model.Close()

	pos := []liq.PositionSnapshot{
		makePos(1, 10, 100, 100),
		makePos(2, -5, 200, 200),
		makePos(3, 8, 150, 150),
	}
	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, err := model.MarginFor(pos); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkPlanCloseout(b *testing.B) {
	s, err := liq.NewScratch(8, 16, 8)
	if err != nil {
		b.Fatal(err)
	}
	defer s.Close()

	model, err := liq.NewLinearModel(nil, liq.LinearInstrumentRates{
		IMRateNum: liq.FromInt64(10),
		MMRateNum: liq.FromInt64(5),
		RateDen:   liq.FromInt64(100),
	})
	if err != nil {
		b.Fatal(err)
	}
	defer model.Close()

	snap := makeSnap(100, 70, 70, 200, 100, true)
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

	// Warmup
	if _, _, err := s.PlanCloseout(1, 10, 1, 0, snap, nil, pos, nil, cfg, model, book); err != nil {
		b.Fatal(err)
	}

	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, _, err := s.PlanCloseout(uint64(i+2), 10, 1, 0, snap, nil, pos, nil, cfg, model, book); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkPlanBatch(b *testing.B) {
	s, err := liq.NewScratch(8, 32, 32)
	if err != nil {
		b.Fatal(err)
	}
	defer s.Close()

	due := []uint64{10, 20, 30, 40, 50, 60, 70, 80}
	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, _, _, err := s.PlanBatch(due, 1); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkPlanADL(b *testing.B) {
	s, err := liq.NewScratch(8, 16, 16)
	if err != nil {
		b.Fatal(err)
	}
	defer s.Close()

	instr := []liq.ADLInstrumentInput{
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
	pol := liq.ADLPolicy{
		Kind:        liq.ADLPolicyADR0014,
		MaxShiftNum: liq.FromInt64(1),
		MaxShiftDen: liq.FromInt64(2),
	}

	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, _, err := s.PlanADL(1, 2, 1, 0, nil, liq.FromInt64(100), instr, pol); err != nil {
			b.Fatal(err)
		}
	}
}

func BenchmarkInsuranceFundApplyDraw(b *testing.B) {
	fund, err := liq.NewInsuranceFund(liq.FromInt64(1_000_000_000), nil, 16, 0)
	if err != nil {
		b.Fatal(err)
	}
	defer fund.Close()

	b.ReportAllocs()
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, _, _, err := fund.ApplyDraw(5, liq.FromInt64(1), uint64(i+1)); err != nil {
			b.Fatal(err)
		}
	}
}
