// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"context"
	"errors"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	mnemic "mnemic.io/go"
)

// recorder is a Telemetry that keeps what it was told.
type recorder struct {
	mu      sync.Mutex
	ops     []mnemic.Operation
	errs    []error
	pool    []string
	stats   func() mnemic.PoolStats
	name    string
	info    mnemic.PoolInfo
	ongoing int
}

func (r *recorder) StartOperation(_ context.Context, op mnemic.Operation) func(error) {
	r.mu.Lock()
	r.ops = append(r.ops, op)
	r.ongoing++
	r.mu.Unlock()
	return func(err error) {
		r.mu.Lock()
		r.errs = append(r.errs, err)
		r.ongoing--
		r.mu.Unlock()
	}
}

func (r *recorder) Pool(pool mnemic.PoolInfo, stats func() mnemic.PoolStats) mnemic.PoolTelemetry {
	r.mu.Lock()
	r.name, r.info, r.stats = pool.Name, pool, stats
	r.mu.Unlock()
	return &poolRecorder{r}
}

type poolRecorder struct{ r *recorder }

func (p *poolRecorder) event(what string) {
	p.r.mu.Lock()
	p.r.pool = append(p.r.pool, what)
	p.r.mu.Unlock()
}
func (p *poolRecorder) Created(time.Duration) { p.event("created") }
func (p *poolRecorder) Waited(time.Duration)  { p.event("waited") }
func (p *poolRecorder) Used(time.Duration)    { p.event("used") }
func (p *poolRecorder) TimedOut()             { p.event("timeout") }
func (p *poolRecorder) Close()                { p.event("closed") }

// What a pool measures of its servers is held by TestWhatAPoolMeasuresOfItsServers.
func (p *poolRecorder) ServerWaited(time.Duration, bool, bool) {}
func (p *poolRecorder) ServerMoved()                           {}
func (p *poolRecorder) WritableServerChanged()                 {}
func (p *poolRecorder) OutcomeUnknown()                        {}

func (r *recorder) names() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	var out []string
	for _, op := range r.ops {
		out = append(out, op.Name)
	}
	return out
}

// TestTelemetryOperations measures each statement as one operation named by its leading keyword, a batch as one
// BATCH operation whose own statements are none, and a transaction's control statements as operations.
func TestTelemetryOperations(t *testing.T) {
	e := newEngine(t)
	rec := &recorder{}
	cfg := e.config()
	cfg.Telemetry = rec
	conn, err := mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if _, err := conn.Exec(t.Context(), " -- a comment\n /* a /* nested */ comment */ insert INTO [A].[B] ([Id]: 1)"); err != nil {
		t.Fatal(err)
	}
	_, failure := conn.Exec(t.Context(), "FAIL")
	op := rec.ops[0]
	if op.Name != "insert" || op.Namespace != "shop" || op.Address != "127.0.0.1" || op.Port != cfg.Port || op.Batch || op.BatchSize != 0 || op.Text == "" {
		t.Fatalf("the operation %+v", op)
	}
	if rec.errs[0] != nil || !errors.Is(rec.errs[1], failure) {
		t.Fatalf("the operations ended with %v", rec.errs)
	}
	if typ, code := mnemic.ErrorType(rec.errs[1]); typ != "User/COLLECTION_NOT_FOUND" || code != "COLLECTION_NOT_FOUND" {
		t.Fatalf("error.type %q, db.response.status_code %q", typ, code)
	}
	if _, err := conn.Batch(t.Context(), []mnemic.BatchStatement{{MQL: "INSERT INTO [A].[B] ([Id]: 1)"}, {MQL: "UPDATE [A].[B] SET ([N]: 1)"}}, mnemic.BatchOptions{}); err != nil {
		t.Fatal(err)
	}
	if err := conn.RunTx(t.Context(), mnemic.TxOptions{}, func(tx *mnemic.Tx) error {
		_, err := tx.Exec(t.Context(), "DELETE FROM [A].[B]")
		return err
	}); err != nil {
		t.Fatal(err)
	}
	rows, err := conn.Query(t.Context(), "FROM [A].[B]")
	if err != nil {
		t.Fatal(err)
	}
	for range rows.All() {
	}
	eventually(t, "every operation's end", func() bool { rec.mu.Lock(); defer rec.mu.Unlock(); return rec.ongoing == 0 })
	if got := rec.names(); !slices.Equal(got, []string{"insert", "FAIL", "BATCH", "BEGIN", "DELETE", "COMMIT", "FROM"}) {
		t.Fatalf("the operations %q", got)
	}
	if batch := rec.ops[2]; !batch.Batch || batch.BatchSize != 2 || batch.Text != "INSERT INTO [A].[B] ([Id]: 1); UPDATE [A].[B] SET ([N]: 1)" {
		t.Fatalf("the batch %+v", batch)
	}
}

