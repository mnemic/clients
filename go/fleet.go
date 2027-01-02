// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"math/rand/v2"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"mnemic.io/go/internal/group"
	"mnemic.io/go/protocol"
)

// groupTimes are the times a pool follows a server group by (server-groups.md#timers); a test sets shorter ones.
type groupTimes struct {
	group.Timers
	// pong is how long a Ping waits for its Pong, shortPong how long once another server took over the writes, check how
	// long a check has until its Connect is written, signIn how long it then waits for the answer, and settle how long a
	// lost COMMIT is asked about.
	pong, shortPong, check, signIn, settle time.Duration
}

func defaultGroupTimes() groupTimes {
	return groupTimes{Timers: group.DefaultTimers(), pong: 5 * time.Second, shortPong: 2 * time.Second, check: 5 * time.Second, signIn: 30 * time.Second, settle: DefaultSettleTimeout}
}

// fleet is what a pool knows of its servers and the connections it has to them: the rules of internal/group, a watch
// and a bounded pool for each server. One mutex guards the rules and is held over no I/O, no channel and no other lock.
// What the rules decide is carried out after it is released, in the order they decided it, by one goroutine at a time.
type fleet struct {
	cfg       *PoolConfig
	times     groupTimes
	telemetry PoolTelemetry
	// changed is told that the servers changed, or is nil.
	changed func()
	started time.Time
	// wall is the wall clock without a monotonic reading, which a test replaces.
	wall func() time.Time

	// follows is set while a group is known that the pool follows, and told once a server told of one.
	follows, told atomic.Bool

	mu       sync.Mutex
	rules    *group.Rules
	closed   bool
	todo     []group.Decision
	carrying bool
	timer    *time.Timer
	calls    map[*group.Call]*call
	checks   map[int]context.CancelCauseFunc
	watches  map[*group.Server]*Conn
	pools    map[*group.Server]*serverPool
	// retired are the pools of servers the client forgot whose connections in use were not given back yet.
	retired []*serverPool
	// failures are what the servers known last failed with.
	failures map[*group.Server]error
	// writable is the last server that took writes, for what is measured.
	writable *group.Server

	// ending ends the checks and Pings under way, and running is every goroutine the fleet started, the closing of
	// connections included.
	ending  context.Context
	end     context.CancelCauseFunc
	running sync.WaitGroup
}

// newFleet follows the servers of cfg, whose every setting is resolved.
func newFleet(cfg *PoolConfig, telemetry PoolTelemetry) *fleet {
	times := defaultGroupTimes()
	if cfg.times != nil {
		times = *cfg.times
	}
	if cfg.SelectTimeout > 0 {
		times.Select = cfg.SelectTimeout
	}
	if cfg.SettleTimeout > 0 {
		times.settle = cfg.SettleTimeout
	}
	addresses := make([]group.Address, 0, len(cfg.addresses()))
	for _, a := range cfg.addresses() {
		addresses = append(addresses, group.Address(a))
	}
	f := &fleet{
		cfg: cfg, times: times, telemetry: telemetry, started: time.Now(), wall: func() time.Time { return time.Now().Round(0) },
		calls: map[*group.Call]*call{}, checks: map[int]context.CancelCauseFunc{}, watches: map[*group.Server]*Conn{},
		pools: map[*group.Server]*serverPool{}, failures: map[*group.Server]error{},
		rules: group.NewRules(group.Options{
			Addresses: addresses, Direct: cfg.direct(), Group: cfg.group(), OwnWrites: !cfg.IgnoreOwnWrites,
			TrustsFingerprints: len(cfg.fingerprints()) > 0, Timers: times.Timers,
			Wait: func() float64 { return 0.5 + rand.Float64()/2 },
		}),
	}
	f.ending, f.end = context.WithCancelCause(context.Background())
	f.timer = time.AfterFunc(time.Hour, func() { f.tell(f.rules.Advance) })
	f.timer.Stop()
	return f
}

