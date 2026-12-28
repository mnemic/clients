// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"fmt"
	"math/rand/v2"
	"slices"
	"strings"
	"sync"
	"time"

	"mnemic.io/go/internal/group"
	"mnemic.io/go/protocol"
)

// NoStaleness is the Staleness of a RequestOptions that asks for current data where the pool's own allows older.
const NoStaleness time.Duration = -1

// asked is what a call asks of its data: where it reads, how old the data may be, zero for current data, and a position
// it must have reached.
type asked struct {
	reads     Reads
	staleness time.Duration
	after     *group.Position
}

// asks is what a call with the options asks, the configuration's own where the options say nothing.
func (c *Config) asks(o RequestOptions) (asked, error) {
	return asked{reads: c.reads(), staleness: c.staleness()}.with(o)
}

// with is what a call with the options asks, a's own where the options say nothing.
func (a asked) with(o RequestOptions) (asked, error) {
	if err := o.Reads.check(); err != nil {
		return a, err
	}
	if o.Reads != ReadsDefault {
		a.reads = o.Reads
	}
	switch {
	case o.Staleness == NoStaleness:
		a.staleness = 0
	case o.Staleness != 0:
		if err := checkStaleness(o.Staleness); err != nil {
			return a, err
		}
		a.staleness = o.Staleness
	}
	if o.After != "" {
		after, ok := group.ParsePosition(o.After)
		if !ok {
			return a, errors.New("mnemic: After is not a position, as Pool.Position or Result.Position gives one")
		}
		a.after = &after
	}
	return a, nil
}

// inTransaction refuses options that ask for another server, on a statement of a transaction.
func (o RequestOptions) inTransaction() error {
	if (o.Reads != ReadsDefault && o.Reads != ReadsWritable) || o.Staleness != 0 || o.After != "" {
		return errors.New("mnemic: a statement of a transaction runs where the transaction does, so its RequestOptions take no Reads, Staleness or After")
	}
	return nil
}

// declare is what a statement on this connection is sent with as a declared read, or nil for one that is none: a query
// where the lease it runs on, or else the connection, was made for reads, and any statement whose own options say so.
// It stays on its server, whatever they say.
func (c *Conn) declare(o RequestOptions, opts submitOptions) (*protocol.DeclaredRead, error) {
	if opts.inTx {
		return nil, o.inTransaction()
	}
	asks := c.asks
	if opts.via != nil {
		asks = opts.via.asks
	}
	asks, err := asks.with(o)
	if err != nil {
		return nil, err
	}
	f := c.link.f
	if asks.after != nil {
		f.mu.Lock()
		id, known := f.rules.Group()
		f.mu.Unlock()
		if !known || !asks.after.IsOf(id, f.cfg.Database) {
			return nil, errOtherPosition
		}
	}
	if !opts.query && o.Reads == ReadsDefault || c.SessionState()&insideTransaction != 0 {
		return nil, nil
	}
	return f.bounds(&f.newCall(asks).Call), nil
}

// bounds is what a declared read is sent with, worked out right before it is sent, or nil when it is sent as any query.
func (f *fleet) bounds(call *group.Call) *protocol.DeclaredRead {
	f.mu.Lock()
	defer f.mu.Unlock()
	if read, declared := f.rules.Bounds(call); declared {
		return &read
	}
	return nil
}

// connectOne opens one connection to a server of cfg that fits its reads, and closes everything that found the server.
func connectOne(ctx context.Context, cfg *Config) (*Conn, error) {
	asks, err := cfg.asks(RequestOptions{})
	if err != nil {
		return nil, err
	}
	f := newFleet((&PoolConfig{Config: *cfg, MaxConnections: 1}).resolved(), nil)
	l, err := f.lease(ctx, f.newCall(asks))
	if err != nil {
		f.close(func() {})
		return nil, err
	}
	l.p.letGo(l.c)
	f.close(func() {})
	l.c.revoke(l)
	l.c.followed.Store(false)
	l.c.asks, l.c.origin = asks, cfg
	return l.c, nil
}

// call is one attempt's way to a connection: what it asks, and the server the rules gave it last.
type call struct {
	group.Call
	mu   sync.Mutex
	last group.Decision
	n    int
	news chan struct{}
	// move ends what the call does with the server it was given, once it is told something else.
	move context.CancelCauseFunc

	// failures are how its openings failed last, by server. Only the call's own goroutine uses them.
	failures map[*group.Server]error
	// full is the full pool the call waited in when it was told something else, or nil.
	full *serverPool
}

