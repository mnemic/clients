// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"time"
)

// Defaults of a PoolConfig.
const (
	DefaultMaxConnections     = 16
	DefaultIdleTimeout        = 5 * time.Minute
	DefaultAcquireTimeout     = 10 * time.Second
	DefaultHealthCheckBypass  = 500 * time.Millisecond
	DefaultHealthCheckTimeout = 2 * time.Second
	DefaultEvictionInterval   = time.Minute
	DefaultResetTimeout       = 5 * time.Second
)

// PoolConfig is a pool's connection configuration and how it sizes, checks and retires its connections. A zero
// duration takes its default.
type PoolConfig struct {
	// Config is how every connection of the pool connects: one server, database, user, password and TLS setup.
	Config
	// MaxConnections bounds the connections the pool holds, leased and idle together; DefaultMaxConnections when 0.
	MaxConnections int
	// IdleTimeout closes a connection idle that long; a negative value keeps idle connections.
	IdleTimeout time.Duration
	// AcquireTimeout bounds how long an acquire waits when every connection is leased; a negative value fails at once.
	AcquireTimeout time.Duration
	// DisableHealthCheck leases an idle connection without probing it with a Ping.
	DisableHealthCheck bool
	// HealthCheckBypass leases an idle connection unprobed when the server sent it something that recently; a
	// negative value probes every reused connection.
	HealthCheckBypass time.Duration
	// HealthCheckTimeout bounds the probe's Pong.
	HealthCheckTimeout time.Duration
	// EvictionInterval is how often idle connections past IdleTimeout, or whose session ended, are closed.
	EvictionInterval time.Duration
	// ResetTimeout bounds the ResetSession a returned connection that holds session state needs.
	ResetTimeout time.Duration
	// Name is the pool's db.client.connection.pool.name, host:port/database by default.
	Name string
}

func orDefault(d, fallback time.Duration) time.Duration {
	if d == 0 {
		return fallback
	}
	return d
}

// ParsePoolConfig reads a connection URL (see ParseConfig) into a pool configuration with the defaults.
func ParsePoolConfig(url string) (*PoolConfig, error) {
	cfg, err := ParseConfig(url)
	if err != nil {
		return nil, err
	}
	return &PoolConfig{Config: *cfg}, nil
}

// PoolStats is a snapshot of a pool's connections.
type PoolStats struct {
	// Idle and Leased connections, and the connections opening or being given back besides, make the pool's size.
	Idle, Leased, Opening, Returning int
	// Pending is the acquires waiting for a connection.
	Pending int
	// MaxConnections is the pool's bound.
	MaxConnections int
}

// PoolExhaustedError is an acquire that found every connection leased for its whole wait; nothing reached the server.
type PoolExhaustedError struct {
	Address        string
	Database       string
	MaxConnections int
	Waited         time.Duration
}

func (e *PoolExhaustedError) Error() string {
	return fmt.Sprintf("mnemic: all %d connections to %s/%s stayed leased for the %s the acquire waited", e.MaxConnections, e.Address, e.Database, e.Waited.Round(time.Millisecond))
}

// ErrPoolClosed refuses an acquire on a closed pool.
var ErrPoolClosed = errors.New("mnemic: the pool is closed")

// ErrLeaseReleased refuses a statement on a lease that was released.
var ErrLeaseReleased = errors.New("mnemic: the lease was released; its connection belongs to the pool again")

type idleConn struct {
	c     *Conn
	since time.Time
}

// handed is what a waiting acquire is given: a connection reserved for it, room to open one, or the pool's end.
type handed struct {
	c    *Conn
	room bool
	err  error
}

type waiter struct {
	ch chan handed
}