// now is the clock the rules and their timers use, which never goes back.
func (f *fleet) now() time.Duration {
	return time.Since(f.started)
}

// moment is one moment by two clocks: the one timers use, which may stand still while the machine sleeps, and the wall
// clock, which may be set back.
type moment struct {
	steady time.Duration
	wall   time.Time
}

func (f *fleet) moment() moment {
	return moment{steady: f.now(), wall: f.wall()}
}

// since is the time from an earlier moment to this one, the longer of what the two clocks say.
func (m moment) since(earlier moment) time.Duration {
	return max(m.steady-earlier.steady, m.wall.Sub(earlier.wall))
}

// tell gives the rules an event and has what they decide carried out. After close it does nothing.
func (f *fleet) tell(event func(now time.Duration)) {
	f.mu.Lock()
	if f.closed {
		f.mu.Unlock()
		return
	}
	event(f.now())
	f.todo = append(f.todo, f.rules.Take()...)
	phase := f.rules.Phase()
	_, told := f.rules.Group()
	f.follows.Store(phase == group.Following || phase == group.Split)
	f.told.Store(told)
	if next, ok := f.rules.Next(); ok {
		f.timer.Reset(max(0, next-f.now()))
	} else {
		f.timer.Stop()
	}
	if f.carrying {
		f.mu.Unlock()
		return
	}
	f.carrying = true
	for len(f.todo) > 0 && !f.closed {
		decisions := f.todo
		f.todo = nil
		f.mu.Unlock()
		for _, d := range decisions {
			f.carryOut(d)
		}
		f.mu.Lock()
	}
	f.carrying = false
	f.mu.Unlock()
}

// carryOut does one thing the rules decided, and waits for nothing.
func (f *fleet) carryOut(d group.Decision) {
	switch d.Action {
	case group.Check:
		f.check(d)
	case group.StopCheck:
		f.mu.Lock()
		stop := f.checks[d.Check]
		f.mu.Unlock()
		if stop != nil {
			stop(errNotNeeded)
		}
	case group.CloseWatch:
		f.mu.Lock()
		watch := f.watches[d.Server]
		delete(f.watches, d.Server)
		f.discardLocked(watch)
		f.mu.Unlock()
	case group.SendPing:
		f.pingWatch(d.Server, false)
	case group.Probe, group.ProbeShort, group.CloseIdle, group.CloseThrough, group.Forget:
		if d.Action == group.ProbeShort {
			f.pingWatch(d.Server, true)
		}
		f.mu.Lock()
		pool := f.pools[d.Server]
		if d.Action == group.Forget {
			delete(f.pools, d.Server)
			delete(f.failures, d.Server)
			if pool != nil {
				f.retired = append(f.retired, pool)
			}
		}
		f.mu.Unlock()
		if pool != nil {
			pool.carryOut(d.Action)
		}
		if d.Action == group.Forget {
			f.dropRetired()
		}
	case group.Give:
		f.mu.Lock()
		call := f.calls[d.Call]
		f.mu.Unlock()
		if call != nil {
			call.give(d)
		}
	case group.Changed:
		f.noteWritable()
		if f.changed != nil {
			f.changed()
		}
	}
}

// noteWritable measures that another server than the last one took over the writes.
func (f *fleet) noteWritable() {
	f.mu.Lock()
	before, now := f.writable, f.rules.Writable()
	if now != nil {
		f.writable = now
	}
	f.mu.Unlock()
	if f.telemetry != nil && before != nil && now != nil && before != now {
		f.telemetry.WritableServerChanged()
	}
}

// measureOutcome measures a call of the application that ended with err when nobody knows whether its work took effect.
func (f *fleet) measureOutcome(err error) {
	if f.telemetry != nil && errors.As(err, new(*TxOutcomeUnknownError)) {
		f.telemetry.OutcomeUnknown()
	}
}

