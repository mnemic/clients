// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"fmt"
	"maps"
	"net"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"mnemic.io/go/internal/group"
)

// theBegun is the id the kit's BEGIN is answered with.
var theBegun = UUID{0x01, 0x93, 0xf2, 0xa1, 0x7b, 0x5c, 0x7d, 0x11, 0x8e, 0x2a, 0x91, 0xb7, 0xc4, 0xd0, 0x5f, 0x13}

// A ROLLBACK lost with its connection failed nothing: only what stopped the work is reported, and decides whether it runs
// again. One answered with an error stops everything and is reported beside it.
func TestAROLLBACKThatIsLostAndOneThatIsRefused(t *testing.T) {
	const (
		conflict = `"WORK": ["Conflict/WRITE_CONFLICT, in the transaction"]`
		cut      = `, "ROLLBACK": ["(close)"]`
		notice   = `, "ROLLBACK": ["SessionTerminated", "(close)"]`
		refused  = `, "ROLLBACK": ["User/INVALID_STATEMENT, nothing in doubt"]`
	)
	batch := func(ctx context.Context, pool *Pool) error {
		_, err := pool.Batch(ctx, []BatchStatement{{MQL: "WORK"}}, BatchOptions{})
		return err
	}
	function := func(ctx context.Context, pool *Pool) error {
		return pool.RunTx(ctx, TxOptions{Retry: RetryPolicy{MaxAttempts: 2}}, func(tx *Tx) error {
			_, err := tx.Exec(ctx, "WORK")
			return err
		})
	}
	byHand := func(end func(ctx context.Context, tx *Tx) error) func(ctx context.Context, pool *Pool) error {
		return func(ctx context.Context, pool *Pool) error {
			lease, err := pool.Acquire(ctx)
			if err != nil {
				return err
			}
			defer lease.Release()
			tx, err := lease.Begin(ctx, IsolationDefault)
			if err != nil {
				return err
			}
			_, _ = tx.Exec(ctx, "WORK")
			return end(ctx, tx)
		}
	}
	commit := byHand(func(ctx context.Context, tx *Tx) error { return tx.Commit(ctx) })
	rollback := byHand(func(ctx context.Context, tx *Tx) error { return tx.Rollback(ctx) })
	for name, c := range map[string]struct {
		does    func(ctx context.Context, pool *Pool) error
		answers string
		outcome string
		// begun is how often the work was begun, and beside whether the failure of the ROLLBACK is in the error too.
		begun  int
		beside bool
	}{
		"a batch, cut":              {batch, conflict + cut, "Conflict/WRITE_CONFLICT", 1, false},
		"a batch, by a notice":      {batch, conflict + notice, "Conflict/WRITE_CONFLICT", 1, false},
		"a batch, refused":          {batch, conflict + refused, "Conflict/WRITE_CONFLICT", 1, true},
		"a function, cut":           {function, conflict + cut, "Conflict/WRITE_CONFLICT", 2, false},
		"a function, by a notice":   {function, conflict + notice, "Conflict/WRITE_CONFLICT", 2, false},
		"a function, refused":       {function, conflict + refused, "Conflict/WRITE_CONFLICT", 1, true},
		"by hand, Commit, cut":      {commit, conflict + cut, "Conflict/WRITE_CONFLICT", 1, true},
		"by hand, Commit, refused":  {commit, conflict + refused, "Conflict/WRITE_CONFLICT", 1, true},
		"by hand, Rollback, cut":    {rollback, conflict + cut, "connection", 1, true},
		"by hand, Rollback, notice": {rollback, conflict + notice, "Cancellation/SESSION_TERMINATED", 1, true},
	} {
		for direct, at := range map[string]string{"": "{a}/shop", ", one server": "{a}/shop?direct=true"} {
			t.Run(name+direct, func(t *testing.T) {
				t.Parallel()
				p, pool := following(t, at, `"a": {`+takesWrites+`, "answers": {`+c.answers+`}}`, nil)
				err := c.does(t.Context(), pool)
				if err == nil {
					t.Fatal("it ended well")
				}
				if got := outcomeOf(err); got != c.outcome {
					t.Errorf("it ended with %v, want %s", err, c.outcome)
				}
				lost := errors.As(err, new(*ConnectionError)) || strings.Contains(err.Error(), "SESSION_TERMINATED") || strings.Contains(err.Error(), "INVALID_STATEMENT")
				if lost != c.beside {
					t.Errorf("the failure of the ROLLBACK is in %v: %t", err, lost)
				}
				if got := slices.DeleteFunc(p.servers["a"].words(), func(word string) bool { return word != "BEGIN" }); len(got) != c.begun {
					t.Errorf("the work was begun %d times, want %d", len(got), c.begun)
				}
			})
		}
	}
}

