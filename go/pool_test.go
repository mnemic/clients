// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"context"
	"errors"
	"os"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	mnemic "mnemic.io/go"
)

func newPool(t *testing.T, e *engine, mutate func(*mnemic.PoolConfig)) *mnemic.Pool {
	t.Helper()
	cfg := e.poolConfig()
	if mutate != nil {
		mutate(cfg)
	}
	p, err := mnemic.NewPoolConfig(cfg)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = p.Close() })
	return p
}

// TestPoolReusesAConnectionAndResetsItsState leases one connection to one holder at a time, gives a connection whose
// session reported state back only through a ResetSession, and keeps one whose session holds nothing as it is.
func TestPoolReusesAConnectionAndResetsItsState(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, nil)
	if _, err := p.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != nil {
		t.Fatal(err)
	}
	if _, err := p.Exec(t.Context(), "SET STATEMENT TIMEOUT 5000"); err != nil {
		t.Fatal(err)
	}
	if _, err := p.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 2)"); err != nil {
		t.Fatal(err)
	}
	if e.connects.Load() != 1 || e.resets.Load() != 1 {
		t.Fatalf("%d Connects and %d resets, want one of each", e.connects.Load(), e.resets.Load())
	}
	if s := p.Stats(); s.Idle != 1 || s.Leased != 0 {
		t.Fatalf("the pool holds %+v", s)
	}
}

func TestPoolClosesAConnectionWhoseResetFails(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, nil)
	e.failReset.Store(true)
	if _, err := p.Exec(t.Context(), "SET STATEMENT TIMEOUT 5000"); err != nil {
		t.Fatal(err)
	}
	eventually(t, "the connection's close", func() bool { return p.Stats().Idle == 0 && p.Stats().Returning == 0 })
	e.failReset.Store(false)
	if _, err := p.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != nil {
		t.Fatal(err)
	}
	if e.connects.Load() != 2 {
		t.Fatalf("%d Connects, want a new connection after the failed reset", e.connects.Load())
	}
}

// TestPoolClosesAConnectionReleasedWithARequestInFlight holds that nothing one holder sent reaches the next.
func TestPoolClosesAConnectionReleasedWithARequestInFlight(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, nil)
	lease, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() {
		_, err := lease.Exec(context.Background(), "HANG")
		done <- err
	}()
	eventually(t, "the statement's arrival", func() bool { return len(e.statements()) == 1 })
	lease.Release()
	select {
	case err := <-done:
		if err == nil {
			t.Fatal("a statement whose connection was closed under it succeeded")
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the connection given back with a statement in flight was kept open")
	}
	if _, err := lease.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); !errors.Is(err, mnemic.ErrLeaseReleased) {
		t.Fatalf("a released lease ran a statement: %v", err)
	}
	if _, err := p.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != nil {
		t.Fatal(err)
	}
	if e.connects.Load() != 2 {
		t.Fatalf("%d Connects, want a new connection after the busy one was closed", e.connects.Load())
	}
}

// TestPoolProbesAReusedConnection sends a Ping before leasing an idle connection, unless the server spoke within the
// bypass window, and replaces one whose Pong does not come in time.
func TestPoolProbesAReusedConnection(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, func(c *mnemic.PoolConfig) {
		c.HealthCheckBypass = 200 * time.Millisecond
		c.HealthCheckTimeout = 100 * time.Millisecond
	})
	exec := func() {
		t.Helper()
		if _, err := p.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != nil {
			t.Fatal(err)
		}
	}
	exec()
	exec()
	if e.pings.Load() != 0 {
		t.Fatalf("%d Pings within the bypass window", e.pings.Load())
	}
	time.Sleep(250 * time.Millisecond)
	exec()
	if e.pings.Load() != 1 || e.connects.Load() != 1 {
		t.Fatalf("%d Pings and %d Connects after the bypass window, want one of each", e.pings.Load(), e.connects.Load())
	}
	time.Sleep(250 * time.Millisecond)
	e.mute.Store(true)
	exec()
	if e.connects.Load() != 2 {
		t.Fatalf("%d Connects, want a new connection for the one whose Pong never came", e.connects.Load())
	}
}

