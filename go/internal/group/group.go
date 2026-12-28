// SPDX-License-Identifier: Apache-2.0

// Package group keeps what a client knows of several servers that hold the same data, and decides by it: which server a
// call goes to, which are checked, and what is sent again (server-groups.md#the-rules). It has no I/O, clock, goroutine
// or randomness of its own: events go in with the time, and decisions come out. After each event the whole state is
// worked out again from what is known, so no rule depends on the order in which events happened to be handled.
//
// Rules is not safe for concurrent use: its owner holds a lock around each call and carries the decisions out in order
// once it let the lock go.
package group

import (
	"net"
	"strconv"
	"time"

	"mnemic.io/go/protocol"
)

// Address is where a server listens, an IPv6 host without its brackets.
type Address struct {
	Host string
	Port int
}

// String is host:port, an IPv6 host in brackets.
func (a Address) String() string {
	return net.JoinHostPort(a.Host, strconv.Itoa(a.Port))
}

// Same reports whether two addresses are one.
func (a Address) Same(b Address) bool {
	return a.Port == b.Port && protocol.SameHost(a.Host, b.Host)
}

// Timers are the times and limits the rules run by (server-groups.md#timers).
type Timers struct {
	Heartbeat, CheckGap, DownFirst, DownMost, Refused, Select, LatencyWindow, StaleFloor, PauseFirst, PauseMost time.Duration

	Attempts int
}

// Limits are how often work whose attempts end in conflicts runs, the first attempt included, and how long it pauses
// before it runs again: the application's own for a transaction function.
type Limits struct {
	Attempts              int
	PauseFirst, PauseMost time.Duration
}

// Limits are those of work the application set none for.
func (t *Timers) Limits() Limits {
	return Limits{Attempts: t.Attempts, PauseFirst: t.PauseFirst, PauseMost: t.PauseMost}
}

// DefaultTimers are the times of the manual.
func DefaultTimers() Timers {
	return Timers{
		Heartbeat: 10 * time.Second, CheckGap: 500 * time.Millisecond, DownFirst: 500 * time.Millisecond, DownMost: 10 * time.Second,
		Refused: 10 * time.Second, Select: 15 * time.Second, LatencyWindow: 15 * time.Millisecond, StaleFloor: 2 * time.Second,
		PauseFirst: 20 * time.Millisecond, PauseMost: time.Second, Attempts: 5,
	}
}

// Options are what the application set.
type Options struct {
	// Addresses are the given ones, in the application's order.
	Addresses []Address
	// Direct stays on the one address given.
	Direct bool
	// Group is the only group accepted, or zero.
	Group protocol.UUID
	// OwnWrites sends a declared read with the highest position known.
	OwnWrites bool
	// TrustsFingerprints says that the application trusts servers by their certificates' fingerprints.
	TrustsFingerprints bool
	Timers             Timers
	// Wait draws the part of its step, 0.5 to 1, that the check of a Down server waits.
	Wait func() float64
}

// State is the state of one server (server-groups.md#states).
type State uint8

// The states of a server.
const (
	New State = iota
	Up
	Suspect
	Down
	Refused
)

// String names the state.
func (s State) String() string {
	return [...]string{"New", "Up", "Suspect", "Down", "Refused"}[s]
}

// Phase is the state of the whole group.
type Phase uint8

// The states of the group.
const (
	Finding Phase = iota
	Single
	Following
	Split
)

// String names the state.
func (p Phase) String() string {
	return [...]string{"Finding", "Single", "Following", "Split"}[p]
}

// Cause is what failed on a server, or why a call ends without one.
type Cause uint8

// What fails.
const (
	None Cause = iota
	// Opening is a connection that could not be opened.
	Opening
	// Ping is a watch that got no Pong in time.
	Ping
	// Ended is a connection that ended in use.
	Ended
	// WatchEnded is a watch that ended while nothing was asked of it.
	WatchEnded
	// Credentials is a server that refused the sign-in, and Certificate one whose certificate is not trusted.
	Credentials
	Certificate
	// ConnectRefused is a call's Connect that the server refused for good, for another reason than the user, such as a
	// database it does not have. It says nothing about the server.
	ConnectRefused
	// ConnectBusy is a Connect the server refused for now, as when its places are taken. It says nothing about a server
	// that is Up either.
	ConnectBusy

	// The rest only ends calls: the codes of the client's own errors, a position of another group or database, a closed
	// pool, and Last for the failure that ended the last attempt of the call's work, on a server that still fits.
	NoWritableServer
	NoReadableServer
	NoServerAnswered
	NotOneGroup
	After
	Closed
	Last

	// anotherGroup refuses a server that tells of another group or of none.
	anotherGroup
)

// String is the kit's name of the cause.
func (c Cause) String() string {
	return [...]string{"", "opening", "ping", "ended", "watchEnded", "credentials", "certificate", "connectRefused", "connectBusy", "NO_WRITABLE_SERVER",
		"NO_READABLE_SERVER", "NO_SERVER_ANSWERED", "SERVERS_NOT_ONE_GROUP", "after", "closed", "last", "another group"}[c]
}

