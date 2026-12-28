// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"net/netip"
	"strings"
	"unicode"
)

// GroupFlags say what the server that wrote a report does (server-groups.md#flags-of-a-report).
type GroupFlags uint8

// The flags of a report.
const (
	// GroupTakesWrites is a server that takes writes now.
	GroupTakesWrites GroupFlags = 1 << iota
	// GroupServesCurrentReads is a server that answers a declared read with current data.
	GroupServesCurrentReads
	// GroupServesStaleReads is a server that answers a declared read that allows data up to an age.
	GroupServesStaleReads
	// GroupAnswersOutcomes is a server that answers SHOW TRANSACTION OUTCOME.
	GroupAnswersOutcomes

	groupFlagsKnown = GroupTakesWrites | GroupServesCurrentReads | GroupServesStaleReads | GroupAnswersOutcomes
)

const (
	// StalenessUnknown is the StalenessMs of a server that does not know how old its data is.
	StalenessUnknown uint32 = 4294967295
	// MaxReportBytes bounds a report; one that keeps every other limit is shorter.
	MaxReportBytes = 24_576
	// MaxGroupServers is the most servers a report lists.
	MaxGroupServers = 64

	maxGroupReason   = 64
	maxGroupServerID = 64
	noGroupServer    = 255
)

// GroupServer is a server in the list of a report.
type GroupServer struct {
	// ID is the server's name in the group, compared byte for byte.
	ID string
	// Host is where a client connects to, an IPv6 address without its brackets.
	Host string
	Port uint16
	// Fingerprint is the fingerprint of the certificate the server presents, when HasFingerprint is set.
	Fingerprint    [32]byte
	HasFingerprint bool
}

// GroupReport is what a server tells of its server group (server-groups.md#the-report): the servers that hold the same
// data, which one takes writes, and what this server serves.
type GroupReport struct {
	GroupID UUID
	// Instance is drawn by the server as it starts, and only ever compared for equality.
	Instance [8]byte
	// Number rises with each new report of an instance.
	Number int64
	// Epoch rises each time another server takes the writes.
	Epoch int64
	// Revision is the version of the server list; of two, the higher, byte for byte, is of the newer list.
	Revision [16]byte
	Flags    GroupFlags
	// StalenessMs is how many milliseconds the server's data is behind at most, or StalenessUnknown.
	StalenessMs uint32
	// Reason is a stable code that says why the server takes no writes, or empty.
	Reason string
	// Self is the index in Servers of the server that wrote the report, and Writable that of the one it believes takes
	// writes; -1 for none.
	Self, Writable int
	Servers        []GroupServer
}

// ServerGroup is a report the server pushed since it changed (push.md#servergroup).
type ServerGroup struct {
	Report GroupReport
}

// Newer reports whether r is newer than previous, a report read earlier on the same connection: one of the same
// instance is by its number, and one of another instance since it arrived later (server-groups.md#when-reports-arrive).
func (r *GroupReport) Newer(previous *GroupReport) bool {
	return previous == nil || r.Instance != previous.Instance || r.Number > previous.Number
}

// ParseServerGroup parses the body of a ServerGroup frame.
func ParseServerGroup(body []byte) (ServerGroup, error) {
	r := newReader(body, "a ServerGroup")
	f := ServerGroup{Report: groupReport(r)}
	return f, r.result()
}

// groupReport reads a report, the last field of its frame.
func groupReport(r *reader) GroupReport {
	if r.remaining() > MaxReportBytes {
		r.failf("its report is %d bytes, more than %d", r.remaining(), MaxReportBytes)
	}
	g := GroupReport{GroupID: r.nonzeroGUID("the group's identity")}
	copy(g.Instance[:], r.take(8, "the instance"))
	if g.Number = r.i64("the report's number"); r.ok() && g.Number < 1 {
		r.failf("its report has the number %d, below 1", g.Number)
	}
	if g.Epoch = r.i64("the epoch"); r.ok() && g.Epoch < 0 {
		r.failf("its report has the negative epoch %d", g.Epoch)
	}
	copy(g.Revision[:], r.take(16, "the revision"))
	if g.Flags = GroupFlags(r.u8("the report's flags")); r.ok() && g.Flags&^groupFlagsKnown != 0 {
		r.failf("its report has the flags 0x%02x, one of them undefined", uint8(g.Flags))
	}
	g.StalenessMs = r.u32("the staleness")
	n := int(r.u8("the reason's length"))
	if r.ok() && n > maxGroupReason {
		r.failf("its report's reason is %d bytes, more than %d", n, maxGroupReason)
	}
	g.Reason = reasonCode(r, n)
	self, writable, count := r.u8("the server's own index"), r.u8("the index of the server that takes writes"), int(r.u8("the number of servers"))
	if r.ok() && count > MaxGroupServers {
		r.failf("its report lists %d servers, more than %d", count, MaxGroupServers)
	}
	g.Self, g.Writable = groupIndex(r, self, count), groupIndex(r, writable, count)
	takesWrites := g.Flags&GroupTakesWrites != 0
	switch {
	case !r.ok():
	case takesWrites && g.Reason != "":
		r.failf("its report gives a reason for taking no writes beside the flag that says the server takes them")
	case takesWrites != (g.Self >= 0 && g.Self == g.Writable):
		r.failf("its report names a server that takes writes other than its flags do")
	case g.Self < 0 && g.Flags&^GroupAnswersOutcomes != 0:
		r.failf("its report is of a server outside its own list that serves the group's data")
	}
	for i := 0; i < count && r.ok(); i++ {
		g.Servers = append(g.Servers, groupServer(r, g.Servers))
	}
	r.finish()
	return g
}