// Pool holds connections of one configuration and leases each to one holder at a time, with the conventions' lease
// guarantees (conventions.md#connection-pools): a connection whose session reported state since its last Connect or
// reset comes back only through a ResetSession that succeeded; one given back while a request on it awaits its answer
// is closed; a reused one is probed with a Ping unless the server spoke within the bypass window; one that faulted,
// whose session ended or that used up its request identifiers is never leased again. Acquires that find every
// connection leased wait in arrival order. A Pool is safe for concurrent use.
type Pool struct {
	cfg       *PoolConfig
	mu        sync.Mutex
	idle      []idleConn
	leased    map[*Conn]time.Time
	opening   int
	returning int
	waiters   []*waiter
	closed    bool
	drained   chan struct{}
	stop      chan struct{}
	closing   sync.WaitGroup
	subs      map[*Lease]struct{}
	telemetry PoolTelemetry
	closeOnce sync.Once
}

// NewPool makes a pool for a URL with the defaults; it connects nothing until the first acquire.
func NewPool(url string) (*Pool, error) {
	cfg, err := ParsePoolConfig(url)
	if err != nil {
		return nil, err
	}
	return NewPoolConfig(cfg)
}

// NewPoolConfig makes a pool for a configuration, refusing one a connection could not use before any socket opens.
func NewPoolConfig(cfg *PoolConfig) (*Pool, error) {
	if err := cfg.Config.check(); err != nil {
		return nil, err
	}
	if cfg.MaxConnections < 0 {
		return nil, errors.New("mnemic: a pool's MaxConnections is 1 or more")
	}
	own := *cfg
	own.Config = *cfg.Config.held()
	p := &Pool{cfg: &own, leased: map[*Conn]time.Time{}, stop: make(chan struct{}), subs: map[*Lease]struct{}{}}
	if p.cfg.MaxConnections == 0 {
		p.cfg.MaxConnections = DefaultMaxConnections
	}
	p.cfg.IdleTimeout = orDefault(p.cfg.IdleTimeout, DefaultIdleTimeout)
	p.cfg.AcquireTimeout = orDefault(p.cfg.AcquireTimeout, DefaultAcquireTimeout)
	p.cfg.HealthCheckBypass = orDefault(p.cfg.HealthCheckBypass, DefaultHealthCheckBypass)
	p.cfg.HealthCheckTimeout = orDefault(p.cfg.HealthCheckTimeout, DefaultHealthCheckTimeout)
	p.cfg.EvictionInterval = orDefault(p.cfg.EvictionInterval, DefaultEvictionInterval)
	p.cfg.ResetTimeout = orDefault(p.cfg.ResetTimeout, DefaultResetTimeout)
	if p.cfg.Name == "" {
		p.cfg.Name = p.cfg.Address() + "/" + p.cfg.Database
	}
	if t := p.cfg.Telemetry; t != nil {
		op := p.cfg.operation("", "")
		p.telemetry = t.Pool(PoolInfo{Name: p.cfg.Name, Namespace: op.Namespace, Address: op.Address, Port: op.Port}, p.Stats)
	}
	go p.evictLoop()
	return p, nil
}

// Stats is a snapshot of the pool's connections.
func (p *Pool) Stats() PoolStats {
	p.mu.Lock()
	defer p.mu.Unlock()
	return PoolStats{Idle: len(p.idle), Leased: len(p.leased), Opening: p.opening, Returning: p.returning, Pending: len(p.waiters), MaxConnections: p.cfg.MaxConnections}
}

func (p *Pool) size() int {
	return len(p.idle) + len(p.leased) + p.opening + p.returning
}

// Acquire leases a connection to the caller alone until it releases the lease: an idle one, probed unless the server
// spoke recently, or a new one while the pool has room; otherwise it waits, in arrival order, up to AcquireTimeout and
// then fails with a *PoolExhaustedError.
func (p *Pool) Acquire(ctx context.Context) (*Lease, error) {
	started := time.Now()
	first := true
	for {
		c, fresh, err := p.take(ctx, started, first)
		first = false
		if err != nil {
			var exhausted *PoolExhaustedError
			if errors.As(err, &exhausted) && p.telemetry != nil {
				p.telemetry.TimedOut()
			}
			return nil, err
		}
		healthy := fresh || p.healthy(ctx, c)
		if !healthy && ctx.Err() != nil {
			// The caller gave up during the probe, which says nothing against the connection: it goes back idle.
			p.giveBack(handed{c: c})
			return nil, &CanceledError{Cause: context.Cause(ctx), Outcome: OutcomeNotSent}
		}
		if healthy {
			p.mu.Lock()
			p.leased[c] = time.Now()
			p.mu.Unlock()
			if p.telemetry != nil {
				p.telemetry.Waited(time.Since(started))
			}
			lease := &Lease{p: p, c: c}
			c.lease(lease)
			return lease, nil
		}
		p.mu.Lock()
		delete(p.leased, c)
		p.discardLocked(c)
		p.serveLocked()
		p.mu.Unlock()
	}
}

