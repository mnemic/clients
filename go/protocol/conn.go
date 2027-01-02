// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"bytes"
	"encoding/binary"
	"errors"
	"maps"
	"math"
	"slices"
	"strconv"
)

// The pending-request budget (requests.md#pending-request-budget): a client that keeps at most this many requests
// awaiting their terminal answers, whose bodies together are at most this many bytes, never meets the server's
// refusal.
const (
	MaxPendingRequests = 64
	MaxPendingBytes    = 16_777_216
)

// Phase is where a connection is in its life.
type Phase uint8

// The phases of a connection.
const (
	// PhaseUnauthenticated is a connection on which no Connect has succeeded yet.
	PhaseUnauthenticated Phase = iota
	// PhaseReady is a connection that serves statements.
	PhaseReady
	// PhaseTerminated is a connection whose session the server ended with SessionTerminated or SessionEnded.
	PhaseTerminated
	// PhaseFaulted is a connection the server broke the protocol on.
	PhaseFaulted
	// PhaseEnded is a connection whose stream ended or failed.
	PhaseEnded
	// PhaseClosed is a connection the client closed.
	PhaseClosed
)

// String names the phase.
func (p Phase) String() string {
	return [...]string{"unauthenticated", "ready", "terminated", "faulted", "ended", "closed"}[p]
}

// RequestKind is one of the three requests, which share one identifier space and each have their own answer grammar.
type RequestKind uint8

// The request kinds.
const (
	RequestConnect RequestKind = iota
	RequestReset
	RequestExecute
)

// String names the request.
func (k RequestKind) String() string {
	return [...]string{"Connect", "ResetSession", "ExecuteMql"}[k]
}

// ErrWithdrawn fails a statement the client cancelled before writing it, which therefore never reached the server.
var ErrWithdrawn = errors.New("mnemic: the statement was withdrawn before it was written")

type request struct {
	id    uint32
	kind  RequestKind
	frame []byte
	size  int
	// connect is what a Connect carries, held until its answer, in place of which it may go again.
	connect    ConnectRequest
	totalCount bool
	// commitOutcome is set for a statement that asked for its commit outcome, which decides the layout of an Error
	// answering it.
	commitOutcome bool
	written       bool
	cancelSent    bool
	decoder       *RowDecoder
	// annotated is set once the answer's StatementAnnotations was read, behind which only its terminal frame comes.
	annotated bool
}

// Options are limits of a Conn that a test may narrow.
type Options struct {
	// MaxPendingRequests is the pending window's request count, MaxPendingRequests when zero.
	MaxPendingRequests int
	// MaxPendingBytes is the pending window's body bytes, MaxPendingBytes when zero.
	MaxPendingBytes int
	// FirstRequestID is the first request identifier, 1 when zero; identifiers count up from it.
	FirstRequestID uint32
}

// Conn is the protocol state of one client connection, without I/O. It owns no socket, timer or goroutine: a
// transport calls Connect, Reset, Execute, Cancel and Ping, writes what TakeOutgoing hands out, feeds what it reads to
// Receive and the end of the stream to ReceiveEnd, and acts on what TakeEvents reports. It keeps every rule of the
// protocol pages: request identifiers that are nonzero and never reused, the pending-request window, each request's
// answer grammar and the order answers arrive in, the session state, the heartbeat's echoes, push routing by
// subscription identifier and kind, the schema level, session termination, and the faults that end a connection. A
// Conn is not safe for concurrent use.
type Conn struct {
	framer        FrameReader
	maxRequests   int
	maxBytes      int
	nextID        uint64
	phase         Phase
	authenticated bool
	bound         bool
	database      string
	schemaLevel   int32
	serverVersion string
	serverGroup   *GroupReport
	features      Features
	sessionState  SessionState
	holdsState    bool
	reusable      bool
	windowBytes   int
	inFlight      []*request
	byID          map[uint32]*request
	queue         []*request
	pings         [][]byte
	routes        map[string]SubscriptionKind
	out           []byte
	events        []Event
	terminated    *ServerError
	err           error
}

