// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"net"
	"syscall"
)

// tcpNotSentLowAt is TCP_NOTSENT_LOWAT of linux/tcp.h, which package syscall names for some processors only.
const tcpNotSentLowAt = 25

// boundUnsent has the system hold at most mostUnsent bytes of a connection that it has not sent. Bytes on their way do
// not count, so nothing is sent more slowly.
func boundUnsent(nc net.Conn) {
	socket, is := socketOf(nc).(syscall.Conn)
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
