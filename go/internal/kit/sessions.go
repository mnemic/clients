// SPDX-License-Identifier: Apache-2.0

package kit

import (
	"encoding/hex"
	"errors"
	"slices"
	"sort"
	"strconv"
	"strings"
	"testing"

	"mnemic.io/go/protocol"
)

// StepFrame is a step's frame in the frame shape of frames.json, or bytes that are not one whole frame.
type StepFrame struct {
	Opcode  *int           `json:"opcode"`
	Payload string         `json:"payload"`
	Frame   string         `json:"frame"`
	Fields  map[string]any `json:"fields"`
	Bytes   string         `json:"bytes"`
}

// Wire is the step's bytes: the whole frame, or the bytes that are not one.
func (f *StepFrame) Wire(tb testing.TB) []byte {
	tb.Helper()
	if f.Frame != "" {
		return FromHex(tb, f.Frame)
	}
	return FromHex(tb, f.Bytes)
}

// Step is one step of a scenario.
type Step struct {
	Connection int            `json:"connection"`
	Send       *StepFrame     `json:"send"`
	Raw        bool           `json:"raw"`
	Receive    *StepFrame     `json:"receive"`
	Expect     map[string]any `json:"expect"`
	Close      string         `json:"close"`
}

// Conn is the step's connection number, 1 when the step names none.
func (s *Step) Conn() int {
	if s.Connection == 0 {
		return 1
	}
	return s.Connection
}

// Scenario is one scenario of sessions.json.
type Scenario struct {
	Name    string `json:"name"`
	About   string `json:"about"`
	Section string `json:"section"`
	Kind    string `json:"kind"`
	Gate    string `json:"gate"`
	// Requires names the features the scenario needs (Skip).
	Requires []string `json:"requires"`
	Varies   []string `json:"varies"`
	Steps    []Step   `json:"steps"`
}

// HasRawStep reports whether a scenario has a step no conforming client writes.
func (s *Scenario) HasRawStep() bool {
	return slices.ContainsFunc(s.Steps, func(step Step) bool { return step.Raw })
}

// SessionsKit is sessions.json.
type SessionsKit struct {
	Setup struct {
		Users []struct {
			User          string `json:"user"`
			Password      string `json:"password"`
			Administrator bool   `json:"administrator"`
		} `json:"users"`
		Server     []string `json:"server"`
		Database   string   `json:"database"`
		Statements []string `json:"statements"`
		Clock      string   `json:"clock"`
	} `json:"setup"`
	Scenarios []Scenario `json:"scenarios"`
}

// Skip skips an entry of the kit that needs a feature the client does not ask for, a name it does not know included
// (conformance.md#features-a-client-asks-for).
func Skip(t *testing.T, requires []string) {
	t.Helper()
	asked := strings.Split(protocol.FeaturesRead.String(), "|")
	for _, name := range requires {
		if !slices.Contains(asked, name) {
			t.Skipf("the client does not ask for %s", name)
		}
	}
}

// ConnectOf is the Connect a frame's fields describe.
func ConnectOf(tb testing.TB, fields map[string]any) protocol.ConnectRequest {
	tb.Helper()
	req := protocol.ConnectRequest{Database: fields["dbName"].(string), User: fields["user"].(string), Password: fields["password"].(string)}
	if features, ok := fields["features"]; ok {
		req.Features = protocol.Features(Number(tb, features))
	}
	parameters, _ := fields["parameters"].([]any)
	for _, p := range parameters {
		entry := p.(map[string]any)
		req.Parameters = append(req.Parameters, protocol.SessionParameter{
			Name: entry["name"].(string), Value: entry["value"].(string), Optional: Number(tb, entry["flags"]) == 1,
		})
	}
	// They are given in the other order, since the frame orders them by name.
	slices.Reverse(req.Parameters)
	return req
}

// Recorder turns one connection's events into the outcomes of the kit (conformance.md#outcomes), collecting each
// answer's rows until its end.
type Recorder struct {
	rows map[uint32]*answerRows
	// annotations are the values of a StatementAnnotations, until the answer it came before.
	annotations map[uint32]map[string]any
}

