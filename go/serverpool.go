// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"sync"
	"time"

	"mnemic.io/go/internal/group"
)

// mostOpenings is how many connections are being opened to one server of a group at once, so that a takeover does not
// bring every client to one server's sign-in in the same moment (server-groups.md#pools-and-watches).
const mostOpenings = 2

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

// waiter is an acquire that waits, through when it needs a connection that carries work on to another server.
type waiter struct {
	ch      chan handed
	through bool
}

// serverPool holds a pool's connections to one server, leased and idle, up to MaxConnections. Acquires that find every
// connection leased wait in arrival order. Its lock is taken before the fleet's, never after.
type serverPool struct {
	f      *fleet
	server *group.Server

	mu        sync.Mutex
	idle      []idleConn
	leased    map[*Conn]time.Time
	opening   int
	returning int
	waiters   []*waiter
	// over is why the pool gives out nothing more: it was closed, or the client forgot its server. Connections in use
	// are closed as they are given back, and drained closes with the last.
	over    error
	drained chan struct{}
}

func (p *serverPool) size() int {
	return len(p.idle) + len(p.leased) + p.opening + p.returning
}

// changed tells the rules how many connections are in use. The caller holds p.mu, so the numbers arrive in order.
func (p *serverPool) changed() {
	p.f.inUse(p.server, len(p.leased)+p.opening)
	if p.drained != nil && len(p.leased)+p.opening+p.returning == 0 {
		close(p.drained)
		p.drained = nil
	}
}

// take gives a connection to the server: an idle one, probed unless the server spoke recently, or a new one to the
// address at while there is room; otherwise it waits, in arrival order, up to AcquireTimeout and then fails with a
// *PoolExhaustedError. It ends with ctx.
func (p *serverPool) take(ctx context.Context, at group.Address, through bool) (*Conn, error) {
	started := time.Now()
	for first := true; ; first = false {
		c, fresh, err := p.reserve(ctx, at, through, started, first)
		if err != nil || fresh || p.healthy(ctx, c) {
			return c, err
		}
		if ctx.Err() != nil {
			// The caller gave up during the probe, which says nothing against the connection: it goes back idle.
			p.putBack(handed{c: c})
			return nil, notSent(ctx)
		}
		p.mu.Lock()
		delete(p.leased, c)
		p.f.discard(c)
		p.serveLocked()
		p.changed()
		p.mu.Unlock()
	}
}

// notSent is the error of a call that ctx ended before anything of it was sent.
func notSent(ctx context.Context) error {
	return &CanceledError{Cause: context.Cause(ctx), Outcome: OutcomeNotSent}
}

// roomLocked reports whether a new connection may be opened now.
func (p *serverPool) roomLocked() bool {
	return p.size() < p.f.cfg.MaxConnections && (p.opening < mostOpenings || !p.f.follows.Load())
}

// findLocked reserves an idle connection of the kind, or room for a new one.
func (p *serverPool) findLocked(through bool) (h handed, found bool) {
	for i := len(p.idle) - 1; i >= 0; i-- {
		if c := p.idle[i].c; c.link.at.Through == through {
			p.idle = slices.Delete(p.idle, i, i+1)
			p.leased[c] = time.Now()
			return handed{c: c}, true
		}
	}
	if len(p.idle) > 0 && p.size() >= p.f.cfg.MaxConnections {
		// Idle ones of the other kind take no room from those that are needed.
		p.f.discard(p.idle[0].c)
		p.idle = slices.Delete(p.idle, 0, 1)
	}
	if p.roomLocked() {
		// Reserved now, so the next waiter cannot be counted into the same room.
		p.opening++
		return handed{room: true}, true
	}
	return handed{}, false
}

// reserve reserves a connection, reported fresh when it was opened for this: an idle one, a new one, or a place in the
// queue. Acquires queued earlier come first: a new one takes no idle connection, and opens none, ahead of them.
func (p *serverPool) reserve(ctx context.Context, at group.Address, through bool, started time.Time, first bool) (*Conn, bool, error) {
	p.mu.Lock()
	if err := p.over; err != nil {
		p.mu.Unlock()
		return nil, false, err
	}
	if ctx.Err() != nil {
		p.mu.Unlock()
		return nil, false, notSent(ctx)
	}
	if len(p.waiters) == 0 || !first {
		if h, found := p.findLocked(through); found {
			p.changed()
			p.mu.Unlock()
			return p.use(ctx, h, at, through)
		}
	}
	wait := p.f.cfg.AcquireTimeout
	if wait < 0 && p.size() >= p.f.cfg.MaxConnections {
		p.mu.Unlock()
		return nil, false, p.exhausted(started)
	}
	w := &waiter{ch: make(chan handed, 1), through: through}
	p.waiters = append(p.waiters, w)
	p.mu.Unlock()
	timer := time.NewTimer(max(0, wait-time.Since(started)))
	defer timer.Stop()
	for {
		select {
		case h := <-w.ch:
			return p.use(ctx, h, at, through)
		case <-timer.C:
			if withdrawn, full := p.withdraw(w, false); !withdrawn {
				return p.use(ctx, <-w.ch, at, through)
			} else if full {
				return nil, false, p.exhausted(started)
			}
			// There is room, and only the openings under way are in front of it: the time to choose a server bounds those.
			timer.Reset(max(wait, time.Second))
		case <-ctx.Done():
			switch withdrawn, full := p.withdraw(w, true); {
			case !withdrawn:
				p.putBack(<-w.ch)
			case full && errors.Is(context.Cause(ctx), errMoved):
				return nil, false, errQueued
			}
			return nil, false, notSent(ctx)
		}
	}
}

