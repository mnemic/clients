// SPDX-License-Identifier: Apache-2.0

package group

import (
	"bytes"
	"slices"
	"time"

	"mnemic.io/go/protocol"
)

// keptStarts is how many replaced starts of a server the client remembers, and how many that may run.
const keptStarts = 4

// place is an address the application gave: the server it leads to, whether a server of the client's group ever
// answered there, and whether its last answer told of another group or of none.
type place struct {
	address  Address
	server   *Server
	belonged bool
	foreign  bool
}

// splits reports whether the address makes the group Split.
func (p *place) splits() bool {
	return p.foreign && !p.belonged
}

// Rules is what the client knows, and what it decides by it.
type Rules struct {
	options Options
	timers  Timers
	now     time.Duration
	started bool
	closed  bool

	group protocol.UUID
	// told is set once a server told of the client's group, and alone once the only address told of none.
	told, alone bool
	epoch       int64
	revision    [16]byte
	list        []protocol.GroupServer
	hasList     bool
	// heldSince is the order in which the report that told the list arrived, and taken is set until the list was applied.
	heldSince int
	taken     bool

	places   []*place
	servers  []*Server
	believed *Server
	calls    []*Call
	// tookWrites is the server believed last to take writes, and tookEpoch the epoch it was; nil once another took over.
	tookWrites *Server
	tookEpoch  int64

	positions map[string]*position
	forgotten time.Duration

	// epochLow and listGone are since when nobody that is Up says the epoch or has the list, or never.
	epochLow, listGone time.Duration

	arrivals, checks int
	shown            []View
	decisions        []Decision
}

// NewRules is a client that knows the addresses given and nothing else.
func NewRules(options Options) *Rules {
	r := &Rules{
		options: options, timers: options.Timers, group: options.Group, epoch: -1, positions: map[string]*position{},
		forgotten: never, epochLow: never, listGone: never,
	}
	for _, address := range options.Addresses {
		s := r.learn(address)
		s.given = []Address{address}
		r.places = append(r.places, &place{address: address, server: s})
	}
	r.shown = r.view()
	return r
}

func (r *Rules) learn(at Address) *Server {
	s := &Server{at: at, begun: never, due: never}
	r.servers = append(r.servers, s)
	return s
}

// Take hands out the decisions made since the last call, in order.
func (r *Rules) Take() []Decision {
	decisions := r.decisions
	r.decisions = nil
	return decisions
}

func (r *Rules) decide(d Decision) {
	r.decisions = append(r.decisions, d)
}

// single reports whether the client works with one server as with any: it stays on its address, or its only address
// has told of no group so far, nor of one the application refuses.
func (r *Rules) single() bool {
	return r.options.Direct || (len(r.places) == 1 && !r.told && !r.split())
}

func (r *Rules) split() bool {
	return !r.options.Direct && slices.ContainsFunc(r.places, (*place).splits)
}

// Phase is the state of the group.
func (r *Rules) Phase() Phase {
	switch {
	case r.options.Direct:
		return Single
	case r.split():
		return Split
	case r.told:
		return Following
	case r.alone:
		return Single
	}
	return Finding
}

// Group is the client's group, once a server told of it.
func (r *Rules) Group() (protocol.UUID, bool) {
	return r.group, r.told
}

// Servers are the servers known, in the order the client learned of them.
func (r *Rules) Servers() []*Server {
	return r.servers
}

// Writable is the server a write would go to, or nil.
func (r *Rules) Writable() *Server {
	return r.believed
}

func (r *Rules) byID(id string) *Server {
	for _, s := range r.servers {
		if id != "" && s.ID == id {
			return s
		}
	}
	return nil
}

func (r *Rules) placeAt(address Address) *place {
	for _, p := range r.places {
		if p.address.Same(address) {
			return p
		}
	}
	return nil
}

// leads reports whether a server is reached at an address, as far as the client knows.
func (r *Rules) leads(at Address, s *Server) bool {
	if p := r.placeAt(at); p != nil {
		return p.server == s
	}
	return s.told != nil && s.told.Same(at)
}

func (r *Rules) knows(s *Server) bool {
	return slices.Contains(r.servers, s)
}

