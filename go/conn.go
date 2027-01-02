// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"crypto/tls"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"math"
	"net"
	"strconv"
	"sync"
	"sync/atomic"
	"time"

	"mnemic.io/go/protocol"
)

// Conn is one connection to a Mnemic server, bound to one database as one user. It is safe for concurrent use:
// statements from several goroutines are pipelined on it and run one at a time, in the order they were sent; a
// program that wants statements to run in parallel opens more connections. A Conn sends a Ping after
// HeartbeatInterval without sending anything, so an idle connection stays open. Close it when done.
type Conn struct {
	cfg      *Config
	nc       net.Conn
	started  time.Time
	lastSend atomic.Int64
	lastRecv atomic.Int64
	// reading is since when the reader waits for the server, and notReading while it waits for the application instead.
	reading atomic.Int64
	// left is how many bytes the writer has handed to the socket, the last of them at lastSend, and queued, which mu guards,
	// how many it was given.
	left   atomic.Int64
	queued int64
	// link is the connection's tie to the pool whose it is, and asks what the queries sent on it alone ask of their data.
	link *link
	asks asked
	// origin is the configuration the application gave, which names every address; cfg names the one connected to.
	origin *Config
	// followed is set while a pool that follows a server group has the connection in use, and alive once its liveness is
	// looked after, which prove has done at once, and hurry within the time it gives, that of a Ping under way too.
	followed  atomic.Bool
	alive     atomic.Bool
	prove     chan struct{}
	hurry     chan time.Duration
	mu        sync.Mutex
	core      *protocol.Conn
	reqs      map[uint32]*request
	requested chan struct{}
	// ending is the last statement that may end what the session holds.
	ending *request
	// opened is the request that began the transaction or the migration the session holds, by the answers read, 0 for none.
	opened uint32
	subs   map[string]*Subscription
	pings  []chan error
	// holder is the lease the connection is leased to, nil while it is not leased. A request made through a lease is
	// handed to the core only while that lease holds the connection, which admitLocked decides under mu, where the
	// request is handed over, and a release revokes the lease under mu before the pool looks at the connection: a
	// request racing the release is either the releasing holder's, which the pool sees awaiting its answer, or refused
	// unsent (conventions.md#connection-pools).
	holder    *Lease
	pending   []byte
	wake      chan struct{}
	done      chan struct{}
	err       error
	closeOnce sync.Once
	wg        sync.WaitGroup
}

// Connect opens a connection to the server a URL names (see ParseConfig), with TLS for tcps://, and returns once the
// server accepted its Connect: the TCP connection within DefaultConnectTimeout, the TLS handshake within
// DefaultTLSHandshakeTimeout and the answer within DefaultConnectAnswerTimeout, and all of it within ctx. Where the
// address is one of several servers, it chooses the one that takes writes, or the one the URL's reads ask for, within
// DefaultSelectTimeout, and stays on it.
func Connect(ctx context.Context, url string) (*Conn, error) {
	cfg, err := ParseConfig(url)
	if err != nil {
		return nil, err
	}
	return ConnectConfig(ctx, cfg)
}

// ConnectConfig opens a connection as cfg describes it.
func ConnectConfig(ctx context.Context, cfg *Config) (*Conn, error) {
	if err := cfg.check(); err != nil {
		return nil, err
	}
	return connectOne(ctx, cfg.held())
}

// open opens the connection of l to the address of cfg, which is checked, with connect as its Connect. When written is
// not 0, it bounds the time until the Connect is written.
func open(ctx context.Context, cfg *Config, connect protocol.ConnectRequest, l *link, written time.Duration) (*Conn, error) {
	answered := ctx
	if written > 0 {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, written)
		defer cancel()
	}
	var tlsCfg *tls.Config
	if cfg.TLS {
		var err error
		if tlsCfg, err = cfg.tlsConfig(); err != nil {
			return nil, err
		}
	}
	dialCtx, cancelDial := context.WithTimeout(ctx, cfg.connectTimeout())
	nc, err := cfg.dial(dialCtx)
	defer cancelDial()
	if err != nil {
		switch over := endOf(ctx); {
		case over == nil && endOf(dialCtx) != nil:
			err = fmt.Errorf("%w: opening the TCP connection took longer than %s: %w", ErrTimeout, cfg.connectTimeout(), err)
		case over != nil && !errors.Is(err, over):
			err = fmt.Errorf("%w: %w", over, err)
		}
		return nil, &ConnectionError{Message: "the connection to " + cfg.Address() + " failed", Outcome: OutcomeNotSent, Err: err}
	}
	if tlsCfg != nil {
		tc := tls.Client(nc, tlsCfg)
		handshakeCtx, cancelHandshake := context.WithTimeout(ctx, cfg.tlsHandshakeTimeout())
		err := tc.HandshakeContext(handshakeCtx)
		bounded := handshakeCtx.Err() != nil && ctx.Err() == nil
		cancelHandshake()
		if err != nil {
			_ = nc.Close()
			if bounded {
				err = fmt.Errorf("%w: the TLS handshake took longer than %s: %w", ErrTimeout, cfg.tlsHandshakeTimeout(), err)
			}
			return nil, &ConnectionError{Message: "the TLS handshake with " + cfg.Address() + " failed", Outcome: OutcomeNotSent, Err: err}
		}
		nc = tc
	}
	ctx = answered
	c := newConn(*cfg, nc, l)
	c.mu.Lock()
	id, err := c.core.ConnectWith(connect)
	var r *request
	if err == nil {
		r = c.track(id, protocol.RequestConnect, false)
		c.flushLocked()
	}
	c.mu.Unlock()
	if err != nil {
		_ = c.Close()
		return nil, err
	}
	answerCtx, cancelAnswer := context.WithTimeout(ctx, cfg.connectAnswerTimeout())
	defer cancelAnswer()
	select {
	case <-r.finishedCh:
	case <-answerCtx.Done():
		// A Connect cannot be cancelled: one given up on closes its connection.
		_ = c.closeWith(context.Cause(answerCtx))
		<-r.finishedCh
	}
	if r.connectOk == nil {
		_ = c.Close()
		if r.serverErr != nil {
			if r.serverErr.Code == "UNKNOWN_OPCODE" && len(cfg.SessionParameters) > 0 {
				r.serverErr.Message = "The server does not take session parameters at connect, and one of those given is required."
			}
			return nil, r.serverErr
		}
		if answerCtx.Err() != nil {
			cause := context.Cause(ctx)
			if ctx.Err() == nil {
				cause = fmt.Errorf("%w: the Connect's answer took longer than %s", ErrTimeout, cfg.connectAnswerTimeout())
			}
			return nil, &ConnectionError{Message: "the server did not accept the Connect in time", Outcome: OutcomeUnknown, Err: cause}
		}
		return nil, r.failure
	}
	if interval := cfg.heartbeat(); interval > 0 {
		c.wg.Add(1)
		go c.heartbeatLoop(interval)
	}
	return c, nil
}

