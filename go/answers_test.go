// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"context"
	"fmt"
	"maps"
	"runtime"
	"slices"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// answers records what a Config's StatementAnswered receives.
type answers struct {
	mu   sync.Mutex
	seen []string
}

func (a *answers) record(answer mnemic.StatementAnswer) {
	a.mu.Lock()
	defer a.mu.Unlock()
	text := fmt.Sprintf("%s %t", answer.MQL, answer.Succeeded)
	if answer.Annotations == nil {
		text += " missing"
	}
	for _, name := range slices.Sorted(maps.Keys(answer.Annotations)) {
		text += fmt.Sprintf(" %s=%v", name, answer.Annotations[name])
	}
	a.seen = append(a.seen, text)
}

func (a *answers) all() []string {
	a.mu.Lock()
	defer a.mu.Unlock()
	return slices.Clone(a.seen)
}

// TestStatementAnswersCarryTheirAnnotations hands the application each answer, rows, an acknowledgement and an error,
// with the values the server's plugins set on it, before the call that sent the statement returns.
func TestStatementAnswersCarryTheirAnnotations(t *testing.T) {
	var seen answers
	s := newFakeServer(t)
	conn, p := s.open(func(c *mnemic.Config) { c.StatementAnswered = seen.record })
	go func() {
		id, _ := p.expect(protocol.OpExecuteMql)
		p.send(kit.ResultSchema(id, kit.IDSchema), kit.IDRow(id, 1),
			kit.Annotations(id, protocol.Annotation{Name: "kit.note", Value: "read"}, protocol.Annotation{Name: "kit.at", Value: int64(-7)}, protocol.Annotation{Name: "kit.flag", Value: true}),
			kit.ResultEnd(id, 0, false))
		id, _ = p.expect(protocol.OpExecuteMql)
		p.send(kit.MqlOk(id, 0, 1, ""))
		id, _ = p.expect(protocol.OpExecuteMql)
		p.send(kit.Annotations(id, protocol.Annotation{Name: "kit.note", Value: ""}), kit.Error(id, 0, protocol.ClassUser, "UNIQUE_VIOLATION", "failed"))
	}()
	want := []string{"FROM [A].[B] true kit.at=-7 kit.flag=true kit.note=read", "INSERT 1 true", "INSERT 2 false kit.note="}
	for i, statement := range []string{"FROM [A].[B]", "INSERT 1", "INSERT 2"} {
		if _, err := conn.Exec(t.Context(), statement); (err != nil) != (i == 2) {
			t.Fatal(err)
		}
		if got := seen.all(); !slices.Equal(got, want[:i+1]) {
			t.Fatalf("after statement %d the application was told of %q, want %q", i, got, want[:i+1])
		}
	}
}

// TestEveryStatementTheClientSendsIsReported reports a transaction's, a batch's and a subscription's own statements once
// each, and nothing for a reset, a statement never sent and one whose connection ended before its answer.
func TestEveryStatementTheClientSendsIsReported(t *testing.T) {
	e := newEngine(t)
	var seen answers
	cfg := e.config()
	cfg.StatementAnswered = seen.record
	conn, err := mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	ctx := t.Context()
	if err := conn.RunTx(ctx, fastRetry, func(tx *mnemic.Tx) error { _, err := tx.Exec(ctx, "INSERT"); return err }); err != nil {
		t.Fatal(err)
	}
	if _, err := conn.Batch(ctx, []mnemic.BatchStatement{{MQL: "UPDATE"}, {MQL: "FAIL"}}, mnemic.BatchOptions{}); err == nil {
		t.Fatal("the batch succeeded")
	}
	sub, err := conn.Subscribe(ctx, "SUBSCRIBE TO [A].[B]")
	if err != nil {
		t.Fatal(err)
	}
	if err := sub.Close(ctx); err != nil {
		t.Fatal(err)
	}
	if err := conn.Reset(ctx); err != nil {
		t.Fatal(err)
	}
	stopped, stop := context.WithCancel(ctx)
	stop()
	_, _ = conn.Exec(stopped, "NEVER")
	_, _ = conn.Exec(ctx, "DROP")
	_, _ = conn.Exec(ctx, "AFTER")
	want := []string{"BEGIN TRANSACTION true", "INSERT true", "COMMIT true", "BEGIN TRANSACTION true", "UPDATE true", "FAIL false", "ROLLBACK true", "SUBSCRIBE TO [A].[B] true", "UNSUBSCRIBE @id true"}
	if got := seen.all(); !slices.Equal(got, want) {
		t.Fatalf("the application was told of\n%q, want\n%q", got, want)
	}
}