// Next is when the rules have something to do though nothing happens, or false.
func (r *Rules) Next() (time.Duration, bool) {
	next := never
	at := func(t time.Duration) {
		if t != never && (next == never || t < next) {
			next = t
		}
	}
	if r.closed || !r.started || r.single() {
		return 0, false
	}
	for _, s := range r.servers {
		if s.check == 0 && s.watch == 0 {
			at(r.checkDue(s))
		}
		if s.watch != 0 {
			at(s.pings)
		}
	}
	for _, since := range []time.Duration{r.epochLow, r.listGone} {
		if since != never {
			at(since + 2*r.timers.Heartbeat)
		}
	}
	for _, c := range r.calls {
		at(c.deadline)
		for _, paused := range c.paused {
			at(paused.until)
		}
	}
	return next, next != never
}

// Advance lets time pass until now, acting on every timer due at its own time.
func (r *Rules) Advance(now time.Duration) {
	for {
		next, ok := r.Next()
		if !ok || next > now {
			break
		}
		r.now = max(r.now, next)
		for _, s := range r.servers {
			if s.watch != 0 && s.pings <= r.now {
				s.pings = r.now + r.timers.Heartbeat
				r.decide(Decision{Action: SendPing, Server: s})
			}
		}
		r.settle()
	}
	r.now = max(r.now, now)
}

// Start is the application's first call, before it asks anything.
func (r *Rules) Start(now time.Duration) {
	r.Advance(now)
	r.started = true
	r.settle()
}

// Close ends everything: each call fails, and no later event changes anything.
func (r *Rules) Close(now time.Duration) {
	r.Advance(now)
	for _, s := range slices.Clone(r.servers) {
		r.forget(s)
	}
	r.endAll(Closed)
	r.believed, r.closed = nil, true
}

func (r *Rules) endAll(why Cause) {
	for _, call := range slices.Clone(r.calls) {
		r.end(call, why, nil)
	}
}

// Link is the connection an event was read on or failed on: its server, which is the one it was opened for until Report
// tells another, the address, the number of the check it is, 0 for one of the pool, and whether it is to carry a call
// on, which asks for no ServedHere.
type Link struct {
	Server  *Server
	Address Address
	Check   int
	Through bool
	// Pushed is set for a report that came after the connection's Connect-Ok: which server answers at the address is
	// known then.
	Pushed bool
}

// Report is a report, nil for a Connect-Ok without one, read on a connection. It returns the server that answered, nil
// when the connection is of no use, and whether the connection is now that server's watch.
func (r *Rules) Report(now time.Duration, on Link, report *protocol.GroupReport) (*Server, bool) {
	r.Advance(now)
	if r.closed {
		return nil, false
	}
	if on.Through {
		return on.Server, false
	}
	var s *Server
	var watch bool
	if r.options.Direct {
		s = r.direct(on.Server, report)
	} else {
		s, watch = r.report(on, report)
	}
	r.settle()
	return s, watch
}

// direct takes a report of the one server a client stays on.
func (r *Rules) direct(s *Server, report *protocol.GroupReport) *Server {
	r.up(s)
	r.told = report != nil
	if only := r.options.Group; only != (protocol.UUID{}) && (!r.told || report.GroupID != only) {
		r.told, s.last, s.claimed = false, nil, 0
		r.endAll(NotOneGroup)
		return nil
	}
	if !r.told {
		s.last, s.claimed = nil, 0
		return s
	}
	r.group = report.GroupID
	if report.Self >= 0 {
		s.ID = report.Servers[report.Self].ID
	}
	if s.isNewer(report) {
		r.accept(s, report)
		r.epoch = report.Epoch
	}
	return s
}

func (r *Rules) report(on Link, report *protocol.GroupReport) (*Server, bool) {
	check := on.Check != 0 && on.Server.check == on.Check
	if check {
		on.Server.check = 0
	} else if (on.Check != 0 && !on.Pushed) || (on.Pushed && !r.knows(on.Server)) {
		// The answer of a check that was given up, or a connection that a forgotten server left behind.
		return nil, false
	}
	if report == nil || (r.group != protocol.UUID{} && report.GroupID != r.group) {
		return r.another(on, report, check)
	}
	r.group, r.alone = report.GroupID, false
	r.told = true
	s := r.answering(on, report)
	if s == nil {
		// What answers at an address the server has left meanwhile says nothing about it.
		if r.knows(on.Server) && (check || has(on.Server.ring(), on.Address)) {
			r.fail(on.Server, on.Address, Opening, check)
		}
		return nil, false
	}
	for _, p := range r.places {
		if p.server == s {
			// Its server is reached now, whichever of its addresses told of another group before.
			p.foreign = false
			p.belonged = p.belonged || p.address.Same(on.Address)
		}
	}
	newer := s.isNewer(report)
	if newer {
		r.accept(s, report)
	}
	if newer || check {
		r.count(s)
		r.askTheOneBefore(s)
	}
	if check || (newer && s.state != Refused) {
		r.up(s)
	}
	if !check || s.watch != 0 {
		return s, false
	}
	// The server's own check is not needed any more when that of another found it.
	r.stopCheck(s)
	s.watch, s.pings = on.Check, r.now+r.timers.Heartbeat
	r.decide(Decision{Action: SendPing, Server: s})
	return s, true
}

