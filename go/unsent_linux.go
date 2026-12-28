// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"net"
	"syscall"
)

const (
	// tcpNotSentLowAt is TCP_NOTSENT_LOWAT, which package syscall does not name.
	tcpNotSentLowAt = 25
	// mostUnsent is how many bytes the system holds that it has not sent yet, few enough to leave within the time for a
	// Pong on a slow line too.
	mostUnsent = 128 << 10
)

// boundUnsent has the system take no more bytes than it sends soon. It would take megabytes at once, and a slow line's
// connection would look silent while they leave. Bytes on their way do not count, so nothing is sent more slowly.
func boundUnsent(nc net.Conn) {
	if over, wraps := nc.(interface{ NetConn() net.Conn }); wraps {
		nc = over.NetConn()
	}
	socket, is := nc.(syscall.Conn)
	if !is {
		return
	}
	raw, err := socket.SyscallConn()
	if err != nil {
		return
	}
	// A socket that knows no such bound goes on without one.
	_ = raw.Control(func(fd uintptr) {
		_ = syscall.SetsockoptInt(int(fd), syscall.IPPROTO_TCP, tcpNotSentLowAt, mostUnsent)
	})
}
