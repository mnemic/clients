// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"time"

	"mnemic.io/go/internal/group"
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
	DefaultSettleTimeout      = 30 * time.Second
)

// PoolConfig is a pool's connection configuration and how it sizes, checks and retires its connections. A zero
// duration takes its default.
type PoolConfig struct {
	// Config is how every connection of the pool connects: its servers, database, user, password and TLS setup.
	Config
	// MaxConnections bounds the connections the pool holds to one server, leased and idle together;
	// DefaultMaxConnections when 0.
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

	// IgnoreOwnWrites keeps declared reads from waiting until their server has what this pool wrote before, for a pool
	// many unrelated users share who read more than they write (server-groups.md#read-your-own-writes).
	IgnoreOwnWrites bool
	// SettleTimeout is how long RunTx asks what became of a transaction whose COMMIT got no answer, and how long
	// TransactionOutcome repeats a question whose answer is lost; DefaultSettleTimeout when 0.
	SettleTimeout time.Duration
	// OnServersChanged is told what the pool knows of its servers each time that changes. The pool runs one call at a
	// time, on a goroutine of its own, and passes over what a newer change replaced.
	OnServersChanged func([]Server)

	// times are the times the pool follows its servers by, nil for the manual's; a test sets shorter ones.
	times *groupTimes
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
	// MaxConnections is the pool's bound, for all the servers it has connections to together.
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

// Pool holds connections and leases each to one holder at a time, with the conventions' lease guarantees
// (conventions.md#connection-pools): a connection whose session reported state since its last Connect or reset comes
// back only through a ResetSession that succeeded; one given back while a request on it awaits its answer is closed; a
// reused one is probed with a Ping unless the server spoke within the bypass window; one that faulted, whose session
// ended or that used up its request identifiers is never leased again. Acquires that find every connection leased wait
// in arrival order.
//
// Where its servers hold the same data, a Pool follows them (server-groups.md): it holds up to MaxConnections to each,
// sends each statement to a server that fits, and sends again what is safe to send again. A Pool is safe for concurrent
// use.
type Pool struct {
	cfg       *PoolConfig
	f         *fleet
	telemetry PoolTelemetry
	stop      chan struct{}
	stopped   chan struct{}
	closeOnce sync.Once

	mu     sync.Mutex
	subs   map[*Lease]struct{}
	closed bool

	shown shownServers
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
	if cfg.SettleTimeout < 0 {
		return nil, errors.New("mnemic: a pool's SettleTimeout is more than 0, or 0 for its default")
	}
	p := &Pool{cfg: cfg.resolved(), stop: make(chan struct{}), stopped: make(chan struct{}), subs: map[*Lease]struct{}{}}
	if t := p.cfg.Telemetry; t != nil {
		op := p.cfg.operation("", "")
		p.telemetry = t.Pool(PoolInfo{Name: p.cfg.Name, Namespace: op.Namespace, Address: op.Address, Port: op.Port}, p.Stats)
	}
	p.f = newFleet(p.cfg, p.telemetry)
	if p.cfg.OnServersChanged != nil {
		p.f.changed = p.showServers
	}
	go p.evictLoop()
	return p, nil
}

// resolved is a copy of the configuration with every default in place, which holds the password as Config.held does.
func (cfg *PoolConfig) resolved() *PoolConfig {
	own := *cfg
	own.Config = *cfg.Config.held()
	if own.MaxConnections == 0 {
		own.MaxConnections = DefaultMaxConnections
	}
	own.IdleTimeout = orDefault(own.IdleTimeout, DefaultIdleTimeout)
	own.AcquireTimeout = orDefault(own.AcquireTimeout, DefaultAcquireTimeout)
	own.HealthCheckBypass = orDefault(own.HealthCheckBypass, DefaultHealthCheckBypass)
	own.HealthCheckTimeout = orDefault(own.HealthCheckTimeout, DefaultHealthCheckTimeout)
	own.EvictionInterval = orDefault(own.EvictionInterval, DefaultEvictionInterval)
	own.ResetTimeout = orDefault(own.ResetTimeout, DefaultResetTimeout)
	if own.Name == "" {
		own.Name = own.Address() + "/" + own.Database
	}
	return &own
}

// Stats is a snapshot of the pool's connections, to every server together.
func (p *Pool) Stats() PoolStats {
	stats := PoolStats{MaxConnections: p.cfg.MaxConnections}
	if p.f == nil {
		return stats
	}
	pools := p.f.allPools()
	for _, pool := range pools {
		pool.addTo(&stats)
	}
	stats.MaxConnections *= max(1, len(pools))
	return stats
}

// Acquire leases a connection to the caller alone until it releases the lease: an idle one, probed unless the server
// spoke recently, or a new one while the pool has room; otherwise it waits, in arrival order, up to AcquireTimeout and
// then fails with a *PoolExhaustedError. Of several servers it takes the one that takes writes, which it waits for up
// to SelectTimeout and then fails with a *NoServerError. The lease stays on its server, and nothing that runs on it is
// sent again.
func (p *Pool) Acquire(ctx context.Context) (*Lease, error) {
	asks, _ := p.cfg.asks(RequestOptions{Reads: ReadsWritable})
	return p.acquire(ctx, asks)
}

func (p *Pool) acquire(ctx context.Context, asks asked) (*Lease, error) {
	l, err := p.f.lease(ctx, p.f.newCall(asks))
	if err != nil {
		return nil, err
	}
	l.asks = asks
	return l, nil
}

// AcquireRead leases a connection for reads, to a server that fits the Reads, Staleness and After of options, or of the
// pool's configuration where those say nothing. The queries of the lease are declared reads, unless their own
// RequestOptions say ReadsWritable. The lease stays on its server, and nothing that runs on it is sent again.
func (p *Pool) AcquireRead(ctx context.Context, options RequestOptions) (*Lease, error) {
	asks, err := p.cfg.asks(options)
	if err != nil {
		return nil, refused(err)
	}
	return p.acquire(ctx, asks)
}

func (p *Pool) evictLoop() {
	defer close(p.stopped)
	ticker := time.NewTicker(p.cfg.EvictionInterval)
	defer ticker.Stop()
	for {
		select {
		case <-p.stop:
			return
		case <-ticker.C:
			for _, pool := range p.f.allPools() {
				pool.evict()
			}
		}
	}
}

// Close closes the pool: waiting acquires fail with ErrPoolClosed, idle connections close, the pool's own
// subscriptions end quietly, a call that asks what became of a transaction ends at once with a *TxOutcomeUnknownError
// that is also ErrPoolClosed, and Close returns once every lease was given back and its connection closed. Nothing of
// the pool runs after it but an OnServersChanged that had begun.
func (p *Pool) Close() error {
	p.closeOnce.Do(func() {
		close(p.stop)
		<-p.stopped
		p.f.close(func() {
			p.mu.Lock()
			p.closed = true
			subs := make([]*Lease, 0, len(p.subs))
			for lease := range p.subs {
				subs = append(subs, lease)
			}
			p.mu.Unlock()
			for _, lease := range subs {
				lease.Release()
			}
		})
		if p.telemetry != nil {
			p.telemetry.Close()
		}
	})
	return nil
}

// Exec runs a statement on a leased connection and gives it back. It goes to the server that takes writes, unless its
// own RequestOptions give Reads, which make it a declared read. Where the pool follows a server group, a statement that
// certainly had no effect, since its server changed or went away, is sent again for as long as SelectTimeout
// (server-groups.md#what-is-sent-again), and one whose answer was lost fails with a *TxOutcomeUnknownError.
func (p *Pool) Exec(ctx context.Context, mql string, args ...any) (Result, error) {
	result := Result{RowsAffected: -1, TotalCount: -1}
	w, req, err := p.statement(ctx, mql, args, false)
	if err != nil {
		return result, err
	}
	err = w.run(ctx, func(l *Lease, asks *group.Call) (group.Attempt, error) {
		defer l.Release()
		var r *request
		var err error
		result, r, err = l.c.execCompiled(ctx, req, submitOptions{traced: true, via: l, read: p.f.bounds(asks)})
		return attemptOf(r, err), err
	})
	return result, err
}

// Query runs a statement on a leased connection and streams its rows; the connection goes back to the pool once the
// answer ended, read to its end or closed. It goes to a server as the pool's Reads say, or its own RequestOptions, and
// is a declared read unless those say ReadsWritable. Where the pool follows a server group, Query returns once the
// first row or the end of the answer arrived, and until then a query is sent again as Exec sends a statement again.
func (p *Pool) Query(ctx context.Context, mql string, args ...any) (*Rows, error) {
	w, req, err := p.statement(ctx, mql, args, true)
	if err != nil {
		return nil, err
	}
	var rows *Rows
	err = w.run(ctx, func(l *Lease, asks *group.Call) (group.Attempt, error) {
		var r *request
		var err error
		rows, r, err = l.c.queryCompiled(ctx, req, submitOptions{traced: true, via: l, read: p.f.bounds(asks), firstRow: l.follows})
		if err != nil {
			l.Release()
			return attemptOf(r, err), err
		}
		// Released from its own goroutine: the answer settles on the connection's reader, which a reset must not wait on.
		r.whenFinished(func() { go l.Release() })
		r.whenFinished(func() {
			r.mu.Lock()
			_, err := r.outcome()
			r.mu.Unlock()
			p.f.measureOutcome(err)
		})
		return group.Attempt{}, nil
	})
	return rows, err
}

// RunTx runs work inside one transaction on a leased connection and commits it, within opts.Retry running it again
// as the failure that decides the attempt says (conventions.md#retrying-transactions): after one of a retryable class
// on the same lease, or on a fresh lease once its connection ended, and on a fresh lease after the connection's end
// before COMMIT was written; a COMMIT written and not answered has an unknown outcome and is never retried.
//
// Where the pool follows a server group, each attempt chooses the server that takes writes anew, and a COMMIT whose
// answer was lost is settled (server-groups.md#a-lost-commit): the server says whether it committed, so RunTx returns
// nil when it did and runs work again when it did not. The attempts of opts.Retry are then for conflicts and a lack of
// resources; an attempt that a change of its server ended has SelectTimeout in their place. It fails with a
// *TxOutcomeUnknownError when nothing says so within SettleTimeout, and when ctx ends first. When ctx ends between two
// attempts, it returns a *CanceledError and not the failure of the one before.
func (p *Pool) RunTx(ctx context.Context, opts TxOptions, work func(tx *Tx) error) error {
	if _, err := beginText(opts.Isolation); err != nil {
		return p.cfg.refuse(ctx, p.cfg.beginOperation(opts.Isolation), err)
	}
	return p.runTx(ctx, opts, work)
}

// Batch runs statements as one atomic batch on a leased connection; see Conn.Batch. An empty batch leases no
// connection (conventions.md#batches): it returns its empty result at once, also on a pool the application closed or
// one whose every connection is leased, and is measured as a batch of size 0 that succeeded. Where the pool follows a
// server group, a batch that certainly had no effect is sent again as Exec sends a statement again. One with a statement
// that may save something by itself, any that does not begin with FROM, WITH, INSERT, UPDATE, REPLACE, DELETE, SEAL or
// UNSEAL, is sent again only when nothing of it was written.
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
	w := p.newWork(group.Statement, asked{}, func(cfg *Config) Operation { return cfg.batchOperation(statements) })
	var results []Result
	err := w.run(ctx, func(l *Lease, _ *group.Call) (tried group.Attempt, err error) {
		defer l.Release()
		results, tried, err = l.c.runBatch(ctx, statements, opts, nil)
		return tried, err
	})
	return results, err
}

