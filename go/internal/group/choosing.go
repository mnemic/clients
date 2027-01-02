// SPDX-License-Identifier: Apache-2.0

package group

import (
	"math"
	"slices"
	"strings"
	"time"

	"mnemic.io/go/protocol"
)

// Reads says where a call may go (server-groups.md#choose-where-reads-go).
type Reads uint8

// Where a call may go. Any but Writable makes it a declared read.
const (
	Writable Reads = iota
	PreferWritable
	ReadOnly
	PreferReadOnly
	Nearest
)

// Call is one attempt that asks for a server. Its exported fields are the asker's, set before Choose, which adds to them
// what the attempt before it failed on; the rest is the Rules' own.
type Call struct {
	Reads Reads
	// Stale is set for a read that may be up to StalenessMs old; without it a declared read is current.
	Stale       bool
	StalenessMs uint32
	// After is a position the read must have reached, or nil, and Database the one the call works in.
	After    *Position
	Database string
	// FailedOn are the servers the work failed on before, those that did not open its connection too.
	FailedOn []*Server
	// OnWritable sends a declared read to the server that takes writes, since one that only reads refused its user.
	OnWritable bool
	// GoesOnFrom is the attempt before, whose end Ended was told of, or nil for the first.
	GoesOnFrom *Call
	// Draw are two numbers drawn from 0 up to 1, 1 not included.
	Draw [2]float64

	// server is the one given and at its address, nil while the call waits; writes is set when it was given as the one
	// that takes writes, and carriers are those that did not carry the call on.
	server          *Server
	at              Address
	through, writes bool
	waits           bool
	carriers        []*Server
	// restarted is set once the call's time to choose started again, or when it may not.
	deadline  time.Duration
	restarted bool
	// before is what the attempts of the call's work came to that ended before it, and since Ended its own too.
	before history
	// refuser is the first server that only reads and refused the call's user or its Connect, and refusal which of the
	// two; refusedBy are those that refused its Connect, which it does not ask again.
	refuser   *Server
	refusal   Cause
	refusedBy []*Server
	// paused are the servers it asks only once a pause is over: those its work failed on, and those that refused its
	// Connect for now. pause is the step the last pause of the latter was drawn from.
	paused []pausedServer
	pause  time.Duration
}

type pausedServer struct {
	server *Server
	until  time.Duration
	// busy is set for one that refused the call's Connect for now.
	busy bool
}

// history is what the attempts of a call's work came to so far (server-groups.md#how-often-it-is-sent-again).
type history struct {
	// conflicts counts the attempts that ended in a conflict or for a lack of resources. changes counts those in a row
	// whose server changed or went away, up to the next conflict, and until is when the time of that row ends. unwritten
	// counts those in a row of which nothing was written, which share deadline and restarted.
	conflicts, changes, unwritten int
	until, deadline               time.Duration
	restarted                     bool
	// pausedUntil is when the servers the work failed on may be asked again.
	pausedUntil time.Duration
}

// pauses reports whether the call waits before it asks a server again.
func (c *Call) pauses(s *Server) bool {
	return slices.ContainsFunc(c.paused, func(p pausedServer) bool { return p.server == s })
}

// Given is the server the call was given, its address, and whether it is to carry the call on; nil while the call waits.
func (c *Call) Given() (*Server, Address, bool) {
	return c.server, c.at, c.through
}

func (c *Call) mayWrite() bool { return c.Reads != ReadOnly || c.OnWritable }

func (c *Call) mayRead() bool { return c.Reads != Writable && !c.OnWritable }

// Choose asks for a server for call. The next Give that names it is the answer, and later ones change it, until Left.
func (r *Rules) Choose(now time.Duration, call *Call) {
	r.Advance(now)
	if r.closed {
		r.decide(Decision{Action: Give, Call: call, End: Closed})
		return
	}
	call.goesOn()
	call.deadline = r.now + r.timers.Select
	switch before := &call.before; {
	case before.changes != 0:
		// The row has one time, which no move starts again.
		call.deadline, call.restarted = before.until, true
	case before.unwritten != 0:
		call.deadline, call.restarted = before.deadline, before.restarted
	}
	if call.before.pausedUntil > r.now {
		for _, s := range call.FailedOn {
			call.paused = append(call.paused, pausedServer{server: s, until: call.before.pausedUntil})
		}
	}
	r.started = true
	r.calls = append(r.calls, call)
	r.settle()
}

// goesOn takes over what the attempt before the call left behind, and lets go of it.
func (c *Call) goesOn() {
	from := c.GoesOnFrom
	if from == nil {
		return
	}
	c.GoesOnFrom, c.before, c.OnWritable = nil, from.before, c.OnWritable || from.OnWritable
	for _, s := range from.FailedOn {
		c.failsOn(s)
	}
}

