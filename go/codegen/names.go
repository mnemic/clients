// SPDX-License-Identifier: Apache-2.0

package codegen

import (
	"fmt"
	"go/token"
	"strconv"
	"strings"
	"unicode/utf8"

	mnemic "mnemic.io/go"
	"mnemic.io/go/codegen/internal/charclass"
	"mnemic.io/go/internal/mql"
	"mnemic.io/go/protocol"
)

// parseName reads a name as the catalog writes it, [Ns].[Name] or [Name], each ] of a name doubled, into its
// namespace (empty at the top level) and name; a ].[ inside a name never splits it.
func parseName(name string) (namespace, own string, err error) {
	switch parts, ok := mql.SplitQualified(name); {
	case ok && len(parts) == 1:
		return "", parts[0], nil
	case ok && len(parts) == 2:
		return parts[0], parts[1], nil
	}
	return "", "", errorf("%q is no name in the form [Namespace].[Name] or [Name]", name)
}

// words splits a name into its runs of letters and digits, apostrophes removed, so "It's refunded" is "Its" and
// "refunded" and "unit price" is "unit" and "price". Letters and digits are those of the generator's Unicode 15.0
// table (charclass), which every Go release the module supports reads in an identifier, whatever the running Go's
// own tables say, so a character Unicode 15.0 does not have separates words as punctuation does.
func words(name string) []string {
	name = strings.NewReplacer("'", "", "’", "").Replace(name)
	return strings.FieldsFunc(name, func(r rune) bool { return !charclass.InIdentifier(r) })
}

// capital is r upper-cased by Unicode 16.0's simple uppercase mappings, the shared table names compare by
// (protocol.FoldCase), or r itself when the table has none for it or its upper case is no letter of the generator's
// Unicode 15.0 table, which no supported Go release could then read in an identifier.
func capital(r rune) rune {
	upper, _ := utf8.DecodeRuneInString(protocol.FoldCase(string(r)))
	if charclass.IsLetter(upper) {
		return upper
	}
	return r
}

// pascal joins a name's words, each with its first letter upper case (capital), the rest kept.
func pascal(name string) string {
	var b strings.Builder
	for _, word := range words(name) {
		r, size := utf8.DecodeRuneInString(word)
		b.WriteRune(capital(r))
		b.WriteString(word[size:])
	}
	return b.String()
}

// exported makes an identifier exported: one that is empty, or does not begin with an upper-case letter of the
// generator's Unicode 15.0 table, such as one that begins with a digit, is prefixed with X.
func exported(identifier, fallback string) string {
	if identifier == "" {
		return fallback
	}
	if r, _ := utf8.DecodeRuneInString(identifier); !charclass.IsUpper(r) {
		return "X" + identifier
	}
	return identifier
}

// isIdentifier reports whether s is a Go identifier by the generator's Unicode 15.0 table, a letter or _ and then
// letters, digits and _, and no keyword: one every supported Go release reads as an identifier.
func isIdentifier(s string) bool {
	if s == "" || token.IsKeyword(s) {
		return false
	}
	for i, r := range s {
		if r != '_' && !charclass.IsLetter(r) && (i == 0 || !charclass.InIdentifier(r)) {
			return false
		}
	}
	return true
}

// typeName is the type of a bracketed MQL name: its namespace's words and then its own, in PascalCase.
func typeName(name string) (string, error) {
	namespace, own, err := parseName(name)
	if err != nil {
		return "", err
	}
	return exported(pascal(namespace)+pascal(own), "Unnamed"), nil
}

// fieldName is the Go field of an MQL field name.
func fieldName(name string) string {
	return exported(pascal(name), "Field")
}

// table hands out identifiers, appending the lowest free number to one already taken, compared exactly.
type table struct {
	taken map[string]bool
}

func newTable(reserved ...string) *table {
	t := &table{taken: map[string]bool{}}
	for _, r := range reserved {
		t.taken[r] = true
	}
	return t
}

func (t *table) take(name string) string {
	candidate := name
	for n := 2; t.taken[candidate]; n++ {
		candidate = name + strconv.Itoa(n)
	}
	t.taken[candidate] = true
	return candidate
}

func (t *table) copy() *table {
	c := newTable()
	for k := range t.taken {
		c.taken[k] = true
	}
	return c
}

// bracketed is a field name as MQL writes it, each ] doubled; a name MQL reads as none, which no catalog holds, fails
// generation.
func bracketed(owner, name string) (string, error) {
	quoted, err := mnemic.QuoteName(name)
	if err != nil {
		return "", errorf("%s: %v", owner, err)
	}
	return quoted, nil
}

// commentText is text safe inside a // comment: as written, or Go-quoted when it holds a control character, a line
// break among them, which would end the comment, a line or paragraph separator, or a format character, such as a byte
// order mark, which Go source holds only at its start, or a bidirectional override, which would show the comment as
// other text than it is.
func commentText(s string) string {
	for _, r := range s {
		if charclass.IsUnsafeInComment(r) {
			return goString(s)
		}
	}
	return s
}

// backslash is the character Go escapes with.
const backslash = '\x5c'

// shortEscapes are the characters a Go literal writes with a letter after the backslash.
var shortEscapes = map[rune]string{'\a': `\a`, '\b': `\b`, '\f': `\f`, '\n': `\n`, '\r': `\r`, '\t': `\t`, '\v': `\v`}

// goString is s as a Go interpreted string literal, as strconv.Quote writes one, but by the generator's Unicode 15.0
// table (charclass) rather than the running Go's, whose printable characters differ from release to release: a
// character the table prints stands as it is, and every other is escaped, so the literal is the same under every Go
// release the module supports.
func goString(s string) string {
	var b strings.Builder
	b.WriteByte('"')
	for i := 0; i < len(s); {
		r, size := utf8.DecodeRuneInString(s[i:])
		if r == utf8.RuneError && size == 1 {
			fmt.Fprintf(&b, `\x%02x`, s[i])
		} else {
			escape(&b, r, '"')
		}
		i += size
	}
	b.WriteByte('"')
	return b.String()
}

// escape writes r as a Go literal quoted with quote holds it, as strconv does by the generator's table: the quote
// and a backslash after a backslash, a printable character as it is, and any other as its escape, \n or \x7f or \u202e.
func escape(b *strings.Builder, r, quote rune) {
	switch short, ok := shortEscapes[r]; {
	case r == quote || r == backslash:
		b.WriteRune(backslash)
		b.WriteRune(r)
	case charclass.IsPrint(r):
		b.WriteRune(r)
	case ok:
		b.WriteString(short)
	case r < ' ' || r == 0x7f:
		fmt.Fprintf(b, `\x%02x`, r)
	case r < 0x10000:
		fmt.Fprintf(b, `\u%04x`, r)
	default:
		fmt.Fprintf(b, `\U%08x`, r)
	}
}

// quotedText is text between single quotes inside a // comment, as the header writes the database's name and every
// client's generator quotes it (conventions.md#code-generation): each ' and \ escaped with a \, and every character
// commentText quotes for, which would end the comment or make it read as other text, written as a Go string literal
// escapes it, such as \n for a line feed and \u202e for a right-to-left override.
func quotedText(s string) string {
	var b strings.Builder
	b.WriteByte('\'')
	for _, r := range s {
		switch {
		case r == '\'' || r == backslash:
			b.WriteRune(backslash)
			b.WriteRune(r)
		case charclass.IsUnsafeInComment(r):
			escape(&b, r, '\'')
		default:
			b.WriteRune(r)
		}
	}
	b.WriteByte('\'')
	return b.String()
}