// NewConn is a connection on which nothing was sent yet.
func NewConn(opts Options) *Conn {
	c := &Conn{
		maxRequests: MaxPendingRequests,
		maxBytes:    MaxPendingBytes,
		nextID:      1,
		reusable:    true,
		byID:        map[uint32]*request{},
		routes:      map[string]SubscriptionKind{},
	}
	if opts.MaxPendingRequests > 0 {
		c.maxRequests = opts.MaxPendingRequests
	}
	if opts.MaxPendingBytes > 0 {
		c.maxBytes = opts.MaxPendingBytes
	}
	if opts.FirstRequestID > 0 {
		c.nextID = uint64(opts.FirstRequestID)
	}
	return c
}

// Phase is where the connection is.
func (c *Conn) Phase() Phase { return c.phase }

// Authenticated reports whether a Connect succeeded, which raises the frame size limit.
func (c *Conn) Authenticated() bool { return c.authenticated }

// Bound reports whether the last successful Connect bound a database rather than opening a server-level connection.
func (c *Conn) Bound() bool { return c.bound }

// SchemaLevel is the bound database's schema level: the highest that Connect-Ok, Reset-Ok and SchemaChanged reported
// since the Connect that bound it, which a Connect naming the same database again keeps as its floor.
func (c *Conn) SchemaLevel() int32 { return c.schemaLevel }

// ServerVersion is the server's release from the last Connect-Ok, for diagnostics only.
func (c *Conn) ServerVersion() string { return c.serverVersion }

// ServerGroup is the newest report of the server's group that the session read, from its Connect-Ok or pushed since, or
// nil while the server told of none.
func (c *Conn) ServerGroup() *GroupReport { return c.serverGroup }

// Features are the features the last successful Connect asked for: none once a server refused them and the Connect went
// again without them.
func (c *Conn) Features() Features { return c.features }

// SessionState is the session-state byte of the last terminal answer, 0 after a successful Connect or ResetSession.
func (c *Conn) SessionState() SessionState { return c.sessionState }

// HoldsSessionState reports whether any answer since the last successful Connect or ResetSession reported a nonzero
// session state; a pool resets such a session before another caller uses it.
func (c *Conn) HoldsSessionState() bool { return c.holdsState }

// Reusable reports whether the connection may be handed to another caller: not once a reset failed, its request
// identifiers ran out, or it stopped serving.
func (c *Conn) Reusable() bool {
	return c.reusable && c.nextID <= math.MaxUint32 && (c.phase == PhaseReady || c.phase == PhaseUnauthenticated)
}

// InFlight is the number of requests written and awaiting their terminal answers.
func (c *Conn) InFlight() int { return len(c.inFlight) }

// Queued is the number of requests waiting for room in the pending window, not yet written.
func (c *Conn) Queued() int { return len(c.queue) }

// WindowBytes is the body bytes of the requests in flight.
func (c *Conn) WindowBytes() int { return c.windowBytes }

// PingsOutstanding is the number of Pings written whose Pong has not arrived.
func (c *Conn) PingsOutstanding() int { return len(c.pings) }

// Subscriptions are the routed subscriptions, by identifier, with the kind each one's MqlOk named.
func (c *Conn) Subscriptions() map[string]SubscriptionKind { return maps.Clone(c.routes) }

// Err is why the connection stopped serving, once it has.
func (c *Conn) Err() error { return c.err }

// TakeOutgoing hands out the bytes to write, in order, since the last call.
func (c *Conn) TakeOutgoing() []byte {
	out := c.out
	c.out = nil
	return out
}

// TakeEvents hands out what happened since the last call, in order.
func (c *Conn) TakeEvents() []Event {
	events := c.events
	c.events = nil
	return events
}

func (c *Conn) stopped() bool {
	return c.phase == PhaseFaulted || c.phase == PhaseEnded || c.phase == PhaseClosed
}

// checkOpen is why the connection takes no further request, or nil while it takes one. A session the server ended
// fails every later request with its SessionTerminated or SessionEnded notice, whatever ended the connection after the notice, the
// stream's end behind it included (connection.md#session-termination); any other end with a *ConnectionError that
// wraps it.
func (c *Conn) checkOpen() error {
	if c.terminated != nil {
		return c.terminated
	}
	switch c.phase {
	case PhaseUnauthenticated, PhaseReady:
		return nil
	}
	return &ConnectionError{Message: "the connection is " + c.phase.String() + " and takes no further request", Outcome: OutcomeNotSent, Err: c.err}
}

