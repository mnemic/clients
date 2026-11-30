// SPDX-License-Identifier: Apache-2.0

package mql_test

import (
	"slices"
	"testing"
	"unicode/utf16"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/internal/mql"
)

// namesKit is names.json (conformance.md#namesjson).
type namesKit struct {
	Written []struct {
		Case, Name, Text string
		Field, Subtype   bool
	} `json:"written"`
	Refused []struct {
		Case, Name, Rule string
	} `json:"refused"`
	Read []struct {
		Case, Text, Name string
	} `json:"read"`
	Unread []struct {
		Case, Text, Rule string
	} `json:"unread"`
	Brackets []struct {
		Case  string `json:"case"`
		Text  string `json:"text"`
		Opens []open `json:"opens"`
	} `json:"brackets"`
}

// open is one [ of a statement: its offset, what it opens and the offset just past the construct, in UTF-16 code units.
type open struct {
	At   int    `json:"at"`
	End  int    `json:"end"`
	Kind string `json:"kind"`
}

func readNames(t *testing.T) namesKit {
	var names namesKit
	kit.Read(t, "names.json", &names)
	if len(names.Written) == 0 || len(names.Refused) == 0 || len(names.Read) == 0 || len(names.Unread) == 0 || len(names.Brackets) == 0 {
		t.Fatal("names.json lacks a section")
	}
	return names
}

// TestKitNames writes every written name as its text and reads the text back as the name, refuses every refused
// name by its rule, reads every read text as its name and refuses every unread text by the rule it breaks.
func TestKitNames(t *testing.T) {
	names := readNames(t)
	for _, v := range names.Written {
		t.Run("written/"+v.Case, func(t *testing.T) {
			if rule := mql.Writable(v.Name); rule != "" {
				t.Fatalf("refused by %q", rule)
			}
			if got := mql.Quote(v.Name); got != v.Text {
				t.Fatalf("written as %q, not %q", got, v.Text)
			}
			if got, rule := mql.Unquote(v.Text); rule != "" || got != v.Name {
				t.Fatalf("its text reads as %q (%q)", got, rule)
			}
		})
	}
	for _, v := range names.Refused {
		t.Run("refused/"+v.Case, func(t *testing.T) {
			if rule := mql.Writable(v.Name); string(rule) != v.Rule {
				t.Fatalf("refused by %q, not %q", rule, v.Rule)
			}
		})
	}
	for _, v := range names.Read {
		t.Run("read/"+v.Case, func(t *testing.T) {
			if got, rule := mql.Unquote(v.Text); rule != "" || got != v.Name {
				t.Fatalf("read as %q (%q), not %q", got, rule, v.Name)
			}
		})
	}
	for _, v := range names.Unread {
		t.Run("unread/"+v.Case, func(t *testing.T) {
			if got, rule := mql.Unquote(v.Text); string(rule) != v.Rule {
				t.Fatalf("read as %q (%q), not refused by %q", got, rule, v.Rule)
			}
		})
	}
}

// TestKitBrackets scans every statement of names.json and finds what each [ outside its strings, comments and names
// opens and where the construct ends.
func TestKitBrackets(t *testing.T) {
	for _, v := range readNames(t).Brackets {
		t.Run(v.Case, func(t *testing.T) {
			if got := opens(v.Text); !slices.Equal(got, v.Opens) {
				t.Fatalf("the brackets\n%v\nwant\n%v", got, v.Opens)
			}
		})
	}
}

// opens is what each [ of text opens, by the scanner, its offsets counted in UTF-16 code units.
func opens(text string) []open {
	units := func(offset int) int { return len(utf16.Encode([]rune(text[:offset]))) }
	var found []open
	var arrays []int
	scanner := mql.NewScanner(text)
	for {
		token, ok := scanner.Next()
		if !ok {
			return found
		}
		switch token.Kind {
		case mql.Name:
			found = append(found, open{At: units(token.Start), End: units(token.End), Kind: "name"})
		case mql.ElementMarker:
			found = append(found, open{At: units(token.Start), End: units(token.End), Kind: "element"})
		case mql.ArrayOpen:
			arrays = append(arrays, len(found))
			found = append(found, open{At: units(token.Start), Kind: "array"})
		case mql.ArrayClose:
			found[arrays[len(arrays)-1]].End = units(token.End)
			arrays = arrays[:len(arrays)-1]
		}
	}
}
