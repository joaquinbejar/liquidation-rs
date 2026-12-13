package liquidation

/*
#include <stdlib.h>
#include "shims.h"
*/
import "C"

import (
	"fmt"
	"unsafe"
)

type scratchState struct {
	ptr       *C.liq_scratch_t
	errDetail *C.liq_error_detail_t
	closed    bool

	positionsBuf  *C.liq_position_snapshot_t
	positionsCap  int
	prioritiesBuf *C.liq_collateral_priority_t
	prioritiesCap int
	bookInstrBuf  *C.liq_book_instrument_t
	bookInstrCap  int
	bookLevelsBuf *C.liq_liquidity_level_t
	bookLevelsCap int
	dueInBuf      *C.uint64_t
	dueInCap      int
	dueOutBuf     *C.uint64_t
	dueOutCap     int
	adlInstrBuf   *C.liq_adl_instrument_input_t
	adlInstrCap   int
	adlCandBuf    *C.liq_adl_candidate_t
	adlCandCap    int
	winnersBuf    *C.liq_profitable_account_t
	winnersCap    int
	survivorsBuf  *C.liq_survivor_df_member_t
	survivorsCap  int
	debitsOutBuf  *C.liq_survivor_debit_t
	debitsOutCap  int
	intentsOutBuf *C.liq_intent_t
	intentsOutCap int

	intentsGo []Intent
	dueGo     []uint64
	debitsGo  []SurvivorDebit
}

// Scratch is a copy-safe handle owning reusable native staging buffers and pending plan results.
//
// Returned slices (intents, due-account queues, survivor debits) are backed by Scratch-owned
// buffers and remain valid only until the next call on the same Scratch or Close(). Use
// CloneIntents when retaining intents across calls. Callers must synchronize concurrent
// accesses to the same Scratch externally.
type Scratch struct {
	state *scratchState
}

func ensureCBuf[T any](buf **T, capPtr *int, needed int, elemSize uintptr) error {
	if needed <= *capPtr {
		return nil
	}
	if err := checkSliceAllocLen(needed, elemSize); err != nil {
		return err
	}
	p := C.realloc(unsafe.Pointer(*buf), C.size_t(needed)*C.size_t(elemSize))
	if p == nil {
		return fmt.Errorf("liquidation: C.realloc failed for %d elements", needed)
	}
	*buf = (*T)(p)
	*capPtr = needed
	return nil
}

func freeCBuf[T any](buf **T, capPtr *int) {
	if *buf != nil {
		C.free(unsafe.Pointer(*buf))
		*buf = nil
	}
	*capPtr = 0
}

// NewScratch allocates a reusable Scratch pre-warmed with the requested capacities.
func NewScratch(positionsCap, intentsCap, accountsCap uint) (Scratch, error) {
	if err := checkABIVersion(); err != nil {
		return Scratch{}, err
	}
	errDetail := (*C.liq_error_detail_t)(C.calloc(1, C.sizeof_liq_error_detail_t))
	if errDetail == nil {
		return Scratch{}, fmt.Errorf("liquidation: C.calloc failed for Scratch errDetail")
	}
	var raw *C.liq_scratch_t
	st := C.liq_shim_scratch_create(
		C.size_t(positionsCap),
		C.size_t(intentsCap),
		C.size_t(accountsCap),
		&raw,
		errDetail,
	)
	if st != C.LIQ_STATUS_OK {
		err := decodeError("NewScratch", st, errDetail)
		C.free(unsafe.Pointer(errDetail))
		return Scratch{}, err
	}
	s := Scratch{
		state: &scratchState{
			ptr:       raw,
			errDetail: errDetail,
		},
	}
	if positionsCap > 0 {
		if err := ensureCBuf(&s.state.positionsBuf, &s.state.positionsCap, int(positionsCap), C.sizeof_liq_position_snapshot_t); err != nil {
			_ = s.Close()
			return Scratch{}, err
		}
	}
	if intentsCap > 0 {
		if err := ensureCBuf(&s.state.intentsOutBuf, &s.state.intentsOutCap, int(intentsCap), C.sizeof_liq_intent_t); err != nil {
			_ = s.Close()
			return Scratch{}, err
		}
		s.state.intentsGo = make([]Intent, 0, int(intentsCap))
	}
	if accountsCap > 0 {
		if err := ensureCBuf(&s.state.dueInBuf, &s.state.dueInCap, int(accountsCap), C.sizeof_uint64_t); err != nil {
			_ = s.Close()
			return Scratch{}, err
		}
		if err := ensureCBuf(&s.state.dueOutBuf, &s.state.dueOutCap, int(accountsCap), C.sizeof_uint64_t); err != nil {
			_ = s.Close()
			return Scratch{}, err
		}
		s.state.dueGo = make([]uint64, 0, int(accountsCap))
	}
	return s, nil
}

