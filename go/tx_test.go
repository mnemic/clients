// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"context"
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

func connectEngine(t *testing.T, e *engine) *mnemic.Conn {
	t.Helper()
	conn, err := mnemic.ConnectConfig(t.Context(), e.config())
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	return conn
}

var fastRetry = mnemic.TxOptions{Retry: mnemic.RetryPolicy{InitialDelay: time.Millisecond, MaxDelay: 2 * time.Millisecond}}

func TestRunTxCommits(t *testing.T) {
	e := newEngine(t)
	conn := connectEngine(t, e)
	var id mnemic.UUID
	err := conn.RunTx(t.Context(), mnemic.TxOptions{Isolation: mnemic.IsolationSerializable}, func(tx *mnemic.Tx) error {
		id, _ = tx.ID()
		_, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)")
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := e.statements(); !slices.Equal(got, []string{"BEGIN TRANSACTION ISOLATION SERIALIZABLE", "INSERT INTO [A].[B] ([Id]: 1)", "COMMIT"}) {
		t.Fatalf("the statements %q", got)
	}
	if id.String() != "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13" {
		t.Fatalf("the transaction's identity %s", id)
	}
}

// TestRunTxRetriesExactlyTheRetryableClasses runs the work again after a Conflict, at COMMIT and at a statement, and
// never after a User error, within the policy's attempts.
func TestRunTxRetriesExactlyTheRetryableClasses(t *testing.T) {
	e := newEngine(t)
	conn := connectEngine(t, e)
	runs := 0
	e.conflicts.Store(2)
	err := conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
		runs++
		_, err := tx.Exec(t.Context(), "CONFLICT")
		return err
	})
	if err != nil || runs != 3 {
		t.Fatalf("two conflicts at a statement: %d runs, %v", runs, err)
	}
	runs = 0
	e.conflicts.Store(1)
	err = conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
		runs++
		_, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)")
		return err
	})
	if err != nil || runs != 2 {
		t.Fatalf("a conflict at COMMIT: %d runs, %v", runs, err)
	}
	runs = 0
	err = conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
		runs++
		_, err := tx.Exec(t.Context(), "FAIL")
		return err
	})
	var e2 *mnemic.Error
	if !errors.As(err, &e2) || e2.Code != "COLLECTION_NOT_FOUND" || runs != 1 {
		t.Fatalf("a User error: %d runs, %v", runs, err)
	}
	runs = 0
	e.conflicts.Store(100)
	limited := fastRetry
	limited.Retry.MaxAttempts = 3
	err = conn.RunTx(t.Context(), limited, func(tx *mnemic.Tx) error {
		runs++
		_, err := tx.Exec(t.Context(), "CONFLICT")
		return err
	})
	if !errors.Is(err, mnemic.ClassConflict) || runs != 3 {
		t.Fatalf("conflicts past the attempts: %d runs, %v", runs, err)
	}
	e.conflicts.Store(0)
}

// TestRunTxRollsBackAfterAFailedStatement rolls back, never commits, when a statement failed, even one the work
// handled, and when the work returned an error.
func TestRunTxRollsBackAfterAFailedStatement(t *testing.T) {
	e := newEngine(t)
	conn := connectEngine(t, e)
	err := conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
		_, _ = tx.Exec(t.Context(), "FAIL")
		return nil
	})
	if err == nil {
		t.Fatal("a transaction whose statement failed committed")
	}
	own := errors.New("the work's own failure")
	if err := conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error { return own }); !errors.Is(err, own) {
		t.Fatalf("the work's failure: %v", err)
	}
	if got := e.statements(); !slices.Equal(got, []string{"BEGIN TRANSACTION", "FAIL", "ROLLBACK", "BEGIN TRANSACTION", "ROLLBACK"}) {
		t.Fatalf("the statements %q", got)
	}
}

// TestPoolRunTxReconnects runs the work again on a new connection when the connection ended before COMMIT was
// written, and never when it ended after: that COMMIT's outcome is unknown.
func TestPoolRunTxReconnects(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, nil)
	runs := 0
	err := p.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
		runs++
		statement := "INSERT INTO [A].[B] ([Id]: 1)"
		if runs == 1 {
			statement = "DROP"
		}
		_, err := tx.Exec(t.Context(), statement)
		return err
	})
	if err != nil || runs != 2 || e.connects.Load() != 2 {
		t.Fatalf("a session that ended before COMMIT: %d runs, %d Connects, %v", runs, e.connects.Load(), err)
	}

	s := newFakeServer(t)
	cfg := &mnemic.PoolConfig{Config: *s.config()}
	pool, err := mnemic.NewPoolConfig(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	done := make(chan error, 1)
	runs = 0
	go func() {
		done <- pool.RunTx(context.Background(), fastRetry, func(tx *mnemic.Tx) error { runs++; return nil })
	}()
	peer := s.accept()
	id, _ := peer.expect(protocol.OpConnect)
	peer.send(kit.ConnectOk(id, 1, "1.0.0"))
	id, _ = peer.expect(protocol.OpExecuteMql)
	peer.send(beginOk(id))
	peer.expect(protocol.OpExecuteMql)
	_ = peer.nc.Close()
	select {
	case err = <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("RunTx went on after a COMMIT written and not answered")
	}
	var ce *mnemic.ConnectionError
	if !errors.As(err, &ce) || ce.Outcome != mnemic.OutcomeUnknown || runs != 1 {
		t.Fatalf("a COMMIT written and not answered: %d runs, %v", runs, err)
	}
	select {
	case <-s.peers:
		t.Fatal("a new connection was opened to run again a transaction whose COMMIT may have committed")
	default:
	}
}