// another takes an answer that tells of another group than the client's, or of none.
func (r *Rules) another(on Link, report *protocol.GroupReport, check bool) (*Server, bool) {
	s := on.Server
	if len(r.places) == 1 && report == nil && r.group == (protocol.UUID{}) {
		r.alone = true
		r.up(s)
		return s, false
	}
	if !r.knows(s) || (!check && report != nil && !s.isNewer(report)) {
		return nil, false
	}
	if p := r.placeAt(on.Address); p != nil && p.server == s {
		p.foreign = true
	}
	r.refuse(s, on.Address, anotherGroup, check)
	return nil, false
}

// answering is the server of the client's group that report comes from, read where on says: the one expected there,
// another the client knows, or one it learns of now (server-groups.md#which-server-answered). It is nil when another
// server than the list says answered at a told address.
func (r *Rules) answering(on Link, report *protocol.GroupReport) *Server {
	s := on.Server
	if report.Self < 0 {
		return r.nameless(on, report)
	}
	id := report.Servers[report.Self].ID
	named := r.byID(id)
	if on.Pushed && s.ID == id {
		return named
	}
	p := r.placeAt(on.Address)
	if p == nil {
		// A told address: only the server the list says counts there.
		if named != s {
			return nil
		}
		s.answered(on.Address)
		return s
	}
	if on.Pushed && p.server != s {
		return named
	}
	switch {
	case named == p.server && named != nil:
	case named == nil && p.server.ID == "":
		p.server.ID, named = id, p.server
	default:
		if named == nil {
			named = r.learn(p.address)
			named.ID = id
		}
		r.move(p, named)
	}
	named.at = p.address
	return named
}

// nameless is the server that wrote a report which names nobody, read where on says.
func (r *Rules) nameless(on Link, report *protocol.GroupReport) *Server {
	s := on.Server
	expected := s.ID == "" || (s.started && s.start == report.Instance) || (!s.listed && !names(report.Servers, s.ID))
	p := r.placeAt(on.Address)
	switch {
	case expected && r.knows(s):
		if !on.Pushed {
			s.answered(on.Address)
		}
		return s
	case p == nil || p.server != s:
		return nil
	}
	other := r.learn(p.address)
	r.move(p, other)
	return other
}

func names(servers []protocol.GroupServer, id string) bool {
	return slices.ContainsFunc(servers, func(s protocol.GroupServer) bool { return s.ID == id })
}

// move gives the address p to the server that answered there. The one before keeps the address the list names, though
// it be the same one, and is Suspect when it has no other; the client forgets it when the list does not name it.
func (r *Rules) move(p *place, to *Server) {
	from := p.server
	p.server = to
	to.given = append(to.given, p.address)
	from.given = slices.DeleteFunc(from.given, p.address.Same)
	if len(from.given) == 0 && !from.listed {
		r.forget(from)
		return
	}
	r.stopCheck(from)
	r.closeWatch(from)
	ring := from.ring()
	if from.at.Same(p.address) {
		from.at = ring[0]
	}
	if len(ring) == 1 && ring[0].Same(p.address) && from.state == Up {
		r.suspect(from)
	}
}

func (r *Rules) forget(s *Server) {
	r.stopCheck(s)
	r.closeWatch(s)
	r.servers = slices.DeleteFunc(r.servers, func(other *Server) bool { return other == s })
	r.decide(Decision{Action: Forget, Server: s})
}

// isNewer reports whether report is newer than the server's last (server-groups.md#when-reports-arrive).
func (s *Server) isNewer(report *protocol.GroupReport) bool {
	if s.last != nil && s.last.Instance == report.Instance {
		return report.Number > s.last.Number
	}
	return !slices.Contains(s.replaced, report.Instance)
}

// replace remembers that a start of the server was replaced by another.
func (s *Server) replace(old [8]byte) {
	if !slices.Contains(s.replaced, old) {
		s.replaced = append(s.replaced, old)
		s.replaced = s.replaced[max(0, len(s.replaced)-keptStarts):]
	}
}