// take reserves a connection: an idle one, room to open one, or a place in the queue. Acquires queued earlier come
// first: a new one takes no idle connection, and opens none, ahead of them.
func (p *Pool) take(ctx context.Context, started time.Time, first bool) (*Conn, bool, error) {
	p.mu.Lock()
	if p.closed {
		p.mu.Unlock()
		return nil, false, ErrPoolClosed
	}
	if err := ctx.Err(); err != nil {
		p.mu.Unlock()
		return nil, false, &CanceledError{Cause: context.Cause(ctx), Outcome: OutcomeNotSent}
	}
	if len(p.waiters) == 0 || !first {
		if n := len(p.idle); n > 0 {
			c := p.idle[n-1].c
			p.idle = p.idle[:n-1]
			p.leased[c] = time.Now()
			p.mu.Unlock()
			return c, false, nil
		}
		if p.size() < p.cfg.MaxConnections {
			p.opening++
			p.mu.Unlock()
			return p.open(ctx)
		}
	}
	if p.cfg.AcquireTimeout < 0 {
		p.mu.Unlock()
		return nil, false, p.exhausted(started)
	}
	w := &waiter{ch: make(chan handed, 1)}
	p.waiters = append(p.waiters, w)
	p.mu.Unlock()
	timer := time.NewTimer(p.cfg.AcquireTimeout - time.Since(started))
	defer timer.Stop()
	var h handed
	select {
	case h = <-w.ch:
	case <-timer.C:
		if !p.withdraw(w) {
			h = <-w.ch
			p.giveBack(h)
		}
		return nil, false, p.exhausted(started)
	case <-ctx.Done():
		if !p.withdraw(w) {
			h = <-w.ch
			p.giveBack(h)
		}
		return nil, false, &CanceledError{Cause: context.Cause(ctx), Outcome: OutcomeNotSent}
	}
	switch {
	case h.err != nil:
		return nil, false, h.err
	case h.room:
		return p.open(ctx)
	}
	return h.c, false, nil
}

func (p *Pool) exhausted(started time.Time) error {
	return &PoolExhaustedError{Address: p.cfg.Address(), Database: p.cfg.Database, MaxConnections: p.cfg.MaxConnections, Waited: time.Since(started)}
}

// withdraw removes a waiter that gave up, reporting false when it was already served.
func (p *Pool) withdraw(w *waiter) bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	for i, other := range p.waiters {
		if other == w {
			p.waiters = append(p.waiters[:i], p.waiters[i+1:]...)
			return true
		}
	}
	return false
}

// giveBack returns what a waiter was served after it gave up.
func (p *Pool) giveBack(h handed) {
	p.mu.Lock()
	defer p.mu.Unlock()
	switch {
	case h.room:
		p.opening--
	case h.c != nil:
		delete(p.leased, h.c)
		if p.closed {
			p.discardLocked(h.c)
		} else {
			p.idle = append(p.idle, idleConn{c: h.c, since: time.Now()})
		}
	}
	p.serveLocked()
	p.checkDrainedLocked()
}

// open connects one connection in room the pool reserved for it.
func (p *Pool) open(ctx context.Context) (*Conn, bool, error) {
	started := time.Now()
	c, err := ConnectConfig(ctx, &p.cfg.Config)
	p.mu.Lock()
	defer p.mu.Unlock()
	p.opening--
	defer p.checkDrainedLocked()
	if err != nil {
		p.serveLocked()
		return nil, false, err
	}
	if p.telemetry != nil {
		p.telemetry.Created(time.Since(started))
	}
	if p.closed {
		p.discardLocked(c)
		return nil, false, ErrPoolClosed
	}
	p.leased[c] = time.Now()
	return c, true, nil
}