// TestPoolWaitsInArrivalOrder serves acquires that found every connection leased in the order they came, and fails
// one that waited its whole timeout with a *PoolExhaustedError.
func TestPoolWaitsInArrivalOrder(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, func(c *mnemic.PoolConfig) {
		c.MaxConnections = 1
		c.AcquireTimeout = 2 * time.Second
	})
	held, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	order := make(chan int, 2)
	for i := range 2 {
		go func() {
			lease, err := p.Acquire(context.Background())
			if err != nil {
				order <- -1
				return
			}
			order <- i
			time.Sleep(20 * time.Millisecond)
			lease.Release()
		}()
		eventually(t, "the waiter's arrival", func() bool { return p.Stats().Pending == i+1 })
	}
	held.Release()
	if first, second := <-order, <-order; first != 0 || second != 1 {
		t.Fatalf("the waiters were served in the order %d, %d", first, second)
	}
	held, _ = p.Acquire(t.Context())
	defer held.Release()
	short, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	quick := newPool(t, e, func(c *mnemic.PoolConfig) { c.MaxConnections = 1; c.AcquireTimeout = 50 * time.Millisecond })
	first, _ := quick.Acquire(short)
	defer first.Release()
	_, err = quick.Acquire(short)
	var exhausted *mnemic.PoolExhaustedError
	if !errors.As(err, &exhausted) || exhausted.MaxConnections != 1 || exhausted.Waited < 50*time.Millisecond {
		t.Fatalf("an acquire past its timeout: %v", err)
	}
}

func TestPoolEvictsIdleAndEndedConnections(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, func(c *mnemic.PoolConfig) {
		c.IdleTimeout = 50 * time.Millisecond
		c.EvictionInterval = 20 * time.Millisecond
	})
	if _, err := p.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != nil {
		t.Fatal(err)
	}
	eventually(t, "the idle connection's eviction", func() bool { return p.Stats().Idle == 0 })

	ended := newPool(t, e, func(c *mnemic.PoolConfig) { c.EvictionInterval = 20 * time.Millisecond })
	if _, err := ended.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != nil {
		t.Fatal(err)
	}
	connects := e.connects.Load()
	_ = e.connection(int(connects) - 1).nc.Close()
	eventually(t, "the ended connection's eviction", func() bool { return ended.Stats().Idle == 0 })
	if _, err := ended.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != nil {
		t.Fatal(err)
	}
	if e.connects.Load() != connects+1 {
		t.Fatal("a connection whose stream ended was leased again")
	}
}

// TestPoolCloseDrainsItsLeases refuses waiting acquires and returns once every lease was given back.
func TestPoolCloseDrainsItsLeases(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, func(c *mnemic.PoolConfig) { c.MaxConnections = 1 })
	lease, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	waiting := make(chan error, 1)
	go func() {
		_, err := p.Acquire(context.Background())
		waiting <- err
	}()
	eventually(t, "the waiter's arrival", func() bool { return p.Stats().Pending == 1 })
	closed := make(chan struct{})
	go func() {
		_ = p.Close()
		close(closed)
	}()
	if err := <-waiting; !errors.Is(err, mnemic.ErrPoolClosed) {
		t.Fatalf("a waiting acquire: %v", err)
	}
	select {
	case <-closed:
		t.Fatal("Close returned while a lease was out")
	case <-time.After(50 * time.Millisecond):
	}
	lease.Release()
	select {
	case <-closed:
	case <-time.After(5 * time.Second):
		t.Fatal("Close did not return once the lease came back")
	}
	if _, err := p.Acquire(t.Context()); !errors.Is(err, mnemic.ErrPoolClosed) {
		t.Fatalf("an acquire on a closed pool: %v", err)
	}
}

// TestPoolQueryHoldsItsLeaseUntilTheAnswerEnds gives the connection back once the rows ran out or were closed.
func TestPoolQueryHoldsItsLeaseUntilTheAnswerEnds(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, nil)
	streaming, err := p.Query(t.Context(), "STREAM")
	if err != nil {
		t.Fatal(err)
	}
	if !streaming.Next() || p.Stats().Leased != 1 {
		t.Fatalf("a query whose answer is still arriving: %d leased, %v", p.Stats().Leased, streaming.Err())
	}
	_ = streaming.Close()
	eventually(t, "the lease's return once the answer ended", func() bool { return p.Stats().Leased == 0 && p.Stats().Idle == 1 })
	rows, err := p.Query(t.Context(), "FROM [A].[B]")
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
	if n != 3 {
		t.Fatalf("%d rows", n)
	}
	eventually(t, "the lease's return", func() bool { return p.Stats().Leased == 0 && p.Stats().Idle == 1 })
}

