// SPDX-License-Identifier: Apache-2.0

//go:build integration

package mnemic_test

import (
	"context"
	"errors"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	mnemic "mnemic.io/go"
)

// itemsDatabase is a fresh database holding [App].[Items] ([Id] INT32 PRIMARY KEY, [N] INT32), and a pool on it.
func itemsDatabase(t *testing.T, mutate func(*mnemic.PoolConfig)) (string, *mnemic.Pool) {
	t.Helper()
	name := database(t, "go_pool")
	cfg := &mnemic.PoolConfig{Config: *configFor(t, serverURL, name), MaxConnections: 4}
	if mutate != nil {
		mutate(cfg)
	}
	pool, err := mnemic.NewPoolConfig(cfg)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = pool.Close() })
	// A migration's statements share one session, so they share one lease.
	lease, err := pool.Acquire(ctxFor(t))
	if err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"BEGIN MIGRATION 0", "CREATE COLLECTION [App].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [N] INT32 NOT NULL)", "COMMIT MIGRATION"} {
		if _, err := lease.Exec(ctxFor(t), statement); err != nil {
			t.Fatal(err)
		}
	}
	lease.Release()
	return name, pool
}

func count(t *testing.T, pool *mnemic.Pool) int {
	t.Helper()
	rows, err := pool.Query(ctxFor(t), "FROM [App].[Items]")
	if err != nil {
		t.Fatal(err)
	}
	n := 0
	for _, err := range rows.All() {
		if err != nil {
			t.Fatal(err)
		}
		n++
	}
	return n
}

// TestPoolOnline runs many statements through a pool of four connections, and resets a session that SET changed
// before another holder gets it.
func TestPoolOnline(t *testing.T) {
	_, pool := itemsDatabase(t, nil)
	var wg sync.WaitGroup
	errs := make(chan error, 64)
	for i := range 64 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if _, err := pool.Exec(context.Background(), "INSERT INTO [App].[Items] ([Id]: @id, [N]: 0)", mnemic.Named("id", int32(i))); err != nil {
				errs <- err
			}
		}()
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatal(err)
	}
	if n := count(t, pool); n != 64 {
		t.Fatalf("%d rows", n)
	}
	if s := pool.Stats(); s.Idle+s.Leased > 4 {
		t.Fatalf("the pool holds %+v", s)
	}
	lease, err := pool.Acquire(ctxFor(t))
	if err != nil {
		t.Fatal(err)
	}
	conn := mnemic.LeasedConn(lease)
	if _, err := lease.Exec(ctxFor(t), "SET STATEMENT TIMEOUT '30s'"); err != nil {
		t.Fatal(err)
	}
	if conn.SessionState()&mnemic.SessionSettings == 0 {
		t.Fatalf("SET left the session state %s", conn.SessionState())
	}
	lease.Release()
	for range 4 {
		again, err := pool.Acquire(ctxFor(t))
		if err != nil {
			t.Fatal(err)
		}
		if mnemic.LeasedConn(again) == conn && conn.SessionState() != 0 {
			t.Fatal("a session SET changed was leased again without a reset")
		}
		defer again.Release()
	}
}