// A function whose own ROLLBACK is lost with the connection runs again on another, as after any other statement the end of
// the connection cut, and one whose own ROLLBACK is refused does not.
func TestAFunctionsOwnROLLBACK(t *testing.T) {
	for name, c := range map[string]struct {
		answers string
		runs    int
		fails   bool
	}{
		"lost":    {`"ROLLBACK": [["(close)"], ["done, no transaction"]]`, 2, false},
		"refused": {`"ROLLBACK": ["User/INVALID_STATEMENT, nothing in doubt"]`, 1, true},
	} {
		for direct, at := range map[string]string{"": "{a}/shop", ", one server": "{a}/shop?direct=true"} {
			t.Run(name+direct, func(t *testing.T) {
				_, pool := following(t, at, `"a": {`+takesWrites+`, "answers": {`+c.answers+`}}`, nil)
				runs := 0
				err := pool.RunTx(t.Context(), TxOptions{}, func(tx *Tx) error {
					runs++
					return tx.Rollback(t.Context())
				})
				if runs != c.runs || (err != nil) != c.fails {
					t.Errorf("RunTx returned %v after %d runs, want %d", err, runs, c.runs)
				}
			})
		}
	}
}

// A batch whose ROLLBACK is refused is not sent again, whatever stopped it, and one whose ROLLBACK is lost is.
func TestABatchSentAgainAfterItsROLLBACK(t *testing.T) {
	const busy = `"INSERT": [["Transient/BUSY, in the transaction"], ["done, in the transaction"]]`
	for name, c := range map[string]struct {
		answers  string
		outcome  string
		received []string
	}{
		"lost":    {busy + `, "ROLLBACK": [["(close)"]]`, "success", []string{"BEGIN", "INSERT", "BEGIN", "INSERT", "COMMIT"}},
		"refused": {busy + `, "ROLLBACK": [["User/INVALID_STATEMENT, nothing in doubt"]]`, "Transient/BUSY", []string{"BEGIN", "INSERT"}},
	} {
		t.Run(name, func(t *testing.T) {
			p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {`+c.answers+`}}`, nil)
			if _, err := pool.Batch(t.Context(), []BatchStatement{{MQL: "INSERT"}}, BatchOptions{}); outcomeOf(err) != c.outcome {
				t.Errorf("the batch ended with %v, want %s", err, c.outcome)
			}
			if got := p.servers["a"].words(); !slices.Equal(got, c.received) {
				t.Errorf("the server received %v, want %v", got, c.received)
			}
			p.mu.Lock()
			defer p.mu.Unlock()
			if n := p.arrivals["a ROLLBACK"]; n != 1 {
				t.Errorf("the server received %d ROLLBACKs", n)
			}
		})
	}
}

// A conflict is followed by its pause, also where the next attempt could begin at once, and a context that ends in the
// pause ends the call with the conflict.
func TestAPauseFollowsAConflict(t *testing.T) {
	_, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`}`, nil)
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	runs := 0
	err := pool.RunTx(ctx, TxOptions{Retry: RetryPolicy{InitialDelay: 100 * time.Hour, MaxDelay: 100 * time.Hour}}, func(*Tx) error {
		if runs++; runs == 1 {
			time.AfterFunc(100*time.Millisecond, cancel)
		}
		return &Error{Class: ClassConflict, Code: "WRITE_CONFLICT"}
	})
	if !errors.As(err, new(*CanceledError)) || runs != 1 {
		t.Errorf("RunTx returned %v after %d runs", err, runs)
	}
}

// ends is telemetry that says how each operation ended, at the instant it did.
type ends func(op Operation, err error)

func (e ends) StartOperation(_ context.Context, op Operation) func(error) {
	return func(err error) { e(op, err) }
}

func (ends) Pool(PoolInfo, func() PoolStats) PoolTelemetry { return nil }

// A caller that gives up between two attempts, in whichever instant, is told so, and not of the failure before it. What it
// gave up on may have an outcome that says more: that of a COMMIT in doubt, or of the statement that was cancelled.
func TestACallerThatGivesUpBetweenTwoAttempts(t *testing.T) {
	statement := func(ctx context.Context, pool *Pool) error { _, err := pool.Exec(ctx, "WORK"); return err }
	function := func(ctx context.Context, pool *Pool) error {
		return pool.RunTx(ctx, TxOptions{}, func(tx *Tx) error { _, err := tx.Exec(ctx, "WORK"); return err })
	}
	for name, c := range map[string]struct {
		answers string
		call    func(ctx context.Context, pool *Pool) error
		at      string
		unknown bool
	}{
		"a statement": {`"WORK": ["Transient/BUSY, nothing in doubt"]`, statement, "WORK", false},
		"a query": {`"WORK": ["Transient/BUSY, nothing in doubt"]`, func(ctx context.Context, pool *Pool) error {
			_, err := pool.Query(ctx, "WORK")
			return err
		}, "WORK", false},
		"a batch": {`"INSERT": ["Transient/BUSY, nothing in doubt"]`, func(ctx context.Context, pool *Pool) error {
			_, err := pool.Batch(ctx, []BatchStatement{{MQL: "INSERT"}}, BatchOptions{})
			return err
		}, "INSERT", false},
		"a function":                    {`"WORK": ["Transient/BUSY, nothing in doubt"]`, function, "WORK", false},
		"a function after a conflict":   {`"WORK": ["Conflict/WRITE_CONFLICT, in the transaction"]`, function, "WORK", false},
		"a function's COMMIT in doubt":  {`"COMMIT": ["Transient/BUSY, in doubt"]`, function, "COMMIT", true},
		"a function's COMMIT not taken": {`"COMMIT": ["Transient/BUSY, nothing in doubt"]`, function, "COMMIT", false},
	} {
		for _, alone := range []bool{false, true} {
			if alone && (!strings.HasPrefix(name, "a function") || !strings.Contains(c.answers, "nothing in doubt")) {
				// A server that is alone gets a statement once, and the kit has no such answer for it that says less.
				continue
			}
			t.Run(fmt.Sprint(name, "&alone=", alone), func(t *testing.T) {
				ctx, cancel := context.WithCancel(t.Context())
				defer cancel()
				server := `"a": {` + takesWrites + `, "answers": {` + c.answers + `}}`
				if alone {
					server = `"a": {"answers": {` + strings.ReplaceAll(c.answers, ", nothing in doubt", "") + `}}`
				}
				p, pool := following(t, "{a}/shop", server, func(cfg *PoolConfig) {
					cfg.Telemetry = ends(func(op Operation, _ error) {
						if op.Name == c.at {
							cancel()
						}
					})
				})
				err := c.call(ctx, pool)
				if ctx.Err() == nil {
					t.Fatal("the caller gave up at no operation")
				}
				canceled, unknown := new(CanceledError), new(TxOutcomeUnknownError)
				switch {
				case c.unknown && !errors.As(err, &unknown):
					t.Errorf("the call ended with %v, and its COMMIT is in doubt", err)
				case !c.unknown && (!errors.As(err, &canceled) || canceled.Outcome != OutcomeNotSent || !errors.Is(err, context.Canceled)):
					t.Errorf("the call ended with %v", err)
				}
				n := 0
				for _, word := range p.servers["a"].words() {
					if word == "WORK" || word == "INSERT" {
						n++
					}
				}
				if n != 1 {
					t.Errorf("the server received the work %d times", n)
				}
			})
		}
	}
}

// A statement its caller cancelled keeps the outcome it was answered with, also when the class of the answer would have it
// sent again.
func TestACancelledStatementKeepsItsAnswer(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"WORK": [{"waitMs": 300}, "Transient/STATEMENT_DRAINED, nothing in doubt"]}}`, nil)
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	go func() {
		for len(p.servers["a"].words()) == 0 {
			time.Sleep(time.Millisecond)
		}
		cancel()
	}()
	_, err := pool.Exec(ctx, "WORK")
	canceled := new(CanceledError)
	if !errors.As(err, &canceled) || canceled.Server == nil || canceled.Server.Code != "STATEMENT_DRAINED" {
		t.Errorf("the call ended with %v", err)
	}
}

