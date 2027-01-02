// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"context"
	"errors"
	"fmt"
	"math"
	"net"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// TestDefaults holds the client's defaults to the conventions' table (conventions.md#defaults).
func TestDefaults(t *testing.T) {
	for name, c := range map[string]struct{ got, want any }{
		"opening a TCP connection": {mnemic.DefaultConnectTimeout, 5 * time.Second},
		"the TLS handshake":        {mnemic.DefaultTLSHandshakeTimeout, 10 * time.Second},
		"the Connect answer":       {mnemic.DefaultConnectAnswerTimeout, 30 * time.Second},
		"heartbeat":                {mnemic.DefaultHeartbeatInterval, 20 * time.Second},
		"cancellation grace":       {mnemic.DefaultCancelGrace, 5 * time.Second},
		"rows held after a cancel": {mnemic.DefaultCancelledRowBytes, 1 << 20},
		"unread notifications":     {mnemic.DefaultSubscriptionBuffer, 1024},
		"pool size":                {mnemic.DefaultMaxConnections, 16},
		"pool idle time":           {mnemic.DefaultIdleTimeout, 5 * time.Minute},
		"pool idle check":          {mnemic.DefaultEvictionInterval, time.Minute},
		"pool wait":                {mnemic.DefaultAcquireTimeout, 10 * time.Second},
		"pool probe bypass":        {mnemic.DefaultHealthCheckBypass, 500 * time.Millisecond},
		"pool probe timeout":       {mnemic.DefaultHealthCheckTimeout, 2 * time.Second},
		"pool reset":               {mnemic.DefaultResetTimeout, 5 * time.Second},
		"transaction attempts":     {mnemic.DefaultRetryAttempts, 5},
		"first retry ceiling":      {mnemic.DefaultRetryInitialDelay, 20 * time.Millisecond},
		"largest retry ceiling":    {mnemic.DefaultRetryMaxDelay, time.Second},
	} {
		if c.got != c.want {
			t.Errorf("%s: %v, not %v", name, c.got, c.want)
		}
	}
}

