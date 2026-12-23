// SPDX-License-Identifier: Apache-2.0

package protocol_test

import (
	"encoding/hex"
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
