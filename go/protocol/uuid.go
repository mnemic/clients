// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"bytes"
	"errors"
)

// UUID is a GUID: the 16 bytes of an RFC 9562 UUID in network byte order, as every GUID travels (values.md#guid).
// It is comparable with ==, and it converts to and from any other [16]byte type, such as the standard library's
// uuid.UUID, by a plain conversion.
type UUID [16]byte

// ParseUUID reads a UUID from its 36-character hyphenated text, in either case, and also from the 32 bare hexadecimal
// digits, the form in braces and the urn:uuid: form, as the standard library's uuid.Parse does.
func ParseUUID(s string) (UUID, error) {
	var u UUID
	switch {
	case len(s) == 36+9 && (s[:9] == "urn:uuid:" || s[:9] == "URN:UUID:"):
		s = s[9:]
	case len(s) == 38 && s[0] == '{' && s[37] == '}':
		s = s[1:37]
	}
	switch len(s) {
	case 36:
		if s[8] != '-' || s[13] != '-' || s[18] != '-' || s[23] != '-' {
			return u, errors.New("mnemic: a UUID's text has its hyphens out of place")
		}
		s = s[:8] + s[9:13] + s[14:18] + s[19:23] + s[24:]
	case 32:
	default:
		return u, errors.New("mnemic: a UUID's text is not 36 hyphenated or 32 bare hexadecimal digits")
	}
	for i := range 16 {
		hi, ok1 := unhex(s[2*i])
		lo, ok2 := unhex(s[2*i+1])
		if !ok1 || !ok2 {
			return UUID{}, errors.New("mnemic: a UUID's text holds a character that is no hexadecimal digit")
		}
		u[i] = hi<<4 | lo
	}
	return u, nil
}

// MustParseUUID is ParseUUID that panics on malformed text, for constants.
func MustParseUUID(s string) UUID {
	u, err := ParseUUID(s)
	if err != nil {
		panic(err)
	}
	return u
}

func unhex(c byte) (byte, bool) {
	switch {
	case '0' <= c && c <= '9':
		return c - '0', true
	case 'a' <= c && c <= 'f':
		return c - 'a' + 10, true
	case 'A' <= c && c <= 'F':
		return c - 'A' + 10, true
	}
	return 0, false
}

// String is the canonical text: 36 lowercase characters in groups of 8, 4, 4, 4 and 12.
func (u UUID) String() string {
	b, _ := u.AppendText(make([]byte, 0, 36))
	return string(b)
}

// AppendText appends the canonical text.
func (u UUID) AppendText(b []byte) ([]byte, error) {
	const digits = "0123456789abcdef"
	for i, c := range u {
		if i == 4 || i == 6 || i == 8 || i == 10 {
			b = append(b, '-')
		}
		b = append(b, digits[c>>4], digits[c&15])
	}
	return b, nil
}

// MarshalText is the canonical text.
func (u UUID) MarshalText() ([]byte, error) {
	return u.AppendText(make([]byte, 0, 36))
}

// UnmarshalText reads any form ParseUUID reads.
func (u *UUID) UnmarshalText(b []byte) error {
	parsed, err := ParseUUID(string(b))
	if err != nil {
		return err
	}
	*u = parsed
	return nil
}

// Compare orders two UUIDs by their bytes, which is how MQL orders GUIDs.
func (u UUID) Compare(v UUID) int {
	return bytes.Compare(u[:], v[:])
}