// endOf is why ctx ended, or nil. The dialer looks at a deadline by itself, and may see it pass a moment before the
// context ends by it. A deadline that passed has ended it here, and the moment is waited for, since callers ask ctx too.
func endOf(ctx context.Context) error {
	if cause := context.Cause(ctx); cause != nil {
		return cause
	}
	if deadline, there := ctx.Deadline(); !there || time.Now().Before(deadline) {
		return nil
	}
	select {
	case <-ctx.Done():
		return context.Cause(ctx)
	case <-time.After(100 * time.Millisecond):
		// A context of the application's own that goes past its deadline.
		return context.DeadlineExceeded
	}
}

// dial opens the TCP connection: through DialContext when the configuration gives one, otherwise by racing the
// addresses the host resolves to, as RFC 8305 (Happy Eyeballs v2) has it: the families interleaved, each attempt on a
// goroutine of its own, the next started when the last fails or attemptDelay after it started, the first to connect
// kept and every other attempt cancelled, a connection one of them makes late closed, all within ctx. TCP_NODELAY and
// keepalive are Go's defaults for a dialed TCP connection, so the client sets neither.
func (cfg *Config) dial(ctx context.Context) (net.Conn, error) {
	address := cfg.Address()
	if cfg.DialContext != nil {
		return cfg.DialContext(ctx, "tcp", address)
	}
	if ip := net.ParseIP(cfg.Host); ip != nil {
		return dialAddress(ctx, address)
	}
	addrs, err := lookupIPAddr(ctx, cfg.Host)
	if err != nil {
		return nil, err
	}
	addrs = interleave(addrs)
	if len(addrs) == 0 {
		return nil, errors.New("the host resolves to no address")
	}
	type ended struct {
		nc  net.Conn
		err error
	}
	race, cancel := context.WithCancel(ctx)
	defer cancel()
	results := make(chan ended, len(addrs))
	started, running := 0, 0
	start := func() {
		target := net.JoinHostPort(addrs[started].String(), strconv.Itoa(cfg.Port))
		started++
		running++
		go func() {
			nc, err := dialAddress(race, target)
			results <- ended{nc, err}
		}()
	}
	// closeLate ends the race: the attempts still running end on the cancelled context, and a connection one of them makes
	// anyway is closed, whichever way the race ended.
	closeLate := func() {
		cancel()
		go func(left int) {
			for ; left > 0; left-- {
				if late := <-results; late.nc != nil {
					late.nc.Close()
				}
			}
		}(running)
	}
	start()
	next := time.NewTimer(attemptDelay)
	defer next.Stop()
	var errs []error
	for running > 0 {
		var tick <-chan time.Time
		if started < len(addrs) {
			tick = next.C
		}
		select {
		case result := <-results:
			running--
			if result.err == nil {
				closeLate()
				return result.nc, nil
			}
			errs = append(errs, result.err)
			if ctx.Err() != nil {
				closeLate()
				return nil, errors.Join(errs...)
			}
			// A failed attempt starts the next at once.
			if started < len(addrs) {
				start()
				next.Reset(attemptDelay)
			}
		case <-tick:
			start()
			next.Reset(attemptDelay)
		case <-ctx.Done():
			closeLate()
			return nil, errors.Join(append(errs, ctx.Err())...)
		}
	}
	return nil, errors.Join(errs...)
}

// attemptDelay is how long an attempt that has neither connected nor failed holds the next one back (RFC 8305,
// section 5).
const attemptDelay = 250 * time.Millisecond

// lookupIPAddr and dialAddress are how a dial resolves a name and opens one address, which a test replaces.
var (
	lookupIPAddr = net.DefaultResolver.LookupIPAddr
	dialAddress  = func(ctx context.Context, address string) (net.Conn, error) {
		var dialer net.Dialer
		return dialer.DialContext(ctx, "tcp", address)
	}
)

