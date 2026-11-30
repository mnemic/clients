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

func optional[T any](present bool, v T) any {
	if !present {
		return nil
	}
	return v
}

// ServerFields parses a server frame's payload into the fields frames.json names.
func ServerFields(opcode int, payload []byte, connectOk bool) (map[string]any, error) {
	switch protocol.Opcode(opcode) {
	case protocol.OpOk:
		if connectOk {
			f, err := protocol.ParseConnectOk(payload)
			return map[string]any{"requestId": f.RequestID, "schemaLevel": f.SchemaLevel, "protocolVersion": f.ProtocolVersion, "serverVersion": f.ServerVersion}, err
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
		f, err := protocol.ParseError(payload)
		return map[string]any{"requestId": f.RequestID, "sessionState": f.SessionState, "message": f.Message, "errorClass": f.Class, "code": f.Code}, err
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
	case protocol.OpSessionTerminated:
		f, err := protocol.ParseSessionTerminated(payload)
		return map[string]any{"message": f.Message, "errorClass": f.Class, "code": f.Code}, err
	}
	return nil, errors.New("no server frame of this opcode")
}
