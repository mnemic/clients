// SPDX-License-Identifier: Apache-2.0

package protocol_test

import (
	"bytes"
	"encoding/binary"
	"errors"
	"testing"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// Every decoder is fuzzed: it never panics, and it refuses what it refuses with a *ProtocolError. The seeds are the
// kit's own bytes, read from the pinned manual.

func requireFault(t *testing.T, err error) {
	t.Helper()
	if err == nil {
		return
	}
	var perr *protocol.ProtocolError
	if !errors.As(err, &perr) {
		t.Fatalf("refused with %T, not a *ProtocolError: %v", err, err)
	}
}

func FuzzServerFrame(f *testing.F) {
	var frames struct {
		Frames []struct {
			Direction string `json:"direction"`
			Opcode    int    `json:"opcode"`
			Payload   string `json:"payload"`
		} `json:"frames"`
		Malformed []struct {
			Opcode  int    `json:"opcode"`
			Payload string `json:"payload"`
		} `json:"malformed"`
	}
	kit.Read(f, "frames.json", &frames)
	for _, v := range frames.Frames {
		if v.Direction == "server" {
			f.Add(byte(v.Opcode), kit.FromHex(f, v.Payload))
		}
	}
	for _, m := range frames.Malformed {
		f.Add(byte(m.Opcode), kit.FromHex(f, m.Payload))
	}
	f.Fuzz(func(t *testing.T, opcode byte, payload []byte) {
		for _, answers := range []string{"", "Connect", kit.AnswersOutcome} {
			if _, err := kit.ServerFields(int(opcode), payload, answers); err != nil && err.Error() != "no server frame of this opcode" {
				requireFault(t, err)
			}
		}
	})
}

func FuzzResultSchema(f *testing.F) {
	var results kit.ResultsKit
	kit.Read(f, "results.json", &results)
	for _, c := range results.Cases {
		f.Add(kit.FromHex(f, c.Schema))
	}
	for _, m := range results.Malformed {
		f.Add(kit.FromHex(f, m.Schema))
	}
	f.Fuzz(func(t *testing.T, payload []byte) {
		schema, err := protocol.DecodeResultSchema(payload)
		requireFault(t, err)
		if err == nil {
			// A schema the decoder accepts compiles into a row decoder.
			protocol.NewRowDecoder(schema)
		}
	})
}

func FuzzRow(f *testing.F) {
	var results kit.ResultsKit
	kit.Read(f, "results.json", &results)
	var decoders []*protocol.RowDecoder
	for _, c := range results.Cases {
		schema, err := protocol.DecodeResultSchema(kit.FromHex(f, c.Schema))
		if err != nil {
			f.Fatal(err)
		}
		index := len(decoders)
		decoders = append(decoders, protocol.NewRowDecoder(schema))
		for _, row := range c.Rows {
			f.Add(byte(index), kit.FromHex(f, row))
		}
	}
	f.Fuzz(func(t *testing.T, which byte, row []byte) {
		_, err := decoders[int(which)%len(decoders)].Decode(row)
		requireFault(t, err)
	})
}

func FuzzDecodeValue(f *testing.F) {
	var params struct {
		Parameters []struct {
			Tag   int    `json:"tag"`
			Bytes string `json:"bytes"`
		} `json:"parameters"`
	}
	kit.Read(f, "parameters.json", &params)
	for _, p := range params.Parameters {
		f.Add(byte(p.Tag), kit.FromHex(f, p.Bytes))
	}
	f.Fuzz(func(t *testing.T, tag byte, data []byte) {
		value, n, err := protocol.DecodeValue(protocol.Tag(tag), data)
		requireFault(t, err)
		if err != nil {
			return
		}
		// What decodes encodes back to the same bytes, but a NaN's payload.
		encoded, err := protocol.AppendValue(nil, value)
		if err != nil {
			t.Fatalf("a decoded %T does not encode: %v", value, err)
		}
		if protocol.Tag(tag) != protocol.TagFloat64 && !bytes.Equal(encoded[1:], data[:n]) {
			t.Fatalf("tag %d: %x decoded to %v, which encodes to %x", tag, data[:n], value, encoded)
		}
	})
}

func FuzzDecimalText(f *testing.F) {
	for _, s := range []string{"0", "-0.00", "12.50", "79228162514264337593543950335", "1.5E-3", ".5", "-1e+5"} {
		f.Add(s)
	}
	f.Fuzz(func(t *testing.T, text string) {
		d, err := protocol.ParseDecimal(text)
		if err != nil {
			return
		}
		again, err := protocol.ParseDecimal(d.String())
		if err != nil || again != d {
			t.Fatalf("%q read as %s, which reads back as %v (%v)", text, d, again, err)
		}
	})
}

// FuzzConnection feeds arbitrary server bytes to a connection with requests of every kind awaiting their answers:
// the core never panics, and when it faults every request fails.
func FuzzConnection(f *testing.F) {
	var sessions kit.SessionsKit
	kit.Read(f, "sessions.json", &sessions)
	for _, s := range sessions.Scenarios {
		for _, step := range s.Steps {
			if step.Receive != nil {
				f.Add(step.Receive.Wire(f))
			}
		}
	}
	f.Add(append(kit.ResultSchema(2, kit.IDSchema), kit.IDRow(2, 1)...))
	f.Fuzz(func(t *testing.T, data []byte) {
		c := protocol.NewConn(protocol.Options{})
		connect, _ := c.Connect("shop", "app", "secret")
		c.Receive(kit.ConnectOk(connect, 1, "1.0.0"))
		for i, mql := range []string{"FROM [A].[B]", "SUBSCRIBE TO [A].[B]", "COMMIT"} {
			if _, err := c.Execute(protocol.ExecuteMql{MQL: mql, Options: protocol.RequestOptions{IncludeTotalCount: i == 0}}); err != nil {
				t.Fatal(err)
			}
		}
		c.Ping(binary.LittleEndian.AppendUint64(nil, 7))
		c.TakeEvents()
		for len(data) > 0 {
			n := min(len(data), 1+int(data[0])%64)
			c.Receive(data[:n])
			data = data[n:]
		}
		c.ReceiveEnd()
		for _, e := range c.TakeEvents() {
			if ev, ok := e.(protocol.Faulted); ok {
				requireFault(t, ev.Err)
			}
		}
		if c.Phase() == protocol.PhaseReady || c.Phase() == protocol.PhaseUnauthenticated || c.InFlight() != 0 || c.Queued() != 0 {
			t.Fatalf("the connection is %s with %d requests in flight after the end of the stream", c.Phase(), c.InFlight())
		}
	})
}