// setDialSeams replaces how a dial resolves a name and opens one address, for a test, and returns what restores them.
func setDialSeams(lookup func(context.Context, string) ([]net.IPAddr, error), open func(context.Context, string) (net.Conn, error)) func() {
	previousLookup, previousOpen := lookupIPAddr, dialAddress
	lookupIPAddr, dialAddress = lookup, open
	return func() { lookupIPAddr, dialAddress = previousLookup, previousOpen }
}

// interleave orders addresses as they are tried (RFC 8305 section 4): the resolver's first address's family first, then
// the families taking turns, each in the resolver's order.
func interleave(addrs []net.IPAddr) []net.IPAddr {
	if len(addrs) < 2 {
		return addrs
	}
	isV4 := func(a net.IPAddr) bool { return a.IP.To4() != nil }
	var first, second []net.IPAddr
	for _, a := range addrs {
		if isV4(a) == isV4(addrs[0]) {
			first = append(first, a)
		} else {
			second = append(second, a)
		}
	}
	ordered := make([]net.IPAddr, 0, len(addrs))
	for i := 0; i < max(len(first), len(second)); i++ {
		if i < len(first) {
			ordered = append(ordered, first[i])
		}
		if i < len(second) {
			ordered = append(ordered, second[i])
		}
	}
	return ordered
}

func newConn(cfg Config, nc net.Conn, l *link) *Conn {
	c := &Conn{
		cfg:     &cfg,
		nc:      nc,
		started: time.Now(),
		core:    protocol.NewConn(protocol.Options{}),
		reqs:    map[uint32]*request{},
		subs:    map[string]*Subscription{},
		wake:    make(chan struct{}, 1),
		// requested is notified as each request is tracked.
		requested: make(chan struct{}, 1),
		done:      make(chan struct{}),
		prove:     make(chan struct{}, 1),
		hurry:     make(chan time.Duration, 1),
		link:      l,
	}
	l.c = c
	c.wg.Add(2)
	go c.readLoop()
	go c.writeLoop()
	return c
}

func (c *Conn) now() int64 {
	return int64(time.Since(c.started))
}

// flushLocked hands the core's outgoing bytes to the writer, in the order the core produced them.
func (c *Conn) flushLocked() {
	if out := c.core.TakeOutgoing(); len(out) > 0 {
		c.pending = append(c.pending, out...)
		c.queued += int64(len(out))
		select {
		case c.wake <- struct{}{}:
		default:
		}
	}
}

func (c *Conn) writeLoop() {
	defer c.wg.Done()
	for {
		c.mu.Lock()
		chunk := c.pending
		c.pending = nil
		c.mu.Unlock()
		if len(chunk) == 0 {
			select {
			case <-c.wake:
				continue
			case <-c.done:
				return
			}
		}
		for len(chunk) > 0 {
			n := min(len(chunk), writtenAtOnce)
			if _, err := c.nc.Write(chunk[:n]); err != nil {
				c.lost(err)
				return
			}
			chunk = chunk[n:]
			c.lastSend.Store(c.now())
			c.left.Add(int64(n))
		}
	}
}

// writtenAtOnce is how many bytes the socket is handed at once, few enough that those that leave show that a slow
// connection lives.
const writtenAtOnce = 16 << 10

func (c *Conn) readLoop() {
	defer c.wg.Done()
	buf := make([]byte, 64<<10)
	for {
		c.reading.Store(c.now())
		n, err := c.nc.Read(buf)
		c.reading.Store(notReading)
		if n > 0 {
			c.lastRecv.Store(c.now())
			c.mu.Lock()
			c.core.Receive(buf[:n])
			events := c.core.TakeEvents()
			c.followLocked(events)
			c.flushLocked()
			phase := c.core.Phase()
			c.mu.Unlock()
			over := phase == protocol.PhaseFaulted || phase == protocol.PhaseTerminated || phase == protocol.PhaseClosed
			if over {
				c.link.ended(c.coreErr())
			}
			c.dispatch(events)
			if over {
				// A client that faulted, read the notice that ended the session or saw its reset fail reads nothing more and closes its side.
				c.shutdown(c.coreErr())
				return
			}
		}
		if err != nil {
			c.mu.Lock()
			if errors.Is(err, io.EOF) {
				c.core.ReceiveEnd()
			} else {
				c.core.ConnectionLost(err)
			}
			events := c.core.TakeEvents()
			c.mu.Unlock()
			c.link.ended(c.coreErr())
			c.dispatch(events)
			c.shutdown(c.coreErr())
			return
		}
	}
}

func (c *Conn) coreErr() error {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.core.Err()
}

// lost takes a failure of the socket.
func (c *Conn) lost(err error) {
	c.mu.Lock()
	c.core.ConnectionLost(err)
	events := c.core.TakeEvents()
	c.mu.Unlock()
	c.link.ended(c.coreErr())
	c.dispatch(events)
	c.shutdown(c.coreErr())
}

// shutdown ends the connection's I/O: it closes the socket, which ends the reader and the writer, and fails every
// Ping awaiting its Pong.
func (c *Conn) shutdown(reason error) {
	c.mu.Lock()
	select {
	case <-c.done:
		c.mu.Unlock()
		return
	default:
	}
	if reason == nil {
		reason = &ConnectionError{Message: "the connection is closed"}
	}
	c.err = reason
	close(c.done)
	pings := c.pings
	c.pings = nil
	c.mu.Unlock()
	_ = c.nc.Close()
	for _, ch := range pings {
		if ch != nil {
			ch <- reason
		}
	}
}

