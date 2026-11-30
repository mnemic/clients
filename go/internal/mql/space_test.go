// SPDX-License-Identifier: Apache-2.0

package mql_test

import (
	"testing"

	"mnemic.io/go/internal/mql"
	"mnemic.io/go/protocol"
)

// TestTheScannerSkipsOnlyMQLsWhiteSpace skips U+0020 and U+0009 to U+000D before and between tokens, and reads every
// other character as a token of its own, every other White_Space character and every character another language's
// space test takes included (syntax.md#white-space), so the client agrees with the lexer on where each token begins.
func TestTheScannerSkipsOnlyMQLsWhiteSpace(t *testing.T) {
	for r := rune(0); r <= 0x3000; r++ {
		skipped := r == ' ' || r >= '\t' && r <= '\r'
		if skipped != mql.IsSpace(r) {
			t.Errorf("U+%04X: IsSpace says %t", r, !skipped)
		}
		if !protocol.IsWhiteSpace(r) && !(r >= 0x1c && r <= 0x1f) && r != 0x180e && r != 0x200b {
			continue
		}
		text := string(r) + "SELECT"
		token, ok := mql.NewScanner(text).Next()
		switch {
		case skipped && (!ok || token.Kind != mql.Word || token.Start != len(string(r))):
			t.Errorf("U+%04X: the first token is %+v, not the word past it", r, token)
		case !skipped && (!ok || token.Kind != mql.Symbol || token.Start != 0 || token.End != len(string(r))):
			t.Errorf("U+%04X: the first token is %+v, not the character itself", r, token)
		}
	}
	if token, ok := mql.NewScanner("\ufeffSELECT").Next(); !ok || token.Kind != mql.Symbol || token.Start != 0 {
		t.Errorf("a byte order mark is the token %+v", token)
	}
	for _, c := range []struct{ text, want string }{
		{" \t\n\v\f\rFROM [A] \r\n", "FROM [A]"},
		{"\u00a0FROM [A]\u3000", "\u00a0FROM [A]\u3000"},
		{"\u0085 WHERE [A] = 1 \u2028", "\u0085 WHERE [A] = 1 \u2028"},
		{"\v\u00a0x\u00a0\f", "\u00a0x\u00a0"},
		{" \t ", ""},
	} {
		if got := mql.TrimSpace(c.text); got != c.want {
			t.Errorf("%q trims to %q, not %q", c.text, got, c.want)
		}
	}
}