// Close releases all native Scratch and C staging resources once.
// It is idempotent and safe to call on zero-value or copied handles.
func (s Scratch) Close() error {
	if s.state == nil || s.state.closed {
		return nil
	}
	C.liq_scratch_destroy(s.state.ptr)
	s.state.ptr = nil
	if s.state.errDetail != nil {
		C.free(unsafe.Pointer(s.state.errDetail))
		s.state.errDetail = nil
	}
	freeCBuf(&s.state.positionsBuf, &s.state.positionsCap)
	freeCBuf(&s.state.prioritiesBuf, &s.state.prioritiesCap)
	freeCBuf(&s.state.bookInstrBuf, &s.state.bookInstrCap)
	freeCBuf(&s.state.bookLevelsBuf, &s.state.bookLevelsCap)
	freeCBuf(&s.state.dueInBuf, &s.state.dueInCap)
	freeCBuf(&s.state.dueOutBuf, &s.state.dueOutCap)
	freeCBuf(&s.state.adlInstrBuf, &s.state.adlInstrCap)
	freeCBuf(&s.state.adlCandBuf, &s.state.adlCandCap)
	freeCBuf(&s.state.winnersBuf, &s.state.winnersCap)
	freeCBuf(&s.state.survivorsBuf, &s.state.survivorsCap)
	freeCBuf(&s.state.debitsOutBuf, &s.state.debitsOutCap)
	freeCBuf(&s.state.intentsOutBuf, &s.state.intentsOutCap)
	s.state.intentsGo = nil
	s.state.dueGo = nil
	s.state.debitsGo = nil
	s.state.closed = true
	return nil
}

// IsClosed reports whether the handle is zero-value or has been closed.
func (s Scratch) IsClosed() bool {
	return s.state == nil || s.state.closed
}

// IntentsCap returns the current C-allocated intent output buffer capacity.
func (s Scratch) IntentsCap() int {
	if s.IsClosed() {
		return 0
	}
	return s.state.intentsOutCap
}

// IsPoisoned reports whether the Scratch was poisoned by an earlier internal Rust panic.
func (s Scratch) IsPoisoned() (bool, error) {
	if s.IsClosed() {
		return false, ErrClosed
	}
	res := C.liq_shim_scratch_is_poisoned(s.state.ptr, s.state.errDetail)
	if res.status != C.LIQ_STATUS_OK {
		return false, decodeError("Scratch.IsPoisoned", res.status, s.state.errDetail)
	}
	return res.flag != 0, nil
}

// Clear discards any pending plan result while retaining native heap capacity.
func (s Scratch) Clear() error {
	if s.IsClosed() {
		return ErrClosed
	}
	st := C.liq_shim_scratch_clear(s.state.ptr, s.state.errDetail)
	if st != C.LIQ_STATUS_OK {
		return decodeError("Scratch.Clear", st, s.state.errDetail)
	}
	return nil
}

// ---- Staging Helpers (C-allocated memory, cgocheck2-safe, 0 Go heap allocs after warmup) ----

func (s Scratch) stagePositions(positions []PositionSnapshot) (*C.liq_position_snapshot_t, C.size_t, error) {
	n := len(positions)
	if n == 0 {
		return nil, 0, nil
	}
	if err := ensureCBuf(&s.state.positionsBuf, &s.state.positionsCap, n, C.sizeof_liq_position_snapshot_t); err != nil {
		return nil, 0, err
	}
	dst := unsafe.Slice(s.state.positionsBuf, n)
	for i := range positions {
		dst[i] = positions[i].toC()
	}
	return s.state.positionsBuf, C.size_t(n), nil
}

func (s Scratch) stagePriorities(priorities []CollateralPriority) (*C.liq_collateral_priority_t, C.size_t, error) {
	n := len(priorities)
	if n == 0 {
		return nil, 0, nil
	}
	if err := ensureCBuf(&s.state.prioritiesBuf, &s.state.prioritiesCap, n, C.sizeof_liq_collateral_priority_t); err != nil {
		return nil, 0, err
	}
	dst := unsafe.Slice(s.state.prioritiesBuf, n)
	for i := range priorities {
		dst[i] = priorities[i].toC()
	}
	return s.state.prioritiesBuf, C.size_t(n), nil
}