// closeWith abandons the connection: every request still awaiting its answer fails, and the socket closes.
func (c *Conn) closeWith(reason error) error {
	c.mu.Lock()
	c.core.Close(reason)
	events := c.core.TakeEvents()
	c.mu.Unlock()
	c.link.ended(c.coreErr())
	c.dispatch(events)
	c.shutdown(c.coreErr())
	return nil
}

// Close closes the connection by closing its side of the stream, after a TLS close_notify. A statement still
// awaiting its answer fails with an unknown outcome, since the server cancels what is running and rolls back the
// session's own transaction when it sees the end.
func (c *Conn) Close() error {
	c.closeOnce.Do(func() {
		_ = c.closeWith(nil)
		c.wg.Wait()
	})
	return nil
}

// Done is closed once the connection stopped serving: it was closed, it faulted, or the server ended it.
func (c *Conn) Done() <-chan struct{} {
	return c.done
}

// Err is why the connection stopped serving, once Done is closed.
func (c *Conn) Err() error {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.err
}

// ServerVersion is the server's release from its Connect-Ok, for diagnostics only.
func (c *Conn) ServerVersion() string {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.core.ServerVersion()
}

// SchemaLevel is the bound database's schema level, which rises with every SchemaChanged the server pushes.
func (c *Conn) SchemaLevel() int32 {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.core.SchemaLevel()
}

// SessionState is what the session held after the last answer.
func (c *Conn) SessionState() SessionState {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.core.SessionState()
}

// Config is a copy of the configuration the connection was opened with. Where that names several servers, Server is the
// one the connection leads to.
func (c *Conn) Config() Config {
	if c.origin != nil {
		return *c.origin.given()
	}
	return *c.cfg.given()
}

// Server is the address the connection was opened to.
func (c *Conn) Server() ServerAddress {
	return ServerAddress{c.cfg.Host, c.cfg.Port}
}

// Reset returns the session to the state a successful Connect leaves (connection.md#resetsession): it rolls back the
// session's transaction or migration, ends its subscriptions quietly and clears what SET changed, keeping the user
// and the database. A ResetSession cannot be cancelled, so a ctx that ends before its answer closes the connection;
// a reset the server refuses closes it too, since the session can no longer be trusted.
func (c *Conn) Reset(ctx context.Context) error {
	return c.reset(ctx, nil)
}

// reset is Reset, made through the lease via when it is not nil, which refuses it with ErrLeaseReleased once via no
// longer holds the connection.
func (c *Conn) reset(ctx context.Context, via *Lease) error {
	c.mu.Lock()
	if err := c.admitLocked(via); err != nil {
		c.mu.Unlock()
		return err
	}
	id, err := c.core.Reset()
	var r *request
	if err == nil {
		r = c.track(id, protocol.RequestReset, false)
		c.flushLocked()
	}
	c.mu.Unlock()
	if err != nil {
		return err
	}
	select {
	case <-r.finishedCh:
	case <-ctx.Done():
		_ = c.closeWith(&ConnectionError{Message: "the session reset was given up on, so the connection is closed", Err: context.Cause(ctx)})
		<-r.finishedCh
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	switch {
	case r.resetOk != nil:
		return nil
	case r.serverErr != nil:
		return r.serverErr
	}
	return r.failure
}

// admitLocked refuses, with ErrLeaseReleased, a request made through the lease via once via no longer holds the
// connection; a request made through no lease, nil, is the connection's own and always admitted. The caller holds mu
// and hands the request to the core under that same hold.
func (c *Conn) admitLocked(via *Lease) error {
	if via != nil && c.holder != via {
		return ErrLeaseReleased
	}
	return nil
}

// lease makes l the connection's holder, as a pool leases it.
func (c *Conn) lease(l *Lease) {
	c.mu.Lock()
	c.holder = l
	c.mu.Unlock()
}

// revoke ends l's hold on the connection, as its release does: from then on no request made through l is handed to
// the core, and every one handed over before is tracked, so the pool that takes the connection back sees each.
func (c *Conn) revoke(l *Lease) {
	c.mu.Lock()
	if c.holder == l {
		c.holder = nil
	}
	c.mu.Unlock()
}

// reusable reports whether the connection may serve another holder: it is open, its session was not ended, and it
// has request identifiers left.
func (c *Conn) reusable() bool {
	select {
	case <-c.done:
		return false
	default:
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.core.Reusable()
}

// busy reports whether a request on the connection still awaits its terminal frame.
func (c *Conn) busy() bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return len(c.reqs) > 0 || c.core.InFlight()+c.core.Queued() > 0
}

// holdsSessionState reports whether an answer since the last Connect or reset reported state.
func (c *Conn) holdsSessionState() bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.core.HoldsSessionState()
}

// quietFor is how long ago the server last sent anything.
func (c *Conn) quietFor() time.Duration {
	return time.Duration(c.now() - c.lastRecv.Load())
}

// Ping sends a Ping and waits for its Pong, which proves the connection alive.
func (c *Conn) Ping(ctx context.Context) error {
	return c.ping(ctx, nil)
}

// ping is Ping, made through the lease via when it is not nil, which refuses it with ErrLeaseReleased once via no
// longer holds the connection.
func (c *Conn) ping(ctx context.Context, via *Lease) error {
	ch, _, err := c.sendPing(via)
	if err != nil {
		return err
	}
	select {
	case err := <-ch:
		return err
	case <-ctx.Done():
		return context.Cause(ctx)
	}
}