// healthy reports whether an idle connection may be leased: it is reusable, and it answers a Ping unless the server
// spoke within the bypass window, since that frame already proves the connection alive.
func (p *Pool) healthy(ctx context.Context, c *Conn) bool {
	if !c.reusable() {
		return false
	}
	if p.cfg.DisableHealthCheck || (p.cfg.HealthCheckBypass > 0 && c.quietFor() < p.cfg.HealthCheckBypass) {
		return true
	}
	probe, cancel := context.WithTimeout(ctx, p.cfg.HealthCheckTimeout)
	defer cancel()
	return c.Ping(probe) == nil
}

// serveLocked hands idle connections, or room for new ones, to the acquires waiting, in the order they came.
func (p *Pool) serveLocked() {
	for len(p.waiters) > 0 && !p.closed {
		var h handed
		if n := len(p.idle); n > 0 {
			h.c = p.idle[n-1].c
			p.idle = p.idle[:n-1]
			p.leased[h.c] = time.Now()
		} else if p.size() < p.cfg.MaxConnections {
			// Room for one more: reserved now, so the next waiter cannot be counted into the same room.
			p.opening++
			h.room = true
		} else {
			return
		}
		w := p.waiters[0]
		p.waiters = p.waiters[1:]
		w.ch <- h
	}
}

func (p *Pool) checkDrainedLocked() {
	if p.drained != nil && len(p.leased)+p.opening+p.returning == 0 {
		close(p.drained)
		p.drained = nil
	}
}

func (p *Pool) discardLocked(c *Conn) {
	p.closing.Add(1)
	go func() {
		defer p.closing.Done()
		_ = c.Close()
	}()
}