func (s Scratch) stageBook(book BookSnapshot) (*C.liq_book_instrument_t, C.size_t, error) {
	nInstr := len(book.Instruments)
	if nInstr == 0 {
		return nil, 0, nil
	}
	totalLevels := 0
	for i := range book.Instruments {
		totalLevels += len(book.Instruments[i].Bids) + len(book.Instruments[i].Asks)
	}
	if err := ensureCBuf(&s.state.bookInstrBuf, &s.state.bookInstrCap, nInstr, C.sizeof_liq_book_instrument_t); err != nil {
		return nil, 0, err
	}
	if totalLevels > 0 {
		if err := ensureCBuf(&s.state.bookLevelsBuf, &s.state.bookLevelsCap, totalLevels, C.sizeof_liq_liquidity_level_t); err != nil {
			return nil, 0, err
		}
	}
	instrs := unsafe.Slice(s.state.bookInstrBuf, nInstr)
	var levels []C.liq_liquidity_level_t
	if totalLevels > 0 {
		levels = unsafe.Slice(s.state.bookLevelsBuf, totalLevels)
	}
	offset := 0
	for i := range book.Instruments {
		src := &book.Instruments[i]
		var bidsPtr *C.liq_liquidity_level_t
		if nb := len(src.Bids); nb > 0 {
			bidsPtr = &levels[offset]
			for j := range src.Bids {
				levels[offset+j] = C.liq_liquidity_level_t{
					price_ticks: u128ToC(src.Bids[j].PriceTicks),
					qty_lots:    C.uint64_t(src.Bids[j].QtyLots),
				}
			}
			offset += nb
		}
		var asksPtr *C.liq_liquidity_level_t
		if na := len(src.Asks); na > 0 {
			asksPtr = &levels[offset]
			for j := range src.Asks {
				levels[offset+j] = C.liq_liquidity_level_t{
					price_ticks: u128ToC(src.Asks[j].PriceTicks),
					qty_lots:    C.uint64_t(src.Asks[j].QtyLots),
				}
			}
			offset += na
		}
		instrs[i] = C.liq_book_instrument_t{
			instrument_id: C.uint64_t(src.InstrumentID),
			bids:          bidsPtr,
			bids_len:      C.size_t(len(src.Bids)),
			asks:          asksPtr,
			asks_len:      C.size_t(len(src.Asks)),
		}
	}
	return s.state.bookInstrBuf, C.size_t(nInstr), nil
}

func (s Scratch) stageADLInstruments(instruments []ADLInstrumentInput) (*C.liq_adl_instrument_input_t, C.size_t, error) {
	nInstr := len(instruments)
	if nInstr == 0 {
		return nil, 0, nil
	}
	totalCands := 0
	for i := range instruments {
		totalCands += len(instruments[i].Candidates)
	}
	if err := ensureCBuf(&s.state.adlInstrBuf, &s.state.adlInstrCap, nInstr, C.sizeof_liq_adl_instrument_input_t); err != nil {
		return nil, 0, err
	}
	if totalCands > 0 {
		if err := ensureCBuf(&s.state.adlCandBuf, &s.state.adlCandCap, totalCands, C.sizeof_liq_adl_candidate_t); err != nil {
			return nil, 0, err
		}
	}
	instrs := unsafe.Slice(s.state.adlInstrBuf, nInstr)
	var cands []C.liq_adl_candidate_t
	if totalCands > 0 {
		cands = unsafe.Slice(s.state.adlCandBuf, totalCands)
	}
	offset := 0
	for i := range instruments {
		src := &instruments[i]
		var candPtr *C.liq_adl_candidate_t
		if nc := len(src.Candidates); nc > 0 {
			candPtr = &cands[offset]
			for j := range src.Candidates {
				cands[offset+j] = src.Candidates[j].toC()
			}
			offset += nc
		}
		instrs[i] = C.liq_adl_instrument_input_t{
			instrument_id:     C.uint64_t(src.InstrumentID),
			bankrupt_qty_lots: C.int64_t(src.BankruptQtyLots),
			lot_size:          C.uint64_t(src.LotSize),
			is_option:         boolToU8(src.IsOption),
			mark_price_ticks:  u128ToC(src.MarkPriceTicks),
			contract_num:      i128ToC(src.ContractNum),
			contract_den:      i128ToC(src.ContractDen),
			candidates:        candPtr,
			candidates_len:    C.size_t(len(src.Candidates)),
		}
	}
	return s.state.adlInstrBuf, C.size_t(nInstr), nil
}

