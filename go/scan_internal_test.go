// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"strings"
	"testing"
	"time"
)

type elementCell interface{ isElementCell() }

type elementWall struct{ Kind string }

func (*elementWall) isElementCell() {}

type elementLine struct{ Sku string }

// elementMember is a type that decodes itself, as a generated enum does, and takes NULL as its zero value.
type elementMember int32

func (m *elementMember) ScanMnemicValue(v any) error {
	n, _ := v.(int32)
	*m = elementMember(n)
	return nil
}

func init() {
	RegisterVariants(func(o Object) (elementCell, error) {
		v := new(elementWall)
		return v, ScanObject(o, v)
	})
}

// TestNoArrayElementIsNull fills a slice from an ARRAY knowing no element is NULL (rows.md#arrays): an element that
// is one is refused whatever the slice's element type could hold, a pointer, a slice, a map, an interface a decoder
// is registered for or a type that decodes itself, at every depth; an empty ARRAY fills an empty slice, never nil, an
// empty BYTES element an empty one, and only a NULL ARRAY leaves the slice nil.
func TestNoArrayElementIsNull(t *testing.T) {
	refused := map[string]struct {
		dest  any
		value []any
	}{
		"a string":                  {new([]string), []any{"a", nil}},
		"a pointer":                 {new([]*string), []any{nil}},
		"a slice":                   {new([][]int64), []any{nil}},
		"a slice of an inner array": {new([][]int64), []any{[]any{int64(1)}, []any{int64(2), nil}}},
		"a slice of pointers":       {new([][]*int64), []any{[]any{nil}}},
		"a byte string":             {new([][]byte), []any{nil}},
		"a map":                     {new([]map[string]any), []any{nil}},
		"a struct":                  {new([]elementLine), []any{nil}},
		"a registered interface":    {new([]elementCell), []any{nil}},
		"a type that scans itself":  {new([]elementMember), []any{int32(1), nil}},
		"a pointer to a slice":      {new(*[]string), []any{nil}},
	}
	for name, c := range refused {
		if err := assign(c.dest, c.value); err == nil || !strings.Contains(err.Error(), "which no array element is") {
			t.Errorf("%s: a NULL element was not refused as one (%v)", name, err)
		}
	}
	var empty []string
	if err := assign(&empty, []any{}); err != nil || empty == nil || len(empty) != 0 {
		t.Errorf("an empty ARRAY filled %#v (%v)", empty, err)
	}
	var inner [][]int64
	if err := assign(&inner, []any{[]any{}, []any{int64(3)}}); err != nil || len(inner) != 2 || inner[0] == nil || len(inner[0]) != 0 || inner[1][0] != 3 {
		t.Errorf("an empty inner ARRAY filled %#v (%v)", inner, err)
	}
	var blobs [][]byte
	if err := assign(&blobs, []any{[]byte{}}); err != nil || len(blobs) != 1 || blobs[0] == nil {
		t.Errorf("an empty BYTES element filled %#v (%v)", blobs, err)
	}
	var pointed *[]string
	if err := assign(&pointed, []any{}); err != nil || pointed == nil || *pointed == nil {
		t.Errorf("an empty ARRAY filled the pointer %#v (%v)", pointed, err)
	}
	null := []string{"kept"}
	if err := assign(&null, nil); err != nil || null != nil {
		t.Errorf("a NULL ARRAY filled %#v (%v)", null, err)
	}
	var nullPointer = new([]string)
	if err := assign(&nullPointer, nil); err != nil || nullPointer != nil {
		t.Errorf("a NULL ARRAY filled the pointer %#v (%v)", nullPointer, err)
	}
}

// TestARefusalNamesAValueByItsMQLType names a row's value by the MQL type it decodes from, with the article English
// gives that name, and the variable it cannot fill as a Go value of its type, so no refusal reads "a int32" or names
// the protocol package's type where the program knows mnemic's; a conversion that would change the value says so.
func TestARefusalNamesAValueByItsMQLType(t *testing.T) {
	for _, c := range []struct {
		value any
		want  string
	}{
		{true, "a BOOL value"},
		{int8(1), "an INT8 value"},
		{int16(1), "an INT16 value"},
		{int32(1), "an INT32 value"},
		{int64(1), "an INT64 value"},
		{float32(1), "a FLOAT32 value"},
		{float64(1), "a FLOAT64 value"},
		{Decimal{}, "a DECIMAL value"},
		{time.Time{}, "a DATETIME value"},
		{DateOnly{}, "a DATEONLY value"},
		{TimeOnly{}, "a TIMEONLY value"},
		{UUID{}, "a GUID value"},
		{"x", "a STRING value"},
		{[]byte{1}, "a BYTES value"},
		{[]float32{1}, "a VECTOR value"},
		{Object{}, "an OBJECT value"},
		{[]any{int32(1)}, "an ARRAY value"},
		{PinnedReference{}, "a pinned reference"},
		{uint16(1), "a Go value of type uint16"},
	} {
		want := c.want + " cannot be scanned into a Go value of type chan int"
		if err := assign(new(chan int), c.value); err == nil || err.Error() != want {
			t.Errorf("%T: %v\nwant %s", c.value, err, want)
		}
	}
	for _, c := range []struct {
		name string
		err  error
		want string
	}{
		{"a conversion that would change the value", assign(new(int32), int64(1)),
			"an INT64 value cannot be scanned into a Go value of type int32 without a loss"},
		{"a DECIMAL into an integer", assign(new(int32), Decimal{}), "a DECIMAL value cannot be scanned into a Go value of type int32"},
		{"an INT32 into a string, which Go converts as a rune", assign(new(string), int32(65)),
			"an INT32 value cannot be scanned into a Go value of type string"},
		{"NULL into a variable that cannot hold it", assign(new(int32), nil),
			"the value is NULL, which a Go value of type int32 cannot hold; scan into a pointer to one"},
		{"a destination that is no pointer", assign(7, int32(1)), "the destination is a Go value of type int, not a non-nil pointer"},
		{"ScanStruct into no pointer", ScanStruct(Row{}, 7), "mnemic: ScanStruct takes a non-nil pointer, not a Go value of type int"},
		{"ScanStruct into a pointer to no struct", ScanStruct(Row{}, new(int)),
			"mnemic: ScanStruct takes a pointer to a struct, not a Go value of type *int"},
		{"ScanObject into a pointer to no struct", ScanObject(Object{}, new(int)),
			"mnemic: ScanObject takes a pointer to a struct, not a Go value of type *int"},
		{"an argument that is no parameter", func() error { _, _, err := compile("FROM [A].[B]", []any{7}); return err }(),
			`mnemic: argument 0 is a Go value of type int; a statement's values are named parameters, passed as mnemic.Named("name", value) or mnemic.NamedArgs, and @name in its text`},
	} {
		if c.err == nil || c.err.Error() != c.want {
			t.Errorf("%s: %v\nwant %s", c.name, c.err, c.want)
		}
	}
}
