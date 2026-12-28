// SPDX-License-Identifier: Apache-2.0

//go:build !linux

package mnemic

import "net"

// boundUnsent does nothing: no other system offers what package syscall can ask of Linux. So a statement of megabytes may
// still lose its connection on a line that takes longer for what the system holds than a Pong may take.
func boundUnsent(net.Conn) {}