// TestALeasesTransactionEndsWithTheLeaseOnline begins a transaction on a lease and releases the lease, which the next
// holder then leases on the same connection and begins a transaction of its own on: the first transaction's statement
// and its Commit are refused and its Rollback sends nothing, so the next holder's transaction runs on, and nothing of
// either commits (conventions.md#connection-pools).
func TestALeasesTransactionEndsWithTheLeaseOnline(t *testing.T) {
	_, pool := itemsDatabase(t, func(c *mnemic.PoolConfig) { c.MaxConnections = 1 })
	lease, err := pool.Acquire(ctxFor(t))
	if err != nil {
		t.Fatal(err)
	}
	conn := mnemic.LeasedConn(lease)
	tx, err := lease.Begin(ctxFor(t), mnemic.IsolationDefault)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := tx.Exec(ctxFor(t), "INSERT INTO [App].[Items] ([Id]: 1, [N]: 0)"); err != nil {
		t.Fatal(err)
	}
	lease.Release()
	next, err := pool.Acquire(ctxFor(t))
	if err != nil {
		t.Fatal(err)
	}
	defer next.Release()
	if mnemic.LeasedConn(next) != conn {
		t.Fatal("the next lease has another connection")
	}
	for _, statement := range []string{"BEGIN TRANSACTION", "INSERT INTO [App].[Items] ([Id]: 2, [N]: 0)"} {
		if _, err := next.Exec(ctxFor(t), statement); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := tx.Exec(ctxFor(t), "INSERT INTO [App].[Items] ([Id]: 3, [N]: 0)"); !errors.Is(err, mnemic.ErrLeaseReleased) {
		t.Errorf("a statement of the transaction whose lease was released: %v", err)
	}
	// Sent, this COMMIT would commit the next holder's transaction.
	if err := tx.Commit(ctxFor(t)); !errors.Is(err, mnemic.ErrLeaseReleased) {
		t.Errorf("the Commit of the transaction whose lease was released: %v", err)
	}
	if err := tx.Rollback(ctxFor(t)); !errors.Is(err, mnemic.ErrTxDone) {
		t.Errorf("the Rollback of the transaction whose lease was released: %v", err)
	}
	if conn.SessionState()&mnemic.SessionTransaction == 0 {
		t.Error("the next holder's transaction ended")
	}
	if _, err := next.Exec(ctxFor(t), "ROLLBACK"); err != nil {
		t.Error(err)
	}
	next.Release()
	if n := count(t, pool); n != 0 {
		t.Errorf("%d rows, want none", n)
	}
}

// TestRunTxRetriesAConflictOnline runs two transactions that write the same document: the second meets the first's
// write as TX_CONFLICT_FWW, rolls back and runs again once the first committed.
func TestRunTxRetriesAConflictOnline(t *testing.T) {
	_, pool := itemsDatabase(t, nil)
	if _, err := pool.Exec(ctxFor(t), "INSERT INTO [App].[Items] ([Id]: 1, [N]: 0)"); err != nil {
		t.Fatal(err)
	}
	wrote, release := make(chan struct{}), make(chan struct{})
	first := make(chan error, 1)
	go func() {
		first <- pool.RunTx(context.Background(), mnemic.TxOptions{}, func(tx *mnemic.Tx) error {
			if _, err := tx.Exec(context.Background(), "UPDATE [App].[Items] SET ([N]: 1) WHERE [Id] = 1"); err != nil {
				return err
			}
			close(wrote)
			<-release
			return nil
		})
	}()
	<-wrote
	var attempts atomic.Int32
	second := make(chan error, 1)
	go func() {
		second <- pool.RunTx(context.Background(), mnemic.TxOptions{Retry: mnemic.RetryPolicy{MaxAttempts: 50, InitialDelay: 10 * time.Millisecond, MaxDelay: 50 * time.Millisecond}}, func(tx *mnemic.Tx) error {
			if attempts.Add(1) == 2 {
				close(release)
			}
			_, err := tx.Exec(context.Background(), "UPDATE [App].[Items] SET ([N]: 2) WHERE [Id] = 1")
			return err
		})
	}()
	if err := <-first; err != nil {
		t.Fatal(err)
	}
	if err := <-second; err != nil {
		t.Fatalf("the second transaction: %v", err)
	}
	if attempts.Load() < 2 {
		t.Fatalf("the second transaction ran %d times; it met no conflict", attempts.Load())
	}
	rows, err := pool.Query(ctxFor(t), "FROM [App].[Items] WHERE [Id] = 1 SELECT [N]")
	if err != nil {
		t.Fatal(err)
	}
	for row, err := range rows.All() {
		if err != nil {
			t.Fatal(err)
		}
		if v, _ := row.Get("N"); v != int32(2) {
			t.Fatalf("the document holds %v", v)
		}
	}
}

// TestBatchOnline commits a batch, and a batch that fails at a statement commits nothing.
func TestBatchOnline(t *testing.T) {
	_, pool := itemsDatabase(t, nil)
	results, err := pool.Batch(ctxFor(t), []mnemic.BatchStatement{
		{MQL: "INSERT INTO [App].[Items] ([Id]: @id, [N]: 1)", Args: []any{mnemic.Named("id", int32(1))}},
		{MQL: "INSERT INTO [App].[Items] ([Id]: @id, [N]: 1)", Args: []any{mnemic.Named("id", int32(2))}},
	}, mnemic.BatchOptions{})
	if err != nil || len(results) != 2 || results[1].RowsAffected != 1 {
		t.Fatalf("a batch: %+v %v", results, err)
	}
	_, err = pool.Batch(ctxFor(t), []mnemic.BatchStatement{
		{MQL: "INSERT INTO [App].[Items] ([Id]: 3, [N]: 1)"},
		{MQL: "INSERT INTO [App].[Items] ([Id]: 1, [N]: 1)"},
		{MQL: "INSERT INTO [App].[Items] ([Id]: 4, [N]: 1)"},
	}, mnemic.BatchOptions{Isolation: mnemic.IsolationSerializable})
	var be *mnemic.BatchError
	var e *mnemic.Error
	if !errors.As(err, &be) || be.Index != 1 || !errors.As(err, &e) {
		t.Fatalf("a batch with a duplicate key: %v", err)
	}
	if n := count(t, pool); n != 2 {
		t.Fatalf("%d rows after the failed batch, want the first batch's 2", n)
	}
}

// TestABatchThatEndsItsTransactionOnline runs batches with a COMMIT of their own. One behind a read that fails is never
// sent, since the failed read leaves a transaction it would commit; one that ends the batch needs no other behind it; and a
// caller that gives up behind one that succeeded reads in the results that something was saved.
func TestABatchThatEndsItsTransactionOnline(t *testing.T) {
	_, pool := itemsDatabase(t, nil)
	insert := func(id int) mnemic.BatchStatement {
		return mnemic.BatchStatement{MQL: "INSERT INTO [App].[Items] ([Id]: @id, [N]: 1)", Args: []any{mnemic.Named("id", int32(id))}}
	}
	commit, begin := mnemic.BatchStatement{MQL: "COMMIT"}, mnemic.BatchStatement{MQL: "BEGIN TRANSACTION"}
	var be *mnemic.BatchError
	for range 20 {
		_, err := pool.Batch(ctxFor(t), []mnemic.BatchStatement{insert(1), {MQL: "FROM [App].[Nowhere]"}, commit, begin, insert(2)}, mnemic.BatchOptions{})
		if !errors.As(err, &be) || be.Index != 1 || len(be.Results) != 1 {
			t.Fatalf("a batch whose read fails: %v", err)
		}
		if n := count(t, pool); n != 0 {
			t.Fatalf("%d rows after a batch whose read failed, want none", n)
		}
	}
	results, err := pool.Batch(ctxFor(t), []mnemic.BatchStatement{insert(1), commit}, mnemic.BatchOptions{})
	if err != nil || len(results) != 2 || count(t, pool) != 1 {
		t.Fatalf("a batch that ends its transaction itself: %+v %v", results, err)
	}
	ctx, cancel := context.WithTimeout(ctxFor(t), 500*time.Millisecond)
	defer cancel()
	slow := mnemic.BatchStatement{MQL: "FROM SERIES 1 TO 1000000 [a] CROSS JOIN SERIES 1 TO 1000000 [b] SELECT COUNT(*) AS [N]"}
	_, err = pool.Batch(ctx, []mnemic.BatchStatement{insert(2), commit, slow, insert(3)}, mnemic.BatchOptions{})
	if !errors.As(err, &be) || be.Index != 2 || len(be.Results) != 2 || !errors.Is(err, context.DeadlineExceeded) || count(t, pool) != 2 {
		t.Fatalf("a batch given up behind its own COMMIT: %v", err)
	}
}

// TestSubscriptionOnline receives a change another session commits, on a subscription written as usual and on one
// whose keyword is in lower case behind a comment a CR ends, which the server reads alike, and ends both with the
// server's error when the collection is dropped.
func TestSubscriptionOnline(t *testing.T) {
	_, pool := itemsDatabase(t, nil)
	sub, err := pool.Subscribe(ctxFor(t), "SUBSCRIBE TO [App].[Items]")
	if err != nil {
		t.Fatal(err)
	}
	lower, err := pool.Subscribe(ctxFor(t), "-- a note a CR ends\rsubscribe to [App].[Items]")
	if err != nil {
		t.Fatal(err)
	}
	if sub.Kind() != mnemic.SubscriptionChange || lower.Kind() != mnemic.SubscriptionChange || pool.Stats().Leased != 2 {
		t.Fatalf("the subscriptions %v and %v hold no lease each: %+v", sub.Kind(), lower.Kind(), pool.Stats())
	}
	if _, err := pool.Exec(ctxFor(t), "INSERT INTO [App].[Items] ([Id]: 7, [N]: 1)"); err != nil {
		t.Fatal(err)
	}
	for _, s := range []*mnemic.Subscription{sub, lower} {
		n, err := s.Next(ctxFor(t))
		if err != nil || n.Key.Value != int32(7) || n.ChangeType != mnemic.ChangeInsert || n.Collection != "[App].[Items]" {
			t.Fatalf("the notification %+v %v", n, err)
		}
	}
	lease, err := pool.Acquire(ctxFor(t))
	if err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"BEGIN MIGRATION 1", "DROP COLLECTION [App].[Items]", "COMMIT MIGRATION"} {
		if _, err := lease.Exec(ctxFor(t), statement); err != nil {
			t.Fatal(err)
		}
	}
	lease.Release()
	for _, s := range []*mnemic.Subscription{sub, lower} {
		_, err = s.Next(ctxFor(t))
		var e *mnemic.Error
		if !errors.As(err, &e) || e.Code != "COLLECTION_NOT_FOUND" {
			t.Fatalf("the end of a dropped collection's subscription: %v", err)
		}
	}
	eventually(t, "the subscriptions' leases", func() bool { return pool.Stats().Leased == 0 })
}