// accept takes a newer report as the server's last.
func (r *Rules) accept(s *Server, report *protocol.GroupReport) {
	if !slices.Contains(s.starts, report.Instance) {
		s.starts = append(s.starts, report.Instance)
		s.starts = s.starts[max(0, len(s.starts)-keptStarts):]
	}
	if report.Self >= 0 {
		// It replaces each start heard of before it, those that named nobody too. One heard of after it may run already.
		before := slices.Index(s.starts, report.Instance)
		for _, old := range s.starts[:before] {
			s.replace(old)
		}
		s.starts = s.starts[before:]
		s.start, s.started = report.Instance, true
	}
	r.arrivals++
	claims := report.Flags&protocol.GroupTakesWrites != 0
	if !claims {
		s.claimed = 0
	} else if s.claimed == 0 || s.last.Epoch != report.Epoch {
		s.claimed = r.arrivals
	}
	s.last, s.arrived = report, r.arrivals
	if report.Epoch >= r.epoch && report.Writable >= 0 {
		if named := r.byID(report.Servers[report.Writable].ID); named != nil && named.state == Down {
			named.due, named.step = r.now, 0
		}
	}
}

// count takes what a server said last into the epoch and the list of the group. A check that brings back a known report
// does so too, since both may have started again without the server.
func (r *Rules) count(s *Server) {
	r.epoch = max(r.epoch, s.last.Epoch)
	if !r.hasList || bytes.Compare(s.last.Revision[:], r.revision[:]) > 0 {
		r.hold(s)
	}
}

// askTheOneBefore has the server that took writes asked for a sign of life when teller, whose report was just taken, names
// another in a higher epoch: that one may have frozen or been cut off, and what is under way there would wait for its next
// Ping otherwise. One that said so itself has just answered.
func (r *Rules) askTheOneBefore(teller *Server) {
	before := r.tookWrites
	if before == nil || r.epoch <= r.tookEpoch {
		return
	}
	if next := r.namedID(); next == "" || next == before.ID {
		return
	}
	r.tookWrites = nil
	if teller != before && (before.state == Up || before.state == Suspect) {
		r.decide(Decision{Action: ProbeShort, Server: before})
	}
}

// hold follows the list of a server's last report.
func (r *Rules) hold(s *Server) {
	r.revision, r.list, r.hasList, r.heldSince, r.taken = s.last.Revision, s.last.Servers, true, s.arrived, true
}

func (r *Rules) up(s *Server) {
	s.state, s.everUp, s.refusal, s.failure = Up, true, None, None
	s.due, s.step = never, 0
}

// Pong is the round trip a server's watch measured.
func (r *Rules) Pong(now time.Duration, s *Server, roundTrip time.Duration) {
	r.Advance(now)
	if r.closed || s.state != Up {
		return
	}
	if !s.measured {
		s.measured, s.roundTrip = true, roundTrip
	} else {
		s.roundTrip += (roundTrip - s.roundTrip) / 5
	}
	r.settle()
}

// InUse is the number of connections in use on a server from now on.
func (r *Rules) InUse(s *Server, n int) {
	s.inUse = n
}

// Failed is a failure on a connection, call's own when call is not nil.
func (r *Rules) Failed(now time.Duration, on Link, by Cause, call *Call) {
	r.Advance(now)
	if r.closed {
		return
	}
	s := on.Server
	mine := call != nil && slices.Contains(r.calls, call) && call.server == s && call.through == on.Through
	check := on.Check != 0 && s.check == on.Check
	switch {
	case on.Through:
		if mine {
			call.carriers = append(call.carriers, s)
			call.server = nil
		}
	case r.single():
		s.failure, s.failedAt = by, r.now
		if mine {
			r.end(call, by, s)
		}
	default:
		if mine {
			r.failedCall(call, by)
		}
		if by == ConnectRefused || (by == ConnectBusy && !check) {
			break
		}
		if r.knows(s) && (on.Check == 0 || check || s.watch == on.Check) {
			if check {
				s.check = 0
			}
			if by == ConnectBusy && s.state == Up {
				r.checkLater(s)
				break
			}
			r.fail(s, on.Address, by, check)
		}
	}
	r.settle()
}

