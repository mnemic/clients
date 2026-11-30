// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"encoding/binary"
	"fmt"
	"unicode/utf8"
)

// reader is a cursor over one frame body. A read past the end, or a byte left at finish, is malformed; the first
// failure sticks, and every later read returns a zero value, so a parser checks err once it read what it needs.
type reader struct {
	data []byte
	pos  int
	end  int
	what string
	err  *ProtocolError
}

func newReader(data []byte, what string) *reader {
	return &reader{data: data, end: len(data), what: what}
}

func (r *reader) failf(format string, args ...any) {
	if r.err == nil {
		r.err = &ProtocolError{Category: FaultBody, Message: r.what + ": " + fmt.Sprintf(format, args...)}
	}
}

func (r *reader) ok() bool {
	return r.err == nil
}

func (r *reader) remaining() int {
	return r.end - r.pos
}

// take returns the next n bytes, or nil once a read failed.
func (r *reader) take(n int, field string) []byte {
	if r.err != nil {
		return nil
	}
	if n < 0 || r.end-r.pos < n {
		r.failf("%s runs past the end of its body", field)
		return nil
	}
	b := r.data[r.pos : r.pos+n : r.pos+n]
	r.pos += n
	return b
}

func (r *reader) u8(field string) uint8 {
	b := r.take(1, field)
	if b == nil {
		return 0
	}
	return b[0]
}

func (r *reader) marker(field string) bool {
	v := r.u8(field)
	if v > 1 {
		r.failf("%s is %d, but a marker is 0 or 1", field, v)
	}
	return v == 1
}

func (r *reader) u16(field string) uint16 {
	b := r.take(2, field)
	if b == nil {
		return 0
	}
	return binary.LittleEndian.Uint16(b)
}

func (r *reader) i16(field string) int16 {
	return int16(r.u16(field))
}

func (r *reader) u32(field string) uint32 {
	b := r.take(4, field)
	if b == nil {
		return 0
	}
	return binary.LittleEndian.Uint32(b)
}

func (r *reader) i32(field string) int32 {
	return int32(r.u32(field))
}

func (r *reader) i64(field string) int64 {
	b := r.take(8, field)
	if b == nil {
		return 0
	}
	return int64(binary.LittleEndian.Uint64(b))
}

func (r *reader) text(n int, field string) string {
	b := r.take(n, field)
	if b == nil {
		return ""
	}
	if !utf8.Valid(b) {
		r.failf("%s is not strict UTF-8", field)
		return ""
	}
	return string(b)
}

// textU16 is text behind a two-byte unsigned length.
func (r *reader) textU16(field string) string {
	return r.text(int(r.u16(field)), field)
}

// textI16 is a result schema's short string: a signed 16-bit length, 0 to 32,767, then strict UTF-8.
func (r *reader) textI16(field string) string {
	n := r.i16(field)
	if n < 0 {
		r.failf("%s has the negative length %d", field, n)
		return ""
	}
	return r.text(int(n), field)
}

// lengthI32 is a signed 32-bit length, never negative.
func (r *reader) lengthI32(field string) int {
	n := r.i32(field)
	if n < 0 {
		r.failf("%s has the negative length %d", field, n)
		return 0
	}
	return int(n)
}

func (r *reader) guid(field string) UUID {
	var u UUID
	copy(u[:], r.take(16, field))
	return u
}

func (r *reader) nonzeroGUID(field string) UUID {
	u := r.guid(field)
	if r.ok() && u == (UUID{}) {
		r.failf("%s is the all-zero GUID", field)
	}
	return u
}

// finish refuses bytes left after the last field.
func (r *reader) finish() {
	if r.err == nil && r.pos != r.end {
		r.failf("%d bytes follow its last field", r.end-r.pos)
	}
}

// result is the reader's failure as an error, or nil.
func (r *reader) result() error {
	if r.err == nil {
		return nil
	}
	return r.err
}