func groupIndex(r *reader, index uint8, count int) int {
	if index == noGroupServer {
		return -1
	}
	if r.ok() && int(index) >= count {
		r.failf("its report names the server %d of a list of %d", index, count)
	}
	return int(index)
}

// groupServer reads one server of a report's list, whose id and address no server before it has.
func groupServer(r *reader, before []GroupServer) GroupServer {
	var s GroupServer
	n := int(r.u8("a server's id length"))
	if r.ok() && (n < 1 || n > maxGroupServerID) {
		r.failf("a server's id is %d bytes, outside 1 to %d", n, maxGroupServerID)
	}
	s.ID = r.text(n, "a server's id")
	s.Host = r.text(int(r.u8("a server's host length")), "a server's host")
	if r.ok() && !IsHost(s.Host) {
		r.failf("a server's host is none a URL can hold")
	}
	if s.Port = r.u16("a server's port"); r.ok() && s.Port == 0 {
		r.failf("a server's port is 0")
	}
	if s.HasFingerprint = r.marker("a server's trust"); s.HasFingerprint {
		copy(s.Fingerprint[:], r.take(len(s.Fingerprint), "a server's fingerprint"))
	}
	for _, other := range before {
		if !r.ok() {
			break
		}
		if other.ID == s.ID {
			r.failf("its report names a server's id twice")
		}
		if other.Port == s.Port && SameHost(other.Host, s.Host) {
			r.failf("its report names a server's address twice")
		}
	}
	return s
}

// reasonCode reads n bytes of a stable code: the letters A to Z, the digits and _, starting with a letter.
func reasonCode(r *reader, n int) string {
	reason := r.take(n, "the reason")
	for i, c := range reason {
		if letter := 'A' <= c && c <= 'Z'; !letter && (i == 0 || (c != '_' && (c < '0' || c > '9'))) {
			r.failf("its reason holds the byte 0x%02x at %d, outside A to Z, 0 to 9 and _ behind a letter", c, i)
			break
		}
	}
	return string(reason)
}

// IsHost reports whether host is one a report's server may have (server-groups.md#hosts-of-a-report): a host name, an
// IPv4 address, or an IPv6 address without brackets and without a zone, which is every host that holds a colon.
func IsHost(host string) bool {
	if host == "" || strings.ContainsAny(host, ",/?#@[]%") {
		return false
	}
	if strings.Contains(host, ":") {
		_, ok := ipv6Host(host)
		return ok
	}
	return !strings.ContainsFunc(host, func(c rune) bool { return unicode.IsControl(c) || IsWhiteSpace(c) })
}

func ipv6Host(host string) (netip.Addr, bool) {
	addr, err := netip.ParseAddr(host)
	return addr, err == nil && addr.Is6() && addr.Zone() == ""
}

// SameHost reports whether two hosts are one: equal without regard to the case of ASCII letters, or IPv6 addresses,
// without brackets, that name one address.
func SameHost(a, b string) bool {
	if equalASCIIFold(a, b) {
		return true
	}
	x, okX := ipv6Host(a)
	y, okY := ipv6Host(b)
	return okX && okY && x == y
}

func equalASCIIFold(a, b string) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range len(a) {
		if lowerASCII(a[i]) != lowerASCII(b[i]) {
			return false
		}
	}
	return true
}

func lowerASCII(c byte) byte {
	if 'A' <= c && c <= 'Z' {
		return c + 'a' - 'A'
	}
	return c
}