// TestAStatementAfterTheEndOnline confirms against a live server what a statement on a connection after its end
// reports (conventions.md#telemetry): after the application closed the connection, ConnectionFailed, and after the
// server ended the session of a dropped database, the SessionTerminated notice, with SESSION_TERMINATED as its status
// code; the operation ends with the error the call returns.
func TestAStatementAfterTheEndOnline(t *testing.T) {
	name := database(t, "go_end")
	for _, c := range []struct {
		name            string
		end             func(*testing.T, *mnemic.Conn)
		errorType, code string
	}{
		{"the application's close", func(_ *testing.T, conn *mnemic.Conn) { _ = conn.Close() }, "ConnectionFailed", ""},
		{"the database's drop", func(t *testing.T, _ *mnemic.Conn) {
			exec(t, connect(t, configFor(t, serverURL, "")), "DROP DATABASE ["+name+"]")
		}, "Cancellation/SESSION_TERMINATED", "SESSION_TERMINATED"},
	} {
		rec := &recorder{}
		cfg := configFor(t, serverURL, name)
		cfg.Telemetry = rec
		conn := connect(t, cfg)
		exec(t, conn, "SET STATEMENT TIMEOUT '30s'")
		c.end(t, conn)
		select {
		case <-conn.Done():
		case <-time.After(10 * time.Second):
			t.Fatalf("the connection outlived %s", c.name)
		}
		rec.mu.Lock()
		rec.errs = nil
		rec.mu.Unlock()
		_, err := conn.Exec(ctxFor(t), "SET STATEMENT TIMEOUT '30s'")
		rec.mu.Lock()
		errs := append([]error(nil), rec.errs...)
		rec.mu.Unlock()
		if errorType, code := mnemic.ErrorType(err); errorType != c.errorType || code != c.code || len(errs) != 1 || errs[0] != err {
			t.Errorf("a statement after %s: %q %q, the operation ended with %v: %v", c.name, errorType, code, errs, err)
		}
	}
}