func (c *Conn) frameLimit() int {
	if c.authenticated {
		return MaxFrameLength
	}
	return MaxFrameLengthBeforeConnect
}

// submit queues the request r, whose frame build writes for the identifier it gives r. What the request holds is checked before the connection is: a
// value it cannot bind or a frame over the limit is refused for itself, a *BindingError or a *RefusedError, also on a
// connection that ended, and only a request no other connection would refuse fails with the connection's end, so a
// transaction tells the two apart by why the request was refused (conventions.md#retrying-transactions).
func (c *Conn) submit(r *request, build func(id uint32) ([]byte, error)) (uint32, error) {
	id := uint32(c.nextID)
	frame, err := build(id)
	if err != nil {
		return 0, err
	}
	if err := fitFrame(r.kind, frame, c.frameLimit()); err != nil {
		return 0, err
	}
	if err := c.checkOpen(); err != nil {
		return 0, err
	}
	if c.nextID > math.MaxUint32 {
		c.reusable = false
		return 0, &RefusedError{Message: "the connection used every request identifier; open a new one"}
	}
	c.nextID++
	r.id, r.frame, r.size = id, frame, len(frame)-5
	c.queue = append(c.queue, r)
	c.admit()
	return id, nil
}

// fitFrame refuses a request's frame whose length is over limit with a *RefusedError.
func fitFrame(kind RequestKind, frame []byte, limit int) error {
	if length := len(frame) - 4; length > limit {
		return &RefusedError{Message: "the " + kind.String() + " frame would be longer than the limit in force",
			Err: errors.New("frame length " + strconv.Itoa(length) + " above " + strconv.Itoa(limit))}
	}
	return nil
}

// CheckExecute refuses a statement as Execute refuses it on a connection whose Connect succeeded, before anything is
// sent: a value it cannot bind, with the binding's error, and an ExecuteMql frame longer than MaxFrameLength, with a
// *RefusedError. A batch checks every statement so before it sends its BEGIN.
func CheckExecute(req ExecuteMql) error {
	frame, err := AppendExecuteMql(nil, 1, req)
	if err != nil {
		return err
	}
	return fitFrame(RequestExecute, frame, MaxFrameLength)
}

// Connect sends a Connect that asks for no feature (ConnectWith).
func (c *Conn) Connect(database, user, password string) (uint32, error) {
	return c.ConnectWith(ConnectRequest{Database: database, User: user, Password: password})
}

// ConnectWith sends a Connect, the first request of a connection or a rebinding one later, and returns its identifier.
// An empty or white-space database opens a server-level connection. A Connect that gives or asks for something its server does
// not know is sent again without it, as the event ConnectRepeated says.
func (c *Conn) ConnectWith(req ConnectRequest) (uint32, error) {
	return c.submit(&request{kind: RequestConnect, connect: req}, func(id uint32) ([]byte, error) {
		return AppendConnectRequest(nil, id, req)
	})
}

// repeatConnect queues, ahead of every waiting request, the Connect that goes in place of r, which refusal answered,
// and reports whether one does.
func (c *Conn) repeatConnect(r *request, refusal *ErrorFrame) bool {
	req, again := r.connect.without(refusal)
	if !again || c.nextID > math.MaxUint32 {
		return false
	}
	id := uint32(c.nextID)
	frame, err := AppendConnectRequest(nil, id, req)
	if err != nil {
		return false
	}
	c.nextID++
	c.queue = slices.Insert(c.queue, 0, &request{id: id, kind: RequestConnect, connect: req, frame: frame, size: len(frame) - 5})
	c.events = append(c.events, ConnectRepeated{RequestID: r.id, RepeatedAs: id})
	return true
}

// Reset sends a ResetSession and returns its identifier.
func (c *Conn) Reset() (uint32, error) {
	return c.submit(&request{kind: RequestReset}, func(id uint32) ([]byte, error) {
		return AppendResetSession(nil, id), nil
	})
}