// A batch is sent again after something of it was written only where each of its statements is known to save nothing by
// itself, whatever the kit's scenarios have not.
func TestWhichStatementsSaveNothingByThemselves(t *testing.T) {
	for mql, safe := range map[string]bool{
		"FROM [T]": true, "WITH x AS (FROM [T]) FROM x": true, "INSERT INTO [T] (a: 1)": true, "update [T] SET a = 1": true,
		"REPLACE INTO [T] (a: 1)": true, "DELETE FROM [T]": true, "SEAL [T]": true, "Unseal [T]": true,
		" \n/* a /* nested */ one */ -- here\nInsert INTO [T] (a: 1)": true,
		"COMMIT": false, "/*INSERT*/commit;": false, "ROLLBACK": false, "BEGIN TRANSACTION": false, "GRANT x TO y": false,
		"CREATE INDEX i ON [T] (a) ONLINE": false, "INSERT1 INTO [T]": false, "WORK": false, "": false, "-- INSERT": false, "1": false,
	} {
		if savesNothingItself(mql) != safe {
			t.Errorf("%q counts as one that saves nothing by itself: %v", mql, !safe)
		}
	}
}

// Once something of a batch is saved, nothing says that it may run again: not the server's error it holds, and not a
// transaction function whose work ran it on another connection.
func TestABatchOfWhichSomethingIsSavedNeverRunsAgain(t *testing.T) {
	const (
		conflict = `"Conflict/WRITE_CONFLICT, nothing in doubt"`
		inside   = `"Conflict/WRITE_CONFLICT, in the transaction"`
	)
	for name, c := range map[string]struct {
		answers string
		batch   []string
		index   int
		saved   bool
	}{
		"a statement behind its own COMMIT": {`"FAILS": [` + conflict + `]`, []string{"WORK", "COMMIT", "FAILS"}, 2, true},
		"a statement of the transaction behind its own COMMIT": {`"FAILS": [` + inside + `]`,
			[]string{"WORK", "COMMIT", "BEGIN TRANSACTION", "FAILS"}, 3, true},
		"its last COMMIT, behind its own": {`"FIRST": ["done, in the transaction"], "COMMIT": [["done, no transaction"], [` + conflict + `]]`,
			[]string{"WORK", "COMMIT", "BEGIN TRANSACTION", "WORK"}, 4, true},
		"a statement behind one that committed by itself": {`"AFTER": ["done, no transaction"], "FAILS": [` + conflict + `]`,
			[]string{"WORK", "ROLLBACK", "AFTER", "FAILS"}, 3, true},
		"its own COMMIT": {`"COMMIT": [` + conflict + `]`, []string{"WORK", "COMMIT", "BEGIN TRANSACTION"}, 1, false},
		"a statement of the transaction behind its own ROLLBACK": {`"FAILS": [` + inside + `]`,
			[]string{"WORK", "ROLLBACK", "BEGIN TRANSACTION", "FAILS"}, 3, false},
		"a statement": {`"FAILS": [` + inside + `]`, []string{"WORK", "FAILS"}, 1, false},
	} {
		t.Run(name, func(t *testing.T) {
			_, others := following(t, "{a}/shop", `"a": {`+takesWrites+`}`, nil)
			lease, err := others.Acquire(t.Context())
			if err != nil {
				t.Fatal(err)
			}
			defer lease.Release()
			batch := make([]BatchStatement, len(c.batch))
			for i, mql := range c.batch {
				batch[i].MQL = mql
			}
			opts := TxOptions{Retry: RetryPolicy{MaxAttempts: 2, InitialDelay: time.Nanosecond}}
			for where, function := range map[string]func(context.Context, TxOptions, func(*Tx) error) error{
				"a pool": others.RunTx, "a lease": lease.RunTx, "a connection": lease.c.RunTx,
			} {
				_, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {`+c.answers+`}}`, nil)
				runs := 0
				err := function(t.Context(), opts, func(*Tx) error {
					runs++
					_, err := pool.Batch(t.Context(), batch, BatchOptions{})
					return err
				})
				var (
					stopped *BatchError
					server  *Error
				)
				if !errors.As(err, &stopped) || !errors.As(err, &server) || !errors.Is(err, ClassConflict) {
					t.Fatalf("on %s the batch gave %T %v", where, err, err)
				}
				if stopped.Index != c.index || len(stopped.Results) != c.index || server.Retryable() == c.saved || runs == 1 != c.saved {
					t.Errorf("on %s it stopped at %d with %d answers, retryable %v, and the function ran %d times: %v",
						where, stopped.Index, len(stopped.Results), server.Retryable(), runs, err)
				}
			}
		})
	}
}

// A batch that ends its transaction itself, handed to a connection that had ended, counts as not written, and so goes to
// another.
func TestABatchOfWhichNothingWasWrittenIsSentAgain(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`}`, nil)
	lease, err := pool.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer lease.Release()
	p.servers["a"].hangUp()
	soon(t, "the end of the connection", lease.c.ended)
	_, tried, err := lease.c.runBatch(t.Context(), []BatchStatement{{MQL: "WORK"}, {MQL: "COMMIT"}}, BatchOptions{}, nil)
	if err == nil || group.Statement.After(tried) != group.Uncounted {
		t.Errorf("the batch ended with %v, and as an attempt %+v", err, tried)
	}
}

// A BEGIN whose answer is lost began nothing that could last, so the function runs. The kit has the same of a batch.
func TestALostBEGINIsSentAgain(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"BEGIN": [["(close)"], ["began"]]}}`, nil)
	if err := pool.RunTx(t.Context(), TxOptions{}, func(tx *Tx) error { _, err := tx.Exec(t.Context(), "WORK"); return err }); err != nil {
		t.Error(err)
	}
	if got := p.servers["a"].words(); !slices.Equal(got, []string{"BEGIN", "BEGIN", "WORK", "COMMIT"}) {
		t.Errorf("the server received %v", got)
	}
}

// Each attempt is an operation, and a call that ends with what its last one failed with is not one more.
func TestACallThatEndsWithItsLastAttemptIsNoOperationMore(t *testing.T) {
	var mu sync.Mutex
	n := 0
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"WORK": ["Transient/BUSY, nothing in doubt"]}}`, func(cfg *PoolConfig) {
		cfg.SelectTimeout = 700 * time.Millisecond
		cfg.Telemetry = ends(func(Operation, error) {
			mu.Lock()
			defer mu.Unlock()
			n++
		})
	})
	_, err := pool.Exec(t.Context(), "WORK")
	if server := new(Error); !errors.As(err, &server) || server.Code != "BUSY" || errors.As(err, new(*ConnectionError)) {
		t.Fatalf("the call ended with %v", err)
	}
	mu.Lock()
	defer mu.Unlock()
	if sent := len(p.servers["a"].words()); n != sent || sent < 2 {
		t.Errorf("%d operations for %d attempts", n, sent)
	}
}

// An attempt that ends as the pool closes is followed by no other, and the call says that the pool is closed.
func TestAnAttemptThatEndsAsThePoolCloses(t *testing.T) {
	_, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`}`, nil)
	closed, runs := make(chan error, 1), 0
	err := pool.RunTx(t.Context(), TxOptions{}, func(*Tx) error {
		runs++
		go func() { closed <- pool.Close() }()
		soon(t, "the end of the pool", func() bool { return pool.f.ending.Err() != nil })
		return &Error{Class: ClassTransient, Code: "BUSY"}
	})
	if !errors.Is(err, ErrPoolClosed) || runs != 1 {
		t.Errorf("RunTx returned %v after %d runs", err, runs)
	}
	if err := <-closed; err != nil {
		t.Error(err)
	}
}

// The settling time alone bounds what asks about a transaction, also while an answer is on its way, and a server that
// answers no cancellation either does not make it longer.
func TestTheSettlingTimeEndsAQuestionUnderWay(t *testing.T) {
	const settle = 400 * time.Millisecond
	for name, does := range map[string]func(ctx context.Context, pool *Pool) error{
		"the application's": func(ctx context.Context, pool *Pool) error {
			_, err := pool.TransactionOutcome(ctx, theBegun, time.Second)
			return err
		},
		"a function's": func(ctx context.Context, pool *Pool) error {
			return pool.RunTx(ctx, TxOptions{}, func(*Tx) error { return nil })
		},
	} {
		for state, answers := range map[string]string{
			"without an answer":          `"COMMIT": ["(close)"], "SHOW": []`,
			"with half an answer":        `"COMMIT": ["(close)"], "SHOW": ["schema of an outcome", "committed"]`,
			"refused again and again":    `"COMMIT": ["(close)"], "SHOW": ["Transient/BUSY, nothing in doubt"]`,
			"with a server that is mute": `"COMMIT": ["(close)"], "SHOW": ["(silent)"]`,
		} {
			t.Run(name+" "+state, func(t *testing.T) {
				t.Parallel()
				p := scripted(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {`+answers+`}}`).hurried()
				p.asksAtOnce, p.timers.pong, p.timers.shortPong = true, 20*time.Second, 20*time.Second
				pool := p.follow(func(cfg *PoolConfig) {
					cfg.SettleTimeout, cfg.SelectTimeout, cfg.CancelGrace = settle, 20*time.Second, 20*time.Second
				})
				began := time.Now()
				err := does(t.Context(), pool)
				took := time.Since(began)
				unknown := new(TxOutcomeUnknownError)
				if !errors.As(err, &unknown) || unknown.TxID != theBegun {
					t.Errorf("it ended with %v", err)
				}
				if took < settle || took > 10*time.Second {
					t.Errorf("it took %v, and the settling time is %v", took, settle)
				}
				for _, s := range pool.Servers() {
					if s.State != ServerUp {
						t.Errorf("a question that was given up made the server %v", s.State)
					}
				}
				p.servers["a"].hangUp()
			})
		}
	}
}