type answerRows struct {
	schema *protocol.ResultSchema
	rows   []any
}

// Outcomes are the outcomes the events reach, in the kit's form.
func (r *Recorder) Outcomes(events []protocol.Event) []map[string]any {
	if r.rows == nil {
		r.rows, r.annotations = map[uint32]*answerRows{}, map[uint32]map[string]any{}
	}
	var out []map[string]any
	for _, event := range events {
		if outcome := r.outcome(event); outcome != nil {
			if id, ok := outcome["answer"].(uint32); ok && r.annotations[id] != nil {
				// A request its connection's end failed has no answer of its own, and none of its values.
				if _, answered := outcome["sessionState"]; answered {
					outcome["annotations"] = r.annotations[id]
				}
				delete(r.annotations, id)
			}
			out = append(out, outcome)
		}
	}
	return out
}

// RowJSON is a row in canonical form, an object of its columns.
func RowJSON(schema *protocol.ResultSchema, row protocol.Row) map[string]any {
	out := map[string]any{}
	for i := range schema.Fields {
		out[schema.Fields[i].Name] = Canonical(&schema.Fields[i], row.Value(i))
	}
	return out
}

// KeyJSON is a change notification's key in the kit's form.
func KeyJSON(k protocol.Key) any {
	return map[string]any{"type": k.Type.String(), "value": Canonical(&protocol.Field{Type: k.Type}, k.Value)}
}

func (r *Recorder) outcome(event protocol.Event) map[string]any {
	switch e := event.(type) {
	case protocol.ConnectOk:
		out := map[string]any{"answer": e.RequestID, "result": "connected", "schemaLevel": e.SchemaLevel, "serverVersion": e.ServerVersion}
		if e.ServerGroup != nil {
			out["serverGroup"] = ReportJSON(e.ServerGroup)
		}
		return out
	case protocol.ResetOk:
		return map[string]any{"answer": e.RequestID, "result": "reset", "schemaLevel": e.SchemaLevel}
	case protocol.SchemaReceived:
		r.rows[e.RequestID] = &answerRows{schema: e.Schema, rows: []any{}}
	case protocol.RowReceived:
		if answer := r.rows[e.RequestID]; answer != nil {
			answer.rows = append(answer.rows, RowJSON(answer.schema, e.Row))
		}
	case protocol.StatementAnnotations:
		values := map[string]any{}
		for _, a := range e.Values {
			kind, value := annotationJSON(a)
			values[a.Name] = map[string]any{"type": kind, "value": value}
		}
		r.annotations[e.RequestID] = values
	case protocol.ResultEnded:
		answer := r.rows[e.End.RequestID]
		delete(r.rows, e.End.RequestID)
		if e.Cancelled {
			return map[string]any{"answer": e.End.RequestID, "result": "cancelled", "sessionState": e.End.SessionState}
		}
		out := map[string]any{"answer": e.End.RequestID, "result": "rows", "sessionState": e.End.SessionState, "rows": []any{}}
		if answer != nil {
			out["rows"] = answer.rows
		}
		if e.End.TotalCount != -1 {
			out["totalCount"] = strconv.FormatInt(e.End.TotalCount, 10)
		}
		return out
	case protocol.MqlOk:
		out := map[string]any{"answer": e.RequestID, "result": "ok", "sessionState": e.SessionState, "resultKind": e.Kind, "affectedCount": strconv.FormatInt(e.AffectedCount, 10)}
		if e.HasTxID {
			out["txId"] = e.TxID.String()
		}
		if e.SubscriptionID != "" {
			out["subscriptionId"] = e.SubscriptionID
			out["subscriptionKind"] = e.SubscriptionKind
		}
		return out
	case protocol.ErrorReceived:
		if e.Cancelled {
			return map[string]any{"answer": e.Frame.RequestID, "result": "cancelled", "sessionState": e.Frame.SessionState}
		}
		return map[string]any{"answer": e.Frame.RequestID, "result": "error", "sessionState": e.Frame.SessionState, "errorClass": e.Frame.Class, "code": e.Frame.Code}
	case protocol.RequestFailed:
		delete(r.rows, e.RequestID)
		var server *protocol.ServerError
		if errors.As(e.Err, &server) {
			return map[string]any{"answer": e.RequestID, "result": "error", "errorClass": server.Class, "code": server.Code}
		}
		if e.Written {
			return map[string]any{"answer": e.RequestID, "result": "unknown"}
		}
		return map[string]any{"answer": e.RequestID, "result": "not-sent"}
	case protocol.Pong:
		return map[string]any{"pong": hex.EncodeToString(e.Echo)}
	case protocol.ChangeNotification:
		out := map[string]any{
			"pushed": "ChangeNotification", "subscriptionId": e.SubscriptionID, "collection": e.Collection, "key": KeyJSON(e.Key),
			"changeType": e.ChangeType, "timestamp": strconv.FormatInt(e.Timestamp, 10), "sourceCollection": nil, "sourceKey": nil,
		}
		if e.HasSource {
			out["sourceCollection"] = e.SourceCollection
			out["sourceKey"] = KeyJSON(e.SourceKey)
		}
		return out
	case protocol.PluginNotification:
		return map[string]any{"pushed": "PluginNotification", "subscriptionId": e.SubscriptionID, "pluginId": e.PluginID.String(), "channel": e.Channel, "payload": hex.EncodeToString(e.Payload)}
	case protocol.SubscriptionEnded:
		return map[string]any{"pushed": "SubscriptionEnded", "subscriptionId": e.SubscriptionID, "errorClass": e.Class, "code": e.Code}
	case protocol.SchemaChanged:
		return map[string]any{"pushed": "SchemaChanged", "schemaLevel": e.SchemaLevel}
	case protocol.ServerGroup:
		out := ReportJSON(&e.Report)
		out["pushed"] = "ServerGroup"
		return out
	case protocol.SessionTerminated:
		return map[string]any{"terminated": true, "errorClass": e.Class, "code": e.Code}
	case protocol.SessionEnded:
		return map[string]any{"terminated": true, "errorClass": e.Class, "code": e.Code, "reason": e.Reason}
	case protocol.Faulted:
		return map[string]any{"fault": e.Err.Category.String()}
	case protocol.StreamEnded:
		return map[string]any{"closed": true}
	case protocol.ClientClosed:
		return map[string]any{"closes": true}
	}
	return nil
}