// moved measures a call whose attempt before was at the server before, or nil, and that goes on with l.
func (f *fleet) moved(before *group.Server, l *Lease) {
	if f.telemetry != nil && before != nil && before != l.p.server {
		f.telemetry.ServerMoved()
	}
}

// dropRetired lets go of the retired pools that nothing is in use of any more. Only the goroutine that carries
// decisions out calls it, and no other changes the list.
func (f *fleet) dropRetired() {
	f.mu.Lock()
	retired := slices.Clone(f.retired)
	f.mu.Unlock()
	retired = slices.DeleteFunc(retired, (*serverPool).ended)
	f.mu.Lock()
	f.retired = retired
	f.mu.Unlock()
}

// failedWithLocked keeps what a server failed with, for the errors and the view that name it. The caller holds f.mu.
func (f *fleet) failedWithLocked(server *group.Server, err error) {
	if slices.Contains(f.rules.Servers(), server) {
		f.failures[server] = err
	}
}

// run runs work on a goroutine of its own, which close waits for, and nothing once the fleet is closed.
func (f *fleet) run(work func()) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.closed {
		return
	}
	f.running.Add(1)
	go func() {
		defer f.running.Done()
		work()
	}()
}

// discardLocked closes a connection the client has no more use for, which says nothing about its server. The caller
// holds f.mu.
func (f *fleet) discardLocked(c *Conn) {
	if c == nil {
		return
	}
	c.link.over = true
	f.running.Add(1)
	go func() {
		defer f.running.Done()
		_ = c.Close()
	}()
}

func (f *fleet) discard(c *Conn) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.discardLocked(c)
}

// Why the client itself ends something.
var (
	errNotNeeded = errors.New("mnemic: the client has no more use for the connection")
	errMoved     = errors.New("mnemic: the call goes to another server")
)

// carriedOnFeatures are what a connection that may carry work on to another server asks for: all but to be served by the server
// it reaches.
const carriedOnFeatures = protocol.FeaturesRead &^ protocol.FeatureServedHere

// configAt is how a connection to a server at an address is opened, trusting the fingerprint its group's list names.
func (f *fleet) configAt(server *group.Server, at group.Address) *Config {
	f.mu.Lock()
	fingerprint := server.Fingerprint()
	f.mu.Unlock()
	fingerprints := f.cfg.fingerprints()
	if fingerprint != nil {
		fingerprints = append(fingerprints[:len(fingerprints):len(fingerprints)], fingerprintText(*fingerprint))
	}
	return f.cfg.at(ServerAddress(at), fingerprints)
}

// open opens a connection of the pool of a server.
func (f *fleet) open(ctx context.Context, server *group.Server, at group.Address, through bool) (*Conn, error) {
	cfg := f.configAt(server, at)
	request := cfg.connectRequest()
	if through {
		request.Features = carriedOnFeatures
	}
	return open(ctx, cfg, request, &link{f: f, at: group.Link{Server: server, Address: at, Through: through}}, 0)
}

// check opens the watch of a server: a server-level connection without session parameters.
func (f *fleet) check(d group.Decision) {
	ctx, stop := context.WithCancelCause(f.ending)
	f.mu.Lock()
	f.checks[d.Check] = stop
	f.mu.Unlock()
	f.run(func() {
		defer func() {
			f.mu.Lock()
			delete(f.checks, d.Check)
			f.mu.Unlock()
			stop(nil)
		}()
		cfg := *f.configAt(d.Server, d.Address)
		cfg.ConnectAnswerTimeout, cfg.HeartbeatInterval = f.times.signIn, -1
		request := protocol.ConnectRequest{User: cfg.User, Password: cfg.password(), Features: protocol.FeaturesRead}
		l := &link{f: f, at: group.Link{Server: d.Server, Address: d.Address, Check: d.Check}}
		c, err := open(ctx, &cfg, request, l, f.times.check)
		if err != nil {
			cause := openingCause(err, false)
			if cause == group.ConnectRefused {
				cause = group.Opening
			}
			f.tell(func(now time.Duration) {
				if ctx.Err() == nil && (cause != group.ConnectBusy || d.Server.State() != group.Up) {
					f.failedWithLocked(d.Server, err)
				}
				f.rules.Failed(now, l.at, cause, nil)
			})
			return
		}
		f.mu.Lock()
		defer f.mu.Unlock()
		if !l.watch {
			f.discardLocked(c)
		}
	})
}