const never = time.Duration(-1)

// Server is one server the client knows. Its owner uses it as a key and reads it only under the lock of the Rules.
type Server struct {
	// ID is its name in the group, empty until it named itself or the list did.
	ID string
	// given are the application's addresses that lead to it, in the order found, and told the one the list names.
	given []Address
	told  *Address
	// at is the address in use, the one that answered last or the next to try.
	at          Address
	fingerprint *[32]byte
	listed      bool

	state State
	last  *protocol.GroupReport
	// start is the last start of the server that named itself, starts are that one and those heard of after it, in the
	// order they were heard of, and replaced those before it, the newest last.
	start    [8]byte
	started  bool
	starts   [][8]byte
	replaced [][8]byte
	// arrived orders the newest reports of all servers, and claimed when this one began to say that it takes writes in
	// its epoch; 0 while it does not.
	arrived, claimed int

	// check is the number of the check that runs, or 0; begun is when the last one began; due is when the next begins,
	// for a Down or a Refused server, and step how long that waited.
	check int
	begun time.Duration
	due   time.Duration
	step  time.Duration
	// watch is the number of the check whose connection is the server's watch, or 0, and pings when that next sends a
	// Ping.
	watch int
	pings time.Duration
	// carries is set while connections to the server may carry work on to another.
	carries bool

	measured  bool
	roundTrip time.Duration
	inUse     int
	everUp    bool

	failure   Cause
	failedAt  time.Duration
	refusal   Cause
	refusedAt time.Duration
}

// Address is the address in use.
func (s *Server) Address() Address { return s.at }

// State is the server's state.
func (s *Server) State() State { return s.state }

// LastFailure is how the server failed last, or None once it answered since.
func (s *Server) LastFailure() Cause { return s.failure }

// Fingerprint is the fingerprint of the list the client trusts for the server, or nil.
func (s *Server) Fingerprint() *[32]byte { return s.fingerprint }

// Report is the newest report of the server, or nil.
func (s *Server) Report() *protocol.GroupReport { return s.last }

// AnswersOutcomes reports whether the server answers what became of a transaction.
func (s *Server) AnswersOutcomes() bool {
	return s.last != nil && s.last.Flags&protocol.GroupAnswersOutcomes != 0
}

// ring is every address of the server in the order they are tried: the given ones, then the told one.
func (s *Server) ring() []Address {
	ring := append([]Address(nil), s.given...)
	if s.told != nil && !has(ring, *s.told) {
		ring = append(ring, *s.told)
	}
	return ring
}

func has(addresses []Address, address Address) bool {
	for _, a := range addresses {
		if a.Same(address) {
			return true
		}
	}
	return false
}

// answered has the server used at the address it answered at, unless that is none of its own any more.
func (s *Server) answered(at Address) {
	if has(s.ring(), at) {
		s.at = at
	}
}

// turn goes on to the address behind failed in the server's ring, when failed is the one in use.
func (s *Server) turn(failed Address) {
	if !s.at.Same(failed) {
		return
	}
	ring := s.ring()
	for i, a := range ring {
		if a.Same(failed) {
			s.at = ring[(i+1)%len(ring)]
			return
		}
	}
}

func (s *Server) says(flag protocol.GroupFlags) bool {
	return s.last != nil && s.last.Flags&flag != 0
}

// View is what the application is shown of a server (server-groups.md#options-in-each-language).
type View struct {
	Server      *Server
	ID          string
	Address     Address
	State       State
	TakesWrites bool
	// HasReport says that the server told of the group: Epoch, StalenessMs and Reason are its report's.
	HasReport   bool
	Epoch       int64
	StalenessMs uint32
	Reason      string
	Measured    bool
	RoundTrip   time.Duration
	Failure     Cause
	FailedFor   time.Duration
}

// Action is what a decision asks its owner to do.
type Action uint8

// The actions.
const (
	// Check opens the server's watch at Address, as check number Check.
	Check Action = iota
	// StopCheck gives up check number Check, whose answer no longer matters.
	StopCheck
	// CloseWatch closes the server's watch.
	CloseWatch
	// SendPing sends a Ping on the server's watch.
	SendPing
	// Probe sends a Ping on each connection of the server that awaits an answer. ProbeShort does so on its watch too, and
	// has the server show a sign of life in a shorter time.
	Probe
	ProbeShort
	// CloseIdle closes the server's idle connections.
	CloseIdle
	// CloseThrough closes the server's connections that carry work on to another.
	CloseThrough
	// Forget lets go of the server: its idle connections close, and leased ones once they are given back.
	Forget
	// Give answers Call: with Server and its Address, Through when the connection is to carry the call on; with End, and
	// the Server whose failure that is, if any; or with neither while the call waits.
	Give
	// Changed tells the application of the servers.
	Changed
)

// Decision is one thing to do.
type Decision struct {
	Action  Action
	Server  *Server
	Address Address
	Check   int
	Call    *Call
	Through bool
	End     Cause
}
