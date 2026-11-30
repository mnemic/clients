// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"encoding/binary"
	"errors"
	"fmt"
	"slices"
	"strings"
	"testing"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

type nestedAddress struct {
	City       string
	PostalCode *string
}

type nestedLine struct {
	Sku string `mnemic:"Sku"`
	Qty int32
}

type nested struct {
	ID        int32 `mnemic:"Id"`
	Address   *nestedAddress
	Scores    []int32
	Tags      []string
	Blobs     [][]byte
	Lines     []nestedLine
	Matrix    [][]int64
	Embedding []float32
	Ignored   string `mnemic:"-"`
}

// TestScanStruct fills a struct by its tags and names, nested objects, arrays of arrays, NULLs and empty arrays included,
// an empty array an empty slice that a notnull field takes, and refuses a struct of another shape.
func TestScanStruct(t *testing.T) {
	rows := kit.CaseRows(t, "nested objects, arrays and a vector")
	var n nested
	if err := mnemic.ScanStruct(rows[0], &n); err != nil {
		t.Fatal(err)
	}
	if n.ID != 1 || n.Address.City != "Stockholm" || *n.Address.PostalCode != "11122" || !slices.Equal(n.Scores, []int32{1, -2, 3}) ||
		!slices.Equal(n.Tags, []string{"a", "", "\u00e5\u00e4\u00f6"}) || len(n.Blobs) != 2 || n.Blobs[1] == nil || len(n.Lines) != 2 || n.Lines[1].Sku != "B-2" ||
		len(n.Matrix) != 3 || n.Matrix[1] == nil || len(n.Matrix[1]) != 0 || n.Matrix[2][0] != 3 || len(n.Embedding) != 3 {
		t.Fatalf("scanned %+v", n)
	}
	var second nested
	if err := mnemic.ScanStruct(rows[1], &second); err != nil {
		t.Fatal(err)
	}
	if second.Address.PostalCode != nil || second.Blobs != nil || second.Lines != nil || second.Matrix != nil || second.Scores == nil || len(second.Scores) != 0 ||
		second.Tags == nil || len(second.Tags) != 0 {
		t.Fatalf("NULLs and empty arrays: %+v", second)
	}
	var missing struct {
		ID      int32 `mnemic:"Id"`
		Address *nestedAddress
	}
	if err := mnemic.ScanStruct(rows[0], &missing); err == nil {
		t.Fatal("a struct without fields for every column was filled")
	}
	var extra struct {
		nested
		More string
	}
	if err := mnemic.ScanStruct(rows[0], &extra); err == nil || !strings.Contains(err.Error(), "the field More of") {
		t.Fatalf("a struct with a field no column fills was filled: %v", err)
	}
	var narrow struct {
		ID        int8 `mnemic:"Id"`
		Address   *nestedAddress
		Scores    []int32
		Tags      []string
		Blobs     [][]byte
		Lines     []nestedLine
		Matrix    [][]int64
		Embedding []float32
	}
	if err := mnemic.ScanStruct(rows[0], &narrow); err == nil {
		t.Fatal("an INT32 was scanned into an int8")
	}
	// An empty ARRAY is no NULL: the second row's empty Scores and Tags fill notnull fields, its NULL Blobs does not.
	var refusing struct {
		ID        int32 `mnemic:"Id"`
		Address   *nestedAddress
		Scores    []int32  `mnemic:"Scores,notnull"`
		Tags      []string `mnemic:"Tags,notnull"`
		Blobs     [][]byte `mnemic:"Blobs,notnull"`
		Lines     []nestedLine
		Matrix    [][]int64
		Embedding []float32
	}
	if err := mnemic.ScanStruct(rows[0], &refusing); err != nil || len(refusing.Blobs) != 2 {
		t.Fatalf("a notnull field given a value: %+v %v", refusing, err)
	}
	if err := mnemic.ScanStruct(rows[1], &refusing); err == nil || !strings.Contains(err.Error(), "Blobs") {
		t.Fatalf("NULL in a notnull field: %v", err)
	}
	var folded struct {
		ID        int32
		ADDRESS   *nestedAddress
		Scores    []int32
		Tags      []string
		Blobs     [][]byte
		Lines     []nestedLine
		Matrix    [][]int64
		Embedding []float32
	}
	if err := mnemic.ScanStruct(rows[0], &folded); err != nil || folded.ID != 1 || folded.ADDRESS.City != "Stockholm" {
		t.Fatalf("names that match only without regard to case: %+v %v", folded, err)
	}
	var embedded struct {
		nested
	}
	if err := mnemic.ScanStruct(rows[0], &embedded); err != nil || embedded.ID != 1 {
		t.Fatalf("an embedded struct: %+v %v", embedded, err)
	}
}

