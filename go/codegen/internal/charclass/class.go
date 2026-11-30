// SPDX-License-Identifier: Apache-2.0

// Package charclass is what the code generator makes of each code point, by a table fixed to one Unicode version, so
// one catalog generates the same file under every Go release the module supports, whose unicode and strconv packages
// each carry the Unicode version of their release, and every Go release reads the identifiers it writes.
//
// The table is Unicode 15.0.0's, the version of Go 1.26, the oldest release the module supports, whose compiler
// reads exactly its letters and decimal digits in an identifier; a later release reads a superset. go generate
// writes it again from the running Go's unicode tables, and refuses to under a Go of another Unicode version.
package charclass

//go:generate go run ./internal/gen 15.0.0 table.go

import (
	"sort"
	"unicode"
)

// Class is what a code point is to the generator.
type Class uint8

const (
	// Unprintable is a space other than U+0020, a private-use or surrogate code point, or one Unicode leaves
	// unassigned: a string literal escapes it, a comment holds it as it is.
	Unprintable Class = iota
	// Unsafe is a control character, a format character, such as a byte order mark or a bidirectional override, or a
	// line or paragraph separator: a comment cannot hold it as it is, so the text holding it is written quoted.
	Unsafe
	// Symbol is a mark, a number other than a decimal digit, punctuation or a symbol: printable, but no part of an
	// identifier.
	Symbol
	// Digit is a decimal digit, Nd, which an identifier holds after its first character.
	Digit
	// Letter is a letter that is not upper case, Ll, Lt, Lm or Lo.
	Letter
	// Upper is an upper-case letter, Lu, which an exported identifier begins with.
	Upper
)

// Of is the class of r by the embedded table (table.go), whatever the running Go's Unicode version is.
func Of(r rune) Class {
	if r < 0 || r > unicode.MaxRune {
		return Unprintable
	}
	i := sort.Search(len(runs), func(i int) bool { return rune(runs[i]>>4) > r }) - 1
	return Class(runs[i] & 0xF)
}

// Classify is the class of r by the running Go's unicode tables, of its own Unicode version: the source table.go is
// generated from, and is held equal to while that version is the table's.
func Classify(r rune) Class {
	switch {
	case unicode.Is(unicode.Lu, r):
		return Upper
	case unicode.IsLetter(r):
		return Letter
	case unicode.Is(unicode.Nd, r):
		return Digit
	case unicode.IsControl(r) || unicode.In(r, unicode.Cf, unicode.Zl, unicode.Zp):
		return Unsafe
	case unicode.In(r, unicode.M, unicode.N, unicode.P, unicode.S):
		return Symbol
	}
	return Unprintable
}

// InIdentifier reports whether Go reads r in an identifier after its first character: a letter or a decimal digit.
func InIdentifier(r rune) bool {
	return Of(r) >= Digit
}

// IsLetter reports whether r is a letter, which Go reads as an identifier's first character, as _ too.
func IsLetter(r rune) bool {
	return Of(r) >= Letter
}

// IsUpper reports whether r is an upper-case letter, which makes an identifier it begins exported.
func IsUpper(r rune) bool {
	return Of(r) == Upper
}

// IsPrint reports whether r is printable as strconv.IsPrint means it, a letter, a mark, a number, punctuation, a
// symbol or U+0020, which a string literal holds as it is.
func IsPrint(r rune) bool {
	return r == ' ' || Of(r) >= Symbol
}

// IsUnsafeInComment reports whether a // comment cannot hold r as it is.
func IsUnsafeInComment(r rune) bool {
	return Of(r) == Unsafe
}
