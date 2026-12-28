// SPDX-License-Identifier: Apache-2.0

package kit

import (
	"encoding/hex"
	"errors"
	"strconv"

	"mnemic.io/go/protocol"
)

func keyOrNil(k protocol.Key, has bool) any {
	if !has {
		return nil
	}
	return KeyJSON(k)
}

// annotationJSON is an annotation's type and value in the kit's form.
func annotationJSON(a protocol.Annotation) (string, any) {
	switch v := a.Value.(type) {
	case int64:
		return "INT64", strconv.FormatInt(v, 10)
	case bool:
		return "BOOL", v
	}
	return "STRING", a.Value
}

func optional[T any](present bool, v T) any {
	if !present {
		return nil
	}
	return v
}

// ReportJSON is a report of a server group in the kit's form.
func ReportJSON(g *protocol.GroupReport) map[string]any {
	index := func(i int) int {
		if i < 0 {
			return 255
		}
		return i
	}
	servers := []any{}
	for _, s := range g.Servers {
		servers = append(servers, map[string]any{
			"id": s.ID, "host": s.Host, "port": s.Port, "fingerprint": optional(s.HasFingerprint, hex.EncodeToString(s.Fingerprint[:])),
		})
	}
	return map[string]any{
		"groupId": g.GroupID.String(), "instance": hex.EncodeToString(g.Instance[:]), "number": strconv.FormatInt(g.Number, 10),
		"epoch": strconv.FormatInt(g.Epoch, 10), "revision": hex.EncodeToString(g.Revision[:]), "flags": g.Flags, "stalenessMs": g.StalenessMs,
		"reason": g.Reason, "self": index(g.Self), "writable": index(g.Writable), "servers": servers,
	}
}

// AnswersOutcome is an Error entry's answers of a request that asked for its commit outcome.
const AnswersOutcome = "ExecuteMql with flag 0x08"

// ServerFields parses a server frame's payload into the fields frames.json names. answers is the request the frame
// answers where that decides its layout: Connect or ResetSession for an Ok, AnswersOutcome for an Error.
func ServerFields(opcode int, payload []byte, answers string) (map[string]any, error) {
	switch protocol.Opcode(opcode) {
	case protocol.OpOk:
		if answers == "Connect" {
			f, err := protocol.ParseConnectOk(payload)
			fields := map[string]any{"requestId": f.RequestID, "schemaLevel": f.SchemaLevel, "protocolVersion": f.ProtocolVersion, "serverVersion": f.ServerVersion}
			if f.ServerGroup != nil {
				fields["serverGroup"] = ReportJSON(f.ServerGroup)
			}
			return fields, err
		}
		f, err := protocol.ParseResetOk(payload)
		return map[string]any{"requestId": f.RequestID, "schemaLevel": f.SchemaLevel}, err
	case protocol.OpMqlOk:
		f, err := protocol.ParseMqlOk(payload)
		return map[string]any{
			"requestId": f.RequestID, "sessionState": f.SessionState, "resultKind": f.Kind, "affectedCount": strconv.FormatInt(f.AffectedCount, 10),
			"message": f.Message, "txId": optional(f.HasTxID, f.TxID.String()), "subscriptionId": optional(f.SubscriptionID != "", f.SubscriptionID),
			"subscriptionKind": optional(f.SubscriptionID != "", f.SubscriptionKind),
		}, err
	case protocol.OpResultEnd:
		f, err := protocol.ParseResultEnd(payload)
		return map[string]any{"requestId": f.RequestID, "sessionState": f.SessionState, "statementOutcome": f.StatementOutcome, "totalCount": strconv.FormatInt(f.TotalCount, 10)}, err
	case protocol.OpError:
		if answers != AnswersOutcome {
			f, err := protocol.ParseError(payload)
			return map[string]any{"requestId": f.RequestID, "sessionState": f.SessionState, "message": f.Message, "errorClass": f.Class, "code": f.Code}, err
		}
		f, err := protocol.ParseErrorWithOutcome(payload)
		outcome := 0
		if f.OutcomeUnknown {
			outcome = 1
		}
		return map[string]any{
			"requestId": f.RequestID, "sessionState": f.SessionState, "message": f.Message, "errorClass": f.Class, "code": f.Code,
			"outcome": optional(f.HasOutcome, outcome), "txId": optional(f.OutcomeUnknown, f.TxID.String()),
		}, err
	case protocol.OpPong:
		f, err := protocol.ParsePong(payload)
		return map[string]any{"echo": hex.EncodeToString(f.Echo)}, err
	case protocol.OpChangeNotification:
		f, err := protocol.ParseChangeNotification(payload)
		return map[string]any{
			"subscriptionId": f.SubscriptionID, "collection": f.Collection, "key": keyOrNil(f.Key, err == nil), "changeType": f.ChangeType,
			"timestamp": strconv.FormatInt(f.Timestamp, 10), "sourceCollection": optional(f.HasSource, f.SourceCollection), "sourceKey": keyOrNil(f.SourceKey, f.HasSource),
		}, err
	case protocol.OpSchemaChanged:
		f, err := protocol.ParseSchemaChanged(payload)
		return map[string]any{"schemaLevel": f.SchemaLevel}, err
	case protocol.OpPluginNotification:
		f, err := protocol.ParsePluginNotification(payload)
		return map[string]any{"subscriptionId": f.SubscriptionID, "pluginId": f.PluginID.String(), "channel": f.Channel, "payload": hex.EncodeToString(f.Payload)}, err
	case protocol.OpSubscriptionEnded:
		f, err := protocol.ParseSubscriptionEnded(payload)
		return map[string]any{"subscriptionId": f.SubscriptionID, "message": f.Message, "errorClass": f.Class, "code": f.Code}, err
	case protocol.OpStatementAnnotations:
		f, err := protocol.ParseStatementAnnotations(payload)
		annotations := []any{}
		for _, a := range f.Values {
			kind, value := annotationJSON(a)
			annotations = append(annotations, map[string]any{"name": a.Name, "type": kind, "value": value})
		}
		return map[string]any{"requestId": f.RequestID, "annotations": annotations}, err
	case protocol.OpServerGroup:
		f, err := protocol.ParseServerGroup(payload)
		return ReportJSON(&f.Report), err
	case protocol.OpSessionTerminated:
		f, err := protocol.ParseSessionTerminated(payload)
		return map[string]any{"message": f.Message, "errorClass": f.Class, "code": f.Code}, err
	case protocol.OpSessionEnded:
		f, err := protocol.ParseSessionEnded(payload)
		return map[string]any{"reason": f.Reason, "message": f.Message, "errorClass": f.Class, "code": f.Code}, err
	}
	return nil, errors.New("no server frame of this opcode")
}