// TestALeaseReportsItsSessionAndRefusesEveryCallOnceReleased holds that a lease is the holder's one handle on its
// connection (conventions.md#connection-pools): it reports the session, the database, the schema level and the server
// release, pings and resets the connection, and once released refuses each of these with ErrLeaseReleased, since its
// connection may already be the next holder's.
func TestALeaseReportsItsSessionAndRefusesEveryCallOnceReleased(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, func(c *mnemic.PoolConfig) { c.MaxConnections = 1 })
	lease, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	if _, err := lease.Exec(t.Context(), "SET STATEMENT TIMEOUT 5000"); err != nil {
		t.Fatal(err)
	}
	if state, err := lease.SessionState(); err != nil || state != mnemic.SessionSettings {
		t.Errorf("SessionState: %s, %v", state, err)
	}
	if holds, err := lease.HoldsSessionState(); err != nil || !holds {
		t.Errorf("HoldsSessionState: %t, %v", holds, err)
	}
	if database, err := lease.Database(); err != nil || database != "shop" {
		t.Errorf("Database: %q, %v", database, err)
	}
	if level, err := lease.SchemaLevel(); err != nil || level != 1 {
		t.Errorf("SchemaLevel: %d, %v", level, err)
	}
	if version, err := lease.ServerVersion(); err != nil || version != "1.0.0+engine" {
		t.Errorf("ServerVersion: %q, %v", version, err)
	}
	if err := lease.Ping(t.Context()); err != nil {
		t.Errorf("Ping: %v", err)
	}
	if err := lease.Reset(t.Context()); err != nil {
		t.Errorf("Reset: %v", err)
	}
	if holds, err := lease.HoldsSessionState(); err != nil || holds {
		t.Errorf("HoldsSessionState after the reset: %t, %v", holds, err)
	}
	if lease.Released() || lease.Closed() {
		t.Error("a lease held reports it was released or closed")
	}
	lease.Release()
	if !lease.Released() || !lease.Closed() {
		t.Error("a lease given back reports it is held or open")
	}
	refusals := map[string]error{
		"Ping":  lease.Ping(t.Context()),
		"Reset": lease.Reset(t.Context()),
	}
	_, refusals["SessionState"] = lease.SessionState()
	_, refusals["HoldsSessionState"] = lease.HoldsSessionState()
	_, refusals["Database"] = lease.Database()
	_, refusals["SchemaLevel"] = lease.SchemaLevel()
	_, refusals["ServerVersion"] = lease.ServerVersion()
	for call, err := range refusals {
		if !errors.Is(err, mnemic.ErrLeaseReleased) {
			t.Errorf("%s on a lease given back: %v", call, err)
		}
	}
	if e.resets.Load() != 1 || e.pings.Load() != 1 {
		t.Errorf("%d resets and %d Pings reached the server, want the lease's own one of each", e.resets.Load(), e.pings.Load())
	}
	held, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer held.Release()
	_ = e.connection(int(e.connects.Load()) - 1).nc.Close()
	eventually(t, "a held lease's closing with its connection", held.Closed)
	if held.Released() {
		t.Error("a lease whose connection ended reports it was released")
	}
}

// TestALeasesTransactionSendsNothingOnceTheLeaseWasGivenBack holds that a transaction begun on a lease ends with it
// (conventions.md#connection-pools): the pool's reset rolls it back, and its statements, its Commit and its Rollback
// send nothing on the connection, which the next holder's session then has to itself.
func TestALeasesTransactionSendsNothingOnceTheLeaseWasGivenBack(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, func(c *mnemic.PoolConfig) { c.MaxConnections = 1 })
	lease, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	tx, err := lease.Begin(t.Context(), mnemic.IsolationDefault)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != nil {
		t.Fatal(err)
	}
	lease.Release()
	next, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer next.Release()
	if _, err := next.Exec(t.Context(), "BEGIN TRANSACTION"); err != nil {
		t.Fatal(err)
	}
	sent := len(e.statements())
	if _, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 2)"); !errors.Is(err, mnemic.ErrLeaseReleased) {
		t.Errorf("a statement of a transaction whose lease was given back: %v", err)
	}
	if _, err := tx.Query(t.Context(), "FROM [A].[B]"); !errors.Is(err, mnemic.ErrLeaseReleased) {
		t.Errorf("a query of a transaction whose lease was given back: %v", err)
	}
	if err := tx.Commit(t.Context()); !errors.Is(err, mnemic.ErrLeaseReleased) {
		t.Errorf("the Commit of a transaction whose lease was given back: %v", err)
	}
	if err := tx.Rollback(t.Context()); !errors.Is(err, mnemic.ErrTxDone) {
		t.Errorf("the Rollback of a transaction whose lease was given back: %v", err)
	}
	if got := e.statements()[sent:]; len(got) != 0 {
		t.Errorf("the transaction of a lease given back sent %q into the next holder's session", got)
	}
	if e.connects.Load() != 1 || e.resets.Load() != 1 {
		t.Errorf("%d Connects and %d resets, want the one connection reset once", e.connects.Load(), e.resets.Load())
	}
	if state, err := next.SessionState(); err != nil || state&mnemic.SessionTransaction == 0 {
		t.Errorf("the next holder's transaction ended: %s, %v", state, err)
	}
}

