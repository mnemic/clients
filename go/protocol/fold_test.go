// SPDX-License-Identifier: Apache-2.0

package protocol_test

import (
	"testing"

	"mnemic.io/go/protocol"
)

// TestNamesCompareByUnicode16 compares names by Unicode 16.0's simple uppercase mappings whatever the Go release's
// own tables are (result-schema.md#names): the page's examples, a mapping 16.0 added, and mappings later versions
// added, which 16.0 does not have.
func TestNamesCompareByUnicode16(t *testing.T) {
	for _, c := range []struct {
		a, b string
		same bool
	}{
		{"Shop", "SHOP", true},
		{"ǆ", "ǅ", true},
		{"ǆ", "Ǆ", true},
		{"ς", "Σ", true},
		{"σ", "ς", true},
		{"ı", "i", false},
		{"ı", "I", false},
		{"ſ", "s", false},
		{"ſ", "S", false},
		{"K", "k", false},
		{"ß", "SS", false},
		{"İ", "i", false},
		{"åäö", "ÅÄÖ", true},
		// Unicode 16.0 added these.
		{"ƛ", "Ƛ", true},
		{"\U00010D70", "\U00010D50", true},
		{"ᲊ", "Ᲊ", true},
		// Unicode 17.0 and 18.0 added these, so names keep them apart.
		{"꟏", "꟎", false},
		{"\U00016EBB", "\U00016EA0", false},
		{"ɷ", "꟝", false},
	} {
		if got := protocol.SameName(c.a, c.b); got != c.same {
			t.Errorf("SameName(%q, %q) = %v", c.a, c.b, got)
		}
	}
}