// TestClientBoundsAreTimeouts fails a connection whose TCP open or TLS handshake outlasts its bound with
// mnemic.ErrTimeout, which error.type reports as Timeout.
func TestClientBoundsAreTimeouts(t *testing.T) {
	cfg, _ := mnemic.ParseConfig("tcp://app:secret@db.example.com/shop")
	cfg.ConnectTimeout = 100 * time.Millisecond
	cfg.DialContext = func(ctx context.Context, _, _ string) (net.Conn, error) {
		<-ctx.Done()
		return nil, ctx.Err()
	}
	if _, err := mnemic.ConnectConfig(t.Context(), cfg); !errors.Is(err, mnemic.ErrTimeout) {
		t.Fatalf("a TCP open past its bound: %v", err)
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	go func() {
		for {
			nc, err := ln.Accept()
			if err != nil {
				return
			}
			go func() {
				defer nc.Close()
				_, _ = nc.Read(make([]byte, 4096))
				time.Sleep(time.Second)
			}()
		}
	}()
	cfg, _ = mnemic.ParseConfig("tcps://app:secret@" + ln.Addr().String() + "/shop")
	cfg.CertificateFingerprint = strings.Repeat("0", 62) + "AB"
	cfg.TLSHandshakeTimeout = 100 * time.Millisecond
	started := time.Now()
	_, err = mnemic.ConnectConfig(t.Context(), cfg)
	if !errors.Is(err, mnemic.ErrTimeout) || time.Since(started) > 900*time.Millisecond {
		t.Fatalf("a TLS handshake past its bound: %v after %s", err, time.Since(started))
	}
	if typ, _ := mnemic.ErrorType(err); typ != "Timeout" {
		t.Fatalf("error.type %q", typ)
	}
	// The application's own deadline is no bound of the client's.
	ctx, cancel := context.WithTimeout(t.Context(), 100*time.Millisecond)
	defer cancel()
	cfg.TLSHandshakeTimeout = 0
	if _, err := mnemic.ConnectConfig(ctx, cfg); err == nil || errors.Is(err, mnemic.ErrTimeout) {
		t.Fatalf("the application's deadline: %v", err)
	}
}

// TestTheConnectAnswerIsBounded closes a connection whose Connect the server does not answer within its bound, a
// Timeout, also when the caller's context has no deadline.
func TestTheConnectAnswerIsBounded(t *testing.T) {
	s := newFakeServer(t)
	cfg := s.config()
	cfg.ConnectAnswerTimeout = 200 * time.Millisecond
	done := make(chan error, 1)
	go func() {
		_, err := mnemic.ConnectConfig(context.Background(), cfg)
		done <- err
	}()
	p := s.accept()
	p.expect(protocol.OpConnect)
	select {
	case err := <-done:
		if typ, _ := mnemic.ErrorType(err); !errors.Is(err, mnemic.ErrTimeout) || typ != "Timeout" {
			t.Fatalf("an unanswered Connect: %v (%s)", err, typ)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("an unanswered Connect waited past its bound")
	}
}

// TestAnAbandonedQueryIsReadToItsEnd reads the answer of rows the caller dropped without closing them to its terminal
// frame in the background, so the connection serves the statements behind it (conventions.md#cancellation).
func TestAnAbandonedQueryIsReadToItsEnd(t *testing.T) {
	e := newEngine(t)
	cfg := e.config()
	cfg.RowBufferBytes = 1
	conn, err := mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	func() {
		if _, err := conn.Query(t.Context(), "FROM [A].[B]"); err != nil {
			t.Fatal(err)
		}
	}()
	deadline := time.Now().Add(10 * time.Second)
	for {
		runtime.GC()
		ctx, cancel := context.WithTimeout(t.Context(), 200*time.Millisecond)
		_, err := conn.Exec(ctx, "INSERT INTO [A].[B] ([Id]: 1)")
		cancel()
		if err == nil {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("the abandoned rows still hold the connection: %v", err)
		}
	}
}

// TestCancelledRowsAreBounded closes the connection when the rows a cancelled query's answer sends before its
// terminal frame pass the bound, and reports the outcome as unknown.
func TestCancelledRowsAreBounded(t *testing.T) {
	e := newEngine(t)
	cfg := e.config()
	cfg.CancelledRowBytes = 256
	// The grace outlasts the test, so only the bound can close the connection.
	cfg.CancelGrace = time.Minute
	conn, err := mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	ctx, cancel := context.WithCancel(t.Context())
	rows, err := conn.Query(ctx, "FLOOD")
	if err != nil {
		t.Fatal(err)
	}
	cancel()
	done := make(chan struct{})
	go func() {
		for range rows.All() {
		}
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("the rows past the bound held the connection open")
	}
	var ce *mnemic.ConnectionError
	if !errors.As(rows.Err(), &ce) || ce.Outcome != mnemic.OutcomeUnknown || errors.Is(rows.Err(), mnemic.ErrTimeout) {
		t.Fatalf("rows past the bound after a cancel: %v", rows.Err())
	}
	select {
	case <-conn.Done():
	case <-time.After(5 * time.Second):
		t.Fatal("the connection stayed open")
	}
}

// TestEmptyBatchSendsNothing returns no results for an empty batch, sends nothing for it, and reports it as a BATCH
// of size 0 that succeeded (conventions.md#batches): on a connection, and on a pool, which leases no connection for
// it, so it succeeds at once also on a pool the application closed and on one whose every connection is leased.
func TestEmptyBatchSendsNothing(t *testing.T) {
	type batcher func(context.Context, []mnemic.BatchStatement, mnemic.BatchOptions) ([]mnemic.Result, error)
	pool := func(t *testing.T, e *engine, rec *recorder, mutate func(*mnemic.PoolConfig)) *mnemic.Pool {
		return newPool(t, e, func(c *mnemic.PoolConfig) {
			c.Telemetry = rec
			if mutate != nil {
				mutate(c)
			}
		})
	}
	for _, c := range []struct {
		name string
		open func(*testing.T, *engine, *recorder) batcher
	}{
		{"a connection", func(t *testing.T, e *engine, rec *recorder) batcher {
			cfg := e.config()
			cfg.Telemetry = rec
			conn, err := mnemic.ConnectConfig(t.Context(), cfg)
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() { _ = conn.Close() })
			return conn.Batch
		}},
		{"an open pool", func(t *testing.T, e *engine, rec *recorder) batcher { return pool(t, e, rec, nil).Batch }},
		{"a closed pool", func(t *testing.T, e *engine, rec *recorder) batcher {
			p := pool(t, e, rec, nil)
			if err := p.Close(); err != nil {
				t.Fatal(err)
			}
			return p.Batch
		}},
		{"a pool whose every connection is leased", func(t *testing.T, e *engine, rec *recorder) batcher {
			p := pool(t, e, rec, func(c *mnemic.PoolConfig) {
				c.MaxConnections = 1
				c.AcquireTimeout = time.Minute
			})
			held, err := p.Acquire(t.Context())
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(held.Release)
			return p.Batch
		}},
	} {
		t.Run(c.name, func(t *testing.T) {
			e := newEngine(t)
			rec := &recorder{}
			batch := c.open(t, e, rec)
			rec.mu.Lock()
			rec.ops, rec.errs, rec.pool = nil, nil, nil
			rec.mu.Unlock()
			connects := e.connects.Load()
			type outcome struct {
				results []mnemic.Result
				err     error
			}
			done := make(chan outcome, 1)
			go func() {
				results, err := batch(t.Context(), nil, mnemic.BatchOptions{})
				done <- outcome{results, err}
			}()
			var got outcome
			select {
			case got = <-done:
			case <-time.After(2 * time.Second):
				t.Fatal("an empty batch waited for a connection")
			}
			if got.err != nil || got.results == nil || len(got.results) != 0 {
				t.Fatalf("an empty batch: %v %v", got.results, got.err)
			}
			if sent := e.statements(); len(sent) != 0 || e.connects.Load() != connects {
				t.Fatalf("an empty batch sent %q, %d Connects", sent, e.connects.Load()-connects)
			}
			rec.mu.Lock()
			defer rec.mu.Unlock()
			if len(rec.ops) != 1 || rec.ops[0].Name != "BATCH" || !rec.ops[0].Batch || rec.ops[0].BatchSize != 0 || rec.ops[0].Text != "" ||
				len(rec.errs) != 1 || rec.errs[0] != nil || len(rec.pool) != 0 {
				t.Fatalf("the empty batch's operation %+v ended with %v, the pool's events %q", rec.ops, rec.errs, rec.pool)
			}
		})
	}
}

// TestRetryFollowsTheConventions retries as the failure that decides an attempt says: the first failure of a statement
// the function sent, or without one the function's own, its BEGIN's or its COMMIT's, a statement refused because the
// connection ended reporting that end only when the function returns it; it reruns on a new connection a transaction
// whose session ended before COMMIT was written, and a retryable one whose connection ended after it, reports the
// failure where it has no other connection, and stops at a failed ROLLBACK and at a ROLLBACK_CLEANUP_FAILED from any
// statement; a hand-run transaction's Commit returns a failed ROLLBACK it wrote with the failure before it
// (conventions.md#retrying-transactions).
func TestRetryFollowsTheConventions(t *testing.T) {
	t.Run("the first statement failure decides", func(t *testing.T) {
		e := newEngine(t)
		conn := connectEngine(t, e)
		e.conflicts.Store(1)
		runs := 0
		err := conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			if _, err := tx.Exec(t.Context(), "CONFLICT"); err != nil {
				return errors.New("the application's own failure")
			}
			return nil
		})
		if err != nil || runs != 2 {
			t.Fatalf("a conflict the function wrapped: %d runs, %v", runs, err)
		}
		// Without a failed statement, the function's own failure decides by what it is: a conflict runs it again, on
		// the same connection, and any other failure of its own nothing.
		runs = 0
		err = conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			if runs == 1 {
				return &mnemic.Error{Class: mnemic.ClassConflict, Code: "TX_CONFLICT_FWW"}
			}
			return nil
		})
		if err != nil || runs != 2 || e.connects.Load() != 1 {
			t.Fatalf("a conflict of the function's own: %d runs, %d Connects, %v", runs, e.connects.Load(), err)
		}
		runs = 0
		err = conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			return &mnemic.Error{Class: mnemic.ClassUser, Code: "COLLECTION_NOT_FOUND"}
		})
		if err == nil || runs != 1 {
			t.Fatalf("a User error of the function's own: %d runs, %v", runs, err)
		}
		// A query whose rows end in a conflict failed first, whether the function read them or not, so the conflict
		// decides over a statement that failed after it, one the function caught or returned.
		for _, c := range []struct {
			name           string
			read, returned bool
		}{{"rows read, a later failure caught", true, false}, {"rows unread, a later failure returned", false, true}} {
			e := newEngine(t)
			conn := connectEngine(t, e)
			e.conflicts.Store(1)
			runs := 0
			err := conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
				runs++
				rows, err := tx.Query(t.Context(), "ROWSCONFLICT")
				if err != nil {
					return err
				}
				if c.read {
					for rows.Next() {
					}
					if runs == 1 && !errors.Is(rows.Err(), mnemic.ClassConflict) {
						return fmt.Errorf("the rows ended with %v", rows.Err())
					}
				}
				if runs > 1 {
					return nil
				}
				_, err = tx.Exec(t.Context(), "FAIL")
				if c.returned {
					return err
				}
				return nil
			})
			if err != nil || runs != 2 {
				t.Errorf("%s: %d runs, %v, %q", c.name, runs, err, e.statements())
			}
		}
		// On a pool, which runs a transaction whose session ended again on a new lease, the first statement failure
		// decides that too: a User error the function caught stops it even when a later statement ended the session,
		// and a failure of the function's own, a connection's failure of another connection's, never runs it again.
		for _, c := range []struct {
			name      string
			conflicts int32
			work      func(tx *mnemic.Tx) error
			runs      int
		}{
			{"a caught User error, then the end of the session", 0, func(tx *mnemic.Tx) error {
				_, _ = tx.Exec(t.Context(), "FAIL")
				_, err := tx.Exec(t.Context(), "DROP")
				return err
			}, 1},
			{"a caught conflict, then the end of the session", 1, func(tx *mnemic.Tx) error {
				_, _ = tx.Exec(t.Context(), "CONFLICT")
				_, err := tx.Exec(t.Context(), "DROP")
				return err
			}, 2},
			{"the end of the session, caught, then the function's own failure", 0, func(tx *mnemic.Tx) error {
				_, _ = tx.Exec(t.Context(), "DROP")
				return errors.New("the application's own failure")
			}, 2},
			{"a statement a SessionTerminated notice failed, caught, then the function's own failure", 0, func(tx *mnemic.Tx) error {
				_, _ = tx.Exec(t.Context(), "TERMINATE")
				return errors.New("the application's own failure")
			}, 2},
			{"a connection's failure no statement of the transaction had", 0, func(tx *mnemic.Tx) error {
				return &mnemic.ConnectionError{Message: "another connection ended"}
			}, 1},
		} {
			pooled := newEngine(t)
			p := newPool(t, pooled, nil)
			pooled.conflicts.Store(c.conflicts)
			runs := 0
			err := p.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
				runs++
				if runs > 1 {
					return nil
				}
				return c.work(tx)
			})
			if runs != c.runs || (c.runs == 1) != (err != nil) {
				t.Errorf("%s: %d runs, %v", c.name, runs, err)
			}
		}
	})
	t.Run("a statement refused because the connection ended reports the end", func(t *testing.T) {
		// The server ends the connection between two statements, by closing it or by a SessionTerminated notice, so
		// the next statement is refused unsent: returned, it decides as the connection's end, which a pool runs again
		// on a new connection, and caught, it is nothing, so the function's own failure decides, or the COMMIT's.
		end := func(t *testing.T, e *engine, conn *mnemic.Conn, notice bool) {
			ec := e.connection(int(e.connects.Load()) - 1)
			if notice {
				ec.write(kit.SessionTerminated())
			}
			_ = ec.nc.Close()
			<-conn.Done()
		}
		own := errors.New("the application's own failure")
		for _, notice := range []bool{false, true} {
			for _, c := range []struct {
				name string
				work func(tx *mnemic.Tx) error
				runs int
				want error
			}{
				{"returned", func(tx *mnemic.Tx) error {
					_, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 2)")
					return err
				}, 2, nil},
				{"caught, then a failure of the function's own", func(tx *mnemic.Tx) error {
					_, _ = tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 2)")
					return own
				}, 1, own},
				{"caught, then the COMMIT", func(tx *mnemic.Tx) error {
					_, _ = tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 2)")
					return nil
				}, 2, nil},
			} {
				e := newEngine(t)
				p := newPool(t, e, func(c *mnemic.PoolConfig) { c.MaxConnections = 1 })
				lease, err := p.Acquire(t.Context())
				if err != nil {
					t.Fatal(err)
				}
				conn := mnemic.LeasedConn(lease)
				lease.Release()
				runs := 0
				err = p.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
					runs++
					if _, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != nil {
						return err
					}
					if runs > 1 {
						return nil
					}
					end(t, e, conn, notice)
					return c.work(tx)
				})
				if runs != c.runs || (c.want == nil) != (err == nil) || (c.want != nil && !errors.Is(err, c.want)) {
					t.Errorf("notice %t, %s: %d runs, %v", notice, c.name, runs, err)
				}
			}
		}
		// A statement refused for what it holds is the function's own failure, also once the connection ended, whichever
		// check refuses it: an argument that is no parameter, a value no tag can carry, or a statement too long for one
		// frame. Why the client refused it decides, never whether the connection had ended when the function sent it.
		for _, c := range []struct {
			name string
			args []any
		}{
			{"an argument that is no parameter", []any{7}},
			{"a value no tag carries", []any{mnemic.Named("id", []float32{float32(math.NaN())})}},
			{"a statement too long for one frame", []any{mnemic.Named("id", strings.Repeat("x", 17<<20))}},
		} {
			e := newEngine(t)
			p := newPool(t, e, func(c *mnemic.PoolConfig) { c.MaxConnections = 1 })
			lease, err := p.Acquire(t.Context())
			if err != nil {
				t.Fatal(err)
			}
			conn := mnemic.LeasedConn(lease)
			lease.Release()
			runs := 0
			err = p.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
				runs++
				if runs == 1 {
					end(t, e, conn, false)
				}
				_, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: @id)", c.args...)
				return err
			})
			if typ, _ := mnemic.ErrorType(err); typ != "Refused" || runs != 1 || e.connects.Load() != 1 {
				t.Errorf("%s, refused after the end: %d runs, %d Connects, %v", c.name, runs, e.connects.Load(), err)
			}
		}
	})
	t.Run("the deciding failure says where an attempt runs again", func(t *testing.T) {
		// A conflict whose connection then ended runs again on a new connection on a pool, and is reported by a
		// connection, which has no other to run it on, without a BEGIN tried on the connection that ended.
		e := newEngine(t)
		conn := connectEngine(t, e)
		e.conflicts.Store(1)
		runs := 0
		err := conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			_, _ = tx.Exec(t.Context(), "CONFLICT")
			_, _ = tx.Exec(t.Context(), "DROP")
			return nil
		})
		var server *mnemic.Error
		if runs != 1 || !errors.As(err, &server) || server.Code != "TX_CONFLICT_FWW" {
			t.Fatalf("a conflict, then the connection's end, on a connection: %d runs, %v", runs, err)
		}
		if got := e.statements(); !slices.Equal(got, []string{"BEGIN TRANSACTION", "CONFLICT", "DROP"}) {
			t.Fatalf("the statements %q", got)
		}
		// A cancelled query whose rows the server ended as a prefix failed nothing in the session, so a function that
		// catches the cancellation commits.
		e = newEngine(t)
		conn = connectEngine(t, e)
		runs = 0
		err = conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			rows, err := tx.Query(ctx, "PREFIX")
			if err != nil {
				return err
			}
			cancel()
			for _, err := range rows.All() {
				var canceled *mnemic.CanceledError
				if err != nil && !errors.As(err, &canceled) {
					return err
				}
			}
			return nil
		})
		if err != nil || runs != 1 || !slices.Contains(e.statements(), "COMMIT") {
			t.Fatalf("a query cancelled to a prefix, caught: %d runs, %v, %q", runs, err, e.statements())
		}
	})
	t.Run("a terminated COMMIT runs again on a new connection", func(t *testing.T) {
		e := newEngine(t)
		p := newPool(t, e, nil)
		e.terminations.Store(1)
		runs := 0
		err := p.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			_, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)")
			return err
		})
		if err != nil || runs != 2 || e.connects.Load() != 2 {
			t.Fatalf("%d runs, %d Connects, %v", runs, e.connects.Load(), err)
		}
		e.terminations.Store(1)
		conn := connectEngine(t, e)
		err = conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error { return nil })
		var terminated *mnemic.Error
		if !errors.As(err, &terminated) || terminated.Code != "SESSION_TERMINATED" {
			t.Fatalf("a connection's own RunTx after its session ended: %v", err)
		}
	})
	t.Run("a failed ROLLBACK stops", func(t *testing.T) {
		e := newEngine(t)
		conn := connectEngine(t, e)
		e.conflicts.Store(5)
		e.rollbackFailures.Store(1)
		runs := 0
		err := conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			_, err := tx.Exec(t.Context(), "CONFLICT")
			return err
		})
		var rollback *mnemic.Error
		if runs != 1 || !errors.Is(err, mnemic.ClassConflict) || !errors.As(err, &rollback) || !slices.ContainsFunc(unwrapAll(err), func(e error) bool {
			var server *mnemic.Error
			return errors.As(e, &server) && server.Code == "INTERNAL_ERROR"
		}) {
			t.Fatalf("%d runs, %v", runs, err)
		}
	})
	t.Run("a ROLLBACK lost with its connection stops nothing", func(t *testing.T) {
		// The end of the session rolled the transaction back, so the pool runs it again on a new lease, as the conflict says,
		// and reports the conflict alone.
		pooled := newEngine(t)
		p := newPool(t, pooled, nil)
		pooled.conflicts.Store(5)
		pooled.rollbackDrops.Store(1)
		runs := 0
		err := p.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			_, err := tx.Exec(t.Context(), "CONFLICT")
			return err
		})
		var lost *mnemic.ConnectionError
		if runs != 5 || !errors.Is(err, mnemic.ClassConflict) || errors.As(err, &lost) || pooled.connects.Load() != 2 {
			t.Fatalf("a ROLLBACK the end of the session failed: %d runs, %d Connects, %v", runs, pooled.connects.Load(), err)
		}
	})
	t.Run("a hand-run transaction's failed ROLLBACK is returned with its failure", func(t *testing.T) {
		// Commit writes the ROLLBACK after a statement that failed and after a COMMIT that failed unsent, its context
		// done: when that ROLLBACK fails, the connection closes and Commit returns the failure joined with the
		// rollback's, answering for the failure's class and code.
		rolledBackFailed := func(err error) bool {
			return slices.ContainsFunc(unwrapAll(err), func(e error) bool {
				var server *mnemic.Error
				return errors.As(e, &server) && server.Code == "INTERNAL_ERROR"
			})
		}
		for _, c := range []struct {
			name   string
			commit func(t *testing.T, tx *mnemic.Tx) error
			failed func(err error) bool
		}{
			{"after a failed statement", func(t *testing.T, tx *mnemic.Tx) error {
				if _, err := tx.Exec(t.Context(), "FAIL"); err == nil {
					t.Fatal("the statement did not fail")
				}
				return tx.Commit(t.Context())
			}, func(err error) bool {
				var server *mnemic.Error
				return errors.As(err, &server) && server.Code == "COLLECTION_NOT_FOUND"
			}},
			{"after a COMMIT that failed", func(t *testing.T, tx *mnemic.Tx) error {
				ctx, cancel := context.WithCancel(t.Context())
				cancel()
				return tx.Commit(ctx)
			}, func(err error) bool {
				var canceled *mnemic.CanceledError
				return errors.As(err, &canceled)
			}},
		} {
			t.Run(c.name, func(t *testing.T) {
				e := newEngine(t)
				conn := connectEngine(t, e)
				tx, err := conn.Begin(t.Context(), mnemic.IsolationDefault)
				if err != nil {
					t.Fatal(err)
				}
				e.rollbackFailures.Store(1)
				err = c.commit(t, tx)
				if !c.failed(err) || !rolledBackFailed(err) {
					t.Fatalf("Commit returned %v", err)
				}
				if !slices.Contains(e.statements(), "ROLLBACK") {
					t.Fatalf("no ROLLBACK was written: %q", e.statements())
				}
				select {
				case <-conn.Done():
				case <-time.After(5 * time.Second):
					t.Fatal("the connection whose ROLLBACK failed stayed open")
				}
			})
		}
	})
	t.Run("ROLLBACK only while the session holds the transaction", func(t *testing.T) {
		// A refused COMMIT ended the transaction, and a session that ended, by the connection's end or a
		// SessionTerminated notice, rolled it back, so no attempt sends a ROLLBACK and each runs again as its deciding
		// failure says.
		insert := func(tx *mnemic.Tx) error {
			_, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)")
			return err
		}
		e := newEngine(t)
		conn := connectEngine(t, e)
		e.conflicts.Store(1)
		if err := conn.RunTx(t.Context(), fastRetry, insert); err != nil {
			t.Fatal(err)
		}
		attempt := []string{"BEGIN TRANSACTION", "INSERT INTO [A].[B] ([Id]: 1)", "COMMIT"}
		if got := e.statements(); !slices.Equal(got, slices.Concat(attempt, attempt)) {
			t.Fatalf("a COMMIT refused with a conflict, then the attempt again: %q", got)
		}
		for _, end := range []string{"DROP", "TERMINATE"} {
			e := newEngine(t)
			p := newPool(t, e, nil)
			runs := 0
			err := p.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
				runs++
				if runs == 1 {
					_, err := tx.Exec(t.Context(), end)
					return err
				}
				return insert(tx)
			})
			if want := slices.Concat([]string{"BEGIN TRANSACTION", end}, attempt); err != nil || !slices.Equal(e.statements(), want) {
				t.Errorf("a session ended by %s: %v, %q", end, err, e.statements())
			}
		}
	})
	t.Run("a refusal the function catches aborts nothing", func(t *testing.T) {
		e := newEngine(t)
		conn := connectEngine(t, e)
		runs := 0
		err := conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			if _, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: @id)", 7); err == nil {
				return errors.New("an argument that is no parameter was sent")
			}
			_, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)")
			return err
		})
		if err != nil || runs != 1 || !slices.Contains(e.statements(), "COMMIT") {
			t.Fatalf("%d runs, %v, %q", runs, err, e.statements())
		}
		runs = 0
		err = conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			_, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: @id)", 7)
			return err
		})
		if typ, _ := mnemic.ErrorType(err); typ != "Refused" || runs != 1 {
			t.Fatalf("a refusal the function returned: %d runs, %v", runs, err)
		}
		// A statement too long for one frame is refused for what it holds on a connection that did not end: on a pool,
		// which runs again on a new lease after the connection's end, returned it is the function's own failure and
		// runs nothing again, and caught it aborts nothing.
		long := mnemic.Named("s", strings.Repeat("x", 17<<20))
		for _, caught := range []bool{false, true} {
			pooled := newEngine(t)
			p := newPool(t, pooled, nil)
			runs := 0
			err := p.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
				runs++
				_, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1, [S]: @s)", long)
				if caught && err != nil {
					_, err = tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)")
				}
				return err
			})
			want := []string{"BEGIN TRANSACTION", "ROLLBACK"}
			if caught {
				want = []string{"BEGIN TRANSACTION", "INSERT INTO [A].[B] ([Id]: 1)", "COMMIT"}
			}
			typ, _ := mnemic.ErrorType(err)
			if runs != 1 || pooled.connects.Load() != 1 || !slices.Equal(pooled.statements(), want) || (caught && err != nil) || (!caught && typ != "Refused") {
				t.Errorf("a statement too long for a frame, caught %t: %d runs, %d Connects, %q, %v", caught, runs, pooled.connects.Load(), pooled.statements(), err)
			}
		}
	})
	t.Run("ROLLBACK_CLEANUP_FAILED stops", func(t *testing.T) {
		e := newEngine(t)
		conn := connectEngine(t, e)
		runs := 0
		err := conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			_, err := tx.Exec(t.Context(), "CLEANUP")
			return err
		})
		if runs != 1 || err == nil {
			t.Fatalf("%d runs, %v", runs, err)
		}
		// From any statement of the attempt, also one after the conflict that decides it.
		e.conflicts.Store(1)
		runs = 0
		err = conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
			runs++
			_, _ = tx.Exec(t.Context(), "CONFLICT")
			_, _ = tx.Exec(t.Context(), "CLEANUP")
			return nil
		})
		if runs != 1 || !errors.Is(err, mnemic.ClassConflict) {
			t.Fatalf("a ROLLBACK_CLEANUP_FAILED after a conflict: %d runs, %v", runs, err)
		}
	})
}