// sendPing sends a Ping, whose Pong or failure arrives on the channel it returns, and says after how many bytes of the
// connection's it has left.
func (c *Conn) sendPing(via *Lease) (pong <-chan error, end int64, err error) {
	ch := make(chan error, 1)
	var payload [8]byte
	binary.LittleEndian.PutUint64(payload[:], uint64(c.now()))
	c.mu.Lock()
	defer c.mu.Unlock()
	if err := c.admitLocked(via); err != nil {
		return nil, 0, err
	}
	if err := c.core.Ping(payload[:]); err != nil {
		return nil, 0, err
	}
	c.pings = append(c.pings, ch)
	c.flushLocked()
	return ch, c.queued, nil
}

// notReading is the time the reader waits since while it waits for the application, or hands on what it read.
const notReading = -1

// proveAlive sends a Ping and returns how long its Pong took, or an ErrTimeout once the server gave no sign of life for
// within. Only the time the client waits for the server counts: a reader that waits for the application to take rows reads
// no Pong either, and neither the time that takes nor the bytes of an answer in front of the Pong say that the server is
// gone. Nor do the bytes in front of the Ping: while they leave, the connection lives, and the Pong's time starts when the
// Ping has left. What is sent behind it says nothing, since the system takes bytes for a server that is gone too.
func (c *Conn) proveAlive(within time.Duration) (time.Duration, error) {
	sent := c.now()
	pong, end, err := c.sendPing(nil)
	if err != nil {
		return 0, err
	}
	silent := newSilence(within, sent)
	// left is when the last byte left, up to those of the Ping.
	left, gone := sent, false
	moved := func() int64 {
		if !gone {
			gone = c.left.Load() >= end
			left = c.lastSend.Load()
		}
		return lastMove(c.reading.Load(), left)
	}
	ticker := time.NewTicker(time.Duration(silent.step))
	defer ticker.Stop()
	for {
		select {
		case err := <-pong:
			return time.Duration(c.now() - sent), err
		case within = <-c.hurry:
			silent = newSilence(within, c.now())
			ticker.Reset(time.Duration(silent.step))
			continue
		case <-ticker.C:
		}
		if silent.over(c.now, moved) {
			return 0, &ConnectionError{Message: fmt.Sprintf("the server answered no Ping within %s", within), Err: ErrTimeout}
		}
	}
}

// silenceSteps is in how many steps the silence of a server is counted.
const silenceSteps = 10

// silence counts how long a server has sent nothing, in steps. None counts for more than its length: when the process or
// its machine stood still, the reader did too, and what waits for it in the socket is no silence of the server's.
type silence struct {
	step, last, counted int64
}

func newSilence(within time.Duration, now int64) silence {
	return silence{step: int64(max(1, within/silenceSteps)), last: now}
}

// proveWithin has the server of the connection show a sign of life within so long: by the Ping that waits for its Pong, or
// else by one that whoever looks after the connection sends for it.
func (c *Conn) proveWithin(within time.Duration) {
	select {
	case c.hurry <- within:
	default:
	}
}

// hurried is the time proveWithin gave and nobody took yet.
func (c *Conn) hurried() (time.Duration, bool) {
	select {
	case within := <-c.hurry:
		return within, true
	default:
		return 0, false
	}
}

// lastMove is when a byte moved last, given since when the reader waits for the server and when the last byte left, or
// notReading.
func lastMove(reading, left int64) int64 {
	if reading == notReading {
		return notReading
	}
	return max(reading, left)
}

// over counts the time up to now, given when a byte moved last, and reports whether the silence has lasted all its steps.
// Half a step less is enough, since a tick may come a little early after a late one.
func (s *silence) over(clock, moved func() int64) bool {
	// The time first: what moves between the two looks is then newer than this step, and the next one counts it.
	now := clock()
	since := moved()
	switch {
	case since == notReading:
		s.counted = 0
	case since > s.last:
		s.counted = min(now-since, s.step)
	default:
		s.counted += min(now-s.last, s.step)
	}
	s.last = now
	return s.counted > silenceSteps*s.step-s.step/2
}

// mostUnsent is how many bytes of a connection the system may hold where its silence is counted, few enough to leave
// within the time for a Pong on a slow line too. It would take megabytes at once, and the connection of a slow line would
// look silent while they leave.
const mostUnsent = 128 << 10

// socketOf is the connection itself, or the one TLS runs over.
func socketOf(nc net.Conn) net.Conn {
	if over, wraps := nc.(interface{ NetConn() net.Conn }); wraps {
		return over.NetConn()
	}
	return nc
}

// lookAfter has the connection send a Ping every interval, and when prove says so, while a request on it awaits its
// answer, and closes it when the server is silent for within.
func (c *Conn) lookAfter(interval, within time.Duration) {
	if c.alive.Swap(true) {
		return
	}
	boundUnsent(c.nc)
	c.wg.Add(1)
	go func() {
		defer c.wg.Done()
		timer := time.NewTimer(interval)
		defer timer.Stop()
		for {
			sign := within
			select {
			case <-c.done:
				return
			case <-c.prove:
			case sign = <-c.hurry:
			case <-timer.C:
			}
			if c.busy() {
				if _, err := c.proveAlive(sign); errors.Is(err, ErrTimeout) {
					_ = c.closeWith(err)
					return
				}
			}
			timer.Reset(interval)
		}
	}()
}