func TestTelemetryPool(t *testing.T) {
	e := newEngine(t)
	rec := &recorder{}
	p := newPool(t, e, func(c *mnemic.PoolConfig) {
		c.Telemetry = rec
		c.MaxConnections = 1
		c.AcquireTimeout = -1
	})
	lease, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	var exhausted *mnemic.PoolExhaustedError
	if _, err := p.Acquire(t.Context()); !errors.As(err, &exhausted) {
		t.Fatalf("an acquire that fails at once: %v", err)
	}
	if s := rec.stats(); s.Leased != 1 || s.MaxConnections != 1 {
		t.Fatalf("the observed stats %+v", s)
	}
	lease.Release()
	_ = p.Close()
	rec.mu.Lock()
	defer rec.mu.Unlock()
	if !slices.Equal(rec.pool, []string{"created", "waited", "timeout", "used", "closed"}) || rec.name != e.config().Address()+"/shop" {
		t.Fatalf("the pool's measurements %q under %q", rec.pool, rec.name)
	}
	if want := (mnemic.PoolInfo{Name: rec.name, Namespace: "shop", Address: "127.0.0.1", Port: e.config().Port}); rec.info != want {
		t.Fatalf("the pool's attributes %+v", rec.info)
	}
}

func TestErrorType(t *testing.T) {
	cases := map[string]error{
		"Conflict/TX_CONFLICT_FWW": &mnemic.Error{Class: mnemic.ClassConflict, Code: "TX_CONFLICT_FWW"},
		"Cancellation/CANCELLED":   &mnemic.CanceledError{Server: &mnemic.Error{Class: mnemic.ClassCancellation, Code: "CANCELLED"}},
		"Cancelled":                &mnemic.CanceledError{Cause: context.Canceled},
		"Timeout ":                 &mnemic.CanceledError{Cause: context.DeadlineExceeded},
		"ConnectionFailed":         &mnemic.ConnectionError{Message: "x"},
		"Timeout":                  &mnemic.ConnectionError{Message: "x", Err: mnemic.ErrTimeout},
		"ProtocolFault":            &mnemic.ProtocolError{Message: "x"},
		"PoolExhausted":            &mnemic.PoolExhaustedError{},
		"Refused":                  &mnemic.BindingError{},
		"User/UNIQUE_VIOLATION":    &mnemic.BatchError{Err: &mnemic.Error{Class: mnemic.ClassUser, Code: "UNIQUE_VIOLATION"}},
		"_OTHER":                   errors.New("x"),
	}
	for _, refused := range []error{mnemic.ErrTxDone, mnemic.ErrLeaseReleased, mnemic.ErrPoolClosed, &mnemic.RefusedError{Message: "x"},
		&mnemic.BatchError{Err: &mnemic.RefusedError{Message: "x"}}} {
		if got, _ := mnemic.ErrorType(refused); got != "Refused" {
			t.Errorf("%v: %q, want Refused", refused, got)
		}
	}
	for want, err := range cases {
		want = strings.TrimSpace(want)
		if got, _ := mnemic.ErrorType(err); got != want {
			t.Errorf("%v: %q, want %q", err, got, want)
		}
	}
}