// failsOn counts s among the servers the call's work failed on.
func (c *Call) failsOn(s *Server) {
	if !slices.Contains(c.FailedOn, s) {
		c.FailedOn = append(slices.Clone(c.FailedOn), s)
	}
}

// Ended takes the end of the attempt of call, which had its connection, and what follows it, one of Again, ServerChanged,
// Uncounted and OnWritable. It reports whether another attempt follows, whose call goes on from this one, and the pause,
// a part of its step that unit is, a number drawn from 0 up to 1. After Again the caller waits it out. After any other it
// asks for a server at once: the pause is then for the servers the work failed on, and the call has another in the moment
// that one fits (server-groups.md#how-often-it-is-sent-again). The limits are for conflicts, and with one attempt nothing
// that ran runs again.
func (r *Rules) Ended(now time.Duration, call *Call, next Next, unit float64, limits Limits) (pause time.Duration, again bool) {
	r.Advance(now)
	h := &call.before
	switch next {
	case Again:
		if h.conflicts+1 >= limits.Attempts {
			return 0, false
		}
		*h = history{conflicts: h.conflicts + 1}
		return limits.Pause(h.conflicts, unit), true
	case ServerChanged:
		until := h.until
		if h.changes == 0 {
			until = r.now + r.timers.Select
		}
		if limits.Attempts == 1 || until <= r.now {
			return 0, false
		}
		*h = history{conflicts: h.conflicts, changes: h.changes + 1, until: until}
		pause = r.timers.Limits().Pause(h.changes, unit)
	case Uncounted:
		// The connection may only have been idle for too long. When the next one has ended too, the server may end each as it
		// begins, and is not to be stormed.
		if h.unwritten != 0 {
			pause = r.timers.Limits().Pause(h.unwritten, unit)
		}
		h.unwritten, h.deadline, h.restarted = h.unwritten+1, call.deadline, call.restarted
	case OnWritable:
		call.OnWritable, h.unwritten, h.pausedUntil = true, 0, 0
		call.failedOnGiven()
		return 0, true
	default:
		return 0, false
	}
	h.pausedUntil = r.now + pause
	call.failedOnGiven()
	return pause, true
}

// failedOnGiven counts the server the call was given among those its work failed on.
func (c *Call) failedOnGiven() {
	if c.server != nil {
		c.failsOn(c.server)
	}
}

// Pause is how long work waits after its attempt numbered attempt, counted from 1, that ended so.
func (l Limits) Pause(attempt int, unit float64) time.Duration {
	step := l.PauseMost
	if doublings := attempt - 1; doublings < 30 && l.PauseFirst<<doublings > 0 {
		step = min(step, l.PauseFirst<<doublings)
	}
	return time.Duration(float64(step) * unit)
}

// Left says that call has its connection, or that its caller gave up: nothing moves it any more.
func (r *Rules) Left(call *Call) {
	r.calls = slices.DeleteFunc(r.calls, func(c *Call) bool { return c == call })
}

// moveCalls gives each call that has no connection yet the server it is to go to now.
func (r *Rules) moveCalls() {
	for _, call := range slices.Clone(r.calls) {
		r.choose(call)
	}
}

func (r *Rules) choose(call *Call) {
	over := !r.single() && call.deadline <= r.now
	call.paused = slices.DeleteFunc(call.paused, func(p pausedServer) bool { return p.until <= r.now && !over })
	if call.server != nil {
		if r.keeps(call) {
			if over {
				r.end(call, Opening, call.server)
			}
			return
		}
		r.release(call)
	}
	switch {
	case r.ofAnother(call):
		r.end(call, After, nil)
		return
	case r.single():
		r.give(call, r.servers[0], false)
		return
	case r.split():
		r.end(call, NotOneGroup, nil)
		return
	case !slices.ContainsFunc(r.servers, func(s *Server) bool { return s.state != Refused }):
		if s := r.latestRefusal(); s != nil {
			r.end(call, s.refusal, s)
		} else {
			r.end(call, NotOneGroup, nil)
		}
		return
	}
	if call.refusedBy != nil && !slices.ContainsFunc(r.servers, func(s *Server) bool { return r.serves(s, call) }) {
		// The server that takes writes has the last word.
		call.OnWritable = true
	}
	s, through := r.pick(call), false
	if s == nil {
		s, through = r.carrier(call), true
	}
	switch {
	case s != nil && over && call.before != (history{}):
		r.end(call, Last, nil)
	case s != nil && over:
		r.end(call, Opening, s)
	case s != nil:
		r.give(call, s, through)
	case over:
		r.end(call, NoServerAnswered, nil)
	case !call.waits:
		r.wait(call)
	}
}