// Execute sends an ExecuteMql once the pending window has room for it, and returns its identifier. Only a connection
// whose Connect succeeded runs statements.
func (c *Conn) Execute(req ExecuteMql) (uint32, error) {
	if c.phase == PhaseUnauthenticated {
		return 0, &RefusedError{Message: "no Connect has succeeded on the connection, so it runs no statement"}
	}
	return c.submit(&request{kind: RequestExecute, totalCount: req.Options.IncludeTotalCount, commitOutcome: req.Options.ReportCommitOutcome}, func(id uint32) ([]byte, error) {
		return AppendExecuteMql(nil, id, req)
	})
}

// Cancel cancels a statement. One not yet written is withdrawn and never sent, failing with ErrWithdrawn; one written
// gets one CancelRequest, and its own terminal answer settles it. It reports whether it wrote a CancelRequest, and
// does nothing for a request that is settled or unknown. A Connect or a ResetSession cannot be cancelled.
func (c *Conn) Cancel(id uint32) (bool, error) {
	if at := slices.IndexFunc(c.queue, func(r *request) bool { return r.id == id }); at >= 0 {
		r := c.queue[at]
		if r.kind != RequestExecute {
			return false, errors.New("mnemic: a " + r.kind.String() + " cannot be cancelled")
		}
		c.queue = slices.Delete(c.queue, at, at+1)
		c.events = append(c.events, RequestFailed{RequestID: id, Err: ErrWithdrawn})
		c.admit()
		return false, nil
	}
	r := c.byID[id]
	if r == nil {
		return false, nil
	}
	if r.kind != RequestExecute {
		return false, errors.New("mnemic: a " + r.kind.String() + " cannot be cancelled")
	}
	if r.cancelSent || c.phase != PhaseReady {
		return false, nil
	}
	r.cancelSent = true
	c.out = AppendCancelRequest(c.out, id)
	return true, nil
}

// Ping sends a Ping; its Pong echoes the payload's first 64 bytes, and Pongs arrive in the order of the Pings.
func (c *Conn) Ping(payload []byte) error {
	if err := c.checkOpen(); err != nil {
		return err
	}
	if len(payload)+1 > c.frameLimit() {
		return &RefusedError{Message: "the Ping would be longer than the frame limit in force"}
	}
	c.pings = append(c.pings, bytes.Clone(payload[:min(len(payload), MaxPingEcho)]))
	c.out = AppendPing(c.out, payload)
	return nil
}

// ReleaseSubscription stops routing a subscription, as once its UNSUBSCRIBE was answered; later pushes for it are
// ignored. It reports whether the subscription was routed.
func (c *Conn) ReleaseSubscription(id string) bool {
	_, ok := c.routes[id]
	delete(c.routes, id)
	return ok
}

// admit writes the queued requests the window has room for, in order. Until a Connect succeeds the server handles
// one request at a time and reads nothing while it does, so the window holds one request until then.
func (c *Conn) admit() {
	for len(c.queue) > 0 && (c.phase == PhaseReady || c.phase == PhaseUnauthenticated) {
		next := c.queue[0]
		limit := c.maxRequests
		if !c.authenticated {
			limit = 1
		}
		if len(c.inFlight) > 0 && (len(c.inFlight) >= limit || c.windowBytes+next.size > c.maxBytes) {
			return
		}
		c.queue = c.queue[1:]
		next.written = true
		c.inFlight = append(c.inFlight, next)
		c.byID[next.id] = next
		c.windowBytes += next.size
		c.out = append(c.out, next.frame...)
		next.frame = nil
	}
}

func (c *Conn) settle(r *request, state *SessionState) {
	at := slices.Index(c.inFlight, r)
	c.inFlight = slices.Delete(c.inFlight, at, at+1)
	delete(c.byID, r.id)
	c.windowBytes -= r.size
	if state != nil {
		c.sessionState = *state
		if *state != 0 {
			c.holdsState = true
		}
	}
	c.admit()
}

// Receive takes bytes read from the server's stream and handles every frame they complete.
func (c *Conn) Receive(data []byte) {
	if c.stopped() {
		return
	}
	c.framer.Feed(data)
	for !c.stopped() {
		frame, ok, err := c.framer.Next()
		if err != nil {
			c.fault(err.(*ProtocolError))
			return
		}
		if !ok {
			return
		}
		if perr := c.handle(frame); perr != nil {
			c.fault(perr)
			return
		}
	}
}