// TestRefusalsAreOperations measures every statement the client refuses before sending it as an operation of its own,
// whose error is the one the call returns and whose error.type is Refused (conventions.md#telemetry): a statement no
// SUBSCRIBE given to Subscribe, on a connection, a lease and a pool, one on a released lease, an ended transaction or
// a closed pool, and a transaction or a batch of an isolation that is none. Nothing reaches the server.
func TestRefusalsAreOperations(t *testing.T) {
	e := newEngine(t)
	rec := &recorder{}
	cfg := e.config()
	cfg.Telemetry = rec
	conn, err := mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	p := newPool(t, e, func(c *mnemic.PoolConfig) { c.Telemetry = rec })
	lease, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer lease.Release()
	released, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	released.Release()
	closed := newPool(t, e, func(c *mnemic.PoolConfig) { c.Telemetry = rec })
	if err := closed.Close(); err != nil {
		t.Fatal(err)
	}
	tx, err := conn.Begin(t.Context(), mnemic.IsolationDefault)
	if err != nil {
		t.Fatal(err)
	}
	if err := tx.Rollback(t.Context()); err != nil {
		t.Fatal(err)
	}
	const notSubscribe = "FROM [Shop].[Orders]"
	none := mnemic.Isolation("READ UNCOMMITTED")
	work := func(*mnemic.Tx) error { return nil }
	batch := []mnemic.BatchStatement{{MQL: "INSERT INTO [A].[B] ([Id]: 1)"}}
	for _, c := range []struct {
		name, op string
		call     func(ctx context.Context) error
	}{
		{"a connection's Subscribe", "FROM", func(ctx context.Context) error { _, err := conn.Subscribe(ctx, notSubscribe); return err }},
		{"a lease's Subscribe", "FROM", func(ctx context.Context) error { _, err := lease.Subscribe(ctx, notSubscribe); return err }},
		{"a pool's Subscribe", "FROM", func(ctx context.Context) error { _, err := p.Subscribe(ctx, notSubscribe); return err }},
		{"a released lease's Exec", "INSERT", func(ctx context.Context) error {
			_, err := released.Exec(ctx, "INSERT INTO [A].[B] ([Id]: 1)")
			return err
		}},
		{"a released lease's Query", "FROM", func(ctx context.Context) error { _, err := released.Query(ctx, "FROM [A].[B]"); return err }},
		{"a released lease's Begin", "BEGIN", func(ctx context.Context) error { _, err := released.Begin(ctx, mnemic.IsolationDefault); return err }},
		{"a released lease's RunTx", "BEGIN", func(ctx context.Context) error { return released.RunTx(ctx, mnemic.TxOptions{}, work) }},
		{"a released lease's Batch", "INSERT", func(ctx context.Context) error {
			_, err := released.Batch(ctx, batch, mnemic.BatchOptions{})
			return err
		}},
		{"a released lease's Subscribe", "SUBSCRIBE", func(ctx context.Context) error {
			_, err := released.Subscribe(ctx, "SUBSCRIBE TO [Shop].[Orders]")
			return err
		}},
		{"an ended transaction's Exec", "DELETE", func(ctx context.Context) error { _, err := tx.Exec(ctx, "DELETE FROM [A].[B]"); return err }},
		{"an ended transaction's Query", "FROM", func(ctx context.Context) error { _, err := tx.Query(ctx, "FROM [A].[B]"); return err }},
		{"a Begin of no isolation", "BEGIN", func(ctx context.Context) error { _, err := conn.Begin(ctx, none); return err }},
		{"a connection's RunTx of no isolation", "BEGIN", func(ctx context.Context) error { return conn.RunTx(ctx, mnemic.TxOptions{Isolation: none}, work) }},
		{"a pool's RunTx of no isolation", "BEGIN", func(ctx context.Context) error { return p.RunTx(ctx, mnemic.TxOptions{Isolation: none}, work) }},
		{"a connection's Batch of no isolation", "INSERT", func(ctx context.Context) error {
			_, err := conn.Batch(ctx, batch, mnemic.BatchOptions{Isolation: none})
			return err
		}},
		{"a pool's Batch of no isolation", "INSERT", func(ctx context.Context) error {
			_, err := p.Batch(ctx, batch, mnemic.BatchOptions{Isolation: none})
			return err
		}},
		{"a closed pool's Exec", "INSERT", func(ctx context.Context) error {
			_, err := closed.Exec(ctx, "INSERT INTO [A].[B] ([Id]: 1)")
			return err
		}},
		{"a closed pool's Query", "FROM", func(ctx context.Context) error { _, err := closed.Query(ctx, "FROM [A].[B]"); return err }},
		{"a closed pool's RunTx", "BEGIN", func(ctx context.Context) error { return closed.RunTx(ctx, mnemic.TxOptions{}, work) }},
		{"a closed pool's Batch", "INSERT", func(ctx context.Context) error {
			_, err := closed.Batch(ctx, batch, mnemic.BatchOptions{})
			return err
		}},
		{"a closed pool's Subscribe", "SUBSCRIBE", func(ctx context.Context) error {
			_, err := closed.Subscribe(ctx, "SUBSCRIBE TO [Shop].[Orders]")
			return err
		}},
	} {
		rec.mu.Lock()
		rec.ops, rec.errs = nil, nil
		rec.mu.Unlock()
		sent := len(e.statements())
		err := c.call(t.Context())
		rec.mu.Lock()
		ops, errs := append([]mnemic.Operation(nil), rec.ops...), append([]error(nil), rec.errs...)
		rec.mu.Unlock()
		typ, _ := mnemic.ErrorType(err)
		if err == nil || typ != "Refused" || len(ops) != 1 || ops[0].Name != c.op || len(errs) != 1 || errs[0] != err {
			t.Errorf("%s: %v (%q), the operations %+v ended with %v", c.name, err, typ, ops, errs)
		}
		if got := e.statements()[sent:]; len(got) != 0 {
			t.Errorf("%s sent %q", c.name, got)
		}
	}
	// The sentinel errors stay themselves, and a Rollback after the end, as a deferred one runs after Commit, is no
	// statement: it measures nothing.
	rec.mu.Lock()
	rec.ops = nil
	rec.mu.Unlock()
	if _, err := released.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)"); err != mnemic.ErrLeaseReleased {
		t.Errorf("a released lease's statement: %v", err)
	}
	if err := tx.Commit(t.Context()); err != mnemic.ErrTxDone {
		t.Errorf("an ended transaction's Commit: %v", err)
	}
	if err := tx.Rollback(t.Context()); err != mnemic.ErrTxDone {
		t.Errorf("an ended transaction's Rollback: %v", err)
	}
	if names := rec.names(); !slices.Equal(names, []string{"INSERT", "COMMIT"}) {
		t.Errorf("the operations of a released lease's statement, a Commit and a Rollback after the end: %q", names)
	}
}