func (s Scratch) decodeIntentsFromC(n int) []Intent {
	if n == 0 {
		return s.state.intentsGo[:0]
	}
	if cap(s.state.intentsGo) < n {
		s.state.intentsGo = make([]Intent, n)
	} else {
		s.state.intentsGo = s.state.intentsGo[:n]
	}
	src := unsafe.Slice(s.state.intentsOutBuf, n)
	for i := 0; i < n; i++ {
		decodeIntentInto(&src[i], &s.state.intentsGo[i])
	}
	return s.state.intentsGo
}

func (s Scratch) decodeDueFromC(n int) []uint64 {
	if n == 0 {
		return s.state.dueGo[:0]
	}
	if cap(s.state.dueGo) < n {
		s.state.dueGo = make([]uint64, n)
	} else {
		s.state.dueGo = s.state.dueGo[:n]
	}
	src := unsafe.Slice(s.state.dueOutBuf, n)
	for i := 0; i < n; i++ {
		s.state.dueGo[i] = uint64(src[i])
	}
	return s.state.dueGo
}

func (s Scratch) decodeDebitsFromC(n int) []SurvivorDebit {
	if n == 0 {
		return s.state.debitsGo[:0]
	}
	if cap(s.state.debitsGo) < n {
		s.state.debitsGo = make([]SurvivorDebit, n)
	} else {
		s.state.debitsGo = s.state.debitsGo[:n]
	}
	src := unsafe.Slice(s.state.debitsOutBuf, n)
	for i := 0; i < n; i++ {
		s.state.debitsGo[i] = SurvivorDebit{
			AccountID:   uint64(src[i].account_id),
			DebitQuanta: i128FromC(src[i].debit_quanta),
		}
	}
	return s.state.debitsGo
}

func (s Scratch) finishIntentPlan(op string, st C.liq_status_t, needed C.size_t, resultGen C.uint64_t) ([]Intent, error) {
	if st == C.LIQ_STATUS_OK {
		return s.decodeIntentsFromC(int(needed)), nil
	}
	if st == C.LIQ_STATUS_BUFFER_TOO_SMALL {
		n := int(needed)
		if err := ensureCBuf(&s.state.intentsOutBuf, &s.state.intentsOutCap, n, C.sizeof_liq_intent_t); err != nil {
			return nil, err
		}
		cp := C.liq_shim_scratch_copy_intents(
			s.state.ptr,
			resultGen,
			s.state.intentsOutBuf,
			C.size_t(s.state.intentsOutCap),
			0,
			s.state.errDetail,
		)
		if cp.status != C.LIQ_STATUS_OK {
			return nil, decodeError(op+".copy_intents", cp.status, s.state.errDetail)
		}
		return s.decodeIntentsFromC(int(cp.intents_len)), nil
	}
	return nil, decodeError(op, st, s.state.errDetail)
}

// ---- Planning & Retrieval Methods ----

