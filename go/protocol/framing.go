// SPDX-License-Identifier: Apache-2.0

package protocol

import "encoding/binary"

// Frame size limits (framing.md#frame-size-limits): the largest length a frame may have, which counts its opcode and
// body.
const (
	// MaxFrameLength bounds every server frame, and every client frame once a Connect succeeded.
	MaxFrameLength = 16_777_216
	// MaxFrameLengthBeforeConnect bounds every client frame until a Connect succeeded.
	MaxFrameLengthBeforeConnect = 16_384
)

// Opcode is the kind of a frame (framing.md#opcodes).
type Opcode uint8

// The opcodes.
const (
	OpConnect       Opcode = 0x60
	OpResetSession  Opcode = 0x61
	OpCancelRequest Opcode = 0x62
	// OpConnectWithSessionParameters is a Connect that also gives the session parameters the session starts with.
	OpConnectWithSessionParameters Opcode = 0x63

	OpPing               Opcode = 0x70
	OpExecuteMql         Opcode = 0xA0
	OpPong               Opcode = 0x71
	OpChangeNotification Opcode = 0x72
	OpSchemaChanged      Opcode = 0x73
	OpPluginNotification Opcode = 0x74
	OpSessionTerminated  Opcode = 0x75
	OpSubscriptionEnded  Opcode = 0x76
	OpSessionEnded       Opcode = 0x77
	OpServerGroup        Opcode = 0x78
	OpOk                 Opcode = 0x80
	OpError              Opcode = 0x81
	OpResultEnd          Opcode = 0xA2
	OpMqlOk              Opcode = 0xA3
	OpRow                Opcode = 0xA4
	OpResultSchema       Opcode = 0xA5
	// OpStatementAnnotations carries the values server plugins set on the answer whose terminal frame it comes before.
	OpStatementAnnotations Opcode = 0xA6
)

// String names the opcode as the framing page does.
func (o Opcode) String() string {
	switch o {
	case OpConnect:
		return "Connect"
	case OpResetSession:
		return "ResetSession"
	case OpCancelRequest:
		return "CancelRequest"
	case OpConnectWithSessionParameters:
		return "ConnectWithSessionParameters"
	case OpPing:
		return "Ping"
	case OpExecuteMql:
		return "ExecuteMql"
	case OpPong:
		return "Pong"
	case OpChangeNotification:
		return "ChangeNotification"
	case OpSchemaChanged:
		return "SchemaChanged"
	case OpPluginNotification:
		return "PluginNotification"
	case OpSessionTerminated:
		return "SessionTerminated"
	case OpSubscriptionEnded:
		return "SubscriptionEnded"
	case OpSessionEnded:
		return "SessionEnded"
	case OpServerGroup:
		return "ServerGroup"
	case OpOk:
		return "Ok"
	case OpError:
		return "Error"
	case OpResultEnd:
		return "ResultEnd"
	case OpMqlOk:
		return "MqlOk"
	case OpRow:
		return "Row"
	case OpResultSchema:
		return "ResultSchema"
	case OpStatementAnnotations:
		return "StatementAnnotations"
	}
	return "0x" + hexByte(uint8(o))
}

func hexByte(b uint8) string {
	const digits = "0123456789abcdef"
	return string([]byte{digits[b>>4], digits[b&15]})
}

// Frame is one frame cut from the stream: its opcode and its body, the bytes after the opcode.
type Frame struct {
	Opcode Opcode
	Body   []byte
}

// FrameReader buffers the bytes of a stream and cuts them into frames: it checks a frame's length as soon as its four
// bytes arrive, then waits for exactly that many bytes.
type FrameReader struct {
	buf   []byte
	start int
}

// Feed appends bytes read from the stream.
func (f *FrameReader) Feed(data []byte) {
	if f.start > 0 && f.start == len(f.buf) {
		f.buf = f.buf[:0]
		f.start = 0
	}
	f.buf = append(f.buf, data...)
}

// Buffered is the number of bytes read but not yet cut into a frame.
func (f *FrameReader) Buffered() int {
	return len(f.buf) - f.start
}

// Next cuts the next complete frame, reporting false until one has arrived. A length below 1 or above MaxFrameLength
// is a framing fault. The frame's body aliases the reader's buffer until the next Feed.
func (f *FrameReader) Next() (Frame, bool, error) {
	pending := f.buf[f.start:]
	if len(pending) < 4 {
		f.compact()
		return Frame{}, false, nil
	}
	length := int32(binary.LittleEndian.Uint32(pending))
	if length < 1 || length > MaxFrameLength {
		return Frame{}, false, faultf(FaultFraming, "a frame has the length %d, outside 1 to %d", length, MaxFrameLength)
	}
	end := 4 + int(length)
	if len(pending) < end {
		f.compact()
		return Frame{}, false, nil
	}
	frame := Frame{Opcode: Opcode(pending[4]), Body: pending[5:end:end]}
	f.start += end
	return frame, true, nil
}

// compact moves an incomplete frame's bytes to the front of the buffer once most of it was consumed.
func (f *FrameReader) compact() {
	if f.start == 0 {
		return
	}
	n := copy(f.buf, f.buf[f.start:])
	f.buf = f.buf[:n]
	f.start = 0
}

// End reports the end of the stream: a framing fault unless it ended between frames.
func (f *FrameReader) End() error {
	if n := f.Buffered(); n > 0 {
		return faultf(FaultFraming, "the stream ended inside a frame, %d bytes into it", n)
	}
	return nil
}

// AppendFrame appends a whole frame: the length, which counts the opcode and the body, the opcode and the body.
func AppendFrame(dst []byte, opcode Opcode, body []byte) []byte {
	dst = binary.LittleEndian.AppendUint32(dst, uint32(len(body)+1))
	dst = append(dst, byte(opcode))
	return append(dst, body...)
}