// TestALeasesTransactionFunctionEndsWithTheLease holds that a transaction function on a lease given back while it runs
// sends nothing more and runs no further attempt (conventions.md#connection-pools): its statements and its COMMIT are
// refused, no ROLLBACK is sent, and it reports the failure that decides the attempt.
func TestALeasesTransactionFunctionEndsWithTheLease(t *testing.T) {
	for _, c := range []struct {
		name string
		// conflicts makes the work's first statement fail with a Conflict, which it catches.
		conflicts int32
		want      func(error) bool
		sent      []string
	}{
		{"once no statement failed, with the refused COMMIT", 0, func(err error) bool { return errors.Is(err, mnemic.ErrLeaseReleased) },
			[]string{"BEGIN TRANSACTION", "CONFLICT"}},
		{"after a caught Conflict, with the Conflict", 5, func(err error) bool {
			var server *mnemic.Error
			return errors.As(err, &server) && server.Code == "TX_CONFLICT_FWW"
		}, []string{"BEGIN TRANSACTION", "CONFLICT"}},
	} {
		t.Run(c.name, func(t *testing.T) {
			e := newEngine(t)
			e.conflicts.Store(c.conflicts)
			p := newPool(t, e, func(c *mnemic.PoolConfig) { c.MaxConnections = 1 })
			lease, err := p.Acquire(t.Context())
			if err != nil {
				t.Fatal(err)
			}
			attempts := 0
			err = lease.RunTx(t.Context(), mnemic.TxOptions{}, func(tx *mnemic.Tx) error {
				attempts++
				_, _ = tx.Exec(t.Context(), "CONFLICT")
				lease.Release()
				if _, err := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); !errors.Is(err, mnemic.ErrLeaseReleased) {
					t.Errorf("a statement of the work after its lease was given back: %v", err)
				}
				return nil
			})
			if !c.want(err) || attempts != 1 {
				t.Errorf("RunTx returned %v after %d attempts", err, attempts)
			}
			if _, err := p.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 3)"); err != nil {
				t.Fatal(err)
			}
			want := append(append([]string(nil), c.sent...), "INSERT INTO [A].[B] ([Id]: 3)")
			if got := e.statements(); !slices.Equal(got, want) {
				t.Errorf("the engine read %q, want %q", got, want)
			}
			if e.connects.Load() != 1 {
				t.Errorf("%d Connects, want one", e.connects.Load())
			}
		})
	}
}

// stressIterations is how many times a stress test races, MNEMIC_STRESS_ITERATIONS or 300.
func stressIterations(t *testing.T) int {
	t.Helper()
	if text := os.Getenv("MNEMIC_STRESS_ITERATIONS"); text != "" {
		n, err := strconv.Atoi(text)
		if err != nil || n < 1 {
			t.Fatalf("MNEMIC_STRESS_ITERATIONS is %q, not a positive number", text)
		}
		return n
	}
	return 300
}