// A polymorphic collection's rows and a field's polymorphic values, decoded through registered variants.
type vehicle interface{ isVehicle() }

type vehicleBase struct {
	Type     string `mnemic:"_type"`
	ID       int32  `mnemic:"Id"`
	Label    string
	Meta     mnemic.Meta
	Envelope []byte
}

type car struct {
	vehicleBase
	Doors *int32
}

type bike struct {
	vehicleBase
	Gears *int32
}

func (*car) isVehicle()  {}
func (*bike) isVehicle() {}

type cell interface{ isCell() }

type cellBase struct {
	Kind string
	Type string `mnemic:"_type"`
}

type wall struct {
	cellBase
	Height *int32
}

type door struct {
	cellBase
	Width *int32
}

func (*wall) isCell() {}
func (*door) isCell() {}

func init() {
	mnemic.RegisterRowVariants(func(row mnemic.Row) (vehicle, error) {
		text, err := mnemic.Discriminator(row.Object, "[Kit].[Vehicles]", "_type")
		if err != nil {
			return nil, err
		}
		switch {
		case mnemic.SameName(text, "Car"):
			v := new(car)
			return v, mnemic.ScanStruct(row, v)
		case mnemic.SameName(text, "Bike"):
			v := new(bike)
			return v, mnemic.ScanStruct(row, v)
		}
		return nil, mnemic.UnknownSubtype("[Kit].[Vehicles]", text)
	})
	mnemic.RegisterVariants(func(o mnemic.Object) (cell, error) {
		text, err := mnemic.Discriminator(o, "cell", "_type")
		if err != nil {
			return nil, err
		}
		switch {
		case mnemic.SameName(text, "wall"):
			v := new(wall)
			return v, mnemic.ScanObject(o, v)
		case mnemic.SameName(text, "door"):
			v := new(door)
			return v, mnemic.ScanObject(o, v)
		}
		return nil, mnemic.UnknownSubtype("cell", text)
	})
}

func TestScanVariants(t *testing.T) {
	rows := kit.CaseRows(t, "a polymorphic collection's rows")
	var first, second vehicle
	if err := mnemic.ScanStruct(rows[0], &first); err != nil {
		t.Fatal(err)
	}
	if err := mnemic.ScanStruct(rows[1], &second); err != nil {
		t.Fatal(err)
	}
	c, ok1 := first.(*car)
	b, ok2 := second.(*bike)
	if !ok1 || !ok2 || *c.Doors != 2 || c.Label != "roadster" || c.Meta.Revision != 1 || c.Envelope == nil || *b.Gears != 21 {
		t.Fatalf("the vehicles %+v %+v", first, second)
	}
	var grid struct {
		ID    int32 `mnemic:"Id"`
		Cells [][]cell
	}
	if err := mnemic.ScanStruct(kit.CaseRows(t, "an array of arrays of polymorphic objects")[0], &grid); err != nil {
		t.Fatal(err)
	}
	w, ok1 := grid.Cells[0][0].(*wall)
	d, ok2 := grid.Cells[0][1].(*door)
	if !ok1 || !ok2 || *w.Height != 3 || w.Kind != "brick" || *d.Width != 2 || len(grid.Cells[1]) != 0 {
		t.Fatalf("the cells %+v", grid.Cells)
	}
	var unregistered interface{ isOther() }
	if err := mnemic.ScanStruct(rows[0], &unregistered); err == nil {
		t.Fatal("an interface without a decoder was filled")
	}
}