// ExecuteOf is the ExecuteMql a frame's fields describe, its parameters bound from their canonical values.
func ExecuteOf(tb testing.TB, fields map[string]any) protocol.ExecuteMql {
	tb.Helper()
	req := protocol.ExecuteMql{MQL: fields["mql"].(string)}
	params, _ := fields["parameters"].([]any)
	for _, p := range params {
		entry := p.(map[string]any)
		req.Params = append(req.Params, protocol.Parameter{Name: entry["name"].(string), Value: ValueOf(tb, entry["type"].(string), entry["value"])})
	}
	req.Options.IncludeTotalCount = fields["includeTotalCount"] == true
	req.Options.ReadSources = fields["readSources"] == true
	if offset, ok := fields["pageOffset"]; ok && offset != nil {
		req.Options.Page = &protocol.Page{Offset: int32(Number(tb, offset)), Limit: int32(Number(tb, fields["pageLimit"]))}
	}
	if flags, ok := fields["flags"]; ok {
		req.Options.ReportCommitOutcome = Number(tb, flags)&0x08 != 0
	}
	if text, ok := fields["txId"].(string); ok {
		id := protocol.MustParseUUID(text)
		req.Options.TxID = &id
	}
	if staleness, ok := fields["maxStalenessMs"]; ok {
		req.Options.Read = &protocol.DeclaredRead{MaxStalenessMs: uint32(Number(tb, staleness)), MinPosition: Number(tb, fields["minPosition"])}
	}
	if flags, ok := fields["flags"]; ok && int64(req.Options.Flags()) != Number(tb, flags) {
		tb.Fatalf("the options give flags %d, the fields %v", req.Options.Flags(), flags)
	}
	return req
}

