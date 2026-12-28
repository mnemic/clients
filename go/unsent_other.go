// SPDX-License-Identifier: Apache-2.0

//go:build !linux

package mnemic

import "net"

// boundUnsent has the system hold at most mostUnsent bytes of a connection, by the size of its send buffer. That counts
// the bytes on their way too, so a fast line with a long way carries no more than those in each round trip: 1.3 MB a
// second where one takes 100 ms. Windows has no bound for the unsent bytes alone. macOS has one, TCP_NOTSENT_LOWAT of
// netinet/tcp.h, but only a poll heeds it and a write does not, and Go polls once a write was refused.
func boundUnsent(nc net.Conn) {
	if socket, is := socketOf(nc).(interface{ SetWriteBuffer(bytes int) error }); is {
		_ = socket.SetWriteBuffer(mostUnsent)
	}
}