// use takes what an acquire was handed.
func (p *serverPool) use(ctx context.Context, h handed, at group.Address, through bool) (*Conn, bool, error) {
	if h.err != nil {
		return nil, false, h.err
	}
	if h.room {
		c, err := p.open(ctx, at, through)
		return c, true, err
	}
	return h.c, false, nil
}

// errQueued is a wait in the queue of a full pool that ended because the call was told something else.
var errQueued = fmt.Errorf("%w, from the queue of a full pool", errMoved)

func (p *serverPool) exhausted(started time.Time) error {
	if p.f.telemetry != nil {
		p.f.telemetry.TimedOut()
	}
	cfg := p.f.cfg
	address := cfg.Address()
	if p.f.follows.Load() {
		p.f.mu.Lock()
		address = p.server.Address().String()
		p.f.mu.Unlock()
	}
	return &PoolExhaustedError{Address: address, Database: cfg.Database, MaxConnections: cfg.MaxConnections, Waited: time.Since(started)}
}

// withdraw removes a waiter that gave up, reporting false when it was already served. One whose time ended stays unless
// the pool is full, which it reports too; always removes it.
func (p *serverPool) withdraw(w *waiter, always bool) (withdrawn, full bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	i := slices.Index(p.waiters, w)
	if i < 0 {
		return false, false
	}
	full = p.size() >= p.f.cfg.MaxConnections
	if full || always {
		p.waiters = slices.Delete(p.waiters, i, i+1)
	}
	return true, full
}

// putBack returns what an acquire was handed and does not use.
func (p *serverPool) putBack(h handed) {
	p.mu.Lock()
	defer p.mu.Unlock()
	switch {
	case h.room:
		p.opening--
	case h.c != nil:
		delete(p.leased, h.c)
		p.keepLocked(h.c)
	}
	p.serveLocked()
	p.changed()
}

// keepLocked makes a connection idle, or closes it when the pool has no more use for it.
func (p *serverPool) keepLocked(c *Conn) {
	if p.over != nil || p.size() >= p.f.cfg.MaxConnections || !c.reusable() {
		p.f.discard(c)
		return
	}
	p.idle = append(p.idle, idleConn{c: c, since: time.Now()})
}

// adopt takes a connection that was opened for another server and answered by this one.
func (p *serverPool) adopt(c *Conn) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.keepLocked(c)
	p.serveLocked()
	p.changed()
}

// errElsewhere is an opening whose connection leads to another server than the one it was opened for, or is of no use.
var errElsewhere = errors.New("mnemic: another server answered")

// open opens one connection in room the pool reserved for it.
func (p *serverPool) open(ctx context.Context, at group.Address, through bool) (*Conn, error) {
	started := time.Now()
	c, err := p.f.open(ctx, p.server, at, through)
	if err == nil {
		if p.f.telemetry != nil {
			p.f.telemetry.Created(time.Since(started))
		}
		p.f.mu.Lock()
		server := c.link.server
		p.f.mu.Unlock()
		if server != p.server {
			err = errElsewhere
			if elsewhere := p.f.poolOf(server); elsewhere != nil {
				elsewhere.adopt(c)
			} else {
				p.f.discard(c)
			}
		}
	}
	p.mu.Lock()
	p.opening--
	if err == nil && p.over != nil {
		p.f.discard(c)
		err = p.over
	}
	if err == nil {
		p.leased[c] = time.Now()
	} else {
		c = nil
		p.serveLocked()
	}
	p.changed()
	p.mu.Unlock()
	return c, err
}

// healthy reports whether an idle connection may be leased: it is reusable, and it answers a Ping unless the server
// spoke within the bypass window, since that frame already proves the connection alive.
func (p *serverPool) healthy(ctx context.Context, c *Conn) bool {
	if !c.reusable() {
		return false
	}
	cfg := p.f.cfg
	if cfg.DisableHealthCheck || (cfg.HealthCheckBypass > 0 && c.quietFor() < cfg.HealthCheckBypass) {
		return true
	}
	probe, cancel := context.WithTimeout(ctx, cfg.HealthCheckTimeout)
	defer cancel()
	return c.Ping(probe) == nil
}