func (r *Rules) give(call *Call, s *Server, through bool) {
	call.server, call.at, call.through, call.waits = s, s.at, through, false
	call.writes = !through && r.claims(s)
	s.carries = s.carries || through
	r.decide(Decision{Action: Give, Call: call, Server: s, Address: s.at, Through: through})
}

// wait has a call wait. The first of those that wait has every Down server checked as if it had just failed. The others
// change nothing, or a client with many calls would never let a server's waits grow.
func (r *Rules) wait(call *Call) {
	first := !slices.ContainsFunc(r.calls, func(c *Call) bool { return c.waits })
	call.waits = true
	r.decide(Decision{Action: Give, Call: call})
	if !first {
		return
	}
	for _, s := range r.servers {
		if s.state == Down {
			s.due, s.step = r.now, 0
		}
	}
}

// end ends a call without a server. NoServerAnswered stands for a call whose time is over: the reason is worked out here.
func (r *Rules) end(call *Call, why Cause, s *Server) {
	if why == NoServerAnswered {
		busy := -1
		for i := range call.paused {
			if call.paused[i].busy {
				busy = i
			}
		}
		waitsOut := busy < 0 && len(call.paused) != 0
		if waitsOut {
			// Its time is over, and with it the pause.
			call.paused = nil
		}
		switch refused := r.latestRefusal(); {
		case busy >= 0:
			why, s = ConnectBusy, call.paused[busy].server
		case waitsOut && r.pick(call) != nil:
			why = Last
		case call.refuser != nil:
			why, s = call.refusal, call.refuser
		case slices.ContainsFunc(r.servers, func(s *Server) bool { return s.state == Up }):
			why = NoWritableServer
			if call.Reads != Writable {
				why = NoReadableServer
			}
		case refused != nil:
			why, s = refused.refusal, refused
		}
	}
	r.Left(call)
	call.server, call.waits = nil, false
	r.decide(Decision{Action: Give, Call: call, Server: s, End: why})
}

// latestRefusal is the server that refused the user or whose certificate was not trusted last, or nil.
func (r *Rules) latestRefusal() *Server {
	var latest *Server
	for _, s := range r.servers {
		if s.state == Refused && s.refusal != anotherGroup && (latest == nil || s.refusedAt >= latest.refusedAt) {
			latest = s
		}
	}
	return latest
}

// release takes back the server a call was given, which stopped fitting. The call's time starts again, once, when that
// server lost its right to take writes, and not when it only failed.
func (r *Rules) release(call *Call) {
	if call.writes && !call.restarted && !(call.server.says(protocol.GroupTakesWrites) && call.server.last.Epoch == r.epoch) {
		call.restarted, call.deadline = true, r.now+r.timers.Select
	}
	call.server, call.through = nil, false
}

// failedCall takes a failure of the connection opened for a call.
func (r *Rules) failedCall(call *Call, by Cause) {
	s := call.server
	switch by {
	case ConnectRefused:
		// A server that only reads may not have a database yet that was made a moment ago.
		if !call.mayRead() || call.writes {
			r.end(call, by, s)
			return
		}
		call.refusedBy = append(call.refusedBy, s)
	case Credentials:
		if !call.mayRead() || call.writes {
			r.end(call, by, s)
			return
		}
		call.OnWritable = true
	case ConnectBusy:
		if call.pause == 0 {
			call.pause = r.timers.PauseFirst
		} else {
			call.pause = min(2*call.pause, r.timers.PauseMost)
		}
		call.paused = append(call.paused, pausedServer{server: s, until: r.now + time.Duration(float64(call.pause)*r.options.Wait()), busy: true})
	}
	if (by == Credentials || by == ConnectRefused) && call.refuser == nil {
		call.refuser, call.refusal = s, by
	}
	call.failsOn(s)
	call.server = nil
}

// keeps reports whether the server a call was given still fits it.
func (r *Rules) keeps(call *Call) bool {
	switch {
	case r.ofAnother(call):
		return false
	case r.single():
		return true
	case r.split() || !r.knows(call.server) || !r.leads(call.at, call.server):
		return false
	case call.through:
		return r.carriesOn(call.server)
	}
	return call.mayWrite() && (call.server == r.believed || (r.claims(call.server) && slices.Contains(call.FailedOn, r.believed))) ||
		call.mayRead() && r.serves(call.server, call)
}