// ReceiveEnd takes the end of the server's stream: a framing fault inside a frame; after SessionTerminated or
// SessionEnded the expected end; otherwise every request awaiting its answer fails with an unknown outcome.
func (c *Conn) ReceiveEnd() {
	if c.stopped() {
		return
	}
	if err := c.framer.End(); err != nil {
		c.fault(err.(*ProtocolError))
		return
	}
	terminated := c.phase == PhaseTerminated
	c.phase = PhaseEnded
	c.reusable = false
	c.out = nil
	if terminated {
		return
	}
	c.err = &ConnectionError{Message: "the server closed the connection"}
	c.failAll(func(written bool) error {
		return &ConnectionError{Message: "the server closed the connection before the answer arrived", Outcome: outcomeOf(written)}
	})
	c.dropRoutes(c.err)
	c.events = append(c.events, StreamEnded{})
}

// ConnectionLost takes a failure of the transport: the stream can no longer be read or written.
func (c *Conn) ConnectionLost(cause error) {
	if c.stopped() {
		return
	}
	c.phase = PhaseEnded
	c.reusable = false
	c.out = nil
	c.err = &ConnectionError{Message: "the connection failed", Err: cause}
	c.failAll(func(written bool) error {
		return &ConnectionError{Message: "the connection failed before the answer arrived", Outcome: outcomeOf(written), Err: cause}
	})
	c.dropRoutes(c.err)
}

// Close abandons the connection here: every request still awaiting its answer fails, and it takes no more.
func (c *Conn) Close(reason error) {
	if c.stopped() {
		return
	}
	c.phase = PhaseClosed
	c.reusable = false
	c.out = nil
	c.err = &ConnectionError{Message: "the connection was closed", Err: reason}
	c.failAll(func(written bool) error {
		return &ConnectionError{Message: "the connection was closed before the answer arrived", Outcome: outcomeOf(written), Err: reason}
	})
	// The client's own close ends the subscriptions quietly; a close for a reason, such as a lapsed grace, fails them.
	if reason == nil {
		c.dropRoutes(nil)
	} else {
		c.dropRoutes(c.err)
	}
}

// resetFailed closes a connection whose ResetSession was refused: the client must not reuse the session, so it
// closes the connection at once, failing every request behind the reset (connection.md#reset-ok).
func (c *Conn) resetFailed(cause *ServerError) {
	c.phase = PhaseClosed
	c.reusable = false
	c.out = nil
	c.err = &ConnectionError{Message: "the session reset failed, so the connection is closed", Err: cause}
	c.failAll(func(written bool) error {
		return &ConnectionError{Message: "the session reset ahead of the request failed, so the connection is closed", Outcome: outcomeOf(written), Err: cause}
	})
	c.dropRoutes(c.err)
	c.events = append(c.events, ClientClosed{Err: c.err})
}

func outcomeOf(written bool) RequestOutcome {
	if written {
		return OutcomeUnknown
	}
	return OutcomeNotSent
}

func (c *Conn) failAll(failure func(written bool) error) {
	written, unsent := c.inFlight, c.queue
	c.inFlight, c.queue = nil, nil
	clear(c.byID)
	c.windowBytes = 0
	c.pings = nil
	for _, r := range written {
		c.events = append(c.events, RequestFailed{RequestID: r.id, Err: failure(true), Written: true})
	}
	for _, r := range unsent {
		c.events = append(c.events, RequestFailed{RequestID: r.id, Err: failure(false)})
	}
}

// dropRoutes stops routing every subscription: err is nil when the session was replaced or closed by the client, and
// the failure that ended the connection otherwise.
func (c *Conn) dropRoutes(err error) {
	ids := slices.Sorted(maps.Keys(c.routes))
	for _, id := range ids {
		c.events = append(c.events, RouteDropped{SubscriptionID: id, Kind: c.routes[id], Err: err})
	}
	clear(c.routes)
}

