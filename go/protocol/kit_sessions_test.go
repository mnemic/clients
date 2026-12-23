// SPDX-License-Identifier: Apache-2.0

package protocol_test

import (
	"testing"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// TestKitSessions replays every scenario of sessions.json without a raw step, of either kind, against the protocol
// core: the frames the client writes, the outcomes it reports after each step and, on a malformed frame, the rule it
// faults the connection on.
func TestKitSessions(t *testing.T) {
	var sessions kit.SessionsKit
	kit.Read(t, "sessions.json", &sessions)
	clients, servers := 0, 0
	for i := range sessions.Scenarios {
		scenario := &sessions.Scenarios[i]
		if scenario.HasRawStep() {
			continue
		}
		if scenario.Kind == "client" {
			clients++
		} else {
			servers++
		}
		t.Run(scenario.Kind+"/"+scenario.Name, func(t *testing.T) {
			kit.Skip(t, scenario.Requires)
			for _, index := range kit.ReplayOffline(t, scenario) {
				// The client never writes a CancelRequest for a request that awaits no answer.
				if op := scenario.Steps[index].Send.Opcode; op == nil || protocol.Opcode(*op) != protocol.OpCancelRequest {
					t.Fatalf("step %d is a send the client did not issue", index)
				}
			}
		})
	}
	if clients == 0 || servers == 0 {
		t.Fatalf("sessions.json holds %d client and %d server scenarios without a raw step", clients, servers)
	}
}
