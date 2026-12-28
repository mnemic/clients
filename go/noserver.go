// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"net"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"

	"mnemic.io/go/internal/group"
	"mnemic.io/go/protocol"
)

// The codes of a NoServerError (server-groups.md#errors).
const (
	// NoWritableServer says that servers answer, and none takes writes.
	NoWritableServer = "NO_WRITABLE_SERVER"
	// NoReadableServer says that servers answer, and none fits what the read asks.
	NoReadableServer = "NO_READABLE_SERVER"
	// NoServerAnswered says that none of the servers answered.
	NoServerAnswered = "NO_SERVER_ANSWERED"
	// ServersNotOneGroup says that the addresses do not lead to the servers of one server group.
	ServersNotOneGroup = "SERVERS_NOT_ONE_GROUP"
)

// NoServerError is a call that found no server that fits it within SelectTimeout, or at once where waiting cures
// nothing. The client makes it itself; no server sends it.
type NoServerError struct {
	// Code is one of the codes above, which stay the same between releases.
	Code string
	// Waited is how long the call waited for a server.
	Waited time.Duration
	// NothingSent says that nothing of the call reached a server. It is false when an attempt before did.
	NothingSent bool
	// Servers is what the client knew of each server when the call ended.
	Servers []Server
	// Cause is what ended the last attempt of the call, or nil when it had none: the failure since which it looked for a
	// server again. Code, Class and Retryable are those of the call, whatever that failure says.
	Cause error
}

// Unwrap returns the failure of the last attempt.
func (e *NoServerError) Unwrap() error {
	return e.Cause
}

// errorType names the error by itself, whatever ended an attempt before.
func (e *NoServerError) errorType() (errorType, statusCode string) { return "NoServer", "" }

func (e *NoServerError) Error() string {
	text := map[string]string{
		NoWritableServer:   "no server takes writes",
		NoReadableServer:   "no server fits the read",
		ServersNotOneGroup: "the servers are not of one server group",
	}[e.Code]
	if text == "" {
		text = "no server answered"
	}
	told := make([]string, len(e.Servers))
	for i, s := range e.Servers {
		told[i] = s.String()
	}
	text = "mnemic: " + text + ": " + strings.Join(told, ", ") + ". Waited " + seconds(e.Waited) + "."
	if e.NothingSent {
		text += " Nothing was sent."
	}
	if e.Cause != nil {
		text += " The attempt before failed: " + e.Cause.Error()
	}
	return text
}

func seconds(d time.Duration) string {
	return strconv.FormatFloat(float64(d.Round(100*time.Millisecond))/float64(time.Second), 'f', -1, 64) + " s"
}

// Class is ClassTransient, or ClassUser for ServersNotOneGroup, which no retry cures.
func (e *NoServerError) Class() ErrorClass {
	if e.Code == ServersNotOneGroup {
		return ClassUser
	}
	return ClassTransient
}

// Retryable reports whether the call may succeed when it is made again.
func (e *NoServerError) Retryable() bool {
	return e.Class() == ClassTransient
}

// ServerState is whether a server gets new work (server-groups.md#states).
type ServerState uint8

// The states of a server. Only one that is ServerUp gets new work.
const (
	// ServerNew is a server the client has not asked yet.
	ServerNew ServerState = iota
	ServerUp
	// ServerSuspect is one that failed a moment ago and is being checked.
	ServerSuspect
	// ServerDown is one that did not answer its last check.
	ServerDown
	// ServerRefused is one that refused the user or presented the wrong certificate, or tells of another server group.
	ServerRefused
)

// String names the state.
func (s ServerState) String() string { return group.State(s).String() }

// Server is what a pool knows of one of its servers.
type Server struct {
	// ID is the server's id in its server group, or empty while no server that named itself answered at the address.
	ID      string
	Address ServerAddress
	State   ServerState
	// TakesWrites is set for the one server a write goes to.
	TakesWrites bool
	// Reported says that the server told of its server group; Epoch, Staleness and Reason are then what it told last.
	// Epoch rises each time another server takes the writes, Staleness is how old the server's data is at most, negative
	// when it cannot tell, and Reason is a stable code that says why it takes no writes, or empty.
	Reported  bool
	Epoch     int64
	Staleness time.Duration
	Reason    string
	// RoundTrip is how long the server takes to answer a Ping, on average, or 0 when it was not measured.
	RoundTrip time.Duration
	// LastFailure says how the server failed last, or is empty, and FailedAgo how long ago that was.
	LastFailure string
	FailedAgo   time.Duration
}