// Subscribe runs a SUBSCRIBE statement on a connection leased for the subscription's life: the connection stays out
// of the pool, and goes back to it, reset, once the subscription ended. Closing the pool ends its subscriptions
// quietly. It refuses any other statement as Conn.Subscribe does, before it leases a connection. Of several servers it
// runs on the one that takes writes, and stays there: when that server ends it, it fails, and the pool never subscribes
// again by itself, since what happened in between would be lost without a word.
func (p *Pool) Subscribe(ctx context.Context, mql string, args ...any) (*Subscription, error) {
	if err := subscribeRefusal(mql); err != nil {
		return nil, p.cfg.refuse(ctx, p.cfg.operation(operationName(mql), mql), err)
	}
	w := p.newWork(group.Statement, asked{}, statement(mql))
	var sub *Subscription
	err := w.run(ctx, func(l *Lease, _ *group.Call) (group.Attempt, error) {
		made, r, err := l.c.subscribe(ctx, mql, args, l)
		if err != nil {
			l.Release()
			return attemptOf(r, err), err
		}
		sub = made
		p.mu.Lock()
		p.subs[l] = struct{}{}
		closed := p.closed
		p.mu.Unlock()
		sub.whenEnded(func() {
			p.mu.Lock()
			delete(p.subs, l)
			p.mu.Unlock()
			go l.Release()
		})
		if closed {
			// Close went over the pool's subscriptions already.
			l.Release()
		}
		return group.Attempt{}, nil
	})
	return sub, err
}

