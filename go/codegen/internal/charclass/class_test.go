// SPDX-License-Identifier: Apache-2.0

package charclass_test

import (
	"go/token"
	"strconv"
	"testing"
	"unicode"

	"mnemic.io/go/codegen/internal/charclass"
)

// TestTheTableIsTheOldestGosUnicode holds the embedded table to its source, the unicode tables of the Go release
// whose Unicode version it is, class for class and printable as strconv says, and under every later release to what
// its compiler reads: each letter and decimal digit in an identifier, each upper-case letter as one an exported
// identifier begins with. So the generator writes the same file under each release, and each release compiles it.
func TestTheTableIsTheOldestGosUnicode(t *testing.T) {
	if charclass.Version != "15.0.0" {
		t.Fatalf("the table is of Unicode %s, not that of Go 1.26, the oldest release the module supports", charclass.Version)
	}
	same := unicode.Version == charclass.Version
	failures := 0
	for r := rune(0); r <= unicode.MaxRune && failures < 10; r++ {
		got := charclass.Of(r)
		if same {
			if want := charclass.Classify(r); got != want {
				t.Errorf("U+%04X is of class %d, Unicode %s's %d: run go generate with Go 1.26", r, got, unicode.Version, want)
				failures++
			}
			if charclass.IsPrint(r) != strconv.IsPrint(r) {
				t.Errorf("U+%04X is printable: %t, strconv says %t", r, charclass.IsPrint(r), strconv.IsPrint(r))
				failures++
			}
			continue
		}
		ok := true
		switch got {
		case charclass.Upper:
			ok = unicode.IsUpper(r) && token.IsExported(string(r))
		case charclass.Letter:
			ok = unicode.IsLetter(r)
		case charclass.Digit:
			ok = unicode.IsDigit(r)
		}
		if !ok {
			t.Errorf("U+%04X is of class %d by Unicode %s, which Go's Unicode %s does not read so in an identifier", r, got, charclass.Version, unicode.Version)
			failures++
		}
	}
	for _, c := range []struct {
		r    rune
		want charclass.Class
	}{{'A', charclass.Upper}, {'a', charclass.Letter}, {'_', charclass.Symbol}, {'7', charclass.Digit}, {' ', charclass.Unprintable},
		{0, charclass.Unsafe}, {0xFEFF, charclass.Unsafe}, {0x2028, charclass.Unsafe}, {0x202E, charclass.Unsafe}, {0xA0, charclass.Unprintable},
		{0x10FFFF, charclass.Unprintable}, {-1, charclass.Unprintable}, {unicode.MaxRune + 1, charclass.Unprintable}} {
		if got := charclass.Of(c.r); got != c.want {
			t.Errorf("U+%04X is of class %d, not %d", c.r, got, c.want)
		}
	}
	if !charclass.IsPrint(' ') || charclass.IsPrint(0xA0) || !charclass.InIdentifier('9') || charclass.IsLetter('9') {
		t.Error("the ASCII space is printable, a no-break space is not, and a digit is in an identifier but begins none")
	}
}