func TestManualTransaction(t *testing.T) {
	e := newEngine(t)
	conn := connectEngine(t, e)
	tx, err := conn.Begin(t.Context(), mnemic.IsolationDefault)
	if err != nil {
		t.Fatal(err)
	}
	rows, err := tx.Query(t.Context(), "FROM [A].[B]")
	if err != nil {
		t.Fatal(err)
	}
	if err := tx.Commit(t.Context()); err != nil {
		t.Fatal(err)
	}
	n := 0
	for _, err := range rows.All() {
		if err != nil {
			t.Fatal(err)
		}
		n++
	}
	if n != 3 {
		t.Fatalf("rows read after COMMIT: %d", n)
	}
	if _, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); !errors.Is(err, mnemic.ErrTxDone) {
		t.Fatalf("a statement after COMMIT: %v", err)
	}
	tx, _ = conn.Begin(t.Context(), mnemic.IsolationSnapshot)
	if err := tx.Rollback(t.Context()); err != nil {
		t.Fatal(err)
	}
	if conn.SessionState() != 0 {
		t.Fatalf("the session holds %s after ROLLBACK", conn.SessionState())
	}
	if _, err := conn.Begin(t.Context(), mnemic.Isolation("READ COMMITTED")); err == nil {
		t.Fatal("an isolation MQL does not have was accepted")
	}
}

// TestBatchFollowsTheRecipe sends every statement behind the successful BEGIN without waiting for their answers,
// commits once all succeeded, and at the first failure cancels the written statements, withdraws the unwritten ones
// and rolls back.
func TestBatchFollowsTheRecipe(t *testing.T) {
	e := newEngine(t)
	conn := connectEngine(t, e)
	statements := []mnemic.BatchStatement{{MQL: "INSERT INTO [A].[B] ([Id]: @id)", Args: []any{mnemic.Named("id", int32(1))}}, {MQL: "UPDATE [A].[B] SET ([N]: 1)"}}
	results, err := conn.Batch(t.Context(), statements, mnemic.BatchOptions{})
	if err != nil || len(results) != 2 || results[0].RowsAffected != 1 {
		t.Fatalf("a batch: %+v %v", results, err)
	}
	if got := e.statements(); !slices.Equal(got, []string{"BEGIN TRANSACTION", "INSERT INTO [A].[B] ([Id]: @id)", "UPDATE [A].[B] SET ([N]: 1)", "COMMIT"}) {
		t.Fatalf("the statements %q", got)
	}

	failing := []mnemic.BatchStatement{{MQL: "INSERT INTO [A].[B] ([Id]: 1)"}, {MQL: "FAIL"}, {MQL: "INSERT INTO [A].[B] ([Id]: 2)"}}
	before := len(e.statements())
	_, err = conn.Batch(t.Context(), failing, mnemic.BatchOptions{})
	var be *mnemic.BatchError
	if !errors.As(err, &be) || be.Index != 1 || len(be.Results) != 1 || !strings.Contains(err.Error(), "statement 1") {
		t.Fatalf("a failed batch: %v", err)
	}
	sent := e.statements()[before:]
	if sent[len(sent)-1] != "ROLLBACK" || slices.Contains(sent, "COMMIT") {
		t.Fatalf("a failed batch sent %q", sent)
	}
	if conn.SessionState() != 0 {
		t.Fatal("a failed batch left its transaction")
	}

	if _, err := conn.Batch(t.Context(), []mnemic.BatchStatement{{MQL: "INSERT"}, {MQL: "INSERT", Args: []any{mnemic.Named("v", map[string]int{})}}}, mnemic.BatchOptions{}); !errors.As(err, &be) || be.Index != 1 {
		t.Fatalf("a batch with a value no tag carries: %v", err)
	}
	if len(e.statements()) != before+len(sent) {
		t.Fatal("a batch refused before sending sent something")
	}
	// A statement too long for one frame is checked with the rest, so nothing is sent, not even the BEGIN.
	long := []mnemic.BatchStatement{{MQL: "INSERT INTO [A].[B] ([Id]: 1)"}, {MQL: "INSERT INTO [A].[B] ([S]: @s)", Args: []any{mnemic.Named("s", strings.Repeat("x", 17<<20))}}}
	_, err = conn.Batch(t.Context(), long, mnemic.BatchOptions{})
	if typ, _ := mnemic.ErrorType(err); !errors.As(err, &be) || be.Index != 1 || typ != "Refused" || len(e.statements()) != before+len(sent) {
		t.Fatalf("a batch with a statement too long for a frame: %q, %v, sent %q", typ, err, e.statements()[before+len(sent):])
	}
}