// release takes a leased connection back: reset when its session holds state, closed when it cannot serve again or
// a request on it still awaits its answer.
func (p *Pool) release(c *Conn) {
	p.mu.Lock()
	since, ok := p.leased[c]
	if !ok {
		p.mu.Unlock()
		return
	}
	delete(p.leased, c)
	p.returning++
	closed := p.closed
	p.mu.Unlock()
	if p.telemetry != nil {
		p.telemetry.Used(time.Since(since))
	}
	keep := !closed && c.reusable() && !c.busy()
	if keep && c.holdsSessionState() {
		ctx, cancel := context.WithTimeout(context.Background(), p.cfg.ResetTimeout)
		keep = c.Reset(ctx) == nil && c.reusable()
		cancel()
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	p.returning--
	if keep && !p.closed {
		p.idle = append(p.idle, idleConn{c: c, since: time.Now()})
	} else {
		p.discardLocked(c)
	}
	p.serveLocked()
	p.checkDrainedLocked()
}

func (p *Pool) evictLoop() {
	ticker := time.NewTicker(p.cfg.EvictionInterval)
	defer ticker.Stop()
	for {
		select {
		case <-p.stop:
			return
		case <-ticker.C:
			p.evict()
		}
	}
}

// evict closes idle connections past the idle timeout, and those whose session ended while they sat idle.
func (p *Pool) evict() {
	p.mu.Lock()
	defer p.mu.Unlock()
	kept := p.idle[:0]
	for _, entry := range p.idle {
		expired := p.cfg.IdleTimeout > 0 && time.Since(entry.since) >= p.cfg.IdleTimeout
		if expired || !entry.c.reusable() {
			p.discardLocked(entry.c)
			continue
		}
		kept = append(kept, entry)
	}
	p.idle = kept
	p.serveLocked()
}

// Close closes the pool: waiting acquires fail with ErrPoolClosed, idle connections close, the pool's own
// subscriptions end quietly, and Close returns once every lease was given back and its connection closed.
func (p *Pool) Close() error {
	p.closeOnce.Do(func() {
		p.mu.Lock()
		p.closed = true
		close(p.stop)
		for _, w := range p.waiters {
			w.ch <- handed{err: ErrPoolClosed}
		}
		p.waiters = nil
		for _, entry := range p.idle {
			p.discardLocked(entry.c)
		}
		p.idle = nil
		subs := make([]*Lease, 0, len(p.subs))
		for lease := range p.subs {
			subs = append(subs, lease)
		}
		var drained chan struct{}
		if len(p.leased)+p.opening+p.returning > 0 {
			drained = make(chan struct{})
			p.drained = drained
		}
		p.mu.Unlock()
		for _, lease := range subs {
			lease.Release()
		}
		if drained != nil {
			<-drained
		}
		p.closing.Wait()
		if p.telemetry != nil {
			p.telemetry.Close()
		}
	})
	return nil
}

// Exec runs a statement on a leased connection and gives it back.
func (p *Pool) Exec(ctx context.Context, mql string, args ...any) (Result, error) {
	lease, err := p.Acquire(ctx)
	if err != nil {
		p.cfg.failedOperation(ctx, p.cfg.operation(operationName(mql), mql), err)
		return Result{RowsAffected: -1, TotalCount: -1}, err
	}
	defer lease.Release()
	return lease.c.Exec(ctx, mql, args...)
}

// Query runs a statement on a leased connection and streams its rows; the connection goes back to the pool once the
// answer ended, read to its end or closed.
func (p *Pool) Query(ctx context.Context, mql string, args ...any) (*Rows, error) {
	lease, err := p.Acquire(ctx)
	if err != nil {
		p.cfg.failedOperation(ctx, p.cfg.operation(operationName(mql), mql), err)
		return nil, err
	}
	rows, err := lease.c.Query(ctx, mql, args...)
	if err != nil {
		lease.Release()
		return nil, err
	}
	// Released from its own goroutine: the answer settles on the connection's reader, which a reset must not wait on.
	rows.req.whenFinished(func() { go lease.Release() })
	return rows, nil
}

// RunTx runs work inside one transaction on a leased connection and commits it, within opts.Retry running it again
// as the failure that decides the attempt says (conventions.md#retrying-transactions): after one of a retryable class
// on the same lease, or on a fresh lease once its connection ended, and on a fresh lease after the connection's end
// before COMMIT was written; a COMMIT written and not answered has an unknown outcome and is never retried.
func (p *Pool) RunTx(ctx context.Context, opts TxOptions, work func(tx *Tx) error) error {
	return runTx(ctx, &p.cfg.Config, opts, true, func() (*Conn, func(), error) {
		lease, err := p.Acquire(ctx)
		if err != nil {
			return nil, nil, err
		}
		return lease.c, lease.Release, nil
	}, work, nil)
}

// Batch runs statements as one atomic batch on a leased connection; see Conn.Batch. An empty batch leases no
// connection (conventions.md#batches): it returns its empty result at once, also on a pool the application closed or
// one whose every connection is leased, and is measured as a batch of size 0 that succeeded.
func (p *Pool) Batch(ctx context.Context, statements []BatchStatement, opts BatchOptions) ([]Result, error) {
	if _, err := beginText(opts.Isolation); err != nil {
		return nil, p.cfg.refuse(ctx, p.cfg.batchOperation(statements), err)
	}
	if len(statements) == 0 {
		if end := p.cfg.startOperation(ctx, p.cfg.batchOperation(statements)); end != nil {
			end(nil)
		}
		return []Result{}, nil
	}
	lease, err := p.Acquire(ctx)
	if err != nil {
		p.cfg.failedOperation(ctx, p.cfg.batchOperation(statements), err)
		return nil, err
	}
	defer lease.Release()
	return lease.c.Batch(ctx, statements, opts)
}

// Subscribe runs a SUBSCRIBE statement on a connection leased for the subscription's life: the connection stays out
// of the pool, and goes back to it, reset, once the subscription ended. Closing the pool ends its subscriptions
// quietly. It refuses any other statement as Conn.Subscribe does, before it leases a connection.
func (p *Pool) Subscribe(ctx context.Context, mql string, args ...any) (*Subscription, error) {
	if err := subscribeRefusal(mql); err != nil {
		return nil, p.cfg.refuse(ctx, p.cfg.operation(operationName(mql), mql), err)
	}
	lease, err := p.Acquire(ctx)
	if err != nil {
		p.cfg.failedOperation(ctx, p.cfg.operation(operationName(mql), mql), err)
		return nil, err
	}
	sub, err := lease.c.subscribe(ctx, mql, args, lease)
	if err != nil {
		lease.Release()
		return nil, err
	}
	p.mu.Lock()
	p.subs[lease] = struct{}{}
	p.mu.Unlock()
	sub.whenEnded(func() {
		p.mu.Lock()
		delete(p.subs, lease)
		p.mu.Unlock()
		go lease.Release()
	})
	return sub, nil
}

// Lease is a connection leased from a pool to one holder; Release gives it back. A Lease is safe for concurrent use
// until it is released, and refuses statements after, with ErrLeaseReleased, and so do the transactions, transaction
// functions, batches and subscriptions it made, which send nothing more on the connection, since it may already be the
// next holder's (conventions.md#connection-pools). It gives out no handle to its connection: everything a holder does
// with the connection it does through the lease, which runs its statements, pings and resets it and reports its
// session, and refuses each of these once released.
type Lease struct {
	p        *Pool
	c        *Conn
	once     sync.Once
	mu       sync.Mutex
	released bool
}

// isReleased reports whether the lease was released.
func (l *Lease) isReleased() bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.released
}