func (f *fleet) newCall(a asked) *call {
	reads := map[Reads]group.Reads{ReadsPreferWritable: group.PreferWritable, ReadsReadOnly: group.ReadOnly, ReadsPreferReadOnly: group.PreferReadOnly, ReadsNearest: group.Nearest}
	c := &call{news: make(chan struct{}, 1), failures: map[*group.Server]error{}}
	c.Call = group.Call{
		Reads: reads[a.reads], Stale: a.staleness > 0, StalenessMs: uint32(a.staleness / time.Millisecond), After: a.after,
		Database: f.cfg.Database, Draw: [2]float64{rand.Float64(), rand.Float64()},
	}
	return c
}

// give tells the call what the rules decided for it, and ends what it does with the server it had. Nothing follows the end
// of the pool, which overtakes a decision that is being carried out.
func (c *call) give(d group.Decision) {
	c.mu.Lock()
	if c.last.End == group.Closed {
		c.mu.Unlock()
		return
	}
	c.last = d
	c.n++
	move := c.move
	c.mu.Unlock()
	if move != nil {
		move(errMoved)
	}
	notify(c.news)
}

// next waits for a decision after the one numbered seen.
func (c *call) next(ctx context.Context, seen int) (group.Decision, int, error) {
	for {
		c.mu.Lock()
		last, n := c.last, c.n
		c.mu.Unlock()
		if n > seen {
			return last, n, nil
		}
		select {
		case <-c.news:
		case <-ctx.Done():
			return group.Decision{}, seen, notSent(ctx)
		}
	}
}

// errOtherPosition refuses an After of another server group or database, and any on a server without a group.
var errOtherPosition = errors.New("mnemic: the position to read after is not one of this server group and database")

// begin has the decision numbered n followed until the next one, which cancels the context it returns.
func (c *call) begin(ctx context.Context, n int) (context.Context, context.CancelCauseFunc) {
	ctx, cancel := context.WithCancelCause(ctx)
	c.mu.Lock()
	c.move = cancel
	moved := c.n != n
	c.mu.Unlock()
	if moved {
		cancel(errMoved)
	}
	return ctx, cancel
}

// lease leases a connection to a server that fits the call, waiting for one as long as the rules let it.
func (f *fleet) lease(ctx context.Context, c *call) (*Lease, error) {
	started := time.Now()
	f.mu.Lock()
	if f.closed {
		f.mu.Unlock()
		return nil, ErrPoolClosed
	}
	if ctx.Err() != nil {
		f.mu.Unlock()
		return nil, notSent(ctx)
	}
	f.calls[&c.Call] = c
	f.mu.Unlock()
	f.tell(func(now time.Duration) { f.rules.Choose(now, &c.Call) })
	defer func() {
		f.mu.Lock()
		delete(f.calls, &c.Call)
		f.mu.Unlock()
		f.tell(func(time.Duration) { f.rules.Left(&c.Call) })
	}()
	for seen := 0; ; {
		given, n, err := c.next(ctx, seen)
		if err != nil {
			return nil, err
		}
		seen = n
		if given.End == group.Opening && c.full != nil {
			// The time to choose a server ended in the queue of a full pool, so no server failed the call.
			return nil, c.full.exhausted(started)
		}
		c.full = nil
		if given.End != group.None {
			return nil, f.refusal(given, c, time.Since(started))
		}
		if given.Server == nil {
			continue
		}
		l, err := f.follow(ctx, c, given, n)
		if err != nil {
			return nil, err
		}
		if l != nil {
			if f.telemetry != nil {
				f.telemetry.Waited(time.Since(started))
			}
			return l, nil
		}
	}
}

