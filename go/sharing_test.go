// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"context"
	"encoding/binary"
	"errors"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// sharedSession is the server's side of one connection that several callers use. It runs the statements in their order as a
// session does, a BEGIN refused while a transaction is open, and answers nothing from the statement at the place hold until
// release, which answers all that came meanwhile in one write, so the client reads those answers before any caller goes on:
//
//	COMMIT          ends the transaction, or fails and ends it while refusals remain
//	FAIL            fails and leaves the transaction
//	LOSE            fails and ends the transaction
//	anything else   an affected count of 1
//
// One cancelled before it ran is answered so, a COMMIT with its transaction ended.
type sharedSession struct {
	t         *testing.T
	p         *peer
	mu        sync.Mutex
	hold      int
	refusals  int
	open      bool
	got       []string
	waiting   []sharedStatement
	cancelled map[uint32]bool
}

type sharedStatement struct {
	id  uint32
	mql string
}

// share connects a client to a sharedSession.
func share(t *testing.T, hold, refusals int) (*mnemic.Conn, *sharedSession) {
	t.Helper()
	conn, p := newFakeServer(t).open(nil)
	s := &sharedSession{t: t, p: p, hold: hold, refusals: refusals, cancelled: map[uint32]bool{}}
	go s.serve()
	return conn, s
}

func (s *sharedSession) serve() {
	for {
		_ = s.p.nc.SetReadDeadline(time.Now().Add(30 * time.Second))
		n, err := s.p.nc.Read(s.p.buf)
		if err != nil {
			return
		}
		s.p.reader.Feed(s.p.buf[:n])
		s.mu.Lock()
		for {
			frame, ok, err := s.p.reader.Next()
			if err != nil || !ok {
				break
			}
			id := binary.LittleEndian.Uint32(frame.Body)
			switch frame.Opcode {
			case protocol.OpCancelRequest:
				s.cancelled[id] = true
			case protocol.OpExecuteMql:
				length := binary.LittleEndian.Uint32(frame.Body[5:])
				mql := string(frame.Body[9 : 9+length])
				s.got = append(s.got, mql)
				s.waiting = append(s.waiting, sharedStatement{id, mql})
			}
		}
		if s.hold < 0 || len(s.got) <= s.hold {
			s.answer()
		}
		s.mu.Unlock()
	}
}

// answer runs what waits and answers it in one write; the caller holds mu.
func (s *sharedSession) answer() {
	var out []byte
	for _, st := range s.waiting {
		out = append(out, s.run(st)...)
	}
	s.waiting = nil
	_, _ = s.p.nc.Write(out)
}

func (s *sharedSession) run(st sharedStatement) []byte {
	refuse := func(class protocol.ErrorClass, code string) []byte {
		return kit.Error(st.id, s.state(), class, code, st.mql+" failed.")
	}
	word, _, _ := strings.Cut(st.mql, " ")
	if s.cancelled[st.id] {
		s.open = s.open && word != "COMMIT"
		return refuse(protocol.ClassCancellation, "CANCELLED")
	}
	switch word {
	case "BEGIN":
		if s.open {
			return refuse(protocol.ClassUser, "INVALID_TRANSACTION_STATE")
		}
		s.open = true
		return beginOk(st.id)
	case "COMMIT", "ROLLBACK":
		if !s.open {
			return refuse(protocol.ClassUser, "INVALID_TRANSACTION_STATE")
		}
		s.open = false
		if word == "COMMIT" && s.refusals > 0 {
			s.refusals--
			return refuse(protocol.ClassConflict, "SERIALIZATION_CONFLICT")
		}
		return kit.MqlOk(st.id, 0, -1, "")
	case "FAIL", "LOSE":
		s.open = s.open && word != "LOSE"
		return refuse(protocol.ClassUser, "COLLECTION_NOT_FOUND")
	}
	return kit.MqlOk(st.id, s.state(), 1, "")
}

func (s *sharedSession) state() protocol.SessionState {
	if s.open {
		return protocol.SessionTransaction
	}
	return 0
}

// arrived waits until n statements came.
func (s *sharedSession) arrived(n int) {
	s.t.Helper()
	eventually(s.t, "the statement", func() bool { return len(s.statements()) >= n })
}