// Lease is a connection leased from a pool to one holder; Release gives it back. A Lease is safe for concurrent use
// until it is released, and refuses statements after, with ErrLeaseReleased, and so do the transactions, transaction
// functions, batches and subscriptions it made, which send nothing more on the connection, since it may already be the
// next holder's (conventions.md#connection-pools). It gives out no handle to its connection: everything a holder does
// with the connection it does through the lease, which runs its statements, pings and resets it and reports its
// session, and refuses each of these once released.
type Lease struct {
	f *fleet
	p *serverPool
	c *Conn
	// asks is what the lease's own queries ask of their data. held is set once the lease has its connection, and follows
	// when the pool follows a server group.
	asks     asked
	held     bool
	follows  bool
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
		return nil, l.f.cfg.refuse(ctx, op(&l.f.cfg.Config), err)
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
	results, _, err := c.runBatch(ctx, statements, opts, l)
	return results, err
}

// Subscribe runs a SUBSCRIBE statement on the leased connection; releasing the lease ends the subscription.
func (l *Lease) Subscribe(ctx context.Context, mql string, args ...any) (*Subscription, error) {
	c, err := l.conn(ctx, statement(mql))
	if err != nil {
		return nil, err
	}
	sub, _, err := c.subscribe(ctx, mql, args, l)
	return sub, err
}

// Server is the address of the server the lease stays on; ErrLeaseReleased once the lease was released.
func (l *Lease) Server() (ServerAddress, error) {
	c, err := l.leased()
	if err != nil {
		return ServerAddress{}, err
	}
	return c.Server(), nil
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