// TestBatchStoppedByItsContext cancels every written statement of a batch whose context ended, withdraws the ones
// the pending window still held, so they never reach the server, and rolls back.
func TestBatchStoppedByItsContext(t *testing.T) {
	e := newEngine(t)
	conn := connectEngine(t, e)
	statements := []mnemic.BatchStatement{{MQL: "HANG"}}
	for range 69 {
		statements = append(statements, mnemic.BatchStatement{MQL: "INSERT INTO [A].[B] ([Id]: 1)"})
	}
	ctx, cancel := context.WithCancel(t.Context())
	done := make(chan error, 1)
	go func() {
		_, err := conn.Batch(ctx, statements, mnemic.BatchOptions{})
		done <- err
	}()
	// BEGIN, then the 64 statements the window holds: the hanging one and 63 behind it.
	eventually(t, "a full window", func() bool { return len(e.statements()) == 65 })
	cancel()
	err := <-done
	var be *mnemic.BatchError
	if !errors.As(err, &be) || be.Index != 0 || !errors.Is(err, context.Canceled) {
		t.Fatalf("a cancelled batch: %v", err)
	}
	got := e.statements()
	if len(got) != 66 || got[65] != "ROLLBACK" || slices.Contains(got, "COMMIT") {
		t.Fatalf("a cancelled batch sent %d statements, ending %q", len(got), got[len(got)-1])
	}
}

// TestASessionAPluginEndedRunsTheTransactionAgain runs a transaction again on a new connection when a SessionEnded
// notice fails a statement of it or its COMMIT, which committed nothing, and reports the notice, its reason among it,
// where there is no other connection to run it on (conventions.md#retrying-transactions).
func TestASessionAPluginEndedRunsTheTransactionAgain(t *testing.T) {
	for _, during := range []string{"END", "COMMIT"} {
		t.Run(during, func(t *testing.T) {
			e := newEngine(t)
			e.endings.Store(true)
			if during == "COMMIT" {
				e.terminations.Store(2)
			}
			runs := 0
			work := func(tx *mnemic.Tx) error {
				runs++
				if during == "END" && runs == 1 {
					_, err := tx.Exec(t.Context(), "END")
					return err
				}
				_, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)")
				return err
			}
			if err := newPool(t, e, nil).RunTx(t.Context(), fastRetry, work); err != nil || runs != int(e.connects.Load()) || runs < 2 {
				t.Fatalf("on a pool: %d runs on %d connections, %v", runs, e.connects.Load(), err)
			}
			runs = 0
			e.terminations.Store(1)
			conn := connectEngine(t, e)
			err := conn.RunTx(t.Context(), fastRetry, work)
			var ended *mnemic.Error
			if !errors.As(err, &ended) || ended.Code != "SESSION_ENDED" || ended.Reason != "MAINTENANCE" || ended.Class != mnemic.ClassTransient || runs != 1 {
				t.Fatalf("on one connection: %d runs, %v", runs, err)
			}
		})
	}
}

// TestAStatementItsCallerCanceledRunsNothingAgain cancels a statement of a transaction function by its own context and
// stops it by a drain, by a catalog publication or by the end of its session: each is the cancellation, which runs nothing again.
func TestAStatementItsCallerCanceledRunsNothingAgain(t *testing.T) {
	for _, stop := range []string{"STATEMENT_DRAINED", "CATALOG_PUBLICATION_RETRY", "END", "TERMINATE"} {
		t.Run(stop, func(t *testing.T) {
			runs := 0
			err := newPool(t, newEngine(t), nil).RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
				runs++
				ctx, cancel := context.WithTimeout(t.Context(), 20*time.Millisecond)
				defer cancel()
				_, err := tx.Exec(ctx, "HANG "+stop)
				return err
			})
			var canceled *mnemic.CanceledError
			if !errors.As(err, &canceled) || canceled.Server == nil || runs != 1 {
				t.Fatalf("%d runs, %v", runs, err)
			}
		})
	}
}

// TestALostTransactionRunsAgainByTheRefusalItNames runs a transaction again when the statement after its loss is
// refused with a retryable class, as a session that asks for the refusal reads it, and not for TX_ABORTED.
func TestALostTransactionRunsAgainByTheRefusalItNames(t *testing.T) {
	for _, c := range []struct {
		class protocol.ErrorClass
		code  string
		runs  int
	}{{protocol.ClassTransient, "ROLE_CHANGING", 2}, {protocol.ClassUser, "TX_ABORTED", 1}} {
		e := newEngine(t)
		conn := connectEngine(t, e)
		runs := 0
		err := conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			if runs > 1 {
				return nil
			}
			e.refuse(c.class, c.code)
			_, err := tx.Exec(t.Context(), "REFUSED")
			return err
		})
		if runs != c.runs || (err == nil) != (c.runs == 2) {
			t.Errorf("%s/%s: %d runs, %v", c.class, c.code, runs, err)
		}
	}
}