// ofAnother reports whether a call reads after a position of another group or database, or on a server without a group.
func (r *Rules) ofAnother(call *Call) bool {
	if call.After == nil {
		return false
	}
	if r.group == (protocol.UUID{}) || (r.options.Direct && !r.told) {
		return r.servers[0].state == Up
	}
	return !call.After.IsOf(r.group, call.Database)
}

// claims reports whether a server is Up and says that it takes writes in the highest epoch.
func (r *Rules) claims(s *Server) bool {
	return s.state == Up && s.says(protocol.GroupTakesWrites) && s.last.Epoch == r.epoch
}

// serves reports whether a server that only reads can answer a declared read.
func (r *Rules) serves(s *Server, call *Call) bool {
	if slices.Contains(call.refusedBy, s) || s.state != Up || !s.listed || s.last == nil || s.last.Epoch != r.epoch || s.says(protocol.GroupTakesWrites) {
		return false
	}
	if !call.Stale {
		return s.says(protocol.GroupServesCurrentReads)
	}
	return s.says(protocol.GroupServesStaleReads) && s.last.StalenessMs != protocol.StalenessUnknown &&
		s.last.StalenessMs <= max(call.StalenessMs, uint32(r.timers.StaleFloor/time.Millisecond))
}

// pick is the server a call goes to, or nil: the ones it failed on before count only when no other fits.
func (r *Rules) pick(call *Call) *Server {
	for _, failed := range []bool{false, true} {
		var writer *Server
		var readers []*Server
		for _, s := range r.servers {
			switch {
			case slices.Contains(call.FailedOn, s) != failed || call.pauses(s):
			case call.mayWrite() && r.claims(s):
				if writer == nil || s == r.believed || (writer != r.believed && s.claimed < writer.claimed) {
					writer = s
				}
			case call.mayRead() && r.serves(s, call):
				readers = append(readers, s)
			}
		}
		if writer != nil {
			switch {
			case call.Reads == Nearest && call.mayRead() && len(call.FailedOn) == 0:
				readers = append(readers, writer)
			case call.Reads == PreferReadOnly && len(call.FailedOn) == 0 && len(readers) != 0:
			default:
				return writer
			}
		}
		if len(readers) != 0 {
			return r.draw(readers, call.Draw)
		}
	}
	return nil
}

// carrier is a server that may carry a call on to the one that takes writes, or nil: the ones the call failed on before
// count only when no other may.
func (r *Rules) carrier(call *Call) *Server {
	if !call.mayWrite() {
		return nil
	}
	for _, failed := range []bool{false, true} {
		var carriers []*Server
		for _, s := range r.servers {
			if r.carriesOn(s) && slices.Contains(call.FailedOn, s) == failed && !slices.Contains(call.carriers, s) && !call.pauses(s) {
				carriers = append(carriers, s)
			}
		}
		if len(carriers) != 0 {
			return r.draw(carriers, call.Draw)
		}
	}
	return nil
}

// carriesOn reports whether a server may carry work on: the one that takes writes is named, and cannot be reached.
func (r *Rules) carriesOn(s *Server) bool {
	if r.believed != nil || s.state != Up || !s.listed || s.last == nil || s.last.Epoch != r.epoch {
		return false
	}
	named := r.named()
	return named != nil && (named.state == Down || named.state == Refused)
}

// named is the server that the newest report of the highest epoch names as taking writes, or nil.
func (r *Rules) named() *Server {
	return r.byID(r.namedID())
}

// namedID is the name of that server, which the client may not know yet, or empty.
func (r *Rules) namedID() string {
	var newest *Server
	for _, s := range r.servers {
		if s.last != nil && s.last.Epoch == r.epoch && (newest == nil || s.arrived > newest.arrived) {
			newest = s
		}
	}
	if newest == nil || newest.last.Writable < 0 {
		return ""
	}
	return newest.last.Servers[newest.last.Writable].ID
}

// draw keeps those of servers that are about as fast as the fastest, draws two of them, and takes the one with fewer
// connections in use.
func (r *Rules) draw(servers []*Server, numbers [2]float64) *Server {
	limit := time.Duration(math.MaxInt64)
	for _, s := range servers {
		if s.measured {
			limit = min(limit, s.roundTrip+r.timers.LatencyWindow)
		}
	}
	servers = slices.DeleteFunc(servers, func(s *Server) bool { return s.measured && s.roundTrip > limit })
	slices.SortFunc(servers, func(a, b *Server) int { return strings.Compare(a.ID, b.ID) })
	n := len(servers)
	if n == 1 {
		return servers[0]
	}
	first, second := int(numbers[0]*float64(n)), int(numbers[1]*float64(n-1))
	if second >= first {
		second++
	}
	if servers[second].inUse < servers[first].inUse {
		return servers[second]
	}
	return servers[first]
}