// PlanBatch executes Phase 1 ONLY: emits CancelRestingOrders intents for dueAccounts in
// deterministic ascending order and returns the BatchPlan, intents, and deduplicated due queue.
func (s Scratch) PlanBatch(dueAccounts []uint64, startIntentID uint64) (BatchPlan, []Intent, []uint64, error) {
	if s.IsClosed() {
		return BatchPlan{}, nil, nil, ErrClosed
	}
	var dueInPtr *C.uint64_t
	var dueInLen C.size_t
	if n := len(dueAccounts); n > 0 {
		if err := ensureCBuf(&s.state.dueInBuf, &s.state.dueInCap, n, C.sizeof_uint64_t); err != nil {
			return BatchPlan{}, nil, nil, err
		}
		dst := unsafe.Slice(s.state.dueInBuf, n)
		for i := range dueAccounts {
			dst[i] = C.uint64_t(dueAccounts[i])
		}
		dueInPtr = s.state.dueInBuf
		dueInLen = C.size_t(n)
	}
	res := C.liq_shim_plan_batch(
		s.state.ptr,
		dueInPtr,
		dueInLen,
		C.uint64_t(startIntentID),
		s.state.intentsOutBuf,
		C.size_t(s.state.intentsOutCap),
		s.state.dueOutBuf,
		C.size_t(s.state.dueOutCap),
		s.state.errDetail,
	)
	plan := batchPlanFromC(res.plan)
	if res.status == C.LIQ_STATUS_OK {
		return plan, s.decodeIntentsFromC(int(res.intents_len)), s.decodeDueFromC(int(res.due_len)), nil
	}
	if res.status == C.LIQ_STATUS_BUFFER_TOO_SMALL {
		nIntents := int(res.intents_len)
		nDue := int(res.due_len)
		if err := ensureCBuf(&s.state.intentsOutBuf, &s.state.intentsOutCap, nIntents, C.sizeof_liq_intent_t); err != nil {
			return BatchPlan{}, nil, nil, err
		}
		if err := ensureCBuf(&s.state.dueOutBuf, &s.state.dueOutCap, nDue, C.sizeof_uint64_t); err != nil {
			return BatchPlan{}, nil, nil, err
		}
		var intents []Intent
		if nIntents > 0 {
			cpIntents := C.liq_shim_scratch_copy_intents(
				s.state.ptr,
				res.plan.result_gen,
				s.state.intentsOutBuf,
				C.size_t(s.state.intentsOutCap),
				0,
				s.state.errDetail,
			)
			if cpIntents.status != C.LIQ_STATUS_OK {
				return BatchPlan{}, nil, nil, decodeError("Scratch.PlanBatch.copy_intents", cpIntents.status, s.state.errDetail)
			}
			intents = s.decodeIntentsFromC(int(cpIntents.intents_len))
		} else {
			intents = s.decodeIntentsFromC(0)
		}
		var due []uint64
		if nDue > 0 {
			cpDue := C.liq_shim_scratch_copy_batch_queue(
				s.state.ptr,
				res.plan.result_gen,
				s.state.dueOutBuf,
				C.size_t(s.state.dueOutCap),
				s.state.errDetail,
			)
			if cpDue.status != C.LIQ_STATUS_OK {
				return BatchPlan{}, nil, nil, decodeError("Scratch.PlanBatch.copy_batch_queue", cpDue.status, s.state.errDetail)
			}
			due = s.decodeDueFromC(int(cpDue.len))
		} else {
			due = s.decodeDueFromC(0)
		}
		return plan, intents, due, nil
	}
	return BatchPlan{}, nil, nil, decodeError("Scratch.PlanBatch", res.status, s.state.errDetail)
}

// PlanCloseout evaluates Stage 2 (collateral waterfall) and Stage 3 (position closeout)
// for one account on its confirmed ledger snapshot.
func (s Scratch) PlanCloseout(
	planID uint64,
	accountID uint64,
	confirmedSeq uint64,
	openOrdersCount uint32,
	snapshot AccountSnapshot,
	previousHealth *AccountHealth,
	positions []PositionSnapshot,
	priorities []CollateralPriority,
	config CloseoutConfig,
	model LinearModel,
	book BookSnapshot,
) (CloseoutPlan, []Intent, error) {
	if s.IsClosed() || model.IsClosed() {
		return CloseoutPlan{}, nil, ErrClosed
	}
	posPtr, posLen, err := s.stagePositions(positions)
	if err != nil {
		return CloseoutPlan{}, nil, err
	}
	prioPtr, prioLen, err := s.stagePriorities(priorities)
	if err != nil {
		return CloseoutPlan{}, nil, err
	}
	bookPtr, bookLen, err := s.stageBook(book)
	if err != nil {
		return CloseoutPlan{}, nil, err
	}
	var hasPrev C.uint8_t
	var prevC C.uint32_t
	if previousHealth != nil {
		hasPrev = 1
		prevC = C.uint32_t(*previousHealth)
	}
	res := C.liq_shim_plan_closeout(
		s.state.ptr,
		C.uint64_t(planID),
		C.uint64_t(accountID),
		C.uint64_t(confirmedSeq),
		C.uint32_t(openOrdersCount),
		snapshot.toC(),
		hasPrev,
		prevC,
		posPtr,
		posLen,
		prioPtr,
		prioLen,
		config.toC(),
		model.state.ptr,
		bookPtr,
		bookLen,
		s.state.intentsOutBuf,
		C.size_t(s.state.intentsOutCap),
		s.state.errDetail,
	)
	intents, err := s.finishIntentPlan("Scratch.PlanCloseout", res.status, res.intents_len, res.plan.result_gen)
	if err != nil {
		return CloseoutPlan{}, nil, err
	}
	return closeoutPlanFromC(res.plan), intents, nil
}