func (c *Conn) fault(err *ProtocolError) {
	c.phase = PhaseFaulted
	c.reusable = false
	c.out = nil
	c.err = err
	c.failAll(func(written bool) error {
		return &ProtocolError{Category: err.Category, Message: err.Message, Outcome: outcomeOf(written), Err: err}
	})
	c.dropRoutes(err)
	c.events = append(c.events, Faulted{Err: err})
}

func asFault(err error) *ProtocolError {
	if err == nil {
		return nil
	}
	if perr, ok := err.(*ProtocolError); ok {
		return perr
	}
	return &ProtocolError{Category: FaultBody, Message: err.Error()}
}

func (c *Conn) handle(f Frame) *ProtocolError {
	if c.phase == PhaseTerminated {
		return faultf(FaultGrammar, "a frame of opcode %s followed the notice that ended the session", f.Opcode)
	}
	switch f.Opcode {
	case OpOk, OpError, OpResultSchema, OpRow, OpResultEnd, OpMqlOk, OpStatementAnnotations:
		return c.handleAnswer(f)
	case OpPong:
		pong, err := ParsePong(f.Body)
		if err != nil {
			return asFault(err)
		}
		if len(c.pings) == 0 {
			return faultf(FaultCorrelation, "a Pong arrived for no Ping")
		}
		if !bytes.Equal(pong.Echo, c.pings[0]) {
			return faultf(FaultCorrelation, "a Pong echoes bytes other than the oldest Ping awaiting one carried")
		}
		c.pings = c.pings[1:]
		c.events = append(c.events, pong)
	case OpChangeNotification:
		n, err := ParseChangeNotification(f.Body)
		if err != nil {
			return asFault(err)
		}
		kind := SubscriptionChange
		if n.HasSource {
			kind = SubscriptionDependency
		}
		if routed, perr := c.route(n.SubscriptionID, kind); perr != nil {
			return perr
		} else if routed {
			c.events = append(c.events, n)
		}
	case OpPluginNotification:
		n, err := ParsePluginNotification(f.Body)
		if err != nil {
			return asFault(err)
		}
		if routed, perr := c.route(n.SubscriptionID, SubscriptionPlugin); perr != nil {
			return perr
		} else if routed {
			c.events = append(c.events, n)
		}
	case OpSubscriptionEnded:
		ended, err := ParseSubscriptionEnded(f.Body)
		if err != nil {
			return asFault(err)
		}
		kind, routed := c.routes[ended.SubscriptionID]
		if !routed {
			return nil
		}
		if kind == SubscriptionPlugin {
			return faultf(FaultBody, "a SubscriptionEnded ended the plugin subscription %q, which never gets one", ended.SubscriptionID)
		}
		delete(c.routes, ended.SubscriptionID)
		c.events = append(c.events, ended)
	case OpSchemaChanged:
		changed, err := ParseSchemaChanged(f.Body)
		if err != nil {
			return asFault(err)
		}
		if !c.authenticated || !c.bound {
			return faultf(FaultBody, "a SchemaChanged arrived on a connection bound to no database")
		}
		if changed.SchemaLevel <= c.schemaLevel {
			return faultf(FaultBody, "a SchemaChanged reports the schema level %d, not above the %d already reported", changed.SchemaLevel, c.schemaLevel)
		}
		c.schemaLevel = changed.SchemaLevel
		c.events = append(c.events, changed)
	case OpSessionTerminated:
		terminated, err := ParseSessionTerminated(f.Body)
		if err != nil {
			return asFault(err)
		}
		c.endSession(terminated.Err)
		c.events = append(c.events, terminated)
	case OpSessionEnded:
		ended, err := ParseSessionEnded(f.Body)
		if err != nil {
			return asFault(err)
		}
		if !c.asked(FeatureSessionEnded) {
			return faultf(FaultBody, "a SessionEnded arrived on a session that did not ask for it")
		}
		c.endSession(ended.Err)
		c.events = append(c.events, ended)
	case OpServerGroup:
		group, err := ParseServerGroup(f.Body)
		if err != nil {
			return asFault(err)
		}
		if !c.asked(FeatureServerGroup) {
			return faultf(FaultBody, "a ServerGroup arrived on a session that did not ask for it")
		}
		if group.Report.Newer(c.serverGroup) {
			c.serverGroup = &group.Report
			c.events = append(c.events, group)
		}
	default:
		return faultf(FaultOpcode, "the opcode %s is no frame a server sends", f.Opcode)
	}
	return nil
}

