// SPDX-License-Identifier: Apache-2.0

package mql_test

import (
	"testing"
	"unicode/utf8"

	"mnemic.io/go/internal/mql"
)

// FuzzScanner holds that the scanner reads any text into tokens that follow one another, each at least one byte long,
// with only the white space MQL skips between them and none past the end, and that a token it reports closed is one: a string ends
// with ', a name and an array's end with ], a block comment with */.
func FuzzScanner(f *testing.F) {
	for _, text := range []string{"FROM [Sales [EU]]].[a]]b] [O'B] WHERE [Groups][][] = 1", "UPDATE [A].[B] SET ([Tags]: [1, [2], []], [C]: ([1st]))",
		"INSERT INTO [A].[B] ([F]: [TRUE, NULL, @p, -1, ([K]: [x]), SUBTYPE [s] ([K]: 1)])", "[x]: [ -- c\n 'x']", "/* /* */ */ 'it''s' ]) [",
		"ALTER [T] (APPEND ['a'], INSERT ['b'] AT 0)", "[C]: [\u00a0'b']", "DEFAULT VECTOR[1, 0]"} {
		f.Add(text)
	}
	f.Fuzz(func(t *testing.T, text string) {
		scanner := mql.NewScanner(text)
		previous := 0
		for {
			token, ok := scanner.Next()
			if !ok {
				break
			}
			if token.Start < previous || token.End <= token.Start || token.End > len(text) {
				t.Fatalf("%q: the token %+v after offset %d", text, token, previous)
			}
			for gap := text[previous:token.Start]; gap != ""; {
				r, size := utf8.DecodeRuneInString(gap)
				if !mql.IsSpace(r) {
					t.Fatalf("%q: %q between tokens at %d", text, gap, previous)
				}
				gap = gap[size:]
			}
			last := text[token.End-1]
			switch {
			case !token.Closed:
			case token.Kind == mql.String && (token.End-token.Start < 2 || last != '\''),
				(token.Kind == mql.Name || token.Kind == mql.ArrayClose || token.Kind == mql.ElementMarker) && last != ']',
				token.Kind == mql.BlockComment && (token.End-token.Start < 4 || text[token.End-2:token.End] != "*/"):
				t.Fatalf("%q: the closed token %+v ends with %q", text, token, last)
			}
			previous = token.End
		}
	})
}

// FuzzQuote holds that every name Writable takes reads back as itself from the text Quote writes, alone and as the
// first of qualified names.
func FuzzQuote(f *testing.F) {
	for _, name := range []string{"Price", "a]b", "]", "x].[y", "[x]", "O'Brien", " lead"} {
		f.Add(name)
	}
	f.Fuzz(func(t *testing.T, name string) {
		if mql.Writable(name) != "" {
			return
		}
		quoted := mql.Quote(name)
		if read, rule := mql.Unquote(quoted); rule != "" || read != name {
			t.Fatalf("%q was written as %q, which reads as %q (%s)", name, quoted, read, rule)
		}
		if names, ok := mql.SplitQualified(quoted + ".[Orders]"); !ok || len(names) != 2 || names[0] != name || names[1] != "Orders" {
			t.Fatalf("%q.[Orders] splits into %q", quoted, names)
		}
	})
}