// hangUp ends every connection the server has.
func (s *scriptedServer) hangUp() {
	s.mu.Lock()
	defer s.mu.Unlock()
	for c := range s.conns {
		_ = c.nc.Close()
	}
}

// A question no server took fails as any other call: after the time to choose a server, or at once for a closed pool.
func TestAQuestionNoServerTook(t *testing.T) {
	_, pool := following(t, "{a}/shop", `"a": {"tells": {"epoch": 7, "flags": ["reads", "staleReads"]}}`, func(cfg *PoolConfig) { cfg.SelectTimeout = 200 * time.Millisecond })
	if _, err := pool.TransactionOutcome(t.Context(), theBegun, time.Second); outcomeOf(err) != NoWritableServer {
		t.Errorf("with no server that takes writes it ended with %v", err)
	}
	_ = pool.Close()
	if _, err := pool.TransactionOutcome(t.Context(), theBegun, time.Second); !errors.Is(err, ErrPoolClosed) || errors.As(err, new(*TxOutcomeUnknownError)) {
		t.Errorf("on a closed pool it ended with %v", err)
	}
}

// A call that finds no server after an attempt says so, by its own code, and holds what ended the attempt.
func TestNoServerAfterAnAttempt(t *testing.T) {
	_, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"WORK": [{"push": {"epoch": 8, "flags": ["reads"]}}, "Transient/BUSY, nothing in doubt"]}}`,
		func(cfg *PoolConfig) { cfg.SelectTimeout = 200 * time.Millisecond })
	_, err := pool.Exec(t.Context(), "WORK")
	none, server := new(NoServerError), new(Error)
	if !errors.As(err, &none) || none.Code != NoWritableServer || none.NothingSent || !errors.As(none.Cause, &server) || server.Code != "BUSY" {
		t.Fatalf("the call ended with %#v", err)
	}
	if kind, code := ErrorType(err); kind != "NoServer" || code != "" {
		t.Errorf("its error.type is %s, with the code %q", kind, code)
	}
	if text := err.Error(); !strings.Contains(text, "no server takes writes") || !strings.Contains(text, "BUSY") || strings.Contains(text, "Nothing was sent") {
		t.Errorf("it says %q", text)
	}
	// Without an attempt there is nothing to hold.
	if _, err := pool.Exec(t.Context(), "WORK"); !errors.As(err, &none) || none.Cause != nil || !none.NothingSent {
		t.Errorf("the next call ended with %#v", err)
	}
}

// A call whose time is over as its next connection is being opened fails with that opening, and says what ended the attempt
// before: that is why it was opening one.
func TestAnOpeningAfterAnAttemptSaysWhatEndedThatAttempt(t *testing.T) {
	type called struct{}
	var dials atomic.Int32
	// The connection of the first attempt ends with its ROLLBACK, so the second needs another, which never opens.
	_, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"ROLLBACK": ["(close)"]}}`, func(cfg *PoolConfig) {
		cfg.SelectTimeout = 1500 * time.Millisecond
		cfg.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
			if ctx.Value(called{}) != nil && dials.Add(1) > 1 {
				<-ctx.Done()
				return nil, context.Cause(ctx)
			}
			return (&net.Dialer{}).DialContext(ctx, network, address)
		}
	})
	err := pool.RunTx(context.WithValue(t.Context(), called{}, true), TxOptions{}, func(*Tx) error { return &Error{Class: ClassTransient, Code: "BUSY"} })
	server := new(Error)
	if !errors.As(err, new(*ConnectionError)) || !errors.Is(err, ErrTimeout) || !errors.As(err, &server) || server.Code != "BUSY" {
		t.Fatalf("the call ended with %v", err)
	}
	if kind, code := ErrorType(err); kind != "Timeout" || code != "" {
		t.Errorf("the failure is named %s %s, and the opening failed", kind, code)
	}
	if text := err.Error(); !strings.Contains(text, "opened within the time") || !strings.Contains(text, "The attempt before failed: ") || strings.Contains(text, "secret") {
		t.Errorf("the failure says %q", text)
	}
}