// asked reports whether the session's Connect, the last that succeeded, asked for a feature.
func (c *Conn) asked(feature Features) bool {
	return c.authenticated && c.features&feature != 0
}

// endSession takes the notice of a session the server ended: every request awaiting its answer and every later one fails
// with its error, which notice makes, every subscription ends with it, and no frame follows it.
func (c *Conn) endSession(notice func() *ServerError) {
	c.phase = PhaseTerminated
	c.reusable = false
	c.terminated = notice()
	c.err = c.terminated
	c.out = nil
	c.failAll(func(bool) error { return notice() })
	c.dropRoutes(c.terminated)
}

func (c *Conn) route(id string, kind SubscriptionKind) (bool, *ProtocolError) {
	known, ok := c.routes[id]
	if !ok {
		return false, nil
	}
	if known != kind {
		return false, faultf(FaultBody, "a %s push reached the %s subscription %q", kind, known, id)
	}
	return true, nil
}

func (c *Conn) handleAnswer(f Frame) *ProtocolError {
	if len(f.Body) < 4 {
		return faultf(FaultBody, "a %s is too short to carry a request identifier", f.Opcode)
	}
	if f.Opcode == OpStatementAnnotations && !c.asked(FeatureStatementAnnotations) {
		return faultf(FaultBody, "a StatementAnnotations arrived on a session that did not ask for it")
	}
	id := binary.LittleEndian.Uint32(f.Body)
	r := c.byID[id]
	if r == nil {
		return faultf(FaultCorrelation, "a %s names request %d, which awaits no answer", f.Opcode, id)
	}
	var errFrame *ErrorFrame
	if f.Opcode == OpError {
		parsed, err := parseError(f.Body, r.commitOutcome)
		if err != nil {
			return asFault(err)
		}
		errFrame = &parsed
	}
	// Answers arrive in the order their requests were sent; only a refusal over the pending budget may overtake.
	if c.inFlight[0] != r && (errFrame == nil || errFrame.Class != ClassResourcePressure || errFrame.Code != "REQUEST_QUEUE_FULL") {
		return faultf(FaultOrder, "a %s answers request %d while request %d, sent before it, awaits its answer", f.Opcode, id, c.inFlight[0].id)
	}
	if errFrame != nil {
		state := errFrame.SessionState
		if r.kind == RequestConnect && c.repeatConnect(r, errFrame) {
			c.settle(r, &state)
			return nil
		}
		c.settle(r, &state)
		c.events = append(c.events, ErrorReceived{Frame: *errFrame, Cancelled: r.cancelSent && errFrame.Err().AnswersCancellation()})
		if r.kind == RequestReset {
			c.resetFailed(errFrame.Err())
		}
		return nil
	}
	if r.kind != RequestExecute {
		if f.Opcode != OpOk {
			return faultf(FaultGrammar, "a %s answers the %s request %d, which takes only Ok or Error", f.Opcode, r.kind, id)
		}
		if r.kind == RequestConnect {
			ok, err := ParseConnectOk(f.Body)
			if err != nil {
				return asFault(err)
			}
			return c.onConnectOk(r, ok)
		}
		ok, err := ParseResetOk(f.Body)
		if err != nil {
			return asFault(err)
		}
		return c.onResetOk(r, ok)
	}
	return c.handleExecuteAnswer(r, f)
}

// onConnectOk takes a Connect-Ok. A Connect naming, byte for byte, the database the connection is bound to binds it
// again, whose level is never below one read for it; any other binding starts the levels anew (push.md#schemachanged).
func (c *Conn) onConnectOk(r *request, ok ConnectOk) *ProtocolError {
	if ok.ServerGroup != nil && r.connect.Features&FeatureServerGroup == 0 {
		return faultf(FaultBody, "a Connect-Ok carries a report of a server group its Connect did not ask for")
	}
	again := c.authenticated && c.bound && r.connect.Database == c.database
	if again && ok.SchemaLevel < c.schemaLevel {
		return faultf(FaultBody, "a Connect-Ok binding the database again reports the schema level %d, below the %d already read for it", ok.SchemaLevel, c.schemaLevel)
	}
	c.authenticated = true
	c.phase = PhaseReady
	c.bound = !IsBlank(r.connect.Database)
	c.database = r.connect.Database
	c.features = r.connect.Features
	c.schemaLevel = ok.SchemaLevel
	c.serverVersion = ok.ServerVersion
	c.serverGroup = ok.ServerGroup
	// A rebinding Connect replaces the whole session: no push of the old session's subscriptions follows it.
	c.dropRoutes(nil)
	c.holdsState = false
	none := SessionState(0)
	c.settle(r, &none)
	c.events = append(c.events, ok)
	return nil
}