func (s *sharedSession) statements() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.got)
}

// release answers what came since hold, and everything after it at once.
func (s *sharedSession) release() {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.hold = -1
	s.answer()
}

type sharedCall func(context.Context, *mnemic.Conn) error

// oneTry runs a transaction function once.
var oneTry = mnemic.TxOptions{Retry: mnemic.RetryPolicy{MaxAttempts: 1}}

func inTx(ctx context.Context, tx *mnemic.Tx, statements []string) error {
	for _, mql := range statements {
		if _, err := tx.Exec(ctx, mql); err != nil {
			return err
		}
	}
	return nil
}

func byHand(statements ...string) sharedCall {
	return func(ctx context.Context, conn *mnemic.Conn) error {
		tx, err := conn.Begin(ctx, mnemic.IsolationDefault)
		if err != nil {
			return err
		}
		if err := inTx(ctx, tx, statements); err != nil {
			return errors.Join(err, tx.Rollback(context.Background()))
		}
		return tx.Commit(ctx)
	}
}

func asFunction(statements ...string) sharedCall {
	return func(ctx context.Context, conn *mnemic.Conn) error {
		return conn.RunTx(ctx, oneTry, func(tx *mnemic.Tx) error { return inTx(ctx, tx, statements) })
	}
}

func asBatch(statements ...string) sharedCall {
	return func(ctx context.Context, conn *mnemic.Conn) error {
		list := make([]mnemic.BatchStatement, len(statements))
		for i, mql := range statements {
			list[i].MQL = mql
		}
		_, err := conn.Batch(ctx, list, mnemic.BatchOptions{})
		return err
	}
}

type begunTx struct {
	tx  *mnemic.Tx
	err error
}

func beginAsync(ctx context.Context, conn *mnemic.Conn) chan begunTx {
	done := make(chan begunTx, 1)
	go func() {
		tx, err := conn.Begin(ctx, mnemic.IsolationDefault)
		done <- begunTx{tx, err}
	}()
	return done
}

func within[T any](t *testing.T, what string, done <-chan T) T {
	t.Helper()
	select {
	case v := <-done:
		return v
	case <-time.After(5 * time.Second):
		t.Fatalf("%s never ended", what)
		panic("unreachable")
	}
}

// commitsWhole ends the transaction another caller holds and fails the test unless it was alone in it to the end.
func commitsWhole(t *testing.T, s *sharedSession, tx *mnemic.Tx) {
	t.Helper()
	before := s.statements()
	if _, err := tx.Exec(t.Context(), "INSERT other"); err != nil {
		t.Fatalf("the other caller's statement: %v, behind %q", err, before)
	}
	if err := tx.Commit(t.Context()); err != nil {
		t.Fatalf("the other caller's COMMIT: %v, behind %q", err, before)
	}
}

