package liquidation

import (
	"errors"
	"testing"
)

func TestValidateABIVersionMatrix(t *testing.T) {
	if err := validateABIVersion(0, 1, 0, 1); err != nil {
		t.Fatalf("expected 0.1 == 0.1 to pass, got %v", err)
	}
	for _, tc := range []struct {
		expMaj, expMin, actMaj, actMin uint32
	}{
		{0, 1, 0, 0},
		{0, 1, 0, 2},
		{0, 1, 1, 0},
		{0, 1, 1, 1},
		{1, 1, 1, 0},
		{1, 1, 2, 1},
	} {
		err := validateABIVersion(tc.expMaj, tc.expMin, tc.actMaj, tc.actMin)
		if !errors.Is(err, ErrABIMismatch) {
			t.Fatalf("expected ErrABIMismatch for exp=%d.%d act=%d.%d, got %v",
				tc.expMaj, tc.expMin, tc.actMaj, tc.actMin, err)
		}
	}
	if err := validateABIVersion(1, 1, 1, 2); err != nil {
		t.Fatalf("expected 1.2 >= 1.1 to pass, got %v", err)
	}
}

func TestEvaluateCcpWaterfallBufferTooSmallRetry(t *testing.T) {
	s, err := NewScratch(0, 0, 0)
	if err != nil {
		t.Fatalf("NewScratch: %v", err)
	}
	defer s.Close()

	if s.state.debitsOutCap != 0 {
		t.Fatalf("expected initial debitsOutCap == 0, got %d", s.state.debitsOutCap)
	}

	surv := []SurvivorDFMember{
		{AccountID: 201, ContributionQuanta: FromInt64(100)},
		{AccountID: 202, ContributionQuanta: FromInt64(200)},
	}
	res, debits, err := s.EvaluateCcpWaterfall(
		FromInt64(500), FromInt64(100), FromInt64(50), FromInt64(50), surv,
	)
	if err != nil {
		t.Fatalf("EvaluateCcpWaterfall failed: %v", err)
	}
	if s.state.debitsOutCap < 2 || len(debits) != 2 || res.DebitsCount != 2 {
		t.Fatalf("expected buffer growth and 2 debits, got cap=%d len=%d res=%+v",
			s.state.debitsOutCap, len(debits), res)
	}
}