// TestTheFirstWordAsTheServerReadsIt runs statements that begin past each of the six white space characters MQL skips
// and past other white space, and finds the server reading their first word as the client does
// (conventions.md#a-statements-first-word): it runs the first, and refuses the others with SYNTAX_ERROR, as Subscribe
// refuses a SUBSCRIBE behind them before sending it.
func TestTheFirstWordAsTheServerReadsIt(t *testing.T) {
	_, pool := itemsDatabase(t, nil)
	for _, skipped := range []string{" ", "\t", "\n", "\v", "\f", "\r", "/* a note */\v", "-- a note\r"} {
		if _, err := pool.Exec(ctxFor(t), skipped+"FROM [App].[Items]"); err != nil {
			t.Errorf("%q before the first word: %v", skipped, err)
		}
		sub, err := pool.Subscribe(ctxFor(t), skipped+"SUBSCRIBE TO [App].[Items]")
		if err != nil {
			t.Errorf("%q before SUBSCRIBE: %v", skipped, err)
			continue
		}
		if err := sub.Close(ctxFor(t)); err != nil {
			t.Fatal(err)
		}
	}
	for _, other := range []string{"\u00a0", "\u0085", "\u2028", "\u3000", "/* a note */\u202f"} {
		_, err := pool.Exec(ctxFor(t), other+"FROM [App].[Items]")
		var e *mnemic.Error
		if !errors.As(err, &e) || e.Code != "SYNTAX_ERROR" {
			t.Errorf("%q before the first word: %v", other, err)
		}
		if _, err := pool.Subscribe(ctxFor(t), other+"SUBSCRIBE TO [App].[Items]"); err == nil || errors.As(err, &e) {
			t.Errorf("%q before SUBSCRIBE was not refused before it was sent: %v", other, err)
		}
	}
}