// TestACallThatEndsLeavesTheTransactionOfAnotherCaller lets another goroutine's BEGIN go out behind the statement at the
// place hold of a call, whose answer ends the call's transaction, and answers both at once: whatever the call does then,
// its transaction is over, so it sends neither a ROLLBACK nor a COMMIT, and the other's transaction commits whole.
func TestACallThatEndsLeavesTheTransactionOfAnotherCaller(t *testing.T) {
	for name, c := range map[string]struct {
		call     sharedCall
		hold     int
		refusals int
		// gives says that the call's context ends once the other's BEGIN went out, and saves that the call succeeds.
		gives, saves bool
		// sends is what the call sends behind the other's BEGIN, one statement at a time, the transaction being the other's.
		sends []string
	}{
		"a refused COMMIT by hand":                    {call: byHand("INSERT"), hold: 2, refusals: 1},
		"a refused COMMIT of a function":              {call: asFunction("INSERT"), hold: 2, refusals: 1},
		"a refused COMMIT of a batch":                 {call: asBatch("INSERT"), hold: 2, refusals: 1},
		"a statement that lost it by hand":            {call: byHand("LOSE"), hold: 1},
		"a statement that lost it of a function":      {call: asFunction("LOSE"), hold: 1},
		"a statement that lost it of a batch":         {call: asBatch("LOSE"), hold: 1},
		"a context that ends at a COMMIT by hand":     {call: byHand("INSERT"), hold: 2, gives: true},
		"a context that ends at a function's COMMIT":  {call: asFunction("INSERT"), hold: 2, gives: true},
		"a context that ends at a batch's COMMIT":     {call: asBatch("INSERT"), hold: 2, gives: true},
		"a context that ends at the list's COMMIT":    {call: asBatch("INSERT", "COMMIT", "INSERT"), hold: 2, gives: true},
		"a context that ends at a BEGIN by hand":      {call: byHand("INSERT"), hold: 0, gives: true},
		"a context that ends at a function's BEGIN":   {call: asFunction("INSERT"), hold: 0, gives: true},
		"a context that ends at a batch's BEGIN":      {call: asBatch("INSERT"), hold: 0, gives: true},
		"a list that ends in its COMMIT":              {call: asBatch("INSERT", "COMMIT"), hold: 2, saves: true},
		"a list that goes on behind its COMMIT":       {call: asBatch("INSERT", "COMMIT", "INSERT", "INSERT"), hold: 2, saves: true, sends: []string{"INSERT", "INSERT"}},
		"a list that goes on behind its ROLLBACK":     {call: asBatch("INSERT", "ROLLBACK", "INSERT"), hold: 2, saves: true, sends: []string{"INSERT"}},
		"a list that fails behind its COMMIT":         {call: asBatch("INSERT", "COMMIT", "INSERT", "FAIL", "INSERT"), hold: 2, sends: []string{"INSERT", "FAIL"}},
		"a list whose next BEGIN is refused":          {call: asBatch("INSERT", "COMMIT", "BEGIN TRANSACTION", "INSERT"), hold: 2, sends: []string{"BEGIN TRANSACTION"}},
		"a list whose next BEGIN is refused, rolled":  {call: asBatch("INSERT", "ROLLBACK", "BEGIN TRANSACTION", "INSERT"), hold: 2, sends: []string{"BEGIN TRANSACTION"}},
		"a list whose COMMIT is refused":              {call: asBatch("INSERT", "COMMIT", "INSERT"), hold: 2, refusals: 1},
		"a function whose own COMMIT text is refused": {call: asFunction("INSERT", "COMMIT"), hold: 2, refusals: 1},
	} {
		t.Run(name, func(t *testing.T) {
			conn, s := share(t, c.hold, c.refusals)
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			done := make(chan error, 1)
			go func() { done <- c.call(ctx, conn) }()
			s.arrived(c.hold + 1)
			begin := beginAsync(t.Context(), conn)
			s.arrived(c.hold + 2)
			if c.gives {
				cancel()
				eventually(t, "the CancelRequest", func() bool {
					s.mu.Lock()
					defer s.mu.Unlock()
					return len(s.cancelled) == 1
				})
			}
			s.release()
			err := within(t, "the call", done)
			if c.saves != (err == nil) {
				t.Fatalf("the call returned %v, behind %q", err, s.statements())
			}
			other := within(t, "the other's BEGIN", begin)
			if other.err != nil {
				t.Fatal(other.err)
			}
			if sent := s.statements()[c.hold+2:]; !slices.Equal(sent, c.sends) {
				t.Fatalf("the call sent %q into the other's transaction", sent)
			}
			commitsWhole(t, s, other.tx)
		})
	}
}