// TestAHandlerThatPanicsFailsNothing lets the answer go on to its caller.
func TestAHandlerThatPanicsFailsNothing(t *testing.T) {
	e := newEngine(t)
	cfg := e.config()
	cfg.StatementAnswered = func(mnemic.StatementAnswer) { panic("the handler failed") }
	conn, err := mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	for range 2 {
		if result, err := conn.Exec(t.Context(), "INSERT"); err != nil || result.RowsAffected != 1 {
			t.Fatalf("%+v %v", result, err)
		}
	}
}

// A handler that blocks, or that waits for its own connection, holds no caller past its context, and one that ends its
// goroutine, as a test's FailNow does, loses no answer.
func TestAHandlerOfStatementAnswersHoldsNoCallerPastItsContext(t *testing.T) {
	for name, handler := range map[string]func(ctx context.Context, c *mnemic.Conn){
		"blocks":              func(ctx context.Context, _ *mnemic.Conn) { <-ctx.Done() },
		"uses its connection": func(ctx context.Context, c *mnemic.Conn) { _, _ = c.Exec(ctx, "INSERT B") },
		"ends its goroutine":  func(context.Context, *mnemic.Conn) { runtime.Goexit() },
	} {
		t.Run(name, func(t *testing.T) {
			engine := newEngine(t)
			cfg := engine.config()
			cfg.CancelGrace = 500 * time.Millisecond
			held, release := context.WithCancel(context.Background())
			defer release()
			var c *mnemic.Conn
			cfg.StatementAnswered = func(answer mnemic.StatementAnswer) {
				if answer.MQL == "INSERT A" {
					handler(held, c)
				}
			}
			c, err := mnemic.ConnectConfig(context.Background(), cfg)
			if err != nil {
				t.Fatal(err)
			}
			defer c.Close()
			for _, mql := range []string{"INSERT A", "INSERT C"} {
				ctx, cancel := context.WithTimeout(context.Background(), 300*time.Millisecond)
				defer cancel()
				done := make(chan error, 1)
				go func() {
					_, err := c.Exec(ctx, mql)
					done <- err
				}()
				select {
				case err := <-done:
					if err != nil {
						t.Errorf("%s: %v, though its answer arrived", mql, err)
					}
				case <-time.After(10 * time.Second):
					t.Fatalf("%s waits past its context", mql)
				}
			}
		})
	}
}

// The caller of a query learns that its rows ended only once the handler was told, however late it reads them.
func TestTheRowsOfAnAnswerEndAfterTheirHandlerReturned(t *testing.T) {
	engine := newEngine(t)
	cfg := engine.config()
	var told atomic.Bool
	cfg.StatementAnswered = func(answer mnemic.StatementAnswer) {
		if answer.MQL == "ROWSCONFLICT" {
			time.Sleep(300 * time.Millisecond)
			told.Store(true)
		}
	}
	c, err := mnemic.ConnectConfig(context.Background(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	rows, err := c.Query(context.Background(), "ROWSCONFLICT")
	if err != nil {
		t.Fatal(err)
	}
	if !rows.Next() {
		t.Fatal(rows.Err())
	}
	time.Sleep(100 * time.Millisecond)
	if rows.Next() || rows.Err() != nil || !told.Load() {
		t.Errorf("the rows ended with %v before the handler returned", rows.Err())
	}
}