// The rows of a query may end as Query returns with the first of them, while the connection still takes in what the end
// says of positions: what is measured of the rows then reads nothing that is being written, which the race detector sees.
func TestRowsThatEndAsTheirQueryReturns(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"ROWS": [{"waitMs": 20}, "schema", "row", "position 7, current", "end of rows"]}}`, nil)
	for i := range 20 {
		var held sync.WaitGroup
		held.Go(func() {
			// Who takes the end in waits for the pool here, so that Query returns meanwhile. Nothing tells of that here: it would
			// put the two in an order.
			for len(p.servers["a"].words()) == i {
				time.Sleep(time.Millisecond)
			}
			pool.f.mu.Lock()
			defer pool.f.mu.Unlock()
			time.Sleep(50 * time.Millisecond)
		})
		rows, err := pool.Query(t.Context(), "ROWS")
		if err != nil {
			t.Fatal(err)
		}
		held.Wait()
		n := 0
		for rows.Next() {
			n++
		}
		if rows.Err() != nil || n != 1 {
			t.Fatalf("%d rows and %v", n, rows.Err())
		}
	}
}

// The pool ends the opening of a call since its server became Suspect, and the server is Up again before the call goes on:
// the call opens another connection to it, and the opening that was ended is no failure of anybody's.
func TestAnOpeningThePoolEndsItself(t *testing.T) {
	type held struct{}
	for name, late := range map[string]bool{"before it connected": false, "as it connected": true} {
		t.Run(name, func(t *testing.T) {
			// Only the first opening of the call is held, which its context tells from the pool's own checks.
			var once atomic.Bool
			dialing, release := make(chan struct{}), make(chan struct{})
			let := sync.OnceFunc(func() { close(release) })
			p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`}`, func(cfg *PoolConfig) {
				cfg.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
					if ctx.Value(held{}) == nil || once.Swap(true) {
						return (&net.Dialer{}).DialContext(ctx, network, address)
					}
					nc, err := (&net.Dialer{}).DialContext(context.WithoutCancel(ctx), network, address)
					close(dialing)
					<-ctx.Done()
					<-release
					if late {
						return nc, err
					}
					_ = nc.Close()
					// As the net package says it, which names no cause.
					return nil, &net.OpError{Op: "dial", Net: network, Err: errors.New("operation was canceled")}
				}
			})
			t.Cleanup(let)
			// The first call brings the pool to follow the group, on a lease that stays out.
			lease, err := pool.Acquire(t.Context())
			if err != nil {
				t.Fatal(err)
			}
			defer lease.Release()
			up := func() bool { servers := pool.Servers(); return servers[0].State == ServerUp && servers[0].TakesWrites }
			soon(t, "the server", up)
			done := make(chan error, 1)
			go func() {
				_, err := pool.Exec(context.WithValue(t.Context(), held{}, true), "WORK")
				done <- err
			}()
			<-dialing
			f := pool.f
			f.tell(func(now time.Duration) {
				s := f.rules.Servers()[0]
				f.rules.Failed(now, group.Link{Server: s, Address: s.Address()}, group.Ended, nil)
			})
			soon(t, "the server's return", up)
			f.mu.Lock()
			f.failures = map[*group.Server]error{}
			f.mu.Unlock()
			let()
			select {
			case err := <-done:
				if err != nil {
					t.Errorf("the call ended with %v", err)
				}
			case <-time.After(10 * time.Second):
				t.Fatal("the call never ended")
			}
			f.mu.Lock()
			defer f.mu.Unlock()
			if len(f.failures) != 0 || f.rules.Servers()[0].State() != group.Up {
				t.Errorf("the opening that was ended is held against the server: %v, %v", f.failures, f.rules.Servers()[0].State())
			}
			if words := p.servers["a"].words(); !slices.Equal(words, []string{"WORK"}) {
				t.Errorf("the server received %v", words)
			}
		})
	}
}

// The server another one took the writes over from has the short time to answer the Ping on its watch too, which is all
// that tells of it while no call uses it: here the pool would else have it as Up for 20 seconds more.
func TestAWatchAnswersInTheShortTimeOnceAnotherServerTookOver(t *testing.T) {
	p := scripted(t, "{a}/shop", `"a": {`+takesWrites+`}, "b": {`+onlyReads+`}`)
	p.timers.Heartbeat, p.timers.pong, p.timers.shortPong = 20*time.Second, 20*time.Second, 300*time.Millisecond
	pool := p.follow(nil)
	if _, err := pool.Exec(t.Context(), "WORK"); err != nil {
		t.Fatal(err)
	}
	up := func(address ServerAddress) bool {
		return slices.ContainsFunc(pool.Servers(), func(s Server) bool { return s.Address == address && s.State == ServerUp })
	}
	a, b := p.servers["a"], p.servers["b"]
	// Each watch has sent its first Ping and has its Pong, so that no Ping is on its way when b takes over.
	soon(t, "the watch of both", func() bool {
		if slices.ContainsFunc(pool.Servers(), func(s Server) bool { return s.RoundTrip == 0 }) {
			return false
		}
		pool.f.mu.Lock()
		defer pool.f.mu.Unlock()
		for _, watch := range pool.f.watches {
			if watch.link.pinged {
				return false
			}
		}
		return len(pool.f.watches) == 2
	})
	soon(t, "both servers", func() bool { return up(a.address) && up(b.address) })
	a.silent.Store(true)
	p.change(map[string]*groupTells{"b": {Epoch: 8, Flags: []string{"writes", "reads"}}})
	soon(t, "the end of the silent server", func() bool { return !up(a.address) })
}

// serverMeasures keeps what a pool measures of its servers.
type serverMeasures struct {
	spans
	mu     sync.Mutex
	waits  []string
	counts map[string]int
}

func (m *serverMeasures) Pool(PoolInfo, func() PoolStats) PoolTelemetry { return m }

func (m *serverMeasures) count(name string) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.counts == nil {
		m.counts = map[string]int{}
	}
	m.counts[name]++
}

func (m *serverMeasures) taken() (waits []string, counts map[string]int) {
	m.mu.Lock()
	defer m.mu.Unlock()
	waits, counts = m.waits, m.counts
	m.waits, m.counts = nil, nil
	return waits, counts
}

func (m *serverMeasures) Created(time.Duration) {}
func (m *serverMeasures) Waited(time.Duration)  {}
func (m *serverMeasures) Used(time.Duration)    {}
func (m *serverMeasures) TimedOut()             {}
func (m *serverMeasures) Close()                {}

func (m *serverMeasures) ServerWaited(d time.Duration, read, found bool) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.waits = append(m.waits, fmt.Sprintf("read %t, found %t", read, found))
	if !found && d < 150*time.Millisecond {
		m.waits = append(m.waits, "too short")
	}
}

func (m *serverMeasures) ServerMoved()           { m.count("moves") }
func (m *serverMeasures) WritableServerChanged() { m.count("changes") }
func (m *serverMeasures) OutcomeUnknown()        { m.count("unknown") }

// What a pool measures of its servers: how long each call waited for one, when it went on at another, when another took
// over the writes, and each call that ended with an unknown outcome, once.
func TestWhatAPoolMeasuresOfItsServers(t *testing.T) {
	ctx := t.Context()
	seen := &serverMeasures{}
	const reads = `"READ": ["schema", "row", "end of rows"]`
	servers := `"a": {"tells": {"epoch": 7, "flags": ["writes", "reads", "outcomes"]}, "answers": {` + reads + `, "WORK": [{"change": {"b": {"epoch": 8, "flags": ["writes", "reads", "outcomes"]}}}, {"push": {"epoch": 8, "flags": ["reads"], "writable": "b"}}, "Transient/BUSY, nothing in doubt"]}},
		"b": {"tells": {"epoch": 7, "flags": ["reads", "outcomes"], "writable": "a"}, "answers": {"LOST": ["(close)"], "ROWS": ["schema", "row", "(close)"], "COMMIT": [["(close)"], ["(close)"], ["done, no transaction"]],
			"SHOW": [["schema of an outcome", "committed", "end of rows"], ["schema of an outcome", "unknown", "end of rows"]], ` + reads + `}}`
	_, pool := following(t, "{a},{b}/shop", servers, func(cfg *PoolConfig) { cfg.Telemetry = seen })
	lease, err := pool.Acquire(ctx)
	if err != nil {
		t.Fatal(err)
	}
	lease.Release()
	soon(t, "both servers", func() bool {
		return len(pool.Servers()) == 2 && !slices.ContainsFunc(pool.Servers(), func(s Server) bool { return s.State != ServerUp })
	})
	seen.taken()
	expect := func(what string, waits []string, counts map[string]int) {
		t.Helper()
		// Another goroutine may tell of the change of servers.
		soon(t, fmt.Sprintf("%q and %v for %s", waits, counts, what), func() bool {
			seen.mu.Lock()
			defer seen.mu.Unlock()
			return slices.Equal(seen.waits, waits) && maps.Equal(seen.counts, counts)
		})
		seen.taken()
	}
	const write, read = "read false, found true", "read true, found true"
	if _, err := pool.Exec(ctx, "WORK"); err != nil {
		t.Fatal(err)
	}
	expect("a write that another server took over", []string{write, write}, map[string]int{"moves": 1, "changes": 1})
	if _, err := pool.Exec(ctx, "LOST"); !errors.As(err, new(*TxOutcomeUnknownError)) {
		t.Fatal(err)
	}
	expect("a write whose answer was lost", []string{write}, map[string]int{"unknown": 1})
	rows, err := pool.Query(ctx, "ROWS")
	if err != nil {
		t.Fatal(err)
	}
	for rows.Next() {
	}
	if !errors.As(rows.Err(), new(*TxOutcomeUnknownError)) {
		t.Fatal(rows.Err())
	}
	soon(t, "the end of the rows", func() bool { return pool.Stats().Leased == 0 })
	expect("rows that broke off", []string{write}, map[string]int{"unknown": 1})
	if rows, err = pool.Query(ctx, "READ", RequestOptions{Reads: ReadsNearest}); err != nil {
		t.Fatal(err)
	}
	_ = rows.Close()
	expect("a declared read", []string{read}, nil)
	nothing := func(*Tx) error { return nil }
	if err := pool.RunTx(ctx, TxOptions{}, nothing); err != nil {
		t.Fatal(err)
	}
	if waits, counts := seen.taken(); len(waits) < 2 || len(counts) != 0 {
		t.Errorf("a lost COMMIT that was settled was measured as %q and %v", waits, counts)
	}
	if err := pool.RunTx(ctx, TxOptions{}, nothing); !errors.As(err, new(*TxOutcomeUnknownError)) {
		t.Fatal(err)
	}
	if _, counts := seen.taken(); !maps.Equal(counts, map[string]int{"unknown": 1}) {
		t.Errorf("a lost COMMIT that nobody knew was measured as %v", counts)
	}
}

// A call that finds no server is measured with its whole wait, and an unknown outcome of one server alone too.
func TestWhatAPoolMeasuresWithoutAServerAndWithOne(t *testing.T) {
	seen := &serverMeasures{}
	_, none := following(t, "{a}/shop", `"a": {"tells": {"epoch": 7, "flags": []}}`, func(cfg *PoolConfig) { cfg.Telemetry, cfg.SelectTimeout = seen, 200*time.Millisecond })
	if _, err := none.Exec(t.Context(), "WORK"); outcomeOf(err) != NoWritableServer {
		t.Fatal(err)
	}
	if _, err := none.Query(t.Context(), "WORK", RequestOptions{Reads: ReadsNearest}); outcomeOf(err) != NoReadableServer {
		t.Fatal(err)
	}
	waits, counts := seen.taken()
	if want := []string{"read false, found false", "read true, found false"}; !slices.Equal(waits, want) || len(counts) != 0 {
		t.Errorf("calls without a server were measured as %q and %v, want %q", waits, counts, want)
	}
	_, one := following(t, "{a}/shop?direct=true", `"a": {`+takesWrites+`, "answers": {"COMMIT": ["(close)"]}}`, func(cfg *PoolConfig) { cfg.Telemetry, cfg.ReportUnknownCommitOutcomes = seen, true })
	if err := one.RunTx(t.Context(), TxOptions{}, func(*Tx) error { return nil }); !errors.As(err, new(*TxOutcomeUnknownError)) {
		t.Fatal(err)
	}
	if waits, counts := seen.taken(); !slices.Equal(waits, []string{"read false, found true"}) || !maps.Equal(counts, map[string]int{"unknown": 1}) {
		t.Errorf("a lost COMMIT at one server was measured as %q and %v", waits, counts)
	}
}

// The server another one took the writes over from has the short time also where the list names it no more: the call that
// waits there ends soon, though its connection is all that is left of that server.
func TestAForgottenServerAnswersInTheShortTimeToo(t *testing.T) {
	for name, silent := range map[string]string{"at once": `"(silent)"`, "with a Ping on its way": `"(silent)", {"waitMs": 300}`} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			p := scripted(t, "{b}/shop", `"a": {`+takesWrites+`, "answers": {"WORK": [`+silent+`, {"change": {"b": {"revision": 2, "epoch": 8, "flags": ["writes", "reads"], "servers": ["b"]}}}]}}, "b": {`+onlyReads+`}`)
			p.timers.Heartbeat, p.timers.pong, p.timers.shortPong = 20*time.Second, 20*time.Second, 300*time.Millisecond
			if name != "at once" {
				p.timers.Heartbeat = 100 * time.Millisecond
			}
			pool := p.follow(nil)
			began := time.Now()
			_, err := pool.Exec(t.Context(), "WORK")
			if took := time.Since(began); !errors.As(err, new(*TxOutcomeUnknownError)) || !errors.Is(err, ErrTimeout) || took > 10*time.Second {
				t.Errorf("after %v: %v", took, err)
			}
			if servers := pool.Servers(); len(servers) != 1 {
				t.Errorf("the pool knows %v", servers)
			}
		})
	}
}