func (c *Conn) heartbeatLoop(interval time.Duration) {
	defer c.wg.Done()
	timer := time.NewTimer(interval)
	defer timer.Stop()
	for {
		select {
		case <-c.done:
			return
		case <-timer.C:
		}
		idle := time.Duration(c.now() - c.lastSend.Load())
		if idle < interval {
			timer.Reset(interval - idle)
			continue
		}
		var payload [8]byte
		binary.LittleEndian.PutUint64(payload[:], uint64(c.now()))
		c.mu.Lock()
		if c.core.Ping(payload[:]) == nil {
			c.pings = append(c.pings, nil)
			c.flushLocked()
		}
		c.mu.Unlock()
		timer.Reset(interval)
	}
}

// track registers a request the core accepted, with c.mu held, and wakes a subscription waiting at its bound, which
// reads on while a request awaits its answer.
func (c *Conn) track(id uint32, kind protocol.RequestKind, discard bool) *request {
	r := newRequest(c, id, kind)
	r.discard = discard
	c.reqs[id] = r
	notify(c.requested)
	return r
}

// trackStatement registers a statement the core accepted, with c.mu held, and notes whether it runs inside the
// transaction or the migration the session holds: it does not when one on its way before it may end that.
func (c *Conn) trackStatement(id uint32, mql string, discard bool) *request {
	r := c.track(id, protocol.RequestExecute, discard)
	r.mql, r.followed = mql, c.followed.Load()
	if c.core.SessionState()&insideTransaction != 0 {
		r.inside = c.ending == nil || c.reqs[c.ending.id] != c.ending
		if endsTransaction(mql) {
			c.ending = r
		}
	}
	return r
}

// followLocked notes by the answers among events which request began what the session holds, with c.mu held: several
// callers may use the connection, and each ends only what its own request began.
func (c *Conn) followLocked(events []protocol.Event) {
	for _, event := range events {
		var state SessionState
		switch e := event.(type) {
		case protocol.MqlOk:
			if state = e.SessionState; state&ownWork != 0 && c.opened == 0 {
				c.opened = e.RequestID
			}
		case protocol.ResultEnded:
			state = e.End.SessionState
		case protocol.ErrorReceived:
			state = e.Frame.SessionState
		case protocol.ConnectOk, protocol.ResetOk:
		default:
			continue
		}
		if state&ownWork == 0 {
			c.opened = 0
		}
	}
}

// mayBeginAnotherLocked reports whether the session may hold another call's transaction once it ran what was handed over,
// with c.mu held: a BEGIN or JOIN stands behind an unanswered statement that may end the one it holds. One that no such
// statement stands before is surely refused.
func (c *Conn) mayBeginAnotherLocked() bool {
	ends, begins := uint32(math.MaxUint32), uint32(0)
	for id, r := range c.reqs {
		switch boundary(r.mql) {
		case "":
		case "BEGIN", "JOIN":
			begins = max(begins, id)
		default:
			ends = min(ends, id)
		}
	}
	return begins > ends
}

func (c *Conn) request(id uint32) *request {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.reqs[id]
}

func (c *Conn) untrack(id uint32) {
	c.mu.Lock()
	delete(c.reqs, id)
	c.mu.Unlock()
}

// dispatch hands events to the requests and pings they belong to, in order; a row waits for room in its result's
// buffer, which is how a slow reader stops the connection reading.
func (c *Conn) dispatch(events []protocol.Event) {
	var last *request
	lookup := func(id uint32) *request {
		if last != nil && last.id == id {
			return last
		}
		last = c.request(id)
		return last
	}
	for _, event := range events {
		switch e := event.(type) {
		case protocol.ConnectOk:
			c.link.connected(e.ServerGroup)
			if r := lookup(e.RequestID); r != nil {
				r.finish(func() { r.connectOk = &e })
			}
		case protocol.ServerGroup:
			c.link.pushed(&e.Report)
		case protocol.ConnectRepeated:
			c.mu.Lock()
			if r := c.reqs[e.RequestID]; r != nil {
				delete(c.reqs, e.RequestID)
				r.id = e.RepeatedAs
				c.reqs[r.id] = r
			}
			c.mu.Unlock()
		case protocol.ResetOk:
			if r := lookup(e.RequestID); r != nil {
				r.finish(func() { r.resetOk = &e })
			}
		case protocol.SchemaReceived:
			if r := lookup(e.RequestID); r != nil {
				r.deliverSchema(e.Schema)
			}
		case protocol.RowReceived:
			if r := lookup(e.RequestID); r != nil {
				r.deliverRow(e.Row, e.Size)
			}
		case protocol.StatementAnnotations:
			if r := lookup(e.RequestID); r != nil {
				r.annotations = e.Values
			}
		case protocol.ResultEnded:
			if r := lookup(e.End.RequestID); r != nil {
				r.finish(func() { r.end = &e.End })
			}
		case protocol.MqlOk:
			if r := lookup(e.RequestID); r != nil {
				if r.subscribe && e.SubscriptionID != "" {
					// The subscription is routed before the next frame's events: its first push can follow at once.
					sub := newSubscription(c, e.SubscriptionID, e.SubscriptionKind, c.cfg.subscriptionBuffer())
					c.mu.Lock()
					c.subs[sub.id] = sub
					c.mu.Unlock()
					r.mu.Lock()
					r.sub = sub
					r.mu.Unlock()
				}
				r.finish(func() { r.ok = &e })
			}
		case protocol.ErrorReceived:
			if r := lookup(e.Frame.RequestID); r != nil {
				r.finish(func() { r.serverErr, r.saysOutcome = e.Frame.Err(), e.Frame.HasOutcome })
			}
		case protocol.RequestFailed:
			if r := lookup(e.RequestID); r != nil {
				r.finish(func() { r.failure = e.Err; r.written = e.Written })
			}
		case protocol.ChangeNotification:
			if sub := c.subscription(e.SubscriptionID); sub != nil {
				sub.deliver(changeNotification(e))
			}
		case protocol.PluginNotification:
			if sub := c.subscription(e.SubscriptionID); sub != nil {
				sub.deliver(pluginNotification(e))
			}
		case protocol.SubscriptionEnded:
			if sub := c.forgetSubscription(e.SubscriptionID); sub != nil {
				sub.end(e.Err())
			}
		case protocol.RouteDropped:
			if sub := c.forgetSubscription(e.SubscriptionID); sub != nil {
				sub.end(e.Err)
			}
		case protocol.Pong:
			c.mu.Lock()
			var ch chan error
			if len(c.pings) > 0 {
				ch = c.pings[0]
				c.pings = c.pings[1:]
			}
			c.mu.Unlock()
			if ch != nil {
				ch <- nil
			}
		}
	}
}