// TestAReleaseRacingAStatementLeavesTheNextHolderNothing races giving a lease back against statements sent through it
// from other goroutines, the lease's own and those of a transaction, a transaction function, a batch and a
// subscription made through it (conventions.md#connection-pools): each statement either reached the connection before
// the release took it back, and is the releasing holder's, or is refused unsent, so the next holder's session, which
// begins with the ResetSession that ends the releasing holder's, never reads one of them.
func TestAReleaseRacingAStatementLeavesTheNextHolderNothing(t *testing.T) {
	for _, c := range []struct {
		name string
		// racers is how many goroutines race the release, eight unless set: one for a reset, since two resets of the
		// releasing holder's own in a row are what a reset of the next holder's session looks like.
		racers  int
		prepare func(ctx context.Context, lease *mnemic.Lease) (prepared, error)
		race    func(ctx context.Context, lease *mnemic.Lease, held prepared, tag string) error
	}{
		{"a lease's Exec", 0, nil, func(ctx context.Context, lease *mnemic.Lease, _ prepared, tag string) error {
			_, err := lease.Exec(ctx, "MARK "+tag)
			return err
		}},
		{"a lease's Query", 0, nil, func(ctx context.Context, lease *mnemic.Lease, _ prepared, tag string) error {
			rows, err := lease.Query(ctx, "MARK "+tag)
			if err != nil {
				return err
			}
			return rows.Close()
		}},
		{"a lease's Begin", 0, nil, func(ctx context.Context, lease *mnemic.Lease, _ prepared, _ string) error {
			_, err := lease.Begin(ctx, mnemic.IsolationDefault)
			return err
		}},
		{"a lease's Reset", 1, nil, func(ctx context.Context, lease *mnemic.Lease, _ prepared, _ string) error {
			return lease.Reset(ctx)
		}},
		{"a lease's Subscribe", 0, nil, func(ctx context.Context, lease *mnemic.Lease, _ prepared, tag string) error {
			_, err := lease.Subscribe(ctx, "SUBSCRIBE TO [Mark].["+tag+"]")
			return err
		}},
		{"a lease's batch", 0, nil, func(ctx context.Context, lease *mnemic.Lease, _ prepared, tag string) error {
			_, err := lease.Batch(ctx, []mnemic.BatchStatement{{MQL: "MARK " + tag}, {MQL: "MARK " + tag}}, mnemic.BatchOptions{})
			return err
		}},
		{"a lease's transaction function", 0, nil, func(ctx context.Context, lease *mnemic.Lease, _ prepared, tag string) error {
			return lease.RunTx(ctx, mnemic.TxOptions{}, func(tx *mnemic.Tx) error {
				_, err := tx.Exec(ctx, "MARK "+tag)
				return err
			})
		}},
		{"a transaction's Exec", 0, beginOn, func(ctx context.Context, _ *mnemic.Lease, held prepared, tag string) error {
			_, err := held.tx.Exec(ctx, "MARK "+tag)
			return err
		}},
		{"a transaction's Commit", 0, beginOn, func(ctx context.Context, _ *mnemic.Lease, held prepared, _ string) error {
			return held.tx.Commit(ctx)
		}},
		{"a transaction's Rollback", 0, beginOn, func(ctx context.Context, _ *mnemic.Lease, held prepared, _ string) error {
			return held.tx.Rollback(ctx)
		}},
		{"a subscription's Close", 0, func(ctx context.Context, lease *mnemic.Lease) (prepared, error) {
			sub, err := lease.Subscribe(ctx, "SUBSCRIBE TO [Mark].[Held]")
			return prepared{sub: sub}, err
		}, func(ctx context.Context, _ *mnemic.Lease, held prepared, _ string) error {
			return held.sub.Close(ctx)
		}},
	} {
		t.Run(c.name, func(t *testing.T) {
			e := newEngine(t)
			p := newPool(t, e, func(c *mnemic.PoolConfig) { c.MaxConnections = 1 })
			ctx := t.Context()
			racers := 8
			if c.racers > 0 {
				racers = c.racers
			}
			for i := range stressIterations(t) {
				tag := strconv.Itoa(i)
				lease, err := p.Acquire(ctx)
				if err != nil {
					t.Fatal(err)
				}
				// The session holds state, so the release resets it, and the next holder's session begins with that reset.
				if _, err := lease.Exec(ctx, "SET "+tag); err != nil {
					t.Fatal(err)
				}
				var held prepared
				if c.prepare != nil {
					if held, err = c.prepare(ctx, lease); err != nil {
						t.Fatal(err)
					}
				}
				var (
					start atomic.Bool
					wg    sync.WaitGroup
					errs  = make(chan error, racers)
				)
				for range racers {
					wg.Go(func() {
						for !start.Load() {
						}
						errs <- c.race(ctx, lease, held, tag)
					})
				}
				start.Store(true)
				// A release a little later each iteration, so the race meets each racer at every step of its send.
				for range i % 97 {
					runtime.Gosched()
				}
				lease.Release()
				wg.Wait()
				close(errs)
				for err := range errs {
					var connection *mnemic.ConnectionError
					if err != nil && !errors.Is(err, mnemic.ErrLeaseReleased) && !errors.Is(err, mnemic.ErrTxDone) && !errors.As(err, &connection) {
						t.Fatalf("iteration %d: a statement racing the release failed with %v", i, err)
					}
				}
			}
			for _, next := range e.afterResets() {
				if !strings.HasPrefix(next, "SET ") {
					t.Fatalf("the next holder's session read %q, which a statement racing the release sent", next)
				}
			}
		})
	}
}

// prepared is what a racer of TestAReleaseRacingAStatementLeavesTheNextHolderNothing made through the lease before
// the race: a transaction or a subscription.
type prepared struct {
	tx  *mnemic.Tx
	sub *mnemic.Subscription
}

// beginOn begins the transaction a racer uses.
func beginOn(ctx context.Context, lease *mnemic.Lease) (prepared, error) {
	tx, err := lease.Begin(ctx, mnemic.IsolationDefault)
	return prepared{tx: tx}, err
}