// fail is a failure on a server at an address, of a check that ran there or of any other connection.
func (r *Rules) fail(s *Server, at Address, by Cause, check bool) {
	switch {
	case by == Credentials || by == Certificate:
		r.saysNothing(s, at)
		r.refuse(s, at, by, check)
	case by == WatchEnded:
		s.watch = 0
	case check:
		s.failure, s.failedAt = by, r.now
		s.turn(at)
		if s.state == Up {
			r.suspect(s)
			return
		}
		if s.state != Down {
			s.step = 0
			r.off(s)
			s.state = Down
		}
		r.checkLater(s)
		r.saysNothing(s, at)
	case s.state == Up:
		s.failure, s.failedAt = by, r.now
		r.suspect(s)
	}
}

// checkLater has a server without a watch checked after a wait that doubles each time.
func (r *Rules) checkLater(s *Server) {
	if s.step == 0 {
		s.step = r.timers.DownFirst
	} else {
		s.step = min(2*s.step, r.timers.DownMost)
	}
	s.due = r.now + time.Duration(float64(s.step)*r.options.Wait())
}

// saysNothing forgets that an address told of another group: it stopped answering, or refuses the user now.
func (r *Rules) saysNothing(s *Server, at Address) {
	if p := r.placeAt(at); p != nil && p.server == s {
		p.foreign = false
	}
}

// off is what a server loses that gets no work until it answered again.
func (r *Rules) off(s *Server) {
	r.closeWatch(s)
	s.measured, s.roundTrip = false, 0
	if s.everUp && s.state != Down && s.state != Refused {
		r.decide(Decision{Action: CloseIdle, Server: s})
	}
}

func (r *Rules) suspect(s *Server) {
	// Checked at once, also when its new watch was to wait.
	s.state, s.due, s.step = Suspect, never, 0
	r.closeWatch(s)
	r.decide(Decision{Action: Probe, Server: s})
}

func (r *Rules) refuse(s *Server, at Address, why Cause, check bool) {
	if s.state == Refused && !check {
		// Its next check is due already, and must not wait for as long as another connection repeats this.
		return
	}
	r.off(s)
	s.state, s.refusal, s.refusedAt, s.failure, s.failedAt = Refused, why, r.now, why, r.now
	s.due, s.step = r.now+r.timers.Refused, 0
	s.turn(at)
}

func (r *Rules) stopCheck(s *Server) {
	if s.check != 0 {
		r.decide(Decision{Action: StopCheck, Server: s, Check: s.check})
		s.check = 0
	}
}

func (r *Rules) closeWatch(s *Server) {
	if s.watch != 0 {
		s.watch = 0
		r.decide(Decision{Action: CloseWatch, Server: s})
	}
}

// settle works the whole state out again.
func (r *Rules) settle() {
	if r.closed {
		return
	}
	if !r.options.Direct {
		r.applyList()
		if r.startAgain() {
			r.applyList()
		}
	}
	r.believe()
	r.moveCalls()
	if r.started && !r.single() {
		for _, s := range r.servers {
			if s.check == 0 && s.watch == 0 && r.checkDue(s) <= r.now {
				r.checks++
				s.check, s.begun, s.due = r.checks, r.now, never
				r.decide(Decision{Action: Check, Server: s, Address: s.at, Check: s.check})
			}
		}
	}
	if view := r.view(); !slices.EqualFunc(view, r.shown, sameView) {
		r.shown = view
		r.decide(Decision{Action: Changed})
	}
}

// checkDue is when the next check of a server without one begins: at once, or when a Down or a Refused one waited
// enough, and never before the gap between two checks has passed.
func (r *Rules) checkDue(s *Server) time.Duration {
	due := r.now
	if s.due != never {
		due = s.due
	}
	if s.begun != never {
		due = max(due, s.begun+r.timers.CheckGap)
	}
	return due
}