// PlanCloseoutForPhase is the phase-aware variant of PlanCloseout honoring PhaseState.
func (s Scratch) PlanCloseoutForPhase(
	planID uint64,
	accountID uint64,
	confirmedSeq uint64,
	openOrdersCount uint32,
	snapshot AccountSnapshot,
	previousHealth *AccountHealth,
	phase PhaseState,
	positions []PositionSnapshot,
	priorities []CollateralPriority,
	config CloseoutConfig,
	model LinearModel,
	book BookSnapshot,
) (CloseoutPlan, []Intent, error) {
	if s.IsClosed() || model.IsClosed() {
		return CloseoutPlan{}, nil, ErrClosed
	}
	posPtr, posLen, err := s.stagePositions(positions)
	if err != nil {
		return CloseoutPlan{}, nil, err
	}
	prioPtr, prioLen, err := s.stagePriorities(priorities)
	if err != nil {
		return CloseoutPlan{}, nil, err
	}
	bookPtr, bookLen, err := s.stageBook(book)
	if err != nil {
		return CloseoutPlan{}, nil, err
	}
	var hasPrev C.uint8_t
	var prevC C.uint32_t
	if previousHealth != nil {
		hasPrev = 1
		prevC = C.uint32_t(*previousHealth)
	}
	res := C.liq_shim_plan_closeout_for_phase(
		s.state.ptr,
		C.uint64_t(planID),
		C.uint64_t(accountID),
		C.uint64_t(confirmedSeq),
		C.uint32_t(openOrdersCount),
		snapshot.toC(),
		hasPrev,
		prevC,
		phase.toC(),
		posPtr,
		posLen,
		prioPtr,
		prioLen,
		config.toC(),
		model.state.ptr,
		bookPtr,
		bookLen,
		s.state.intentsOutBuf,
		C.size_t(s.state.intentsOutCap),
		s.state.errDetail,
	)
	intents, err := s.finishIntentPlan("Scratch.PlanCloseoutForPhase", res.status, res.intents_len, res.plan.result_gen)
	if err != nil {
		return CloseoutPlan{}, nil, err
	}
	return closeoutPlanFromC(res.plan), intents, nil
}

// PlanCollateralWaterfall plans Stage-2 multi-asset spot collateral waterfall sales.
func (s Scratch) PlanCollateralWaterfall(
	accountID uint64,
	priorities []CollateralPriority,
	book BookSnapshot,
	initialMMShortfall I128,
	initialCashShortfall I128,
	maxLevels uint,
	takerFeeNum I128,
	takerFeeDen I128,
	startIntentID uint64,
) (WaterfallSummary, []Intent, error) {
	if s.IsClosed() {
		return WaterfallSummary{}, nil, ErrClosed
	}
	prioPtr, prioLen, err := s.stagePriorities(priorities)
	if err != nil {
		return WaterfallSummary{}, nil, err
	}
	bookPtr, bookLen, err := s.stageBook(book)
	if err != nil {
		return WaterfallSummary{}, nil, err
	}
	res := C.liq_shim_plan_collateral_waterfall(
		s.state.ptr,
		C.uint64_t(accountID),
		prioPtr,
		prioLen,
		bookPtr,
		bookLen,
		i128ToC(initialMMShortfall),
		i128ToC(initialCashShortfall),
		C.size_t(maxLevels),
		i128ToC(takerFeeNum),
		i128ToC(takerFeeDen),
		C.uint64_t(startIntentID),
		s.state.intentsOutBuf,
		C.size_t(s.state.intentsOutCap),
		s.state.errDetail,
	)
	intents, err := s.finishIntentPlan("Scratch.PlanCollateralWaterfall", res.status, res.intents_len, res.summary.result_gen)
	if err != nil {
		return WaterfallSummary{}, nil, err
	}
	return waterfallSummaryFromC(res.summary), intents, nil
}

// PlanADL plans atomic ADL closeout intents across instruments using the configured ADLPolicy.
func (s Scratch) PlanADL(
	planID uint64,
	bankruptAccount uint64,
	confirmedSeq uint64,
	openOrdersCount uint32,
	positionsForDigest []PositionSnapshot,
	yRequested I128,
	instruments []ADLInstrumentInput,
	policy ADLPolicy,
) (ADLPlan, []Intent, error) {
	if s.IsClosed() {
		return ADLPlan{}, nil, ErrClosed
	}
	posPtr, posLen, err := s.stagePositions(positionsForDigest)
	if err != nil {
		return ADLPlan{}, nil, err
	}
	instrPtr, instrLen, err := s.stageADLInstruments(instruments)
	if err != nil {
		return ADLPlan{}, nil, err
	}
	res := C.liq_shim_plan_adl(
		s.state.ptr,
		C.uint64_t(planID),
		C.uint64_t(bankruptAccount),
		C.uint64_t(confirmedSeq),
		C.uint32_t(openOrdersCount),
		posPtr,
		posLen,
		i128ToC(yRequested),
		instrPtr,
		instrLen,
		policy.toC(),
		s.state.intentsOutBuf,
		C.size_t(s.state.intentsOutCap),
		s.state.errDetail,
	)
	intents, err := s.finishIntentPlan("Scratch.PlanADL", res.status, res.intents_len, res.plan.result_gen)
	if err != nil {
		return ADLPlan{}, nil, err
	}
	return adlPlanFromC(res.plan), intents, nil
}