// onResetOk takes a Reset-Ok, whose level is never below one the connection read before it; every SchemaChanged
// after it is above it.
func (c *Conn) onResetOk(r *request, ok ResetOk) *ProtocolError {
	if ok.SchemaLevel < c.schemaLevel {
		return faultf(FaultBody, "a Reset-Ok reports the schema level %d, below the %d already read", ok.SchemaLevel, c.schemaLevel)
	}
	c.schemaLevel = ok.SchemaLevel
	c.dropRoutes(nil)
	c.holdsState = false
	none := SessionState(0)
	c.settle(r, &none)
	c.events = append(c.events, ok)
	return nil
}

func (c *Conn) handleExecuteAnswer(r *request, f Frame) *ProtocolError {
	id := r.id
	if r.annotated && f.Opcode != OpResultEnd && f.Opcode != OpMqlOk {
		return faultf(FaultGrammar, "a %s answers request %d after its StatementAnnotations, behind which only the answer's end comes", f.Opcode, id)
	}
	switch f.Opcode {
	case OpStatementAnnotations:
		annotations, err := ParseStatementAnnotations(f.Body)
		if err != nil {
			return asFault(err)
		}
		r.annotated = true
		c.events = append(c.events, annotations)
	case OpResultSchema:
		if r.decoder != nil {
			return faultf(FaultGrammar, "a second ResultSchema answers request %d", id)
		}
		schema, err := DecodeResultSchema(f.Body[4:])
		if err != nil {
			return asFault(err)
		}
		r.decoder = NewRowDecoder(schema)
		c.events = append(c.events, SchemaReceived{RequestID: id, Schema: schema})
	case OpRow:
		if r.decoder == nil {
			return faultf(FaultGrammar, "a Row answers request %d before its ResultSchema", id)
		}
		row, err := r.decoder.Decode(f.Body[4:])
		if err != nil {
			return asFault(err)
		}
		c.events = append(c.events, RowReceived{RequestID: id, Row: row, Size: len(f.Body) - 4})
	case OpResultEnd:
		if r.decoder == nil {
			return faultf(FaultGrammar, "a ResultEnd answers request %d before its ResultSchema", id)
		}
		end, err := ParseResultEnd(f.Body)
		if err != nil {
			return asFault(err)
		}
		if !r.totalCount && end.TotalCount != -1 {
			return faultf(FaultBody, "the ResultEnd of request %d carries the total count %d, which the request did not ask for", id, end.TotalCount)
		}
		state := end.SessionState
		c.settle(r, &state)
		c.events = append(c.events, ResultEnded{End: end, Cancelled: r.cancelSent && !end.StatementOutcome})
	case OpMqlOk:
		if r.decoder != nil {
			return faultf(FaultGrammar, "an MqlOk answers request %d after its ResultSchema", id)
		}
		ok, err := ParseMqlOk(f.Body)
		if err != nil {
			return asFault(err)
		}
		if ok.SubscriptionID != "" {
			if _, held := c.routes[ok.SubscriptionID]; held {
				return faultf(FaultBody, "SUBSCRIBE named the subscription %q, which the session already holds", ok.SubscriptionID)
			}
			// Routing starts, with the subscription's kind, before the next frame is read: its first push can follow.
			c.routes[ok.SubscriptionID] = ok.SubscriptionKind
		}
		state := ok.SessionState
		c.settle(r, &state)
		c.events = append(c.events, ok)
	default:
		return faultf(FaultGrammar, "an %s answers the statement %d, which takes no Ok", f.Opcode, id)
	}
	return nil
}