// serveLocked hands idle connections, or room for new ones, to the acquires waiting, in the order they came.
func (p *serverPool) serveLocked() {
	for len(p.waiters) > 0 && p.over == nil {
		h, found := p.findLocked(p.waiters[0].through)
		if !found {
			return
		}
		w := p.waiters[0]
		p.waiters = p.waiters[1:]
		w.ch <- h
	}
}

// release takes a leased connection back: reset when its session holds state, closed when it cannot serve again or
// a request on it still awaits its answer.
func (p *serverPool) release(c *Conn) {
	p.mu.Lock()
	since, ok := p.leased[c]
	if !ok {
		p.mu.Unlock()
		return
	}
	delete(p.leased, c)
	p.returning++
	over := p.over != nil
	p.changed()
	p.mu.Unlock()
	if p.f.telemetry != nil {
		p.f.telemetry.Used(time.Since(since))
	}
	keep := !over && c.reusable() && !c.busy()
	if keep && c.holdsSessionState() {
		ctx, cancel := context.WithTimeout(context.Background(), p.f.cfg.ResetTimeout)
		keep = c.Reset(ctx) == nil && c.reusable()
		cancel()
	}
	c.followed.Store(false)
	p.f.mu.Lock()
	c.link.leased = false
	if c.link.at.Through && p.f.rules.Writable() != nil {
		// What it carried on goes there itself again.
		keep = false
	}
	p.f.mu.Unlock()
	p.mu.Lock()
	defer p.mu.Unlock()
	p.returning--
	if keep {
		p.keepLocked(c)
	} else {
		p.f.discard(c)
	}
	p.serveLocked()
	p.changed()
}

// letGo gives a leased connection away: the pool has nothing to do with it any more.
func (p *serverPool) letGo(c *Conn) {
	p.mu.Lock()
	defer p.mu.Unlock()
	delete(p.leased, c)
	p.changed()
}

// evict closes idle connections past the idle timeout, and those whose session ended while they sat idle.
func (p *serverPool) evict() {
	idleTimeout := p.f.cfg.IdleTimeout
	p.dropIdle(func(entry idleConn) bool {
		return idleTimeout > 0 && time.Since(entry.since) >= idleTimeout || !entry.c.reusable()
	})
}

func (p *serverPool) dropIdle(drop func(idleConn) bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.idle = slices.DeleteFunc(p.idle, func(entry idleConn) bool {
		dropped := drop(entry)
		if dropped {
			p.f.discard(entry.c)
		}
		return dropped
	})
	p.serveLocked()
}

// carryOut does what the rules decided for the server's connections.
func (p *serverPool) carryOut(action group.Action) {
	switch action {
	case group.Probe:
		p.mu.Lock()
		for c := range p.leased {
			notify(c.prove)
		}
		p.mu.Unlock()
	case group.ProbeShort:
		p.mu.Lock()
		for c := range p.leased {
			c.proveWithin(p.f.times.shortPong)
		}
		p.mu.Unlock()
	case group.CloseIdle:
		p.dropIdle(func(entry idleConn) bool { return !entry.c.link.at.Through })
	case group.CloseThrough:
		p.dropIdle(func(entry idleConn) bool { return entry.c.link.at.Through })
	case group.Forget:
		p.end(errMoved)
	}
}

// end stops the pool for a reason: acquires that wait fail with it and idle connections close.
func (p *serverPool) end(why error) <-chan struct{} {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.over = why
	for _, w := range p.waiters {
		w.ch <- handed{err: why}
	}
	p.waiters = nil
	for _, entry := range p.idle {
		p.f.discard(entry.c)
	}
	p.idle = nil
	drained := p.drained
	if drained == nil {
		drained = make(chan struct{})
		p.drained = drained
	}
	p.changed()
	return drained
}

// close ends the pool, and returns what closes once every connection in use was given back.
func (p *serverPool) close() <-chan struct{} {
	return p.end(ErrPoolClosed)
}

// ended reports whether the pool is over and nothing of it is in use any more.
func (p *serverPool) ended() bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.over != nil && p.size() == 0
}

// addTo adds the pool's connections to a snapshot.
func (p *serverPool) addTo(stats *PoolStats) {
	p.mu.Lock()
	defer p.mu.Unlock()
	stats.Idle += len(p.idle)
	stats.Leased += len(p.leased)
	stats.Opening += p.opening
	stats.Returning += p.returning
	stats.Pending += len(p.waiters)
}