// openingCause is what the failure to open a connection says of its server.
func openingCause(err error, through bool) group.Cause {
	server := new(Error)
	switch {
	case through:
		return group.Opening
	case untrusted(err):
		return group.Certificate
	case endNotice(err) != nil, !errors.As(err, &server):
		return group.Opening
	case server.Class == ClassTransient, server.Class == ClassResourcePressure:
		return group.ConnectBusy
	case server.Code == "AUTHENTICATION_FAILED":
		return group.Credentials
	}
	return group.ConnectRefused
}

// pingWatch sends a Ping on a server's watch and tells the rules how long its Pong took. One that waits for its Pong already
// is not sent twice: hurry only shortens its time.
func (f *fleet) pingWatch(server *group.Server, hurry bool) {
	f.mu.Lock()
	watch := f.watches[server]
	pinged := watch != nil && watch.link.pinged
	if watch != nil {
		watch.link.pinged = true
	}
	f.mu.Unlock()
	switch {
	case watch == nil:
		return
	case pinged:
		if hurry {
			watch.proveWithin(f.times.shortPong)
		}
		return
	}
	within := f.times.pong
	if hurry {
		within = f.times.shortPong
	}
	f.run(func() {
		took, err := watch.proveAlive(within)
		f.mu.Lock()
		watch.link.pinged = false
		f.mu.Unlock()
		if late, asked := watch.hurried(); asked && err == nil {
			// It was to hurry as its Pong came.
			took, err = watch.proveAlive(late)
		}
		switch {
		case err == nil:
			f.tell(func(now time.Duration) {
				if f.watches[server] == watch {
					f.rules.Pong(now, server, took)
				}
			})
		case errors.Is(err, ErrTimeout):
			f.tell(func(now time.Duration) {
				if f.watches[server] == watch {
					f.failedWithLocked(server, err)
					watch.link.failedLocked(now, group.Ping)
					f.discardLocked(watch)
				}
			})
		}
	})
}

// inUse is told of the connections in use on a server each time their number changes.
func (f *fleet) inUse(server *group.Server, n int) {
	f.mu.Lock()
	f.rules.InUse(server, n)
	f.mu.Unlock()
}

// poolOf is the pool of a server, made when it is first used, or nil for a server the client forgot and once closed.
func (f *fleet) poolOf(server *group.Server) *serverPool {
	f.mu.Lock()
	defer f.mu.Unlock()
	pool := f.pools[server]
	if pool != nil || f.closed {
		return pool
	}
	if slices.Contains(f.rules.Servers(), server) {
		pool = &serverPool{f: f, server: server, leased: map[*Conn]time.Time{}}
		f.pools[server] = pool
	}
	return pool
}

// allPools are the pools of the servers there are now, and those of forgotten ones that are still in use.
func (f *fleet) allPools() []*serverPool {
	f.mu.Lock()
	defer f.mu.Unlock()
	pools := slices.Clone(f.retired)
	for _, pool := range f.pools {
		pools = append(pools, pool)
	}
	return pools
}