func (c *Conn) subscription(id string) *Subscription {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.subs[id]
}

func (c *Conn) forgetSubscription(id string) *Subscription {
	c.mu.Lock()
	defer c.mu.Unlock()
	sub := c.subs[id]
	delete(c.subs, id)
	return sub
}

// request is one request's answer as it arrives: the schema, a bounded queue of rows and the terminal frame.
type request struct {
	c    *Conn
	id   uint32
	kind protocol.RequestKind

	mu         sync.Mutex
	signal     chan struct{}
	space      chan struct{}
	finishedCh chan struct{}
	schema     *protocol.ResultSchema
	queue      []queuedRow
	queueBytes int
	rowsSeen   int64
	discard    bool
	cancelling bool
	// overflowed is set once the rows held after a cancel passed their bound and the connection was closed; abandoned
	// once the rows were dropped unclosed and the answer is read to its end in the background.
	overflowed bool
	abandoned  bool
	cause      error
	finished   bool
	// released is set once the caller may see the answer end: its operation ended and StatementAnswered was told of it.
	released  bool
	gaveUp    bool
	written   bool
	connectOk *protocol.ConnectOk
	resetOk   *protocol.ResetOk
	end       *protocol.ResultEnd
	ok        *protocol.MqlOk
	serverErr *protocol.ServerError
	failure   error
	stopCtx   func() bool
	grace     *time.Timer
	// unbounded lifts the row budget, for rows nobody will read before the answers behind them are needed.
	unbounded bool
	// subscribe marks a SUBSCRIBE whose MqlOk makes sub.
	subscribe bool
	sub       *Subscription
	// mql is a statement's text and annotations the values that came before its terminal frame, for StatementAnswered;
	// only the goroutine that dispatches the connection's events uses the annotations.
	mql         string
	annotations []protocol.Annotation
	// unawaited is closed once the caller of a request that settled no longer waits for StatementAnswered to return.
	unawaited chan struct{}
	// named is the transaction a statement named for its own commit, whose outcome is unknown once the statement was
	// written and never answered; nil for a statement that named none or whose client did not ask for unknown outcomes.
	named *UUID
	// sentAt is when the statement was handed over, by the pool's clock. declared is set for a declared read, question for
	// the client's own question about a transaction, settles for a COMMIT whose lost answer the pool settles, inTx for a
	// statement of a transaction the client began, inside for one that runs inside a transaction or a migration, and followed
	// for one sent while a pool that follows a server group had the connection in use. saysOutcome is set when the server's
	// error said whether a commit is in doubt, and given when the caller was handed the rows before their end.
	sentAt                                              time.Duration
	declared, question, settles, inTx, inside, followed bool
	saysOutcome, given                                  bool
	// positionText is the position the answer told, as text, or empty.
	positionText string
	// measured ends the request's telemetry operation; onFinish run once it settled.
	measured func(error)
	onFinish []func()
}

type queuedRow struct {
	row  protocol.Row
	size int
}

func newRequest(c *Conn, id uint32, kind protocol.RequestKind) *request {
	return &request{
		c: c, id: id, kind: kind,
		signal: make(chan struct{}, 1), space: make(chan struct{}, 1), finishedCh: make(chan struct{}),
		unawaited: make(chan struct{}),
	}
}

func notify(ch chan struct{}) {
	select {
	case ch <- struct{}{}:
	default:
	}
}

func (r *request) deliverSchema(schema *protocol.ResultSchema) {
	r.mu.Lock()
	r.schema = schema
	r.mu.Unlock()
	notify(r.signal)
}

// deliverRow queues a row, waiting while the queue is over its budget; a cancelled request holds the rows until its
// answer says what they are, up to CancelledRowBytes, past which it closes the connection, and a discarded one counts
// them.
func (r *request) deliverRow(row protocol.Row, size int) {
	budget := r.c.cfg.rowBufferBytes()
	r.mu.Lock()
	if r.cancelling && !r.discard && !r.finished {
		// The bound counts the bodies of the rows received and not yet delivered (conventions.md#cancellation).
		if r.queueBytes+size > r.c.cfg.cancelledRowBytes() {
			overflowed := r.overflowed
			r.overflowed = true
			r.mu.Unlock()
			if !overflowed {
				_ = r.c.closeWith(&ConnectionError{Message: "the rows of the cancelled statement's answer passed the client's bound before its terminal frame"})
			}
			return
		}
	}
	for !r.discard && !r.cancelling && !r.finished && !r.unbounded && len(r.queue) > 0 && r.queueBytes+size > budget {
		r.mu.Unlock()
		select {
		case <-r.space:
		case <-r.c.done:
			return
		}
		r.mu.Lock()
	}
	r.rowsSeen++
	if !r.discard && !r.finished {
		r.queue = append(r.queue, queuedRow{row: row, size: size})
		r.queueBytes += size
	}
	r.mu.Unlock()
	notify(r.signal)
}