// String is the server as an error lists it.
func (s Server) String() string {
	since := ""
	if s.LastFailure != "" {
		since = " (" + s.LastFailure + ", " + strconv.FormatInt(int64(s.FailedAgo/time.Second), 10) + " s ago)"
	}
	switch s.State {
	case ServerUp:
		text := s.Address.String() + " reads only"
		if s.TakesWrites {
			text = s.Address.String() + " takes writes"
		}
		if s.Reason != "" {
			text += " (" + s.Reason + ")"
		}
		return text
	case ServerRefused:
		return s.Address.String() + " cannot be used" + since
	case ServerNew:
		return s.Address.String() + " was not asked yet"
	}
	return s.Address.String() + " did not answer" + since
}

// view is what the application is shown of the servers.
func (f *fleet) view() []Server {
	f.mu.Lock()
	defer f.mu.Unlock()
	view := f.rules.View()
	servers := make([]Server, len(view))
	for i, v := range view {
		s := Server{
			ID: v.ID, Address: ServerAddress(v.Address), State: ServerState(v.State), TakesWrites: v.TakesWrites, Reported: v.HasReport,
			Epoch: v.Epoch, Staleness: time.Duration(int64(v.StalenessMs)) * time.Millisecond, Reason: v.Reason,
		}
		if v.HasReport && v.StalenessMs == protocol.StalenessUnknown {
			s.Staleness = -1
		}
		if v.Measured {
			s.RoundTrip = v.RoundTrip
		}
		if v.Failure != group.None {
			s.LastFailure, s.FailedAgo = failureText(v.Failure, f.failures[v.Server]), v.FailedFor
		}
		servers[i] = s
	}
	return servers
}

// failureText says how a server failed, in words that quote nothing the server sent.
func failureText(cause group.Cause, err error) string {
	switch cause {
	case group.Credentials:
		return "it refused the user or the password"
	case group.Certificate:
		return "its certificate is not trusted"
	case group.Ping:
		return "it answered no Ping"
	case group.Ended, group.WatchEnded:
		return "its connection ended"
	case group.Opening, group.ConnectRefused, group.ConnectBusy:
		var name *net.DNSError
		var timeout net.Error
		switch {
		case errors.Is(err, syscall.ECONNREFUSED):
			return "connection refused"
		case errors.As(err, &name) && name.IsNotFound:
			return "unknown host"
		case errors.Is(err, ErrTimeout), errors.Is(err, context.DeadlineExceeded), errors.As(err, &timeout) && timeout.Timeout():
			return "timed out"
		}
		if server := answered(err); server != nil {
			return server.Code
		}
		return "no connection could be opened"
	}
	return "it is of another server group or of none"
}

// Servers is what the pool knows of its servers now: those the addresses lead to and those the servers told of.
func (p *Pool) Servers() []Server {
	return p.f.view()
}

// shownServers is what OnServersChanged was not told yet. It runs on one goroutine at a time and passes over what
// something newer replaced.
type shownServers struct {
	mu      sync.Mutex
	pending bool
	running bool
}

// showServers has OnServersChanged told of the servers.
func (p *Pool) showServers() {
	p.shown.mu.Lock()
	defer p.shown.mu.Unlock()
	p.shown.pending = true
	if p.shown.running {
		return
	}
	p.shown.running = true
	go func() {
		for {
			p.shown.mu.Lock()
			if !p.shown.pending {
				p.shown.running = false
				p.shown.mu.Unlock()
				return
			}
			p.shown.pending = false
			p.shown.mu.Unlock()
			p.tellServers()
		}
	}()
}

// tellServers calls OnServersChanged, whose panic is dropped: an observer never stops the pool.
func (p *Pool) tellServers() {
	defer func() { _ = recover() }()
	p.cfg.OnServersChanged(p.Servers())
}