// unwrapAll is err and every error it wraps, depth first.
func unwrapAll(err error) []error {
	out := []error{err}
	switch e := err.(type) {
	case interface{ Unwrap() []error }:
		for _, inner := range e.Unwrap() {
			out = append(out, unwrapAll(inner)...)
		}
	case interface{ Unwrap() error }:
		if inner := e.Unwrap(); inner != nil {
			out = append(out, unwrapAll(inner)...)
		}
	}
	return out
}

// TestOperationsByTheConventions names each operation by its leading keyword as written, a batch of two or more as
// BATCH and the keyword they share, a batch of one as its statement, and a span by the operation and its target.
func TestOperationsByTheConventions(t *testing.T) {
	e := newEngine(t)
	rec := &recorder{}
	cfg := e.config()
	cfg.Telemetry = rec
	conn, err := mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	for _, mql := range []string{" -- a comment\n /* a /* nested */ comment */ insert INTO [A].[B] ([Id]: 1)", "begin_work", "\u00a0Update [A].[B]", "[A]", "\u00c5sa",
		"-- a comment a CR ends\rinsert INTO [A].[B] ([Id]: 2)", "-- one a CR LF ends\r\nDelete FROM [A].[B]", "upsert2 INTO [A].[B]",
		// Past the six white space characters MQL skips and no other: a statement that begins with any other white space
		// or with a digit begins with no word (conventions.md#a-statements-first-word).
		"\t\n\v\f\r Upsert INTO [A].[B]", "\u3000/* c */ INSERT INTO [A].[B]", "/* c */\u2028INSERT INTO [A].[B]", "\u0085INSERT INTO [A].[B]",
		"\ufeffINSERT INTO [A].[B]", "-- \u00a0 \u3000\nREPLACE INTO [A].[B]", "1st INTO [A].[B]", "_x1y INTO [A].[B]"} {
		if _, err := conn.Exec(t.Context(), mql); err != nil {
			t.Fatal(err)
		}
	}
	batch := func(texts ...string) {
		var statements []mnemic.BatchStatement
		for _, text := range texts {
			statements = append(statements, mnemic.BatchStatement{MQL: text})
		}
		if _, err := conn.Batch(t.Context(), statements, mnemic.BatchOptions{}); err != nil {
			t.Fatal(err)
		}
	}
	batch("INSERT INTO [A].[B] ([Id]: 1)", "INSERT INTO [A].[B] ([Id]: 1)")
	batch("INSERT INTO [A].[B] ([Id]: 1)", "insert INTO [A].[B] ([Id]: 2)")
	batch("UPDATE [A].[B] SET ([N]: 1)")
	batch("-- a CR ends this\rDELETE FROM [A].[B]", "DELETE FROM [A].[B]")
	eventually(t, "every operation's end", func() bool { rec.mu.Lock(); defer rec.mu.Unlock(); return rec.ongoing == 0 })
	rec.mu.Lock()
	defer rec.mu.Unlock()
	var names []string
	for _, op := range rec.ops {
		if op.Name != "BEGIN" && op.Name != "COMMIT" {
			names = append(names, op.Name)
		}
	}
	if !slices.Equal(names, []string{"insert", "begin_work", "", "", "", "insert", "Delete", "upsert", "Upsert", "", "", "", "", "REPLACE", "",
		"_x", "BATCH INSERT", "BATCH", "UPDATE", "BATCH DELETE"}) {
		t.Fatalf("the operations %q", names)
	}
	same, mixed, one := rec.ops[16], rec.ops[17], rec.ops[18]
	if !same.Batch || same.BatchSize != 2 || same.Text != "INSERT INTO [A].[B] ([Id]: 1)" {
		t.Fatalf("a batch of the same statement twice %+v", same)
	}
	if !mixed.Batch || mixed.Text != "INSERT INTO [A].[B] ([Id]: 1); insert INTO [A].[B] ([Id]: 2)" {
		t.Fatalf("a batch of two statements %+v", mixed)
	}
	if one.Batch || one.BatchSize != 0 || one.Text != "UPDATE [A].[B] SET ([N]: 1)" {
		t.Fatalf("a batch of one statement %+v", one)
	}
	for _, c := range []struct {
		op   mnemic.Operation
		want string
	}{
		{mnemic.Operation{Name: "INSERT", Namespace: "shop", Address: "h", Port: 5150}, "INSERT shop"},
		{mnemic.Operation{Name: "LIST", Address: "h", Port: 5150}, "LIST h:5150"},
		{mnemic.Operation{Name: "LIST", Address: "::1", Port: 5150}, "LIST [::1]:5150"},
		{mnemic.Operation{Namespace: "shop", Address: "h", Port: 5150}, "shop"},
		{mnemic.Operation{Address: "h", Port: 5150}, "h:5150"},
		{mnemic.Operation{}, "mnemic"},
		{mnemic.Operation{Address: "2001:db8::1", Port: 1}, "[2001:db8::1]:1"},
	} {
		if got := c.op.SpanName(); got != c.want {
			t.Errorf("the span name of %+v is %q, not %q", c.op, got, c.want)
		}
	}
}

