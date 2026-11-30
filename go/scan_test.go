// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"fmt"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// scalarRows are the rows of the kit's case of every scalar type, present (row 0) and NULL (row 1).
func scalarRows(t *testing.T) []mnemic.Row {
	t.Helper()
	return kit.CaseRows(t, "every scalar type, present and null")
}

type orderID int32

func TestScan(t *testing.T) {
	rows := scalarRows(t)
	var (
		id   orderID
		i8   int64
		i16  int
		i64  *int64
		f32  float64
		f64  float64
		dec  mnemic.Decimal
		flag bool
		uid  mnemic.UUID
		at   time.Time
		day  mnemic.DateOnly
		tod  mnemic.TimeOnly
		text string
		data []byte
	)
	if err := mnemic.ScanRow(rows[0], &id, &i8, &i16, &i64, &f32, &f64, &dec, &flag, &uid, &at, &day, &tod, &text, &data); err != nil {
		t.Fatal(err)
	}
	if id != 1 || i8 != -128 || i16 != 32767 || *i64 != 9007199254740993 || f32 != 1.5 || f64 != 0.1 || dec.String() != "12.50" || !flag ||
		uid.String() != "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13" || protocol.FormatDateTime(at) != "2024-06-15T10:30:45.1234567+02:00" ||
		day.String() != "2024-02-29" || tod.String() != "12:34:56.7890123" || text != "åäö 日本語" || string(data) != "\x00\xff\x10\x80" {
		t.Fatalf("scanned %v %v %v %v %v %v %v %v %v %v %v %v %q %x", id, i8, i16, *i64, f32, f64, dec, flag, uid, at, day, tod, text, data)
	}
	var anything any
	var nullable *string
	values := make([]any, rows[1].Len())
	for i := range values {
		values[i] = &anything
	}
	values[12] = &nullable
	values[13] = &data
	if err := mnemic.ScanRow(rows[1], values...); err != nil || nullable != nil || data != nil {
		t.Fatalf("NULLs: %v %v %v", err, nullable, data)
	}
	// A refused column is named by its place and its name, its value by its MQL type and the variable by its Go type.
	var narrow int8
	var notNull string
	var whole int32
	for _, c := range []struct {
		name   string
		row    mnemic.Row
		column int // the destination refused; every other one is an *any
		dest   any
		want   string // the refusal, after the column it names
	}{
		{"INT16 into an int8", rows[0], 2, &narrow, "an INT16 value cannot be scanned into a Go value of type int8 without a loss"},
		{"NULL into a string", rows[1], 12, &notNull, "the value is NULL, which a Go value of type string cannot hold; scan into a pointer to one"},
		{"a FLOAT64 into int64", rows[0], 5, &i8, "a FLOAT64 value cannot be scanned into a Go value of type int64 without a loss"},
		{"a DECIMAL into an int32", rows[0], 6, &whole, "a DECIMAL value cannot be scanned into a Go value of type int32"},
		{"not a pointer", rows[0], 1, id, "the destination is a Go value of type mnemic_test.orderID, not a non-nil pointer"},
	} {
		dest := make([]any, c.row.Len())
		for i := range dest {
			dest[i] = &anything
		}
		dest[c.column] = c.dest
		want := fmt.Sprintf("mnemic: column %d (%s): %s", c.column, c.row.Name(c.column), c.want)
		if err := mnemic.ScanRow(c.row, dest...); err == nil || err.Error() != want {
			t.Errorf("%s: %v\nwant %s", c.name, err, want)
		}
	}
	for _, c := range []struct {
		row  mnemic.Row
		dest []any
		want string
	}{
		{rows[0], []any{&anything}, fmt.Sprintf("mnemic: the row has %d columns, and Scan was given 1 destination", rows[0].Len())},
		{rowOf(t, col{"A", int32(1)}), []any{&anything, &anything}, "mnemic: the row has 1 column, and Scan was given 2 destinations"},
	} {
		if err := mnemic.ScanRow(c.row, c.dest...); err == nil || err.Error() != c.want {
			t.Errorf("%v\nwant %s", err, c.want)
		}
	}
}