// TestCollectRows decodes rows into structs, into one column's values and through a collection's descriptor.
func TestCollectRows(t *testing.T) {
	e := newEngine(t)
	conn := connectEngine(t, e)
	type id struct {
		ID int32 `mnemic:"Id"`
	}
	structs, err := mnemic.QueryAs[id](t.Context(), conn, "FROM [A].[B]")
	if err != nil || len(structs) != 3 || structs[2].ID != 3 {
		t.Fatalf("structs: %v %v", structs, err)
	}
	values, err := mnemic.QueryAs[int64](t.Context(), conn, "FROM [A].[B]")
	if err != nil || !slices.Equal(values, []int64{1, 2, 3}) {
		t.Fatalf("one column's values: %v %v", values, err)
	}
	collection := mnemic.Collection[id, struct{ ID string }]{Name: "[A].[B]", PrimaryKey: "Id", Fields: struct{ ID string }{ID: "[Id]"}}
	var got []int32
	for row, err := range collection.Query(t.Context(), conn, "ORDER BY [Id]") {
		if err != nil {
			t.Fatal(err)
		}
		got = append(got, row.ID)
	}
	if !slices.Equal(got, []int32{1, 2, 3}) || collection.From() != "FROM [A].[B]" {
		t.Fatalf("the collection's rows %v", got)
	}
	if !slices.Contains(e.statements(), "FROM [A].[B] ORDER BY [Id]") {
		t.Fatalf("the statements %q", e.statements())
	}
	// The clauses are trimmed of the white space MQL skips and of no other, which the server then refuses
	// (syntax.md#white-space), and blank clauses of those six leave the collection's FROM alone.
	for _, c := range []struct{ clauses, sent string }{
		{"\t\n\v\f\r WHERE [Id] = 1 \r\n", "FROM [A].[B] WHERE [Id] = 1"},
		{"\u00a0WHERE [Id] = 2\u3000", "FROM [A].[B] \u00a0WHERE [Id] = 2\u3000"},
		{" \u0085ORDER BY [Id] ", "FROM [A].[B] \u0085ORDER BY [Id]"},
		{" \t ", "FROM [A].[B]"},
	} {
		for _, err := range collection.Query(t.Context(), conn, c.clauses) {
			if err != nil {
				t.Fatal(err)
			}
		}
		if statements := e.statements(); statements[len(statements)-1] != c.sent {
			t.Errorf("the clauses %q sent %q, not %q", c.clauses, statements[len(statements)-1], c.sent)
		}
	}
	_, err = mnemic.QueryAs[struct{ Other int32 }](t.Context(), conn, "FROM [A].[B]")
	if err == nil || errors.Is(err, mnemic.ErrPoolClosed) {
		t.Fatalf("rows of another shape: %v", err)
	}
	scanned, err := mnemic.QueryAs[label](t.Context(), conn, "FROM [A].[B]")
	if err != nil || len(scanned) != 3 || scanned[1].text != "#2" {
		t.Fatalf("a struct that scans itself as a value: %v %v", scanned, err)
	}
}

// label is a struct that decodes itself from one value.
type label struct{ text string }

func (l *label) ScanMnemicValue(v any) error {
	l.text = fmt.Sprintf("#%v", v)
	return nil
}

// TestTagsNameEveryColumn reads a tag's trailing comma as the end of its column's name, so a tag names a column "-", one
// that ends with ",notnull" and one that ends with a comma, as generated code writes them.
func TestTagsNameEveryColumn(t *testing.T) {
	names := []string{"-", "x,notnull", "trailing,", "Kept"}
	schema := []byte{0xFF, 0x01, 1, 0, 0, 0, 0, 0, byte(len(names)), 0}
	doc := []byte{0}
	for i, name := range names {
		schema = append(append(schema, byte(protocol.TypeInt32), byte(protocol.FlagNullable), 0, byte(len(name)), 0), name...)
		doc = append(doc, byte(i+1), 0, 0, 0)
	}
	decoded, err := protocol.DecodeResultSchema(schema)
	if err != nil {
		t.Fatal(err)
	}
	row, err := protocol.NewRowDecoder(decoded).Decode(doc)
	if err != nil {
		t.Fatal(err)
	}
	var v struct {
		Dash     *int32 `mnemic:"-,"`
		Notnull  int32  `mnemic:"x,notnull,"`
		Trailing *int32 `mnemic:"trailing,,"`
		Kept     int32  `mnemic:"Kept,notnull"`
		Skipped  string `mnemic:"-"`
	}
	if err := mnemic.ScanStruct(row, &v); err != nil {
		t.Fatal(err)
	}
	if *v.Dash != 1 || v.Notnull != 2 || *v.Trailing != 3 || v.Kept != 4 {
		t.Fatalf("scanned %+v", v)
	}
}

