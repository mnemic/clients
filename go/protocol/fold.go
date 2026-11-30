// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"slices"
	"strings"
)

// IsWhiteSpace reports whether r is white space as the protocol pages mean it where they call text blank: exactly the
// Unicode White_Space property (framing.md#white-space), which excludes U+001C to U+001F, U+180E, U+200B and U+FEFF,
// as a language's own space test may not. Statement text is no such text: MQL skips only U+0020 and U+0009 to U+000D
// between its tokens (syntax.md#white-space), and a reader of it skips no more (conventions.md#white-space).
func IsWhiteSpace(r rune) bool {
	switch {
	case r >= 0x09 && r <= 0x0D, r == 0x20, r == 0x85, r == 0xA0, r == 0x1680, r >= 0x2000 && r <= 0x200A,
		r == 0x2028, r == 0x2029, r == 0x202F, r == 0x205F, r == 0x3000:
		return true
	}
	return false
}

// IsBlank reports whether text is empty or only white space (IsWhiteSpace): the test of every text a page calls
// blank, a URL's database, a name, a Connect-Ok's server version and a result schema's names among them.
func IsBlank(text string) bool {
	for _, r := range text {
		if !IsWhiteSpace(r) {
			return false
		}
	}
	return true
}

//go:generate go run ./internal/namecasegen ../../unicode/name-case-16.0.0.txt namecase_table.go

// FoldCase maps each code point of text to its simple uppercase mapping in Unicode 16.0's character database, keeping
// a code point that has none and always keeping U+0131 and U+017F: two names are the same without regard to case when
// their folds are equal (result-schema.md#names). Nothing is normalized beyond that, and the mappings are those of
// the table nameCase holds, never the Go release's own, which are of another Unicode version.
func FoldCase(text string) string {
	ascii := true
	for i := 0; i < len(text); i++ {
		if text[i] >= 0x80 {
			ascii = false
			break
		}
	}
	if ascii {
		return strings.ToUpper(text)
	}
	return strings.Map(simpleUpper, text)
}

func simpleUpper(r rune) rune {
	if at, found := slices.BinarySearchFunc(nameCase[:], r, func(m [2]rune, r rune) int { return int(m[0] - r) }); found {
		return nameCase[at][1]
	}
	return r
}

// SameName reports whether two names are the same without regard to case.
func SameName(a, b string) bool {
	return a == b || FoldCase(a) == FoldCase(b)
}