// applyList brings the servers in line with the list the client holds.
func (r *Rules) applyList() {
	if !r.hasList {
		return
	}
	for i := range r.list {
		entry := &r.list[i]
		told := Address{entry.Host, int(entry.Port)}
		s := r.byID(entry.ID)
		// A given address where nobody named itself is the listed server's at once, unless the one there said so later than
		// the list. What it told of another group counts no more when the listed one answers elsewhere.
		if p := r.placeAt(told); p != nil && p.server.ID == "" && p.server.arrived <= r.heldSince {
			if s == nil {
				s = p.server
				s.ID = entry.ID
			} else {
				from := p.server
				p.server, p.foreign = s, p.foreign && s.state != Up
				s.given = append(s.given, p.address)
				r.forget(from)
			}
		}
		if s == nil {
			s = r.learn(told)
			s.ID = entry.ID
		}
		if s.told == nil || !s.told.Same(told) {
			moved := s.told != nil
			s.told = &told
			if ring := s.ring(); !has(ring, s.at) {
				s.at = ring[0]
			}
			if moved && s.state != Up {
				s.at, s.due = s.ring()[0], r.now
				r.stopCheck(s)
			}
		}
		if r.taken && s.last != nil && s.last.Self < 0 {
			// What answered last named nobody, and may be another server than the one the list names now.
			r.stopCheck(s)
			r.closeWatch(s)
			s.due = r.now
		}
		s.listed, s.fingerprint = true, nil
		if r.options.TrustsFingerprints && entry.HasFingerprint {
			s.fingerprint = &entry.Fingerprint
		}
	}
	r.taken = false
	for _, s := range slices.Clone(r.servers) {
		if !s.listed || names(r.list, s.ID) {
			continue
		}
		if len(s.given) == 0 {
			r.forget(s)
			continue
		}
		s.listed, s.told, s.fingerprint = false, nil, nil
		if !has(s.given, s.at) {
			s.at = s.given[0]
		}
		if s.state == Up {
			r.decide(Decision{Action: CloseIdle, Server: s})
		}
	}
}

// startAgain gives up an epoch, or a list, that nobody who is Up has told for two heartbeats, and reports whether it
// did (server-groups.md#who-takes-writes).
func (r *Rules) startAgain() bool {
	epoch, writer, held, anyUp := int64(-1), int64(-1), false, false
	for _, s := range r.servers {
		if s.state != Up || s.last == nil {
			continue
		}
		anyUp = true
		epoch = max(epoch, s.last.Epoch)
		if s.says(protocol.GroupTakesWrites) {
			writer = max(writer, s.last.Epoch)
		}
		held = held || s.last.Revision == r.revision
	}
	long := func(since *time.Duration, lasts bool) bool {
		if !lasts {
			*since = never
			return false
		}
		if *since == never {
			*since = r.now
		}
		if r.now < *since+2*r.timers.Heartbeat {
			return false
		}
		*since = never
		return true
	}
	again := false
	if long(&r.epochLow, writer >= 0 && writer == epoch && writer < r.epoch) {
		r.epoch, r.positions, r.forgotten = writer, map[string]*position{}, r.now
		r.holdNewest(func(s *Server) bool { return s.last.Epoch == writer })
		r.listGone, again = never, true
	}
	if !again && long(&r.listGone, r.hasList && anyUp && !held) {
		r.holdNewest(func(*Server) bool { return true })
		again = true
	}
	return again
}

// holdNewest holds the newest list of the servers that are Up and those counts.
func (r *Rules) holdNewest(counts func(*Server) bool) {
	r.hasList = false
	for _, s := range r.servers {
		if s.state == Up && s.last != nil && counts(s) && (!r.hasList || bytes.Compare(s.last.Revision[:], r.revision[:]) > 0) {
			r.hold(s)
		}
	}
}

// believe works out which server takes writes: the one believed so far while it says so in the highest epoch, or else
// the one that says so first (server-groups.md#who-takes-writes).
func (r *Rules) believe() {
	if r.believed != nil && r.knows(r.believed) && r.claims(r.believed) {
		r.tookEpoch = r.epoch
		return
	}
	r.believed = nil
	for _, s := range r.servers {
		if r.claims(s) && (r.believed == nil || s.claimed < r.believed.claimed) {
			r.believed = s
		}
	}
	if r.believed == nil {
		return
	}
	r.tookWrites, r.tookEpoch = r.believed, r.epoch
	// Nothing needs to be carried on any more.
	for _, s := range r.servers {
		if s.carries {
			s.carries = false
			r.decide(Decision{Action: CloseThrough, Server: s})
		}
	}
}

// View is what the application is shown, and the same for the text of an error.
func (r *Rules) View() []View {
	view := r.view()
	for i := range view {
		s := view[i].Server
		view[i].Measured, view[i].RoundTrip = s.measured, s.roundTrip
		view[i].Failure, view[i].FailedFor = s.failure, r.now-s.failedAt
	}
	return view
}

func (r *Rules) view() []View {
	view := make([]View, len(r.servers))
	for i, s := range r.servers {
		view[i] = View{Server: s, ID: s.ID, Address: s.at, State: s.state, TakesWrites: s == r.believed}
		if s.last != nil {
			view[i].HasReport, view[i].Epoch, view[i].StalenessMs, view[i].Reason = true, s.last.Epoch, s.last.StalenessMs, s.last.Reason
		}
	}
	return view
}

func sameView(a, b View) bool {
	return a == b
}