// col is one column of a row rowOf builds: an INT32 for an int32 or nil, which is NULL, and a STRING for a string.
type col struct {
	name  string
	value any
}

// rowOf decodes a row of the columns given, in their order, whatever their names: the way a test builds a row the
// server never sends, two columns of one name as MQL compares names among them.
func rowOf(t *testing.T, columns ...col) mnemic.Row {
	t.Helper()
	schema := &protocol.ResultSchema{}
	bitmap := make([]byte, (len(columns)+7)/8)
	var fixed, variable [][]byte
	for i, c := range columns {
		f := protocol.Field{Name: c.name, Type: protocol.TypeInt32, Flags: protocol.FlagNullable}
		switch v := c.value.(type) {
		case nil:
			bitmap[i/8] |= 1 << (i % 8)
			fixed = append(fixed, make([]byte, 4))
		case int32:
			fixed = append(fixed, binary.LittleEndian.AppendUint32(nil, uint32(v)))
		case string:
			f.Type = protocol.TypeString
			variable = append(variable, append(binary.LittleEndian.AppendUint32(nil, uint32(len(v))), v...))
		default:
			t.Fatalf("rowOf takes no %T", v)
		}
		schema.Fields = append(schema.Fields, f)
	}
	doc := bitmap
	offset := len(bitmap) + 4*len(variable) + 4*len(fixed)
	for _, v := range variable {
		doc = binary.LittleEndian.AppendUint32(doc, uint32(offset))
		offset += len(v)
	}
	for _, f := range fixed {
		doc = append(doc, f...)
	}
	for _, v := range variable {
		doc = append(doc, v...)
	}
	row, err := protocol.NewRowDecoder(schema).Decode(doc)
	if err != nil {
		t.Fatal(err)
	}
	return row
}

// A polymorphic value of plain columns, decoded as generated code decodes one: its discriminator first, through
// mnemic.Discriminator, and then its subtype's struct.
type shape interface{ isShape() }

type shapeBase struct {
	Type string `mnemic:"_type"`
	ID   int32  `mnemic:"Id"`
}

type circle struct {
	shapeBase
	Radius *int32
}

type square struct {
	shapeBase
	Side *int32
}

func (*circle) isShape() {}
func (*square) isShape() {}

func init() {
	mnemic.RegisterRowVariants(func(row mnemic.Row) (shape, error) {
		name, err := mnemic.Discriminator(row.Object, "[Kit].[Shapes]", "_type")
		if err != nil {
			return nil, err
		}
		switch {
		case mnemic.SameName(name, "circle"):
			v := new(circle)
			return v, mnemic.ScanStruct(row, v)
		case mnemic.SameName(name, "square"):
			v := new(square)
			return v, mnemic.ScanStruct(row, v)
		}
		return nil, mnemic.UnknownSubtype("[Kit].[Shapes]", name)
	})
}

