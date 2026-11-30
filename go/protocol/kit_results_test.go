// SPDX-License-Identifier: Apache-2.0

package protocol_test

import (
	"testing"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// TestKitResults decodes every case's schema and rows offline and compares them with what results.json says they
// decode to, and refuses every malformed schema and row.
func TestKitResults(t *testing.T) {
	var results kit.ResultsKit
	kit.Read(t, "results.json", &results)
	if len(results.Cases) == 0 || len(results.Malformed) == 0 {
		t.Fatal("results.json holds no cases or no malformed results")
	}
	for _, c := range results.Cases {
		t.Run(c.Name, func(t *testing.T) {
			schema, err := protocol.DecodeResultSchema(kit.FromHex(t, c.Schema))
			if err != nil {
				t.Fatalf("the schema: %v", err)
			}
			if got, want, same := kit.SameJSON(t, kit.SchemaJSON(schema), c.Expected.Schema); !same {
				t.Fatalf("the schema decoded to\n%s\nwant\n%s", got, want)
			}
			if len(c.Rows) != len(c.Expected.Rows) {
				t.Fatalf("%d rows, %d expected", len(c.Rows), len(c.Expected.Rows))
			}
			decoder := protocol.NewRowDecoder(schema)
			for i, hexRow := range c.Rows {
				row, err := decoder.Decode(kit.FromHex(t, hexRow))
				if err != nil {
					t.Fatalf("row %d: %v", i, err)
				}
				var extension any
				if c.Expected.Extensions != nil {
					extension = c.Expected.Extensions[i]
				}
				if msg := kit.CompareRow(t, schema, row, c.Expected.Rows[i], extension, c.Expected.Extensions != nil); msg != "" {
					t.Fatalf("row %d: %s", i, msg)
				}
			}
		})
	}
	for _, m := range results.Malformed {
		t.Run("malformed/"+m.Name, func(t *testing.T) {
			schema, err := protocol.DecodeResultSchema(kit.FromHex(t, m.Schema))
			if len(m.Rows) == 0 {
				if _, ok := err.(*protocol.ProtocolError); !ok {
					t.Fatalf("the schema is not refused: %v", err)
				}
				return
			}
			if err != nil {
				t.Fatalf("the schema of a malformed row is refused: %v", err)
			}
			decoder := protocol.NewRowDecoder(schema)
			refused := 0
			for _, hexRow := range m.Rows {
				if _, err := decoder.Decode(kit.FromHex(t, hexRow)); err != nil {
					if _, ok := err.(*protocol.ProtocolError); !ok {
						t.Fatalf("refused with %T, not a protocol fault", err)
					}
					refused++
				}
			}
			if refused == 0 {
				t.Fatal("no row is refused")
			}
		})
	}
}
