// SPDX-License-Identifier: Apache-2.0

package kit

import (
	"encoding/binary"

	"mnemic.io/go/protocol"
)

// The frames a server writes, for tests that script one.

func u32(v uint32) []byte { return binary.LittleEndian.AppendUint32(nil, v) }

func text16(s string) []byte {
	return append(binary.LittleEndian.AppendUint16(nil, uint16(len(s))), s...)
}

// ConnectOk is a Connect-Ok frame.
func ConnectOk(id uint32, level int32, version string) []byte {
	body := append(u32(id), u32(uint32(level))...)
	body = binary.LittleEndian.AppendUint16(body, protocol.ProtocolVersion)
	return protocol.AppendFrame(nil, protocol.OpOk, append(body, text16(version)...))
}

// Report is a report of a server group as the end of a Connect-Ok and the body of a ServerGroup carry it.
func Report(g *protocol.GroupReport) []byte {
	b := append(append([]byte{}, g.GroupID[:]...), g.Instance[:]...)
	b = binary.LittleEndian.AppendUint64(b, uint64(g.Number))
	b = binary.LittleEndian.AppendUint64(b, uint64(g.Epoch))
	b = append(append(b, g.Revision[:]...), byte(g.Flags))
	b = append(b, u32(g.StalenessMs)...)
	b = append(append(b, byte(len(g.Reason))), g.Reason...)
	b = append(b, byte(g.Self), byte(g.Writable), byte(len(g.Servers)))
	for _, s := range g.Servers {
		b = append(append(b, byte(len(s.ID))), s.ID...)
		b = append(append(b, byte(len(s.Host))), s.Host...)
		b = binary.LittleEndian.AppendUint16(b, s.Port)
		if !s.HasFingerprint {
			b = append(b, 0)
			continue
		}
		b = append(append(b, 1), s.Fingerprint[:]...)
	}
	return b
}

// ResetOk is a Reset-Ok frame.
func ResetOk(id uint32, level int32) []byte {
	return protocol.AppendFrame(nil, protocol.OpOk, append(u32(id), u32(uint32(level))...))
}

// MqlOk is an MqlOk frame of kind affected (count >= 0) or done (count < 0), without a transaction or subscription.
func MqlOk(id uint32, state protocol.SessionState, count int64, message string) []byte {
	kind, n := byte(protocol.ResultAffected), count
	if count < 0 {
		kind, n = byte(protocol.ResultDone), 0
	}
	body := append(u32(id), byte(state), kind)
	body = binary.LittleEndian.AppendUint64(body, uint64(n))
	body = append(body, text16(message)...)
	return protocol.AppendFrame(nil, protocol.OpMqlOk, append(body, 0, 0))
}

// SubscribeOk is the MqlOk of a SUBSCRIBE naming a subscription and its kind.
func SubscribeOk(id uint32, subscription string, kind protocol.SubscriptionKind) []byte {
	body := append(u32(id), byte(protocol.SessionSubscriptions), byte(protocol.ResultDone))
	body = binary.LittleEndian.AppendUint64(body, 0)
	body = append(body, text16("Subscription created.")...)
	body = append(body, 0, 1)
	body = append(body, text16(subscription)...)
	return protocol.AppendFrame(nil, protocol.OpMqlOk, append(body, byte(kind)))
}

// Error is an Error frame.
func Error(id uint32, state protocol.SessionState, class protocol.ErrorClass, code, message string) []byte {
	body := append(u32(id), byte(state))
	body = append(body, text16(message)...)
	body = append(body, byte(class), byte(len(code)))
	return protocol.AppendFrame(nil, protocol.OpError, append(body, code...))
}

// WithOutcome is an Error frame with the outcome a request that asked for it reads: the transaction whose commit is in
// doubt, or none when tx is nil.
func WithOutcome(frame []byte, tx *protocol.UUID) []byte {
	body := append([]byte{}, frame[5:]...)
	if tx == nil {
		return protocol.AppendFrame(nil, protocol.OpError, append(body, 0))
	}
	return protocol.AppendFrame(nil, protocol.OpError, append(append(body, 1), tx[:]...))
}

// IDSchema is a result schema payload of one column, [Id] INT32 PRIMARY KEY.
var IDSchema = []byte{0xFF, 0x01, 0, 0, 0, 0, 0, 0, 1, 0, 0x01, 0x02, 0x00, 2, 0, 'I', 'd'}

// ResultSchema is a ResultSchema frame carrying a schema payload.
func ResultSchema(id uint32, schema []byte) []byte {
	return protocol.AppendFrame(nil, protocol.OpResultSchema, append(u32(id), schema...))
}

// IDRow is a Row frame of IDSchema.
func IDRow(id uint32, value int32) []byte {
	return protocol.AppendFrame(nil, protocol.OpRow, append(append(u32(id), 0), u32(uint32(value))...))
}

// ResultEnd is a ResultEnd frame without a total count.
func ResultEnd(id uint32, state protocol.SessionState, outcome bool) []byte {
	body := append(u32(id), byte(state), 0)
	if outcome {
		body[5] = 1
	}
	return protocol.AppendFrame(nil, protocol.OpResultEnd, binary.LittleEndian.AppendUint64(body, ^uint64(0)))
}

// Pong is a Pong frame.
func Pong(echo []byte) []byte {
	return protocol.AppendFrame(nil, protocol.OpPong, echo)
}

// SchemaChanged is a SchemaChanged frame.
func SchemaChanged(level int32) []byte {
	return protocol.AppendFrame(nil, protocol.OpSchemaChanged, u32(uint32(level)))
}

// SessionTerminated is a SessionTerminated frame.
func SessionTerminated() []byte {
	body := text16("The server is shutting down.")
	body = append(body, byte(protocol.ClassCancellation), byte(len("SESSION_TERMINATED")))
	return protocol.AppendFrame(nil, protocol.OpSessionTerminated, append(body, "SESSION_TERMINATED"...))
}

// Annotations is a StatementAnnotations frame of values, each a string, an int64 or a bool.
func Annotations(id uint32, values ...protocol.Annotation) []byte {
	body := append(u32(id), byte(len(values)))
	for _, a := range values {
		body = append(append(body, byte(len(a.Name))), a.Name...)
		switch v := a.Value.(type) {
		case string:
			body = append(append(append(body, 1), u32(uint32(len(v)))...), v...)
		case int64:
			body = binary.LittleEndian.AppendUint64(append(body, 3), uint64(v))
		case bool:
			body = append(body, 5, 0)
			if v {
				body[len(body)-1] = 1
			}
		}
	}
	return protocol.AppendFrame(nil, protocol.OpStatementAnnotations, body)
}

// SessionEnded is the SessionEnded frame of a session a server plugin ended for reason.
func SessionEnded(reason string) []byte {
	body := append([]byte{byte(len(reason))}, reason...)
	body = append(body, text16("The session was ended by the server: "+reason+".")...)
	body = append(body, byte(protocol.ClassTransient), byte(len("SESSION_ENDED")))
	return protocol.AppendFrame(nil, protocol.OpSessionEnded, append(body, "SESSION_ENDED"...))
}

// Change is a ChangeNotification frame with an INT32 key and no source.
func Change(subscription string, key int32) []byte {
	body := text16(subscription)
	body = append(body, text16("[Shop].[Orders]")...)
	body = append(body, byte(protocol.TagInt32))
	body = append(body, u32(uint32(key))...)
	body = append(body, text16("Insert")...)
	body = binary.LittleEndian.AppendUint64(body, 638_540_370_000_000_000)
	return protocol.AppendFrame(nil, protocol.OpChangeNotification, append(body, 0))
}