// TestFailuresByTheVocabulary reports a failure the server did not answer by the conventions' error.type values,
// from the paths that produce them: a refused statement, a lapsed grace, an exhausted pool.
func TestFailuresByTheVocabulary(t *testing.T) {
	e := newEngine(t)
	rec := &recorder{}
	cfg := e.config()
	cfg.Telemetry = rec
	cfg.CancelGrace = 100 * time.Millisecond
	conn, err := mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	_, refusedArg := conn.Exec(t.Context(), "FROM [A].[B] WHERE [Id] = @id", 7)
	_, refusedText := conn.Exec(t.Context(), "FROM [A].[B] WHERE [Name] = '\xff'")
	// A statement too long for one frame is refused before it is sent, and the connection runs the next one.
	_, refusedSize := conn.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1, [S]: @s)", mnemic.Named("s", strings.Repeat("x", 17<<20)))
	if _, err := conn.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != nil {
		t.Fatalf("the statement after a refusal: %v", err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 50*time.Millisecond)
	defer cancel()
	_, lapsed := conn.Exec(ctx, "DEAF")
	for _, c := range []struct {
		err  error
		want string
	}{{refusedArg, "Refused"}, {refusedText, "Refused"}, {refusedSize, "Refused"}, {lapsed, "Timeout"}} {
		if got, _ := mnemic.ErrorType(c.err); got != c.want || c.err == nil {
			t.Errorf("%v: %q, not %q", c.err, got, c.want)
		}
	}
	eventually(t, "every operation's end", func() bool { rec.mu.Lock(); defer rec.mu.Unlock(); return rec.ongoing == 0 })
	rec.mu.Lock()
	if len(rec.ops) != 5 || rec.ops[0].Name != "FROM" || rec.ops[2].Name != "INSERT" {
		t.Errorf("the refused statements' operations %+v", rec.ops)
	} else if kind, _ := mnemic.ErrorType(rec.errs[2]); kind != "Refused" {
		t.Errorf("the operation of a statement too long for a frame ended with %v", rec.errs[2])
	}
	rec.mu.Unlock()

	pooled := &recorder{}
	p := newPool(t, e, func(c *mnemic.PoolConfig) {
		c.Telemetry = pooled
		c.MaxConnections = 1
		c.AcquireTimeout = -1
	})
	held, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer held.Release()
	_, exhausted := p.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)")
	pooled.mu.Lock()
	defer pooled.mu.Unlock()
	if typ, _ := mnemic.ErrorType(exhausted); typ != "PoolExhausted" || len(pooled.ops) != 1 || pooled.ops[0].Name != "INSERT" || !errors.Is(pooled.errs[0], exhausted) {
		t.Fatalf("an exhausted pool's statement: %q %+v %v", typ, pooled.ops, pooled.errs)
	}
}