// follow gets a connection to the server a call was given, or neither a lease nor an error when the call is told
// something else.
func (f *fleet) follow(ctx context.Context, c *call, given group.Decision, n int) (*Lease, error) {
	pool := f.poolOf(given.Server)
	if pool == nil {
		return nil, nil
	}
	during, done := c.begin(ctx, n)
	defer done(nil)
	conn, err := pool.take(during, given.Address, given.Through)
	switch {
	case err == nil:
	case ctx.Err() != nil:
		return nil, err
	case errors.Is(err, errMoved), errors.Is(err, errElsewhere), during.Err() != nil:
		if errors.Is(err, errQueued) {
			c.full = pool
		}
		return nil, nil
	case errors.Is(err, ErrPoolClosed), errors.As(err, new(*PoolExhaustedError)):
		return nil, err
	default:
		c.failures[given.Server] = err
		cause := openingCause(err, given.Through)
		f.tell(func(now time.Duration) {
			if cause != group.ConnectRefused && cause != group.ConnectBusy {
				f.failedWithLocked(given.Server, err)
			}
			f.rules.Failed(now, group.Link{Server: given.Server, Address: given.Address, Through: given.Through}, cause, &c.Call)
		})
		return nil, nil
	}
	l := &Lease{f: f, p: pool, c: conn, asks: asked{reads: ReadsWritable}}
	f.tell(func(time.Duration) {
		server, _, through := c.Given()
		if server != given.Server || through != given.Through {
			return
		}
		f.rules.Left(&c.Call)
		conn.link.leased = true
		l.held = true
	})
	if !l.held {
		pool.putBack(handed{c: conn})
		return nil, nil
	}
	l.follows = f.follows.Load()
	conn.followed.Store(l.follows)
	if l.follows {
		conn.lookAfter(f.times.Heartbeat, f.times.pong)
	}
	conn.lease(l)
	return l, nil
}

// onlyReads reports whether a server's own report says that it takes no writes.
func (f *fleet) onlyReads(server *group.Server) bool {
	f.mu.Lock()
	defer f.mu.Unlock()
	report := server.Report()
	return report != nil && report.Flags&protocol.GroupTakesWrites == 0
}

// refusesUser reports whether a server's error refuses the user, whom one that only reads may not know yet.
func refusesUser(err error) bool {
	server := answered(err)
	return server != nil && (server.Code == "AUTHENTICATION_FAILED" || server.Code == "INSUFFICIENT_PRIVILEGE")
}

// refusal is the error a call ends with that got no connection.
func (f *fleet) refusal(end group.Decision, c *call, waited time.Duration) error {
	code := ""
	switch end.End {
	case group.Closed:
		return ErrPoolClosed
	case group.After:
		return refused(errOtherPosition)
	case group.NoWritableServer:
		code = NoWritableServer
	case group.NoReadableServer:
		code = NoReadableServer
	case group.NoServerAnswered:
		code = NoServerAnswered
	case group.NotOneGroup:
		code = ServersNotOneGroup
	default:
		// A failure to open a connection to the server the rules name: the call's own, or the last one anybody met.
		own := c.failures[end.Server]
		if own != nil && openingCause(own, false) == end.End {
			return own
		}
		f.mu.Lock()
		failure := f.failures[end.Server]
		f.mu.Unlock()
		switch {
		case failure != nil:
			return failure
		case own != nil:
			return own
		}
		return &ConnectionError{Message: fmt.Sprintf("no connection to %s opened within the time to choose a server", end.Server.Address()),
			Outcome: OutcomeNotSent, Err: ErrTimeout}
	}
	return &NoServerError{Code: code, Waited: waited, NothingSent: true, Servers: f.view()}
}