// PlanSocializedLoss computes floored proportional haircuts across profitable winner accounts.
func (s Scratch) PlanSocializedLoss(
	yDeficit I128,
	winners []ProfitableAccount,
	residualPolicy SocializedResidualPolicy,
	startIntentID uint64,
) (SocializedLossSummary, []Intent, error) {
	if s.IsClosed() {
		return SocializedLossSummary{}, nil, ErrClosed
	}
	var winnersPtr *C.liq_profitable_account_t
	var winnersLen C.size_t
	if n := len(winners); n > 0 {
		if err := ensureCBuf(&s.state.winnersBuf, &s.state.winnersCap, n, C.sizeof_liq_profitable_account_t); err != nil {
			return SocializedLossSummary{}, nil, err
		}
		dst := unsafe.Slice(s.state.winnersBuf, n)
		for i := range winners {
			dst[i] = C.liq_profitable_account_t{
				account_id:    C.uint64_t(winners[i].AccountID),
				profit_quanta: i128ToC(winners[i].ProfitQuanta),
			}
		}
		winnersPtr = s.state.winnersBuf
		winnersLen = C.size_t(n)
	}
	res := C.liq_shim_plan_socialized_loss(
		s.state.ptr,
		i128ToC(yDeficit),
		winnersPtr,
		winnersLen,
		C.uint32_t(residualPolicy),
		C.uint64_t(startIntentID),
		s.state.intentsOutBuf,
		C.size_t(s.state.intentsOutCap),
		s.state.errDetail,
	)
	intents, err := s.finishIntentPlan("Scratch.PlanSocializedLoss", res.status, res.intents_len, res.summary.result_gen)
	if err != nil {
		return SocializedLossSummary{}, nil, err
	}
	return socializedSummaryFromC(res.summary), intents, nil
}

// EvaluateCcpWaterfall evaluates [DefaulterIm, DefaulterDf, CcpSitg, SurvivorsDfProRata].
func (s Scratch) EvaluateCcpWaterfall(
	deficit I128,
	defaulterIM I128,
	defaulterDF I128,
	ccpSITG I128,
	survivors []SurvivorDFMember,
) (CCPWaterfallResult, []SurvivorDebit, error) {
	if s.IsClosed() {
		return CCPWaterfallResult{}, nil, ErrClosed
	}
	var survPtr *C.liq_survivor_df_member_t
	var survLen C.size_t
	if n := len(survivors); n > 0 {
		if err := ensureCBuf(&s.state.survivorsBuf, &s.state.survivorsCap, n, C.sizeof_liq_survivor_df_member_t); err != nil {
			return CCPWaterfallResult{}, nil, err
		}
		dst := unsafe.Slice(s.state.survivorsBuf, n)
		for i := range survivors {
			dst[i] = C.liq_survivor_df_member_t{
				account_id:          C.uint64_t(survivors[i].AccountID),
				contribution_quanta: i128ToC(survivors[i].ContributionQuanta),
			}
		}
		survPtr = s.state.survivorsBuf
		survLen = C.size_t(n)
	}
	res := C.liq_shim_evaluate_ccp_waterfall(
		s.state.ptr,
		i128ToC(deficit),
		i128ToC(defaulterIM),
		i128ToC(defaulterDF),
		i128ToC(ccpSITG),
		survPtr,
		survLen,
		s.state.debitsOutBuf,
		C.size_t(s.state.debitsOutCap),
		s.state.errDetail,
	)
	out := ccpResultFromC(res.result)
	if res.status == C.LIQ_STATUS_OK {
		return out, s.decodeDebitsFromC(int(res.debits_len)), nil
	}
	if res.status == C.LIQ_STATUS_BUFFER_TOO_SMALL {
		n := int(res.debits_len)
		if err := ensureCBuf(&s.state.debitsOutBuf, &s.state.debitsOutCap, n, C.sizeof_liq_survivor_debit_t); err != nil {
			return CCPWaterfallResult{}, nil, err
		}
		cp := C.liq_shim_scratch_copy_ccp_debits(
			s.state.ptr,
			res.result.result_gen,
			s.state.debitsOutBuf,
			C.size_t(s.state.debitsOutCap),
			s.state.errDetail,
		)
		if cp.status != C.LIQ_STATUS_OK {
			return CCPWaterfallResult{}, nil, decodeError("Scratch.EvaluateCcpWaterfall.copy_ccp_debits", cp.status, s.state.errDetail)
		}
		return out, s.decodeDebitsFromC(int(cp.len)), nil
	}
	return CCPWaterfallResult{}, nil, decodeError("Scratch.EvaluateCcpWaterfall", res.status, s.state.errDetail)
}