// leased is the leased connection, or ErrLeaseReleased once the lease was released.
func (l *Lease) leased() (*Conn, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.released {
		return nil, ErrLeaseReleased
	}
	return l.c, nil
}

// conn is the leased connection for a statement, which a released lease refuses before it is sent, recorded as an
// operation of its own by op (conventions.md#telemetry).
func (l *Lease) conn(ctx context.Context, op func(*Config) Operation) (*Conn, error) {
	c, err := l.leased()
	if err != nil {
		return nil, l.p.cfg.refuse(ctx, op(&l.p.cfg.Config), err)
	}
	return c, nil
}

// statement is the operation of a statement's text, for Lease.conn.
func statement(mql string) func(*Config) Operation {
	return func(cfg *Config) Operation { return cfg.operation(operationName(mql), mql) }
}

// Release gives the connection back to the pool; releasing twice does nothing more. A subscription made on the lease
// ends quietly, since the pool resets the session. A statement sent through the lease, or through a transaction, a
// transaction function, a batch or a subscription it made, from another goroutine while Release runs either reached
// the connection before Release took it back, and is then this holder's, which the pool sees awaiting its answer, or
// is refused unsent with ErrLeaseReleased; Release waits for no statement's answer.
func (l *Lease) Release() {
	l.once.Do(func() {
		l.mu.Lock()
		l.released = true
		l.mu.Unlock()
		l.c.revoke(l)
		l.p.release(l.c)
	})
}

// Exec runs a statement on the leased connection.
func (l *Lease) Exec(ctx context.Context, mql string, args ...any) (Result, error) {
	c, err := l.conn(ctx, statement(mql))
	if err != nil {
		return Result{RowsAffected: -1, TotalCount: -1}, err
	}
	result, _, err := c.exec(ctx, mql, args, l, false)
	return result, err
}

// Query runs a statement on the leased connection and streams its rows.
func (l *Lease) Query(ctx context.Context, mql string, args ...any) (*Rows, error) {
	c, err := l.conn(ctx, statement(mql))
	if err != nil {
		return nil, err
	}
	rows, _, err := c.query(ctx, mql, args, l, false)
	return rows, err
}

// Begin begins a transaction on the leased connection, which Release ends: the pool's reset rolls it back, and the
// transaction refuses its statements and its Commit with ErrLeaseReleased, its Rollback sending nothing.
func (l *Lease) Begin(ctx context.Context, isolation Isolation) (*Tx, error) {
	c, err := l.conn(ctx, func(cfg *Config) Operation { return cfg.beginOperation(isolation) })
	if err != nil {
		return nil, err
	}
	return c.begin(ctx, isolation, l)
}