// attemptOf is what the failure err of a statement, the request r, says of the attempt it ended; r is nil when the
// client handed none to the connection.
func attemptOf(r *request, err error) group.Attempt {
	fails := group.Attempt{End: group.Answered, Class: ClassUser}
	switch {
	case err == nil:
		return fails
	case r == nil:
		if endedSession(err) {
			return group.Attempt{End: group.NotWritten}
		}
		return fails
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	a := group.Attempt{End: group.Lost, Rows: r.rowsSeen > 0 && !r.discard}
	switch {
	case r.serverErr != nil:
		a.End, a.Class = group.Answered, r.serverErr.Class
		switch {
		case r.serverErr.OutcomeUnknown:
			a.Outcome = group.InDoubt
		case r.saysOutcome:
			a.Outcome = group.NothingWritten
		}
	case r.end != nil || r.ok != nil:
		// The rows of a query its caller cancelled.
		return fails
	case !r.written:
		a.End = group.NotWritten
	case endNotice(r.failure) != nil:
		a.End = group.NotRun
	}
	return a
}

// work is what a pool runs for one call of the application, each attempt on a server it chooses anew
// (server-groups.md#what-is-sent-again).
type work struct {
	p     *Pool
	kind  group.Work
	asks  asked
	op    func(*Config) Operation
	retry RetryPolicy
	// until, unless it is zero, bounds the attempts by a time instead of by their number.
	until time.Time
	// settle, of a transaction function, finds out what became of the transaction whose COMMIT ended an attempt.
	settle func(err error) (group.Next, error)
}

func (p *Pool) newWork(kind group.Work, asks asked, op func(*Config) Operation) *work {
	times := p.f.times
	return &work{p: p, kind: kind, asks: asks, op: op, retry: RetryPolicy{MaxAttempts: times.Attempts, InitialDelay: times.PauseFirst, MaxDelay: times.PauseMost}}
}

// statement is the work of one statement and the statement itself. A query is a declared read when the reads in force
// let it go elsewhere than to the server that takes writes, any other statement only when its own options do.
func (p *Pool) statement(ctx context.Context, mql string, args []any, query bool) (*work, protocol.ExecuteMql, error) {
	req, options, err := compile(mql, args)
	var asks asked
	if err == nil {
		asks, err = p.cfg.asks(options)
	}
	if err != nil {
		return nil, req, p.cfg.refuse(ctx, statement(mql)(&p.cfg.Config), err)
	}
	if !query && options.Reads == ReadsDefault {
		asks.reads = ReadsWritable
	}
	kind := group.Statement
	if asks.reads != ReadsWritable {
		kind = group.DeclaredRead
	}
	return p.newWork(kind, asks, statement(mql)), req, nil
}

// run runs attempts until one succeeds or its failure may not be cured by another. An attempt gives its lease back
// unless it succeeded, and says how it ended.
func (w *work) run(ctx context.Context, attempt func(*Lease, *group.Call) (group.Attempt, error)) error {
	f := w.p.f
	c := f.newCall(w.asks)
	written := false
	// unwritten counts the attempts in a row of which nothing was written.
	unwritten := 0
	var refusal error
	for number := 1; ; {
		l, err := f.lease(ctx, c)
		if err != nil {
			var none *NoServerError
			if errors.As(err, &none) {
				none.NothingSent = !written
				if refusal != nil {
					err = refusal
				}
			}
			w.p.cfg.failedOperation(ctx, w.op(&w.p.cfg.Config), err)
			return err
		}
		server, follows := l.p.server, l.follows
		tried, err := attempt(l, &c.Call)
		if err == nil {
			return nil
		}
		if !follows {
			return err
		}
		written = written || tried.End != group.NotWritten
		tried.RefusedUser = w.kind == group.DeclaredRead && !c.OnWritable && tried.End == group.Answered && refusesUser(err) && f.onlyReads(server)
		next := w.kind.After(tried)
		if next == group.Settle {
			next, err = w.settle(err)
		}
		switch {
		case next == group.Return:
			return nil
		case next == group.Fail || next == group.Unknown || ctx.Err() != nil:
			return err
		}
		if next == group.OnWritable {
			refusal = err
		}
		failedOn := server
		if tried.End == group.Answered && group.KeepsServer(tried.Class) {
			failedOn = nil
		}
		before := c
		c = f.elsewhere(w.asks, before, failedOn, next == group.OnWritable)
		switch next {
		case group.Uncounted:
			c.GoesOnFrom, before.GoesOnFrom = &before.Call, nil
			// The connection it was given had ended. When the next one has too, the server may end each as it begins.
			if unwritten++; unwritten > 1 && w.retry.backoff(ctx, unwritten-1, f.ending.Done()) != nil {
				return err
			}
		case group.Again, group.OnWritable:
			if w.isLast(number) {
				return err
			}
			if next == group.Again && w.pause(ctx, c, number) != nil {
				return err
			}
			number++
			unwritten = 0
		}
	}
}

// isLast reports whether nothing follows the attempt numbered number.
func (w *work) isLast(number int) bool {
	if !w.until.IsZero() {
		return !time.Now().Before(w.until)
	}
	return number >= w.retry.MaxAttempts
}

// elsewhere is the call of the attempt after one that failed on a server, nil when that says nothing about it.
func (f *fleet) elsewhere(asks asked, before *call, failedOn *group.Server, onWritable bool) *call {
	c := f.newCall(asks)
	c.FailedOn = slices.Clone(before.FailedOn)
	if failedOn != nil && !slices.Contains(c.FailedOn, failedOn) {
		c.FailedOn = append(c.FailedOn, failedOn)
	}
	c.OnWritable = onWritable || before.OnWritable
	return c
}

// pause waits before the attempt after the one numbered number, which none does after the first when another server
// that fits is known, nor once the pool closes.
func (w *work) pause(ctx context.Context, next *call, number int) error {
	atOnce := false
	w.p.f.tell(func(now time.Duration) { atOnce = w.p.f.rules.GoesOnAtOnce(now, &next.Call, number) })
	if atOnce {
		return nil
	}
	return w.retry.backoff(ctx, number, w.p.f.ending.Done())
}

// runTx is RunTx, whose isolation is one there is.
func (p *Pool) runTx(ctx context.Context, opts TxOptions, body func(tx *Tx) error) error {
	begin := func(cfg *Config) Operation { return cfg.beginOperation(opts.Isolation) }
	w := p.newWork(group.Transaction, asked{reads: ReadsWritable}, begin)
	w.retry = opts.Retry.resolved()
	if p.cfg.times != nil && opts.Retry == (RetryPolicy{}) {
		w.retry = p.newWork(group.Transaction, asked{}, begin).retry
	}
	var began moment
	var failed *attemptFailure
	w.settle = func(err error) (group.Next, error) { return p.settle(ctx, failed, began, err) }
	return w.run(ctx, func(l *Lease, _ *group.Call) (group.Attempt, error) {
		if !l.follows {
			// One server: its own rules, which keep the lease between attempts.
			open := func() (*Conn, func(), error) {
				if first := l; first != nil {
					l = nil
					return first.c, first.Release, nil
				}
				again, err := p.Acquire(ctx)
				if err != nil {
					return nil, nil, err
				}
				return again.c, again.Release, nil
			}
			return group.Attempt{End: group.Answered, Class: ClassUser}, runTx(ctx, &p.cfg.Config, opts, true, open, body, nil)
		}
		defer l.Release()
		began = p.f.moment()
		if failed = attempt(ctx, l.c, nil, opts.Isolation, body, true); failed == nil {
			return group.Attempt{}, nil
		}
		tried := failed.tried
		if failed.final {
			tried = group.Attempt{End: group.Answered, Class: ClassUser}
		}
		if failed.inDoubt() && w.kind.After(tried) != group.Settle {
			p.f.writeLost()
		}
		return tried, failed.err
	})
}

// writeLost says that a write's position is not known.
func (f *fleet) writeLost() {
	f.tell(func(now time.Duration) { f.rules.WriteLost(now, f.cfg.Database) })
}

// settle finds out what became of the transaction whose COMMIT ended an attempt in doubt, with err
// (server-groups.md#a-lost-commit). It asks the server that takes writes until that says so, or the settling time or ctx
// ends, and returns what follows with the error the function then fails with.
func (p *Pool) settle(ctx context.Context, failed *attemptFailure, began moment, err error) (group.Next, error) {
	next, position, asking := p.settled(ctx, failed.tx, failed.hasID, began)
	switch next {
	case group.Return:
		if position == nil {
			p.f.writeLost()
			break
		}
		p.f.tell(func(now time.Duration) { p.f.rules.Positioned(now, p.cfg.Database, *position, false, asking) })
	case group.Again:
		return next, notCommitted(err)
	default:
		p.f.writeLost()
		err = p.inDoubt(ctx, failed.tx, err)
	}
	return next, err
}

// notCommitted is the failure of a COMMIT that ended in doubt, once a server said that nothing was committed.
func notCommitted(err error) error {
	var unknown *TxOutcomeUnknownError
	if errors.As(err, &unknown) {
		if unknown.Cause == nil {
			server := *unknown.Server
			server.OutcomeUnknown, server.TxID = false, UUID{}
			return &server
		}
		err = unknown.Cause
	}
	var connection *ConnectionError
	if errors.As(err, &connection) {
		known := *connection
		known.Outcome = 0
		err = &known
	}
	return &ConnectionError{Message: "the connection ended before the COMMIT was answered, and the server says that the transaction did not commit", Err: err}
}

// inDoubt is the unknown outcome of tx's COMMIT, which ended with err and could not be settled before ctx, the pool or
// the settling time ended.
func (p *Pool) inDoubt(ctx context.Context, tx UUID, err error) error {
	var unknown *TxOutcomeUnknownError
	switch server := answered(err); {
	case errors.As(err, &unknown):
	case server != nil:
		err = answeredUnknown(server, tx)
	default:
		err = unanswered(tx, "the COMMIT", err)
	}
	if !errors.As(err, &unknown) {
		return err
	}
	given := *unknown
	if ctx.Err() != nil && !errors.Is(given.Cause, context.Cause(ctx)) {
		given.Cause = errors.Join(given.Cause, &CanceledError{Cause: context.Cause(ctx), Outcome: OutcomeUnknown})
	}
	if p.f.ending.Err() != nil {
		given.Cause = errors.Join(given.Cause, ErrPoolClosed)
	}
	return &given
}

// ask asks on a lease what became of a transaction, and gives the lease back. The question changes nothing, so a pool
// that closes waits for no answer to it.
func (p *Pool) ask(ctx context.Context, l *Lease, tx UUID, age, wait time.Duration) (transactionAnswer, group.Attempt, error) {
	defer l.Release()
	defer context.AfterFunc(p.f.ending, func() { _ = l.c.closeWith(ErrPoolClosed) })()
	return l.c.askOutcome(ctx, tx, age, wait, l)
}

func (p *Pool) settled(ctx context.Context, tx UUID, hasID bool, began moment) (next group.Next, position *int64, asking time.Duration) {
	if !hasID {
		return group.Unknown, nil, 0
	}
	settling, cancel := context.WithTimeout(ctx, p.f.times.settle)
	defer cancel()
	ends, _ := settling.Deadline()
	retry := p.newWork(group.Transaction, asked{}, nil).retry
	for number := 1; ; number++ {
		wait := min(mostWait, time.Until(ends))
		l, err := p.f.lease(settling, p.f.newCall(asked{reads: ReadsWritable}))
		next = group.Ask
		switch {
		case errors.Is(err, ErrPoolClosed):
			return group.Unknown, nil, 0
		case err == nil:
			age := max(1, p.f.moment().since(began))
			if age > mostAge || !p.f.answersOutcomes(l) {
				l.Release()
				return group.Unknown, nil, 0
			}
			var answer transactionAnswer
			var tried group.Attempt
			asking = p.f.now()
			answer, tried, err = p.ask(settling, l, tx, age, max(0, min(wait, time.Until(ends))))
			if err == nil {
				next, position = group.SettledBy(answer.outcome), answer.position
			} else {
				next = group.SettledWithout(tried.End != group.Answered, tried.Class)
			}
		}
		if next != group.Ask {
			return next, position, asking
		}
		if settling.Err() != nil || retry.backoff(settling, number, p.f.ending.Done()) != nil {
			return group.Unknown, nil, 0
		}
	}
}

// answersOutcomes reports whether the server a lease leads to answers what became of a transaction.
func (f *fleet) answersOutcomes(l *Lease) bool {
	f.mu.Lock()
	defer f.mu.Unlock()
	return l.c.link.at.Through || l.p.server.AnswersOutcomes()
}

const (
	// mostAge is the oldest a transaction may be whose outcome is asked, and mostWait how long the server waits at most
	// for one that still runs.
	mostAge  = 24 * time.Hour
	mostWait = 5 * time.Second
)

// TxOutcome is what became of a transaction.
type TxOutcome string

// What a server says of a transaction. TxOutcomeUnknown is its answer when it cannot tell, whose Reason says why.
const (
	TxCommitted      TxOutcome = "committed"
	TxNotCommitted   TxOutcome = "not-committed"
	TxRunning        TxOutcome = "running"
	TxOutcomeUnknown TxOutcome = "unknown"
)

// TransactionOutcome is a server's answer to what became of a transaction
// (transactions.md#ask-what-became-of-a-transaction).
type TransactionOutcome struct {
	Outcome TxOutcome
	// Position is that of a committed transaction, for the After of a RequestOptions, or empty when the server did not
	// tell it.
	Position string
	// Reason says why the outcome is unknown, a stable code, or is empty.
	Reason string
}

// TransactionOutcome asks the server that takes writes what became of a transaction, by the id a *TxOutcomeUnknownError
// carries. age is how long ago the application began it, at most a day, and never too short: the server takes a
// transaction it forgot for one that never reached it when age says it is younger than it is. With 0, it answers unknown
// for a transaction it has no trace of. A server without a server group refuses with FEATURE_NOT_SUPPORTED.
//
// Where the pool follows a server group, a question whose answer was lost, or that a server refused for a moment, is asked
// again within SettleTimeout. When nobody answers it, or the pool closes meanwhile, it fails with a *TxOutcomeUnknownError
// that names id.
func (p *Pool) TransactionOutcome(ctx context.Context, id UUID, age time.Duration) (TransactionOutcome, error) {
	op := statement(outcomeQuestion)
	if age < 0 || age > mostAge {
		return TransactionOutcome{}, p.cfg.refuse(ctx, op(&p.cfg.Config), errors.New("mnemic: the age of a transaction is 0 to 24 hours"))
	}
	var answer transactionAnswer
	// The question writes nothing, so it is sent again as a read is, and as often as that of a lost COMMIT.
	w := p.newWork(group.DeclaredRead, asked{reads: ReadsWritable}, op)
	w.until = time.Now().Add(p.f.times.settle)
	began := p.f.moment()
	// open is set while the last answer said nothing about the transaction.
	open := false
	err := w.run(ctx, func(l *Lease, _ *group.Call) (tried group.Attempt, err error) {
		aged := age
		if age > 0 {
			aged = age + p.f.moment().since(began)
		}
		if aged > mostAge {
			// No age makes the server answer unknown where a shorter one than the true one could make it wrong.
			aged = 0
		}
		answer, tried, err = p.ask(ctx, l, id, aged, 0)
		open = err != nil && group.SettledWithout(tried.End != group.Answered, tried.Class) == group.Ask
		return tried, err
	})
	switch {
	case err == nil:
	case open || errors.Is(err, ErrPoolClosed):
		return TransactionOutcome{}, &TxOutcomeUnknownError{TxID: id, Cause: err, Server: &Error{
			Class: ClassCancellation, Code: commitOutcomeUnknown, OutcomeUnknown: true, TxID: id,
			Message: "No server said what became of the transaction, so it may have committed.",
		}}
	default:
		return TransactionOutcome{}, err
	}
	outcome := TransactionOutcome{Outcome: TxOutcome(answer.outcome), Reason: answer.reason}
	if answer.position != nil {
		outcome.Position = p.f.positionText(*answer.position)
	}
	return outcome, nil
}

// positionText is a position of the pool's group and database as text, or empty while no group is known.
func (f *fleet) positionText(value int64) string {
	f.mu.Lock()
	id, known := f.rules.Group()
	f.mu.Unlock()
	if !known {
		return ""
	}
	return group.Position{Group: id, Value: value, Database: f.cfg.Database}.String()
}

// Position is the highest position any answer told this pool, as text, or empty before the first and on a server
// without a server group. Another process that gives it as the After of a RequestOptions reads what this pool wrote.
func (p *Pool) Position() string {
	p.f.mu.Lock()
	value, known := p.f.rules.Highest(p.cfg.Database)
	p.f.mu.Unlock()
	if !known {
		return ""
	}
	return p.f.positionText(value)
}

const outcomeQuestion = "SHOW TRANSACTION OUTCOME"

// transactionAnswer is the row a server answers the question with.
type transactionAnswer struct {
	outcome  string
	position *int64
	reason   string
}

// askOutcome asks what became of a transaction that began age ago, 0 when that is not known.
func (c *Conn) askOutcome(ctx context.Context, tx UUID, age, wait time.Duration, via *Lease) (transactionAnswer, group.Attempt, error) {
	var options []string
	if age > 0 {
		options = append(options, fmt.Sprintf("AGE '%dms'", (age+time.Millisecond-1)/time.Millisecond))
	}
	if wait > 0 {
		options = append(options, fmt.Sprintf("WAIT '%dms'", wait/time.Millisecond))
	}
	text := outcomeQuestion + " '" + tx.String() + "'"
	if options != nil {
		text += " OPTION(" + strings.Join(options, ", ") + ")"
	}
	rows, r, err := c.queryCompiled(ctx, protocol.ExecuteMql{MQL: text}, submitOptions{traced: true, question: true, via: via, firstRow: true})
	if err != nil {
		return transactionAnswer{}, attemptOf(r, err), err
	}
	var answer transactionAnswer
	for rows.Next() {
		row := rows.Values()
		if len(row) != 3 {
			break
		}
		answer.outcome, _ = row[0].(string)
		if position, told := row[1].(int64); told {
			answer.position = &position
		}
		answer.reason, _ = row[2].(string)
	}
	if err := rows.Err(); err != nil {
		tried := attemptOf(r, err)
		// Its one row says nothing before its end arrived.
		tried.Rows = false
		return transactionAnswer{}, tried, err
	}
	return answer, group.Attempt{}, nil
}