// issue runs on a core the command a send step's fields describe and reports whether it wrote a frame.
func issue(tb testing.TB, core *protocol.Conn, frame *StepFrame) bool {
	tb.Helper()
	f := frame.Fields
	var err error
	switch protocol.Opcode(*frame.Opcode) {
	case protocol.OpConnect, protocol.OpConnectWithSessionParameters:
		_, err = core.ConnectWith(ConnectOf(tb, f))
	case protocol.OpResetSession:
		_, err = core.Reset()
	case protocol.OpExecuteMql:
		_, err = core.Execute(ExecuteOf(tb, f))
	case protocol.OpCancelRequest:
		var sent bool
		sent, err = core.Cancel(uint32(Number(tb, f["targetRequestId"])))
		if err == nil && !sent {
			return false
		}
	case protocol.OpPing:
		err = core.Ping(FromHex(tb, f["payload"].(string)))
	default:
		tb.Fatalf("no command writes a frame of opcode %d", *frame.Opcode)
	}
	if err != nil {
		tb.Fatalf("the command of opcode %d failed: %v", *frame.Opcode, err)
	}
	return true
}

func outcomeKey(tb testing.TB, connection int, outcome map[string]any) string {
	tb.Helper()
	with := map[string]any{"connection": connection}
	for k, v := range outcome {
		with[k] = v
	}
	text, _, _ := SameJSON(tb, with, with)
	return text
}

// ReplayOffline replays a scenario without a raw step against the protocol core, one core per connection: each
// send step issued as the command its fields describe and its frame compared byte for byte, a Connect the core sends
// on its own in place of a refused one being the next send step, which is not issued, each receive handed to
// the core, each close ended, and after each step the outcomes the core reports compared with the expect steps that
// follow it, in any order. It returns the send steps the client never issues, which only a CancelRequest for no
// request awaiting its answer may be.
func ReplayOffline(t *testing.T, scenario *Scenario) (notIssued []int) {
	t.Helper()
	type connection struct {
		core     *protocol.Conn
		recorder Recorder
		ended    bool
		// repeated is set while a Connect the core sent in place of a refused one waits for its send step.
		repeated bool
	}
	connections := map[int]*connection{}
	var reached, expected []string
	after := "the start"
	compare := func() {
		sort.Strings(reached)
		sort.Strings(expected)
		if !slices.Equal(reached, expected) {
			t.Fatalf("the outcomes after %s:\n got  %v\n want %v", after, reached, expected)
		}
		reached, expected = nil, nil
	}
	for index := range scenario.Steps {
		step := &scenario.Steps[index]
		number := step.Conn()
		if step.Expect != nil {
			expected = append(expected, outcomeKey(t, number, step.Expect))
			continue
		}
		compare()
		after = "step " + strconv.Itoa(index)
		c := connections[number]
		if c == nil {
			c = &connection{core: protocol.NewConn(protocol.Options{})}
			connections[number] = c
		}
		switch {
		case step.Send != nil:
			if !c.repeated {
				c.core.TakeOutgoing()
			}
			if again := c.repeated; again || issue(t, c.core, step.Send) {
				c.repeated = false
				if got, want := hex.EncodeToString(c.core.TakeOutgoing()), hex.EncodeToString(step.Send.Wire(t)); got != want {
					t.Fatalf("step %d writes\n %s\nwant\n %s", index, got, want)
				}
			} else {
				notIssued = append(notIssued, index)
			}
		case step.Receive != nil:
			c.core.Receive(step.Receive.Wire(t))
		case step.Close == "server":
			c.core.ReceiveEnd()
		case step.Close == "client":
			c.core.Close(nil)
			c.ended = true
		}
		events := c.core.TakeEvents()
		for _, event := range events {
			if _, ok := event.(protocol.ConnectRepeated); ok {
				c.repeated = true
			}
		}
		if c.ended {
			continue
		}
		for _, outcome := range c.recorder.Outcomes(events) {
			reached = append(reached, outcomeKey(t, number, outcome))
		}
	}
	compare()
	return notIssued
}