// CopyIntents copies pending intents stored in Scratch for expectedResultGen without re-running the planner.
func (s Scratch) CopyIntents(expectedResultGen uint64) ([]Intent, PlanMeta, error) {
	if s.IsClosed() {
		return nil, PlanMeta{}, ErrClosed
	}
	res := C.liq_shim_scratch_copy_intents(
		s.state.ptr,
		C.uint64_t(expectedResultGen),
		s.state.intentsOutBuf,
		C.size_t(s.state.intentsOutCap),
		1,
		s.state.errDetail,
	)
	if res.status == C.LIQ_STATUS_BUFFER_TOO_SMALL {
		n := int(res.intents_len)
		if err := ensureCBuf(&s.state.intentsOutBuf, &s.state.intentsOutCap, n, C.sizeof_liq_intent_t); err != nil {
			return nil, PlanMeta{}, err
		}
		res = C.liq_shim_scratch_copy_intents(
			s.state.ptr,
			C.uint64_t(expectedResultGen),
			s.state.intentsOutBuf,
			C.size_t(s.state.intentsOutCap),
			1,
			s.state.errDetail,
		)
	}
	if res.status != C.LIQ_STATUS_OK {
		return nil, PlanMeta{}, decodeError("Scratch.CopyIntents", res.status, s.state.errDetail)
	}
	return s.decodeIntentsFromC(int(res.intents_len)), planMetaFromC(res.meta), nil
}

// CopyBatchQueue copies the pending Phase-1 due-account queue for expectedResultGen.
func (s Scratch) CopyBatchQueue(expectedResultGen uint64) ([]uint64, error) {
	if s.IsClosed() {
		return nil, ErrClosed
	}
	res := C.liq_shim_scratch_copy_batch_queue(
		s.state.ptr,
		C.uint64_t(expectedResultGen),
		s.state.dueOutBuf,
		C.size_t(s.state.dueOutCap),
		s.state.errDetail,
	)
	if res.status == C.LIQ_STATUS_BUFFER_TOO_SMALL {
		n := int(res.len)
		if err := ensureCBuf(&s.state.dueOutBuf, &s.state.dueOutCap, n, C.sizeof_uint64_t); err != nil {
			return nil, err
		}
		res = C.liq_shim_scratch_copy_batch_queue(
			s.state.ptr,
			C.uint64_t(expectedResultGen),
			s.state.dueOutBuf,
			C.size_t(s.state.dueOutCap),
			s.state.errDetail,
		)
	}
	if res.status != C.LIQ_STATUS_OK {
		return nil, decodeError("Scratch.CopyBatchQueue", res.status, s.state.errDetail)
	}
	return s.decodeDueFromC(int(res.len)), nil
}

// CopyCcpDebits copies survivor default-fund debits computed by EvaluateCcpWaterfall for expectedResultGen.
func (s Scratch) CopyCcpDebits(expectedResultGen uint64) ([]SurvivorDebit, error) {
	if s.IsClosed() {
		return nil, ErrClosed
	}
	res := C.liq_shim_scratch_copy_ccp_debits(
		s.state.ptr,
		C.uint64_t(expectedResultGen),
		s.state.debitsOutBuf,
		C.size_t(s.state.debitsOutCap),
		s.state.errDetail,
	)
	if res.status == C.LIQ_STATUS_BUFFER_TOO_SMALL {
		n := int(res.len)
		if err := ensureCBuf(&s.state.debitsOutBuf, &s.state.debitsOutCap, n, C.sizeof_liq_survivor_debit_t); err != nil {
			return nil, err
		}
		res = C.liq_shim_scratch_copy_ccp_debits(
			s.state.ptr,
			C.uint64_t(expectedResultGen),
			s.state.debitsOutBuf,
			C.size_t(s.state.debitsOutCap),
			s.state.errDetail,
		)
	}
	if res.status != C.LIQ_STATUS_OK {
		return nil, decodeError("Scratch.CopyCcpDebits", res.status, s.state.errDetail)
	}
	return s.decodeDebitsFromC(int(res.len)), nil
}
