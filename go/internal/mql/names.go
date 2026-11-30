// SPDX-License-Identifier: Apache-2.0

// Package mql reads and writes MQL text where the client needs to without a parser: a name between brackets, which the
// client writes into statements and reads back from the catalog (syntax.md#characters-in-a-bracketed-name), and the
// tokens of a statement with what each [ in it opens (syntax.md#square-brackets-names-and-arrays), which a statement
// built from parts is checked by. It follows the reference implementation's scanner, so the client and the server
// agree on every string, name, array and comment boundary.
package mql

import (
	"strings"
	"unicode/utf8"

	"mnemic.io/go/protocol"
)

// Rule is the rule of names.json a name or a bracketed text breaks, empty for none.
type Rule string

const (
	// Empty is the empty name, which is no name: [] is an element marker or an empty array.
	Empty Rule = "empty"
	// WhiteSpace is a name of the Unicode White_Space characters alone (framing.md#white-space).
	WhiteSpace Rule = "white-space"
	// Nul is a name holding NUL, which no statement text holds.
	Nul Rule = "nul"
	// NotUTF8 is a name that is not well-formed UTF-8, which no statement text holds.
	NotUTF8 Rule = "utf-8"
	// Unclosed is a bracketed text that ends before a ] that no other ] follows.
	Unclosed Rule = "unclosed"
	// Trailing is a bracketed text whose name closes before the text ends.
	Trailing Rule = "trailing"
	// Unopened is a text that does not begin with [.
	Unopened Rule = "unopened"
)

// Writable is the rule a name breaks that MQL reads no bracketed text as: the empty name, white space alone, a name
// holding NUL and one that is not UTF-8. Every other name can be written, whatever characters it holds.
func Writable(name string) Rule {
	switch {
	case name == "":
		return Empty
	case !utf8.ValidString(name):
		return NotUTF8
	case strings.IndexByte(name, 0) >= 0:
		return Nul
	case protocol.IsBlank(name):
		return WhiteSpace
	}
	return ""
}

// Quote is the name in brackets as MQL reads it: [, the name with each ] doubled, and ]. It assumes Writable holds.
func Quote(name string) string {
	return "[" + strings.ReplaceAll(name, "]", "]]") + "]"
}

// ScanName reads a bracketed name from i, just after its [: two ] in a row stand for one ] of the name, and the
// first ] that no other ] follows closes it. It returns the offset of that ], or len(text) and false when the text
// ends first.
func ScanName(text string, i int) (int, bool) {
	for i < len(text) {
		next := strings.IndexByte(text[i:], ']')
		if next < 0 {
			break
		}
		i += next
		if i+1 < len(text) && text[i+1] == ']' {
			i += 2
			continue
		}
		return i, true
	}
	return len(text), false
}

// ReadName reads the bracketed name whose [ is at at: the name, with each doubled ] read as one, and the offset just
// past its closing ]. It is false where no [ is there or the text ends before the name closes.
func ReadName(text string, at int) (name string, end int, ok bool) {
	if at < 0 || at >= len(text) || text[at] != '[' {
		return "", at, false
	}
	closing, ok := ScanName(text, at+1)
	if !ok {
		return "", len(text), false
	}
	return strings.ReplaceAll(text[at+1:closing], "]]", "]"), closing + 1, true
}

// Unquote reads text as exactly one bracketed name, refusing by its rule a text that is not one, a name that closes
// before the text ends, and a name MQL reads as none: empty, white space alone or holding NUL.
func Unquote(text string) (string, Rule) {
	if text == "" || text[0] != '[' {
		return "", Unopened
	}
	name, end, ok := ReadName(text, 0)
	switch {
	case !ok:
		return "", Unclosed
	case end != len(text):
		return "", Trailing
	}
	if rule := Writable(name); rule != "" {
		return "", rule
	}
	return name, ""
}

// SplitQualified reads text, bracketed names joined by ., such as a catalog's [Ns].[Name], into its names in order;
// a ].[ inside a name never splits it. It is false where a part is no bracketed name or text follows the last.
func SplitQualified(text string) ([]string, bool) {
	var names []string
	at := 0
	for {
		name, end, ok := ReadName(text, at)
		if !ok || Writable(name) != "" {
			return nil, false
		}
		names = append(names, name)
		if end == len(text) {
			return names, true
		}
		if text[end] != '.' {
			return nil, false
		}
		at = end + 1
	}
}