// close ends everything: each call that waits fails with ErrPoolClosed, and every watch and idle connection closes. It
// returns once the connections in use were given back and nothing the fleet started runs any more; before it waits
// for them it runs given, which gives back those the pool leased to itself.
func (f *fleet) close(given func()) {
	f.mu.Lock()
	f.rules.Close(f.now())
	f.closed = true
	f.timer.Stop()
	f.follows.Store(false)
	for _, watch := range f.watches {
		f.discardLocked(watch)
	}
	calls := f.calls
	f.watches, f.calls = nil, map[*group.Call]*call{}
	f.mu.Unlock()
	f.end(ErrPoolClosed)
	for asked, call := range calls {
		call.give(group.Decision{Action: group.Give, Call: asked, End: group.Closed})
	}
	var drained []<-chan struct{}
	for _, pool := range f.allPools() {
		drained = append(drained, pool.close())
	}
	given()
	for _, done := range drained {
		<-done
	}
	f.running.Wait()
}

// link ties a connection to the server it leads to, for the fleet whose connection it is.
type link struct {
	f *fleet
	c *Conn
	// at is how the connection was opened. The rest is guarded by f.mu: server is the one that answered, nil until then
	// and when the connection is of no use, watch is set for that server's watch, leased while the connection is in use,
	// and over once its end says nothing more.
	at     group.Link
	server *group.Server
	watch  bool
	leased bool
	over   bool
	// pinged is set while a Ping of the watch waits for its Pong.
	pinged bool
}

// connected takes the report of the connection's Connect-Ok, nil for none, before anything that came after it is read.
func (l *link) connected(report *protocol.GroupReport) {
	l.f.tell(func(now time.Duration) {
		server, watch := l.f.rules.Report(now, l.at, report)
		l.server, l.watch = server, watch
		if watch {
			// It is the server's watch from here on, before anything the report led to is done.
			l.f.watches[server] = l.c
		}
	})
}

// pushed takes a report the server pushed later.
func (l *link) pushed(report *protocol.GroupReport) {
	l.f.tell(func(now time.Duration) {
		if l.server != nil {
			at := l.at
			at.Server, at.Pushed = l.server, true
			l.f.rules.Report(now, at, report)
		}
	})
}

// failedLocked tells the rules, once, of the connection's failure. The caller holds f.mu, in an event.
func (l *link) failedLocked(now time.Duration, cause group.Cause) {
	if l.over || l.server == nil {
		return
	}
	l.over = true
	if l.watch {
		if l.f.watches[l.server] != l.c {
			return
		}
		delete(l.f.watches, l.server)
	}
	at := l.at
	at.Server = l.server
	l.f.rules.Failed(now, at, cause, nil)
}

// ended is told that the connection ended, before any of its requests is. An idle one says nothing about its server,
// and neither does a watch, since an idle limit may have ended it, unless the server ended it with a notice.
func (l *link) ended(reason error) {
	l.f.tell(func(now time.Duration) {
		switch {
		case l.watch && endNotice(reason) == nil:
			l.failedLocked(now, group.WatchEnded)
		case l.watch || l.leased:
			if l.server != nil && !l.over {
				l.f.failedWithLocked(l.server, reason)
			}
			l.failedLocked(now, group.Ended)
		}
	})
}

// givenUp takes that the caller stopped waiting for the end of an answer whose first rows it was handed, and goes on before
// that end says anything of positions.
func (l *link) givenUp(r *request) {
	if l.f.told.Load() && r.mayWrite() {
		l.f.writeLost()
	}
}

// answered takes what the answer to a statement tells of positions, before its caller sees the answer.
func (l *link) answered(r *request) {
	if r.kind != protocol.RequestExecute || !l.f.told.Load() {
		return
	}
	position, current := r.position()
	known := position != protocol.NoPosition
	lost := r.losesPosition(known)
	if known {
		text := l.f.positionText(position)
		// The request counts as finished already, so another may ask for its outcome meanwhile.
		r.mu.Lock()
		r.positionText = text
		r.mu.Unlock()
	}
	if !known && !current && !lost {
		return
	}
	l.f.tell(func(now time.Duration) {
		database := l.f.cfg.Database
		if known || current {
			l.f.rules.Positioned(now, database, position, current, r.sentAt)
		}
		if lost {
			l.f.rules.WriteLost(now, database)
		}
	})
}
