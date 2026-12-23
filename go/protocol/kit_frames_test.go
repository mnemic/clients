// SPDX-License-Identifier: Apache-2.0

package protocol_test

import (
	"encoding/hex"
	"errors"
	"testing"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

type parameterVector struct {
	Name        string `json:"name"`
	Type        string `json:"type"`
	Value       any    `json:"value"`
	Tag         int    `json:"tag"`
	Bytes       string `json:"bytes"`
	EncodeExact *bool  `json:"encodeExact"`
}

// TestKitParameters encodes every value of parameters.json to its tag and bytes and decodes every tag and bytes
// back to its value.
func TestKitParameters(t *testing.T) {
	var params struct {
		Parameters []parameterVector `json:"parameters"`
	}
	kit.Read(t, "parameters.json", &params)
	if len(params.Parameters) == 0 {
		t.Fatal("parameters.json holds no vector")
	}
	for _, v := range params.Parameters {
		t.Run(v.Name, func(t *testing.T) {
			want := kit.FromHex(t, v.Bytes)
			value := kit.ValueOf(t, v.Type, v.Value)
			encoded, err := protocol.AppendValue(nil, value)
			if err != nil {
				t.Fatalf("encoding %v: %v", value, err)
			}
			if encoded[0] != byte(v.Tag) {
				t.Fatalf("tag %d, want %d", encoded[0], v.Tag)
			}
			if v.EncodeExact == nil || *v.EncodeExact {
				if hex.EncodeToString(encoded[1:]) != v.Bytes {
					t.Fatalf("bytes %x, want %s", encoded[1:], v.Bytes)
				}
			}
			decoded, n, err := protocol.DecodeValue(protocol.Tag(v.Tag), want)
			if err != nil {
				t.Fatalf("decoding: %v", err)
			}
			if n != len(want) {
				t.Fatalf("decoding read %d of %d bytes", n, len(want))
			}
			if v.Type == "NULL" {
				if decoded != nil {
					t.Fatalf("NULL decoded to %v", decoded)
				}
				return
			}
			typ, ok := protocol.ParseType(v.Type)
			if !ok {
				t.Fatalf("no type %s", v.Type)
			}
			if msg := kit.SameValue(t, typ, decoded, v.Value); msg != "" {
				t.Fatal(msg)
			}
		})
	}
}

type frameVector struct {
	Name      string         `json:"name"`
	Direction string         `json:"direction"`
	Opcode    int            `json:"opcode"`
	Payload   string         `json:"payload"`
	Frame     string         `json:"frame"`
	Fields    map[string]any `json:"fields"`
	// Answers is the request an Error answers when that decides its layout.
	Answers  string   `json:"answers"`
	Requires []string `json:"requires"`
}

type malformedFrame struct {
	Name    string `json:"name"`
	Opcode  int    `json:"opcode"`
	Payload string `json:"payload"`
	// Answers is the request an Ok answers, Connect or ResetSession, or an Error's, which decides the frame's layout.
	Answers  string   `json:"answers"`
	Requires []string `json:"requires"`
}

// buildClientFrame is the whole frame a client frame's fields describe.
func buildClientFrame(tb testing.TB, opcode int, fields map[string]any) []byte {
	tb.Helper()
	switch protocol.Opcode(opcode) {
	case protocol.OpConnect, protocol.OpConnectWithSessionParameters:
		frame, err := protocol.AppendConnectRequest(nil, uint32(kit.Number(tb, fields["requestId"])), kit.ConnectOf(tb, fields))
		if err != nil {
			tb.Fatal(err)
		}
		return frame
	case protocol.OpExecuteMql:
		frame, err := protocol.AppendExecuteMql(nil, uint32(kit.Number(tb, fields["requestId"])), kit.ExecuteOf(tb, fields))
		if err != nil {
			tb.Fatal(err)
		}
		return frame
	case protocol.OpCancelRequest:
		return protocol.AppendCancelRequest(nil, uint32(kit.Number(tb, fields["targetRequestId"])))
	case protocol.OpResetSession:
		return protocol.AppendResetSession(nil, uint32(kit.Number(tb, fields["requestId"])))
	case protocol.OpPing:
		return protocol.AppendPing(nil, kit.FromHex(tb, fields["payload"].(string)))
	}
	tb.Fatalf("no client frame of opcode %d", opcode)
	return nil
}

// TestKitFrames builds every client frame of frames.json from its fields, parses every server frame to its fields,
// and refuses every malformed payload with a protocol fault.
func TestKitFrames(t *testing.T) {
	var frames struct {
		Frames    []frameVector    `json:"frames"`
		Malformed []malformedFrame `json:"malformed"`
	}
	kit.Read(t, "frames.json", &frames)
	if len(frames.Frames) == 0 || len(frames.Malformed) == 0 {
		t.Fatal("frames.json holds no frames or no malformed payloads")
	}
	for _, v := range frames.Frames {
		t.Run(v.Direction+"/"+v.Name, func(t *testing.T) {
			kit.Skip(t, v.Requires)
			frame := kit.FromHex(t, v.Frame)
			if want := protocol.AppendFrame(nil, protocol.Opcode(v.Opcode), kit.FromHex(t, v.Payload)); hex.EncodeToString(want) != v.Frame {
				t.Fatalf("the kit's frame %s is not its payload framed", v.Frame)
			}
			if v.Direction == "client" {
				if got := buildClientFrame(t, v.Opcode, v.Fields); hex.EncodeToString(got) != v.Frame {
					t.Fatalf("built %x, want %s", got, v.Frame)
				}
				return
			}
			var reader protocol.FrameReader
			reader.Feed(frame)
			cut, ok, err := reader.Next()
			if err != nil || !ok || int(cut.Opcode) != v.Opcode || hex.EncodeToString(cut.Body) != v.Payload {
				t.Fatalf("the frame reader cut %v %v %v", cut, ok, err)
			}
			answers := v.Answers
			if _, connectOk := v.Fields["serverVersion"]; connectOk {
				answers = "Connect"
			}
			fields, err := kit.ServerFields(v.Opcode, cut.Body, answers)
			if err != nil {
				t.Fatalf("parsing: %v", err)
			}
			if got, want, same := kit.SameJSON(t, fields, v.Fields); !same {
				t.Fatalf("parsed\n%s\nwant\n%s", got, want)
			}
		})
	}
	for _, m := range frames.Malformed {
		t.Run("malformed/"+m.Name, func(t *testing.T) {
			kit.Skip(t, m.Requires)
			if protocol.Opcode(m.Opcode) == protocol.OpOk && m.Answers != "Connect" && m.Answers != "ResetSession" {
				t.Fatalf("an Ok entry answers %q, not Connect or ResetSession", m.Answers)
			}
			_, err := kit.ServerFields(m.Opcode, kit.FromHex(t, m.Payload), m.Answers)
			var perr *protocol.ProtocolError
			if !errors.As(err, &perr) {
				t.Fatalf("not refused with a protocol fault: %v", err)
			}
			if perr.Category != protocol.FaultBody {
				t.Fatalf("refused as %s, want body", perr.Category)
			}
		})
	}
}