// TestModelDecoder holds the struct decoder to the conventions' model decoder (conventions.md#decoding-rows-into-models):
// a column takes the field of exactly its name or else of its name as MQL compares names; a struct whose two fields
// are one name is refused before it decodes anything; a column whose field an earlier one took is refused, the field
// keeping the first; and a row is refused at the first of its discriminator, a column in the row's order, the first
// field in the struct's order no column fills and a value in the struct's order, depth first, naming only that one.
func TestModelDecoder(t *testing.T) {
	type pair struct {
		A string
		B int32
	}
	type wide struct {
		ID         int32 `mnemic:"Id"`
		More, Most string
	}
	type foldedTwice struct {
		Sku int32
		SKU int32
	}
	type taggedTwice struct {
		A int32 `mnemic:"sku"`
		B int32 `mnemic:"Sku"`
	}
	type overBase struct {
		shapeBase
		Other int32 `mnemic:"ID"`
	}
	type address struct {
		PostalCode int32
		City       int32
	}
	type scoresFirst struct {
		ID        int32 `mnemic:"Id"`
		Scores    []string
		Address   *address
		Tags      []string
		Blobs     [][]byte
		Lines     []nestedLine
		Matrix    [][]int64
		Embedding []float32
	}
	type addressFirst struct {
		ID        int32 `mnemic:"Id"`
		Address   *address
		Scores    []string
		Tags      []string
		Blobs     [][]byte
		Lines     []nestedLine
		Matrix    [][]int64
		Embedding []float32
	}
	type objectAsNumber struct {
		ID        int32 `mnemic:"Id"`
		Address   *int32
		Scores    []int32
		Tags      []string
		Blobs     [][]byte
		Lines     []nestedLine
		Matrix    [][]int64
		Embedding []float32
	}
	type vectorAsText struct {
		ID        int32 `mnemic:"Id"`
		Embedding []string
		Address   *address
		Scores    []int32
		Tags      []string
		Blobs     [][]byte
		Lines     []nestedLine
		Matrix    [][]int64
	}
	type nestedLevel struct {
		ID      int32 `mnemic:"Id"`
		Address *struct {
			City       int32
			PostalCode *string
			Floor      int32
		}
		Scores    []string
		Tags      []string
		Blobs     [][]byte
		Lines     []nestedLine
		Matrix    [][]int64
		Embedding []float32
	}
	type innerTwice struct {
		X int32
		Y int32 `mnemic:"x"`
	}
	type outer struct {
		A     int32
		Inner []*innerTwice
	}
	type node struct {
		ID       int32 `mnemic:"Id"`
		Children []node
	}
	nestedRows := kit.CaseRows(t, "nested objects, arrays and a vector")
	scan := func(row mnemic.Row, dest any) func() error {
		return func() error { return mnemic.ScanStruct(row, dest) }
	}
	for _, c := range []struct {
		name string
		scan func() error
		want string // the error, or empty for a row that decodes
	}{
		{"a column takes the field of its name as MQL compares names", scan(rowOf(t, col{"a", "x"}, col{"b", int32(2)}), &pair{}), ""},
		{"two fields of one name by the comparison", scan(rowOf(t, col{"Sku", int32(1)}), &foldedTwice{}),
			`mnemic: the fields Sku and SKU of mnemic_test.foldedTwice take the columns "Sku" and "SKU", which are one name`},
		{"two tags of one name by the comparison", scan(rowOf(t, col{"sku", int32(1)}, col{"Other", int32(2)}), &taggedTwice{}),
			`mnemic: the fields A and B of mnemic_test.taggedTwice take the columns "sku" and "Sku", which are one name`},
		{"a field of one name with an embedded struct's", scan(rowOf(t, col{"_type", "circle"}, col{"Id", int32(1)}, col{"ID", int32(2)}), &overBase{}),
			`mnemic: the fields shapeBase.ID and Other of mnemic_test.overBase take the columns "Id" and "ID", which are one name`},
		{"two fields of one name in a nested struct, before any value", scan(rowOf(t, col{"A", nil}, col{"Inner", nil}), &outer{}),
			`mnemic: the fields X and Y of mnemic_test.innerTwice take the columns "X" and "x", which are one name`},
		{"a struct that holds itself", scan(rowOf(t, col{"Id", int32(1)}, col{"Children", nil}), &node{}), ""},
		{"a column whose field an earlier column took by the comparison", scan(rowOf(t, col{"a", "x"}, col{"A", "y"}, col{"B", int32(2)}), &pair{}),
			`mnemic: the column "A" lands in the field A of mnemic_test.pair, which the column "a" took`},
		{"a column no field takes, before a NULL in a field that refuses it", scan(rowOf(t, col{"B", nil}, col{"A", "x"}, col{"Extra", int32(1)}), &pair{}),
			`mnemic: the column "Extra" has no field in mnemic_test.pair`},
		{"a column, in the row's order", scan(rowOf(t, col{"Extra", int32(1)}, col{"a", "x"}, col{"A", "y"}), &pair{}),
			`mnemic: the column "Extra" has no field in mnemic_test.pair`},
		{"the first field no column fills, before a value", scan(rowOf(t, col{"Id", nil}), &wide{}),
			"mnemic: the field More of mnemic_test.wide receives no column"},
		{"a value in the struct's order, not the row's", scan(rowOf(t, col{"B", nil}, col{"A", int32(1)}), &pair{}),
			`mnemic: column "A": an INT32 value cannot be scanned into a Go value of type string`},
		{"an array's element, in the struct's order", scan(nestedRows[0], &scoresFirst{}),
			`mnemic: column "Scores": element 0: an INT32 value cannot be scanned into a Go value of type string`},
		{"an OBJECT's value, in the struct's order", scan(nestedRows[0], &addressFirst{}),
			`mnemic: column "Address": mnemic: column "PostalCode": a STRING value cannot be scanned into a Go value of type int32`},
		{"an OBJECT into a field of a number", scan(nestedRows[0], &objectAsNumber{}),
			`mnemic: column "Address": an OBJECT value cannot be scanned into a Go value of type int32`},
		{"a VECTOR into a field of strings", scan(nestedRows[0], &vectorAsText{}),
			`mnemic: column "Embedding": a VECTOR value cannot be scanned into a Go value of type []string`},
		{"an OBJECT's names before its values and the next field's", scan(nestedRows[0], &nestedLevel{}),
			`mnemic: column "Address": mnemic: the field Floor of struct { City int32; PostalCode *string; Floor int32 } receives no column`},
		{"the discriminator by the comparison", scan(rowOf(t, col{"_TYPE", "square"}, col{"Id", int32(1)}, col{"Side", int32(3)}), new(shape)), ""},
		{"the discriminator of the exact name, not an earlier one by the comparison", scan(rowOf(t, col{"_TYPE", "square"}, col{"_type", "hexagon"}, col{"Extra", int32(1)}), new(shape)),
			`mnemic: [Kit].[Shapes] has no subtype "hexagon"`},
		{"the first discriminator by the comparison, whose field the next one cannot take", scan(rowOf(t, col{"_Type", "square"}, col{"_TYPE", "circle"}, col{"Id", int32(1)}, col{"Side", int32(3)}), new(shape)),
			`mnemic: the column "_TYPE" lands in the field shapeBase.Type of mnemic_test.square, which the column "_Type" took`},
		{"a missing discriminator, before a column no field takes", scan(rowOf(t, col{"Extra", int32(1)}, col{"Id", int32(1)}), new(shape)),
			`mnemic: [Kit].[Shapes] has no discriminator "_type"`},
		{"a NULL discriminator", scan(rowOf(t, col{"_type", nil}, col{"Id", int32(1)}), new(shape)),
			`mnemic: the discriminator "_type" of [Kit].[Shapes] is NULL, not a STRING`},
		{"a discriminator of another type", scan(rowOf(t, col{"_type", int32(7)}, col{"Id", int32(1)}), new(shape)),
			`mnemic: the discriminator "_type" of [Kit].[Shapes] is an INT32 value, not a STRING`},
		{"a discriminator that names no subtype, before a column no field takes", scan(rowOf(t, col{"_type", "hexagon"}, col{"Extra", int32(1)}), new(shape)),
			`mnemic: [Kit].[Shapes] has no subtype "hexagon"`},
	} {
		err := c.scan()
		got := ""
		if err != nil {
			got = err.Error()
		}
		if got != c.want {
			t.Errorf("%s:\n got %s\nwant %s", c.name, got, c.want)
		}
	}
	var folded pair
	if err := mnemic.ScanStruct(rowOf(t, col{"a", "x"}, col{"b", int32(2)}), &folded); err != nil || folded.A != "x" || folded.B != 2 {
		t.Errorf("columns of the fields' names by the comparison: %+v %v", folded, err)
	}
	var decoded shape
	if err := mnemic.ScanStruct(rowOf(t, col{"_TYPE", "square"}, col{"Id", int32(1)}, col{"Side", int32(3)}), &decoded); err != nil {
		t.Fatal(err)
	} else if s, ok := decoded.(*square); !ok || s.Type != "square" || s.ID != 1 || *s.Side != 3 {
		t.Errorf("a discriminator by the comparison: %+v", decoded)
	}
}

// TestAnUntypedRowFindsTheExactName reads a row without a model by a column's exact name only: a name that is the
// same only as MQL compares names finds nothing (conventions.md#decoding-rows-into-models).
func TestAnUntypedRowFindsTheExactName(t *testing.T) {
	row := rowOf(t, col{"Sku", "A-1"}, col{"sku", "B-2"}, col{"Qty", int32(3)})
	for _, c := range []struct {
		name  string
		value any
		found bool
	}{{"Sku", "A-1", true}, {"sku", "B-2", true}, {"SKU", nil, false}, {"qty", nil, false}, {"Qty", int32(3), true}} {
		if v, ok := row.Get(c.name); ok != c.found || v != c.value {
			t.Errorf("Get(%q): %v %v", c.name, v, ok)
		}
	}
}