// TestACallRefusedBehindAnothersBeginLeavesItsTransaction refuses or cancels the BEGIN of a call that went out behind
// another goroutine's, which the server answers in the same moment: the call began nothing, so it ends nothing.
func TestACallRefusedBehindAnothersBeginLeavesItsTransaction(t *testing.T) {
	for name, call := range map[string]sharedCall{"by hand": byHand("INSERT"), "a function": asFunction("INSERT"), "a batch": asBatch("INSERT")} {
		for _, gives := range []bool{false, true} {
			t.Run(name+map[bool]string{false: ", refused", true: ", given up"}[gives], func(t *testing.T) {
				conn, s := share(t, 0, 0)
				begin := beginAsync(t.Context(), conn)
				s.arrived(1)
				ctx, cancel := context.WithCancel(t.Context())
				defer cancel()
				done := make(chan error, 1)
				go func() { done <- call(ctx, conn) }()
				s.arrived(2)
				if gives {
					cancel()
				}
				s.release()
				if err := within(t, "the call", done); err == nil {
					t.Fatal("a call whose BEGIN was refused succeeded")
				}
				other := within(t, "the other's BEGIN", begin)
				if other.err != nil {
					t.Fatal(other.err)
				}
				commitsWhole(t, s, other.tx)
				if got := s.statements(); !slices.Equal(got, []string{"BEGIN TRANSACTION", "BEGIN TRANSACTION", "INSERT other", "COMMIT"}) {
					t.Fatalf("the client sent %q", got)
				}
			})
		}
	}
}

// TestAROLLBACKThatMayMeetAnotherCallersTransactionIsNotSent rolls back by hand while a COMMIT of the application's own is
// unanswered and another goroutine's BEGIN stands behind it: whose transaction a ROLLBACK would end is unknown, so the
// connection closes and every caller is told. A BEGIN the server surely refuses, the transaction being open, is nobody's.
func TestAROLLBACKThatMayMeetAnotherCallersTransactionIsNotSent(t *testing.T) {
	t.Run("unknown", func(t *testing.T) {
		conn, s := share(t, 1, 0)
		tx, err := conn.Begin(t.Context(), mnemic.IsolationDefault)
		if err != nil {
			t.Fatal(err)
		}
		committed := execAsync(t.Context(), conn, "COMMIT")
		s.arrived(2)
		begin := beginAsync(t.Context(), conn)
		s.arrived(3)
		ctx, cancel := context.WithTimeout(t.Context(), 2*time.Second)
		defer cancel()
		if err := tx.Rollback(ctx); err != nil {
			t.Errorf("Rollback: %v", err)
		}
		if got := s.statements(); len(got) != 3 {
			t.Fatalf("the client sent %q", got)
		}
		for what, err := range map[string]error{"COMMIT": within(t, "the COMMIT", committed).err, "BEGIN": within(t, "the BEGIN", begin).err} {
			if ce := new(mnemic.ConnectionError); !errors.As(err, &ce) || ce.Outcome != mnemic.OutcomeUnknown || !strings.Contains(err.Error(), "another call") {
				t.Fatalf("the %s was told %v", what, err)
			}
		}
	})
	t.Run("surely refused", func(t *testing.T) {
		conn, s := share(t, 1, 0)
		tx, err := conn.Begin(t.Context(), mnemic.IsolationDefault)
		if err != nil {
			t.Fatal(err)
		}
		begin := beginAsync(t.Context(), conn)
		s.arrived(2)
		done := make(chan error, 1)
		go func() { done <- tx.Rollback(t.Context()) }()
		s.arrived(3)
		s.release()
		if err := within(t, "the ROLLBACK", done); err != nil {
			t.Fatal(err)
		}
		if err := within(t, "the BEGIN", begin).err; err == nil || conn.Err() != nil {
			t.Fatalf("the BEGIN: %v, the connection: %v", err, conn.Err())
		}
	})
}

// TestATransactionBegunAsTextThroughItsHandleIsItsOwn rolls back the transaction a statement of the application's began
// through the handle, once another ended the first one, and one a batch's list began.
func TestATransactionBegunAsTextThroughItsHandleIsItsOwn(t *testing.T) {
	for name, call := range map[string]sharedCall{
		"by hand": byHand("COMMIT", "BEGIN TRANSACTION", "FAIL"),
		"a batch": asBatch("COMMIT", "BEGIN TRANSACTION", "FAIL"),
	} {
		t.Run(name, func(t *testing.T) {
			conn, s := share(t, -1, 0)
			if err := call(t.Context(), conn); err == nil {
				t.Fatal("a statement that fails succeeded")
			}
			if got := s.statements(); !slices.Equal(got, []string{"BEGIN TRANSACTION", "COMMIT", "BEGIN TRANSACTION", "FAIL", "ROLLBACK"}) {
				t.Fatalf("the client sent %q", got)
			}
		})
	}
}