// RunTx runs a transaction on the leased connection, whose every attempt runs on it; see Conn.RunTx. Released while
// work runs, the lease ends the transaction: its statements and its COMMIT are refused with ErrLeaseReleased, no
// ROLLBACK is sent, and no attempt runs again, RunTx returning the failure that decided the attempt.
func (l *Lease) RunTx(ctx context.Context, opts TxOptions, work func(tx *Tx) error) error {
	c, err := l.conn(ctx, func(cfg *Config) Operation { return cfg.beginOperation(opts.Isolation) })
	if err != nil {
		return err
	}
	return runTx(ctx, c.cfg, opts, false, func() (*Conn, func(), error) { return c, func() {}, nil }, work, l)
}

// Batch runs statements as one atomic batch on the leased connection; see Conn.Batch. Released while the batch runs,
// the lease refuses the statement or the COMMIT it would send next with ErrLeaseReleased.
func (l *Lease) Batch(ctx context.Context, statements []BatchStatement, opts BatchOptions) ([]Result, error) {
	c, err := l.conn(ctx, func(cfg *Config) Operation { return cfg.batchOperation(statements) })
	if err != nil {
		return nil, err
	}
	return c.runBatch(ctx, statements, opts, l)
}

// Subscribe runs a SUBSCRIBE statement on the leased connection; releasing the lease ends the subscription.
func (l *Lease) Subscribe(ctx context.Context, mql string, args ...any) (*Subscription, error) {
	c, err := l.conn(ctx, statement(mql))
	if err != nil {
		return nil, err
	}
	return c.subscribe(ctx, mql, args, l)
}

// Ping proves the leased connection alive.
func (l *Lease) Ping(ctx context.Context) error {
	c, err := l.leased()
	if err != nil {
		return err
	}
	return c.ping(ctx, l)
}

// Reset resets the leased connection's session.
func (l *Lease) Reset(ctx context.Context) error {
	c, err := l.leased()
	if err != nil {
		return err
	}
	return c.reset(ctx, l)
}

// Released reports whether the lease was released.
func (l *Lease) Released() bool {
	return l.isReleased()
}

// Closed reports whether the lease can no longer run anything: it was released, or its connection stopped serving,
// closed, faulted or ended by the server.
func (l *Lease) Closed() bool {
	if l.isReleased() {
		return true
	}
	select {
	case <-l.c.done:
		return true
	default:
		return false
	}
}

// SessionState is what the leased connection's session held after its last answer; ErrLeaseReleased once the lease
// was released, since the session may then be the next holder's.
func (l *Lease) SessionState() (SessionState, error) {
	c, err := l.leased()
	if err != nil {
		return 0, err
	}
	return c.SessionState(), nil
}

// HoldsSessionState reports whether an answer since the session's Connect or last reset reported state, which the
// pool resets when the lease is released; ErrLeaseReleased once it was.
func (l *Lease) HoldsSessionState() (bool, error) {
	c, err := l.leased()
	if err != nil {
		return false, err
	}
	return c.holdsSessionState(), nil
}

// Database is the database the leased connection is bound to, empty on a server-level connection; ErrLeaseReleased
// once the lease was released.
func (l *Lease) Database() (string, error) {
	if _, err := l.leased(); err != nil {
		return "", err
	}
	return l.c.cfg.Database, nil
}

// SchemaLevel is the bound database's schema level, as the leased connection last read it; ErrLeaseReleased once the
// lease was released.
func (l *Lease) SchemaLevel() (int32, error) {
	c, err := l.leased()
	if err != nil {
		return 0, err
	}
	return c.SchemaLevel(), nil
}

// ServerVersion is the server's release from the leased connection's Connect-Ok, for diagnostics only;
// ErrLeaseReleased once the lease was released.
func (l *Lease) ServerVersion() (string, error) {
	c, err := l.leased()
	if err != nil {
		return "", err
	}
	return c.ServerVersion(), nil
}
