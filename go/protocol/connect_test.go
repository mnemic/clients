// SPDX-License-Identifier: Apache-2.0

package protocol_test

import (
	"encoding/hex"
	"fmt"
	"slices"
	"strings"
	"testing"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// connectFrame is the Connect or ConnectWithSessionParameters req writes as request id.
func connectFrame(t *testing.T, id uint32, req protocol.ConnectRequest) string {
	t.Helper()
	frame, err := protocol.AppendConnectRequest(nil, id, req)
	if err != nil {
		t.Fatal(err)
	}
	return hex.EncodeToString(frame)
}

// connecting is a core that sent req, whose frame it returns.
func connecting(t *testing.T, req protocol.ConnectRequest) (*protocol.Conn, uint32) {
	t.Helper()
	c := protocol.NewConn(protocol.Options{})
	id, err := c.ConnectWith(req)
	if err != nil {
		t.Fatal(err)
	}
	if got, want := hex.EncodeToString(c.TakeOutgoing()), connectFrame(t, id, req); got != want {
		t.Fatalf("it wrote %s, want %s", got, want)
	}
	return c, id
}

// TestAServerOfOneZeroGetsAConnectWithoutFeatures sends the Connect again without its features once a server refuses
// the field as malformed, and reads what that server answers.
func TestAServerOfOneZeroGetsAConnectWithoutFeatures(t *testing.T) {
	req := protocol.ConnectRequest{Database: "shop", User: "app", Password: "secret", Features: protocol.FeaturesRead}
	c, id := connecting(t, req)
	c.Receive(kit.Error(id, 0, protocol.ClassUser, "MALFORMED_REQUEST", "Connect has trailing bytes."))
	req.Features = 0
	if got, want := hex.EncodeToString(c.TakeOutgoing()), connectFrame(t, id+1, req); got != want {
		t.Fatalf("it wrote %s, want %s", got, want)
	}
	events := c.TakeEvents()
	if len(events) != 1 || events[0] != (protocol.ConnectRepeated{RequestID: id, RepeatedAs: id + 1}) {
		t.Fatalf("the refusal reported %v", events)
	}
	c.Receive(kit.ConnectOk(id+1, 1, "1.0.1"))
	if c.Phase() != protocol.PhaseReady || c.Features() != 0 {
		t.Fatalf("the connection is %s with the features %s", c.Phase(), c.Features())
	}
}

// TestTheFeaturesThisClientReads names each one, in the order of their bits.
func TestTheFeaturesThisClientReads(t *testing.T) {
	if got := (protocol.FeaturesRead | 1<<31).String(); got != "StatementDrained|SessionEnded|LostTransactionRefusal|StatementAnnotations|ServerGroup|ServedHere|0x80000000" {
		t.Fatalf("the client reads %s", got)
	}
}

// TestARefusalOfTheConnectIsTheServersAnswer reports any other refusal, and one of a Connect that asked for nothing.
func TestARefusalOfTheConnectIsTheServersAnswer(t *testing.T) {
	for _, c := range []struct {
		name     string
		features protocol.Features
		class    protocol.ErrorClass
		code     string
	}{
		{"another code", protocol.FeaturesRead, protocol.ClassUser, "INVALID_CREDENTIALS"},
		{"another class", protocol.FeaturesRead, protocol.ClassInternal, "MALFORMED_REQUEST"},
		{"no features asked for", 0, protocol.ClassUser, "MALFORMED_REQUEST"},
	} {
		t.Run(c.name, func(t *testing.T) {
			core, id := connecting(t, protocol.ConnectRequest{Database: "shop", User: "app", Password: "secret", Features: c.features})
			core.Receive(kit.Error(id, 0, c.class, c.code, "Refused."))
			events := core.TakeEvents()
			if len(events) != 1 {
				t.Fatalf("the refusal reported %v", events)
			}
			if refused, ok := events[0].(protocol.ErrorReceived); !ok || refused.Frame.Code != c.code || len(core.TakeOutgoing()) != 0 {
				t.Fatalf("the refusal reported %v", events)
			}
		})
	}
}

// TestADrainAnswersACancelledStatementAsItsCancellation reports the retryable answers of a drain as the cancellation the
// caller asked for, and an answer that leaves a commit in doubt never so.
func TestADrainAnswersACancelledStatementAsItsCancellation(t *testing.T) {
	tx := protocol.MustParseUUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13")
	for _, c := range []struct {
		name      string
		class     protocol.ErrorClass
		code      string
		tx        *protocol.UUID
		cancelled bool
	}{
		{"the cancellation itself", protocol.ClassCancellation, "CANCELLED", nil, true},
		{"a drained statement", protocol.ClassTransient, "STATEMENT_DRAINED", nil, true},
		{"a catalog publication", protocol.ClassTransient, "CATALOG_PUBLICATION_RETRY", nil, true},
		{"another retryable error", protocol.ClassTransient, "LOCK_TIMEOUT", nil, false},
		{"an unknown commit", protocol.ClassCancellation, "COMMIT_OUTCOME_UNKNOWN", nil, false},
		{"a commit in doubt", protocol.ClassCancellation, "CANCELLED", &tx, false},
	} {
		t.Run(c.name, func(t *testing.T) {
			core := ready(t, protocol.Options{})
			id, err := core.Execute(protocol.ExecuteMql{MQL: "INSERT", Options: protocol.RequestOptions{ReportCommitOutcome: true}})
			if err != nil {
				t.Fatal(err)
			}
			if _, err := core.Cancel(id); err != nil {
				t.Fatal(err)
			}
			core.Receive(kit.WithOutcome(kit.Error(id, 0, c.class, c.code, "Stopped."), c.tx))
			events := core.TakeEvents()
			if len(events) != 1 {
				t.Fatalf("the answer reported %v", events)
			}
			if answer, ok := events[0].(protocol.ErrorReceived); !ok || answer.Cancelled != c.cancelled {
				t.Fatalf("the answer reported %+v", events[0])
			}
		})
	}
}

// TestSessionParametersAreWrittenByTheOrderOfNames writes them in the ascending order of their folded names, whatever
// order they are given in, a name before every longer one it begins (conventions.md#session-parameters-at-connect).
func TestSessionParametersAreWrittenByTheOrderOfNames(t *testing.T) {
	given := []protocol.SessionParameter{{Name: "b"}, {Name: "a_b"}, {Name: "aZ"}, {Name: "a.b"}, {Name: "Ab"}, {Name: "a"}, {Name: "a1"}}
	kept := slices.Clone(given)
	ordered, err := protocol.OrderSessionParameters(given)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, p := range ordered {
		names = append(names, p.Name)
	}
	if got := strings.Join(names, " "); got != "a a.b a1 Ab aZ a_b b" {
		t.Fatalf("ordered as %s", got)
	}
	if !slices.Equal(given, kept) {
		t.Fatalf("the caller's own order changed to %v", given)
	}
}

// TestSessionParametersAreRefusedBeforeTheyAreSent refuses what no server takes, naming no value, which a program may
// have made a secret by mistake.
func TestSessionParametersAreRefusedBeforeTheyAreSent(t *testing.T) {
	many := make([]protocol.SessionParameter, 65)
	for i := range many {
		many[i] = protocol.SessionParameter{Name: fmt.Sprintf("kit.p%d", i), Value: "x"}
	}
	if _, err := protocol.OrderSessionParameters(many[:64]); err != nil {
		t.Fatalf("64 parameters: %v", err)
	}
	one := func(name, value string) []protocol.SessionParameter {
		return []protocol.SessionParameter{{Name: name, Value: value}}
	}
	if _, err := protocol.OrderSessionParameters(one(strings.Repeat("n", 127), strings.Repeat("v", 4096))); err != nil {
		t.Fatalf("the longest name and value: %v", err)
	}
	for name, refused := range map[string][]protocol.SessionParameter{
		"65 parameters":                many,
		"an empty name":                one("", "hidden"),
		"a name of 128 bytes":          one(strings.Repeat("n", 128), "hidden"),
		"a name with a space":          one("slow query", "hidden"),
		"a name outside ASCII":         one("långsam", "hidden"),
		"a value of 4,097 bytes":       one("kit.p", "hidden"+strings.Repeat("v", 4091)),
		"a value that is not UTF-8":    one("kit.p", "hidden\xff"),
		"a name twice":                 {{Name: "kit.p", Value: "hidden"}, {Name: "kit.p", Value: "hidden"}},
		"a name twice in another case": {{Name: "kit.p", Value: "hidden"}, {Name: "KIT.P", Value: "hidden", Optional: true}},
	} {
		t.Run(name, func(t *testing.T) {
			_, err := protocol.OrderSessionParameters(refused)
			if err == nil {
				t.Fatal("accepted")
			}
			if strings.Contains(err.Error(), "hidden") {
				t.Fatalf("the refusal quotes the value: %v", err)
			}
			c := protocol.NewConn(protocol.Options{})
			if _, err := c.ConnectWith(protocol.ConnectRequest{Database: "shop", Parameters: refused}); err == nil || len(c.TakeOutgoing()) != 0 {
				t.Fatalf("the Connect was sent: %v", err)
			}
		})
	}
}

// TestSessionParametersOnServersWithoutThem goes on without parameters that are all optional, and further without
// features where the server refuses those too, and fails where one is required.
func TestSessionParametersOnServersWithoutThem(t *testing.T) {
	unknown := func(id uint32) []byte {
		return kit.Error(id, 0, protocol.ClassUser, "UNKNOWN_OPCODE", "Unknown opcode: 0x63")
	}
	req := protocol.ConnectRequest{Database: "shop", User: "app", Password: "secret", Features: protocol.FeaturesRead,
		Parameters: []protocol.SessionParameter{{Name: "kit.a", Value: "1", Optional: true}, {Name: "kit.b", Value: "2", Optional: true}}}
	c, id := connecting(t, req)
	c.Receive(unknown(id))
	plain := req
	plain.Parameters = nil
	if got, want := hex.EncodeToString(c.TakeOutgoing()), connectFrame(t, id+1, plain); got != want {
		t.Fatalf("it wrote %s, want %s", got, want)
	}
	c.Receive(kit.Error(id+1, 0, protocol.ClassUser, "MALFORMED_REQUEST", "Connect has trailing bytes."))
	plain.Features = 0
	if got, want := hex.EncodeToString(c.TakeOutgoing()), connectFrame(t, id+2, plain); got != want {
		t.Fatalf("it wrote %s, want %s", got, want)
	}
	c.Receive(kit.ConnectOk(id+2, 1, "1.0.1"))
	if c.Phase() != protocol.PhaseReady {
		t.Fatalf("the connection is %s", c.Phase())
	}
	req.Parameters[0].Optional = false
	for _, refusal := range []string{"UNKNOWN_OPCODE", "MALFORMED_REQUEST", "INVALID_VALUE"} {
		c, id := connecting(t, req)
		c.Receive(kit.Error(id, 0, protocol.ClassUser, refusal, "Refused."))
		if out := c.TakeOutgoing(); len(out) != 0 {
			t.Fatalf("after %s it wrote %x", refusal, out)
		}
		events := c.TakeEvents()
		if len(events) != 1 || events[0].(protocol.ErrorReceived).Frame.Code != refusal {
			t.Fatalf("%s reported %v", refusal, events)
		}
	}
}