// TestALeasesTransactionRefusalsAreOperations measures each statement and the COMMIT a transaction refuses once its
// lease was released as an operation of its own whose error type is Refused, and its Rollback, which sends nothing, as
// none (conventions.md#connection-pools).
func TestALeasesTransactionRefusalsAreOperations(t *testing.T) {
	e := newEngine(t)
	rec := &recorder{}
	p := newPool(t, e, func(c *mnemic.PoolConfig) { c.Telemetry = rec })
	lease, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	tx, err := lease.Begin(t.Context(), mnemic.IsolationDefault)
	if err != nil {
		t.Fatal(err)
	}
	lease.Release()
	rec.mu.Lock()
	rec.ops, rec.errs = nil, nil
	rec.mu.Unlock()
	_, execErr := tx.Exec(t.Context(), "INSERT INTO [A].[B] ([Id]: 1)")
	commitErr := tx.Commit(t.Context())
	rollbackErr := tx.Rollback(t.Context())
	if !errors.Is(execErr, mnemic.ErrLeaseReleased) || !errors.Is(commitErr, mnemic.ErrLeaseReleased) || !errors.Is(rollbackErr, mnemic.ErrTxDone) {
		t.Fatalf("the statement, the Commit and the Rollback returned %v, %v and %v", execErr, commitErr, rollbackErr)
	}
	if names := rec.names(); !slices.Equal(names, []string{"INSERT", "COMMIT"}) {
		t.Errorf("the operations: %q", names)
	}
	rec.mu.Lock()
	defer rec.mu.Unlock()
	for _, err := range rec.errs {
		if typ, code := mnemic.ErrorType(err); typ != "Refused" || code != "" {
			t.Errorf("an operation ended with %v, error type %q and status code %q", err, typ, code)
		}
	}
}