// finish settles the request with its terminal frame or its failure.
func (r *request) finish(set func()) {
	r.mu.Lock()
	if r.finished {
		r.mu.Unlock()
		return
	}
	set()
	r.finished = true
	if r.grace != nil {
		r.grace.Stop()
	}
	r.mu.Unlock()
	r.c.link.answered(r)
	r.mu.Lock()
	measured, hooks := r.measured, r.onFinish
	r.onFinish = nil
	var outcome error
	if measured != nil {
		_, outcome = r.outcome()
	}
	r.mu.Unlock()
	// The operation ends before the caller is released, so its span covers the whole call.
	if measured != nil {
		measured(outcome)
	}
	r.reportAnswer()
	r.mu.Lock()
	r.released = true
	stop := r.stopCtx
	r.mu.Unlock()
	if stop != nil {
		stop()
	}
	r.c.untrack(r.id)
	close(r.finishedCh)
	notify(r.signal)
	for _, hook := range hooks {
		hook()
	}
}

// reportAnswer hands the application a statement's answer, before its caller sees the answer end, and nothing for a
// request that is no statement or failed without its answer. What the handler panics with is dropped: an observer of the
// answers never stops one from reaching its caller. The handler runs on a goroutine of its own, so one that ends its
// goroutine ends no reading, and the reading waits for it only while the statement's caller does: a handler that blocks,
// or uses its own connection, holds nobody past the context the statement was given.
func (r *request) reportAnswer() {
	handler := r.c.cfg.StatementAnswered
	if handler == nil || r.kind != protocol.RequestExecute || (r.ok == nil && r.end == nil && r.serverErr == nil) {
		return
	}
	answer := StatementAnswer{MQL: r.mql, Succeeded: r.serverErr == nil, Annotations: make(map[string]any, len(r.annotations))}
	for _, a := range r.annotations {
		answer.Annotations[a.Name] = a.Value
	}
	returned := make(chan struct{})
	go func() {
		defer close(returned)
		defer func() { _ = recover() }()
		handler(answer)
	}()
	select {
	case <-returned:
	case <-r.unawaited:
	}
}

// whenFinished runs hook once the request settled, at once when it already has.
func (r *request) whenFinished(hook func()) {
	r.mu.Lock()
	if !r.finished {
		r.onFinish = append(r.onFinish, hook)
		r.mu.Unlock()
		return
	}
	r.mu.Unlock()
	hook()
}

// unbind lifts the row budget, so rows nobody reads yet cannot hold up the answers behind them; they stay readable.
func (r *request) unbind() {
	r.mu.Lock()
	r.unbounded = true
	r.mu.Unlock()
	notify(r.space)
}

// cancel asks the server to stop the request: one not written yet is withdrawn, one written gets a CancelRequest,
// and a cancelled request whose answer does not arrive within the grace closes the connection.
func (r *request) cancel(cause error) {
	r.mu.Lock()
	if r.finished || r.cancelling {
		if r.finished && !r.gaveUp {
			r.gaveUp = true
			close(r.unawaited)
		}
		r.mu.Unlock()
		return
	}
	r.cancelling = true
	r.cause = cause
	given := r.given
	r.mu.Unlock()
	notify(r.signal)
	notify(r.space)
	c := r.c
	if given {
		c.link.givenUp(r)
	}
	c.mu.Lock()
	sent, _ := c.core.Cancel(r.id)
	events := c.core.TakeEvents()
	c.flushLocked()
	c.mu.Unlock()
	c.dispatch(events)
	if sent {
		r.mu.Lock()
		if !r.finished {
			r.grace = time.AfterFunc(c.cfg.cancelGrace(), func() {
				_ = c.closeWith(&ConnectionError{Message: "the cancelled statement's answer did not arrive within the cancellation grace",
					Err: fmt.Errorf("%w: the cancellation grace of %s: %w", ErrTimeout, c.cfg.cancelGrace(), cause)})
			})
		}
		r.mu.Unlock()
	}
}

// abandon reads to its terminal frame, in the background and within the cancellation grace, the answer of rows the
// caller dropped without closing them, so the connection serves the requests behind it; its outcome is lost.
func (r *request) abandon() {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.finished || r.cancelling || r.abandoned {
		return
	}
	r.abandoned = true
	r.discard = true
	r.queue, r.queueBytes = nil, 0
	notify(r.space)
	c := r.c
	r.grace = time.AfterFunc(c.cfg.cancelGrace(), func() {
		_ = c.closeWith(&ConnectionError{Message: "the answer of rows dropped unclosed did not end within the cancellation grace",
			Err: fmt.Errorf("%w: the cancellation grace of %s", ErrTimeout, c.cfg.cancelGrace())})
	})
}

// watch cancels the request when ctx is done.
func (r *request) watch(ctx context.Context) {
	stop := context.AfterFunc(ctx, func() { r.cancel(context.Cause(ctx)) })
	r.mu.Lock()
	if r.finished {
		r.mu.Unlock()
		stop()
		return
	}
	r.stopCtx = stop
	r.mu.Unlock()
}