// TestAStatementAfterTheEndReportsTheEnd records the error.type, and the status code where one is set, of a statement
// run on a connection after the connection ended (conventions.md#telemetry): the end itself, whatever ended it, a
// SessionTerminated notice's error the statement fails with as itself; while a statement refused for what it holds
// is Refused on an ended connection as on an open one. Nothing reaches the server.
func TestAStatementAfterTheEndReportsTheEnd(t *testing.T) {
	long := strings.Repeat("x", 17<<20)
	exec := func(statement string) func(*testing.T, *engine, *mnemic.Conn) {
		return func(t *testing.T, _ *engine, conn *mnemic.Conn) { _, _ = conn.Exec(t.Context(), statement) }
	}
	terminated := func(t *testing.T, e *engine, conn *mnemic.Conn) {
		exec("TERMINATE")(t, e, conn)
		<-conn.Done()
		_ = conn.Close()
	}
	reset := func(failed bool, given func(context.Context) (context.Context, context.CancelFunc)) func(*testing.T, *engine, *mnemic.Conn) {
		return func(t *testing.T, e *engine, conn *mnemic.Conn) {
			e.failReset.Store(failed)
			e.deafReset.Store(!failed)
			ctx, cancel := given(t.Context())
			defer cancel()
			_ = conn.Reset(ctx)
		}
	}
	untilCancelled := func(ctx context.Context) (context.Context, context.CancelFunc) {
		ctx, cancel := context.WithCancel(ctx)
		time.AfterFunc(50*time.Millisecond, cancel)
		return ctx, cancel
	}
	for _, c := range []struct {
		name            string
		configure       func(*mnemic.Config)
		end             func(*testing.T, *engine, *mnemic.Conn)
		errorType, code string
	}{
		{"the application's close", nil, func(_ *testing.T, _ *engine, conn *mnemic.Conn) { _ = conn.Close() }, "ConnectionFailed", ""},
		{"the server's stream ending", nil, exec("DROP"), "ConnectionFailed", ""},
		{"the transport failing", nil, exec("ABORT"), "ConnectionFailed", ""},
		{"a protocol fault", nil, exec("FAULT"), "ProtocolFault", ""},
		{"a SessionTerminated notice and the stream's end behind it", nil, exec("TERMINATE"), "Cancellation/SESSION_TERMINATED", "SESSION_TERMINATED"},
		{"a SessionEnded notice and the stream's end behind it", nil, exec("END"), "Transient/SESSION_ENDED", "SESSION_ENDED"},
		{"a SessionTerminated notice and then the application's close", nil, terminated, "Cancellation/SESSION_TERMINATED", "SESSION_TERMINATED"},
		{"a SessionTerminated notice and a frame it puts out of place", nil, exec("OVERRUN"), "Cancellation/SESSION_TERMINATED", "SESSION_TERMINATED"},
		{"the cancellation grace passing", func(c *mnemic.Config) { c.CancelGrace = 50 * time.Millisecond }, func(t *testing.T, _ *engine, conn *mnemic.Conn) {
			ctx, cancel := context.WithTimeout(t.Context(), 20*time.Millisecond)
			defer cancel()
			_, _ = conn.Exec(ctx, "DEAF")
		}, "Timeout", ""},
		{"the rows held after a cancel passing their bound", func(c *mnemic.Config) {
			c.CancelledRowBytes = 256
			c.CancelGrace = time.Minute
		}, func(t *testing.T, _ *engine, conn *mnemic.Conn) {
			ctx, cancel := context.WithCancel(t.Context())
			rows, err := conn.Query(ctx, "FLOOD")
			if err != nil {
				t.Fatal(err)
			}
			cancel()
			for range rows.All() {
			}
		}, "ConnectionFailed", ""},
		{"a reset the server refused", nil, reset(true, context.WithCancel), "ConnectionFailed", ""},
		{"a reset given up at its deadline", nil, reset(false, func(ctx context.Context) (context.Context, context.CancelFunc) {
			return context.WithTimeout(ctx, 50*time.Millisecond)
		}), "Timeout", ""},
		{"a reset given up when the application cancelled it", nil, reset(false, untilCancelled), "ConnectionFailed", ""},
		{"a ROLLBACK that failed", nil, func(t *testing.T, e *engine, conn *mnemic.Conn) {
			e.rollbackFailures.Store(1)
			_ = conn.RunTx(t.Context(), fastRetry, func(tx *mnemic.Tx) error {
				_, err := tx.Exec(t.Context(), "FAIL")
				return err
			})
		}, "ConnectionFailed", ""},
	} {
		t.Run(c.name, func(t *testing.T) {
			e := newEngine(t)
			rec := &recorder{}
			cfg := e.config()
			cfg.Telemetry = rec
			if c.configure != nil {
				c.configure(cfg)
			}
			conn, err := mnemic.ConnectConfig(t.Context(), cfg)
			if err != nil {
				t.Fatal(err)
			}
			defer conn.Close()
			c.end(t, e, conn)
			select {
			case <-conn.Done():
			case <-time.After(5 * time.Second):
				t.Fatal("the connection did not end")
			}
			eventually(t, "every operation's end", func() bool { rec.mu.Lock(); defer rec.mu.Unlock(); return rec.ongoing == 0 })
			rec.mu.Lock()
			rec.ops, rec.errs = nil, nil
			rec.mu.Unlock()
			sent := len(e.statements())
			_, ended := conn.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)")
			_, unbound := conn.Exec(t.Context(), "FROM [A].[B] WHERE [Id] = @id", 7)
			_, tooLong := conn.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1, [S]: @s)", mnemic.Named("s", long))
			rec.mu.Lock()
			errs := slices.Clone(rec.errs)
			rec.mu.Unlock()
			if len(errs) != 3 || errs[0] != ended || errs[1] != unbound || errs[2] != tooLong {
				t.Fatalf("the operations ended with %v, the statements with %v, %v and %v", errs, ended, unbound, tooLong)
			}
			for _, s := range []struct {
				what            string
				err             error
				errorType, code string
			}{{"a statement", ended, c.errorType, c.code}, {"a value it cannot bind", unbound, "Refused", ""}, {"a statement too long for a frame", tooLong, "Refused", ""}} {
				if errorType, code := mnemic.ErrorType(s.err); errorType != s.errorType || code != s.code {
					t.Errorf("%s after %s: %q %q, not %q %q: %v", s.what, c.name, errorType, code, s.errorType, s.code, s.err)
				}
			}
			if _, notice := ended.(*mnemic.Error); notice != strings.HasPrefix(c.code, "SESSION_") {
				t.Errorf("a statement after %s failed with a %T: %v", c.name, ended, ended)
			}
			if got := e.statements()[sent:]; len(got) != 0 {
				t.Errorf("the statements after %s sent %q", c.name, got)
			}
		})
	}
}

// TestVersionIsTheBuilds names the client's release as the build records the module, (devel) for the module's own
// test binary, where it is the main module.
func TestVersionIsTheBuilds(t *testing.T) {
	if got := mnemic.Version(); got != "(devel)" {
		t.Fatalf("the version %q", got)
	}
}
