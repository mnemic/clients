// SPDX-License-Identifier: Apache-2.0

package protocol_test

import (
	"encoding/binary"
	"reflect"
	"strings"
	"testing"

	"mnemic.io/go/protocol"
)

func short(s string) []byte {
	return append(binary.LittleEndian.AppendUint16(nil, uint16(len(s))), s...)
}

// field encodes one result-schema field; extended is its extended-flags byte, written when not negative.
func field(t protocol.Type, flags protocol.FieldFlags, extended int, name string, rest ...[]byte) []byte {
	b := binary.LittleEndian.AppendUint16([]byte{byte(t)}, uint16(flags))
	if extended >= 0 {
		b = append(b, byte(extended))
	}
	b = append(b, short(name)...)
	for _, r := range rest {
		b = append(b, r...)
	}
	return b
}

func fieldList(fields ...[]byte) []byte {
	b := binary.LittleEndian.AppendUint16(nil, uint16(len(fields)))
	for _, f := range fields {
		b = append(b, f...)
	}
	return b
}

func schemaOf(flags uint16, fields ...[]byte) []byte {
	b := []byte{0xFF, 0x01, 1, 0, 0, 0}
	b = binary.LittleEndian.AppendUint16(b, flags)
	return append(b, fieldList(fields...)...)
}

func i32(v int32) []byte { return binary.LittleEndian.AppendUint32(nil, uint32(v)) }

var enumID = []byte{1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16}

func nested(depth int) []byte {
	if depth == 0 {
		return field(protocol.TypeInt32, 0, -1, "Leaf")
	}
	return field(protocol.TypeObject, 0, -1, "Level", fieldList(nested(depth-1)))
}

// pinLists is the ARRAY Lists of arrays of INT64 pins, each level setting the pinned flag as asked: an array of arrays
// of pins sets it on the inner ARRAY alone (result-schema.md#field-flags).
func pinLists(outer, inner, leaf bool) []byte {
	pinned := func(on bool) protocol.FieldFlags {
		if on {
			return protocol.FlagPinned
		}
		return 0
	}
	element := field(protocol.TypeArray, pinned(inner), -1, "Element", field(protocol.TypeInt64, pinned(leaf), -1, "Element"))
	return field(protocol.TypeArray, protocol.FlagNullable|pinned(outer), -1, "Lists", element)
}

// cells is the ARRAY Cells of polymorphic OBJECT elements, a Wall or a Door by _type, its element setting the flags
// given besides the polymorphic ones.
func cells(element protocol.FieldFlags) []byte {
	subtype := func(value, own string) []byte {
		return append(short(value), fieldList(field(protocol.TypeInt32, 0, -1, own))...)
	}
	const polymorphic = protocol.FlagPolymorphic | protocol.FlagDiscriminator
	object := field(protocol.TypeObject, element|polymorphic|protocol.FlagSubtypes, -1, "Element",
		fieldList(field(protocol.TypeString, 0, -1, "Kind"), field(protocol.TypeString, 0, -1, "_type")), short("_type"),
		binary.LittleEndian.AppendUint16(nil, 2), subtype("Wall", "Height"), subtype("Door", "Width"))
	return field(protocol.TypeArray, protocol.FlagNullable|polymorphic, -1, "Cells", object, short("_type"))
}

// TestNoArrayElementIsNullable refuses an element field that sets the nullable flag in the shapes the kit's malformed
// schemas leave out, since no element is ever NULL (rows.md#arrays): each shape is accepted with the flag clear and
// refused for the flag alone with it set, while the ARRAY itself stays free to be nullable.
func TestNoArrayElementIsNullable(t *testing.T) {
	id := field(protocol.TypeInt32, protocol.FlagPrimaryKey, -1, "Id")
	shapes := map[string]func(element protocol.FieldFlags) []byte{
		"an array of polymorphic objects": func(e protocol.FieldFlags) []byte { return schemaOf(0, id, cells(e)) },
		"an array inside an object": func(e protocol.FieldFlags) []byte {
			tags := field(protocol.TypeArray, protocol.FlagNullable, -1, "Tags", field(protocol.TypeString, e, -1, "Element"))
			return schemaOf(0, id, field(protocol.TypeObject, protocol.FlagNullable, -1, "O", fieldList(tags)))
		},
		"an array inside a subtype's fields": func(e protocol.FieldFlags) []byte {
			sizes := field(protocol.TypeArray, 0, -1, "Sizes", field(protocol.TypeInt32, e, -1, "Element"))
			poly := field(protocol.TypeObject, protocol.FlagNullable|protocol.FlagPolymorphic|protocol.FlagDiscriminator|protocol.FlagSubtypes, -1, "P",
				fieldList(field(protocol.TypeString, 0, -1, "_type")), short("_type"), []byte{1, 0}, short("Box"), fieldList(sizes))
			return schemaOf(0, id, poly)
		},
		"an array of vectors": func(e protocol.FieldFlags) []byte {
			return schemaOf(0, id, field(protocol.TypeArray, 0, -1, "Vs", field(protocol.TypeVector, e, -1, "Element", i32(3))))
		},
		"an array of byte strings": func(e protocol.FieldFlags) []byte {
			return schemaOf(0, id, field(protocol.TypeArray, protocol.FlagNullable, -1, "Blobs", field(protocol.TypeBytes, e, -1, "Element")))
		},
		"the inner array of an array of arrays of pins": func(e protocol.FieldFlags) []byte {
			inner := field(protocol.TypeArray, e|protocol.FlagPinned, -1, "Element", field(protocol.TypeInt64, 0, -1, "Element"))
			return schemaOf(0, id, field(protocol.TypeArray, 0, -1, "Lists", inner))
		},
		"a pin of an array of arrays of pins": func(e protocol.FieldFlags) []byte {
			inner := field(protocol.TypeArray, protocol.FlagPinned, -1, "Element", field(protocol.TypeInt64, e, -1, "Element"))
			return schemaOf(0, id, field(protocol.TypeArray, 0, -1, "Lists", inner))
		},
		"an array three levels deep": func(e protocol.FieldFlags) []byte {
			cube := field(protocol.TypeArray, 0, -1, "Element", field(protocol.TypeArray, 0, -1, "Element", field(protocol.TypeInt32, e, -1, "Element")))
			return schemaOf(0, id, field(protocol.TypeArray, protocol.FlagNullable, -1, "Cube", cube))
		},
	}
	for name, shape := range shapes {
		if _, err := protocol.DecodeResultSchema(shape(0)); err != nil {
			t.Errorf("%s: %v", name, err)
		}
		_, err := protocol.DecodeResultSchema(shape(protocol.FlagNullable))
		if _, ok := err.(*protocol.ProtocolError); !ok || !strings.Contains(err.Error(), "nullable flag") {
			t.Errorf("%s with a nullable element: not refused for its element (%v)", name, err)
		}
	}
}

// TestResultSchemaRules holds the rules of the result-schema page that the kit's malformed payloads do not cover.
func TestResultSchemaRules(t *testing.T) {
	id := field(protocol.TypeInt32, protocol.FlagPrimaryKey, -1, "Id")
	accepted := map[string][]byte{
		"a primary key":                    schemaOf(0, id),
		"a STRING primary key":             schemaOf(0, field(protocol.TypeString, protocol.FlagPrimaryKey, -1, "Key")),
		"an enum of INT16":                 schemaOf(0, field(protocol.TypeInt16, protocol.FlagEnum, -1, "E", enumID)),
		"a default":                        schemaOf(0, field(protocol.TypeInt32, protocol.FlagDefault, -1, "D", short("12"))),
		"a pending reference":              schemaOf(0, field(protocol.TypeInt64, protocol.FlagReference|protocol.FlagNullable, -1, "R", i32(0), short("[A].[B]"), short("SetNull"))),
		"objects 32 levels deep":           schemaOf(0, nested(32)),
		"the CreatedBy marker":             schemaOf(0x0008, field(protocol.TypeBytes, protocol.FlagNullable, 1, "CreatedBy")),
		"no fields":                        schemaOf(0),
		"empty read sources":               append(schemaOf(0x0004, id), 0, 0, 0, 0),
		"a VECTOR of 32,768":               schemaOf(0, field(protocol.TypeVector, 0, -1, "V", i32(32_768))),
		"names the same only in the Turks": schemaOf(0, field(protocol.TypeInt32, 0, -1, "ı"), field(protocol.TypeInt32, 0, -1, "I")),
		"an array of arrays of pins":       schemaOf(0, id, pinLists(false, true, false)),
		"a name holding ' and other marks": schemaOf(0, field(protocol.TypeInt32, 0, -1, "O'Brien;--/*")),
	}
	for name, payload := range accepted {
		if _, err := protocol.DecodeResultSchema(payload); err != nil {
			t.Errorf("%s: %v", name, err)
		}
	}
	refused := map[string][]byte{
		"another magic":                         append([]byte{0xFE}, schemaOf(0, id)[1:]...),
		"format version 2":                      append([]byte{0xFF, 0x02}, schemaOf(0, id)[2:]...),
		"a negative schema version":             append([]byte{0xFF, 0x01, 0xFF, 0xFF, 0xFF, 0xFF}, schemaOf(0, id)[6:]...),
		"the reserved collection flag":          schemaOf(0x0002, id),
		"an undefined collection flag":          schemaOf(0x0010, id),
		"an undefined type byte":                schemaOf(0, field(protocol.Type(0x11), 0, -1, "X")),
		"a blank name":                          schemaOf(0, field(protocol.TypeInt32, 0, -1, " 　")),
		"names the same without regard to case": schemaOf(0, field(protocol.TypeInt32, 0, -1, "Straße"), field(protocol.TypeInt32, 0, -1, "STRASSE"), field(protocol.TypeInt32, 0, -1, "straße")),
		"a nullable primary key":                schemaOf(0, field(protocol.TypeInt32, protocol.FlagPrimaryKey|protocol.FlagNullable, -1, "Id")),
		"a FLOAT64 primary key":                 schemaOf(0, field(protocol.TypeFloat64, protocol.FlagPrimaryKey, -1, "Id")),
		"auto-increment on a STRING key":        schemaOf(0, field(protocol.TypeString, protocol.FlagPrimaryKey|protocol.FlagAutoIncrement, -1, "Id")),
		"auto-increment off the key":            schemaOf(0, field(protocol.TypeInt32, protocol.FlagAutoIncrement, -1, "N")),
		"sequential on an INT32 key":            schemaOf(0, field(protocol.TypeInt32, protocol.FlagPrimaryKey|protocol.FlagSequential, -1, "Id")),
		"an enum of STRING":                     schemaOf(0, field(protocol.TypeString, protocol.FlagEnum, -1, "E", enumID)),
		"an all-zero enum identity":             schemaOf(0, field(protocol.TypeInt32, protocol.FlagEnum, -1, "E", make([]byte, 16))),
		"a named type on an INT32":              schemaOf(0, field(protocol.TypeInt32, protocol.FlagNamedType, -1, "N", enumID)),
		"object checks on an INT32":             schemaOf(0, field(protocol.TypeInt32, protocol.FlagObjectChecks, -1, "C", []byte{1, 0}, short("a"), short("[x] > 0"), i32(5), []byte{1, 0, 0, 0, 0})),
		"extended flags without a marker":       schemaOf(0x0008, field(protocol.TypeBytes, 0, 0, "B")),
		"an undefined extended flag":            schemaOf(0x0008, field(protocol.TypeBytes, 0, 3, "B")),
		"the CreatedBy marker on an INT32":      schemaOf(0x0008, field(protocol.TypeInt32, 0, 1, "N")),
		"a VECTOR of no dimension":              schemaOf(0, field(protocol.TypeVector, 0, -1, "V", i32(0))),
		"a polymorphic INT32":                   schemaOf(0, field(protocol.TypeInt32, protocol.FlagPolymorphic, -1, "P")),
		"a discriminator without polymorphism":  schemaOf(0, field(protocol.TypeObject, protocol.FlagDiscriminator, -1, "O", fieldList(field(protocol.TypeString, 0, -1, "_type")), short("_type"))),
		"objects 33 levels deep":                schemaOf(0, nested(33)),
		"a trailing byte":                       append(schemaOf(0, id), 0),
		"a field cut short":                     schemaOf(0, id)[:12],
		"a negative reference target":           schemaOf(0, field(protocol.TypeInt64, protocol.FlagReference, -1, "R", i32(-1), short(""))),
		"a blank pending target":                schemaOf(0, field(protocol.TypeInt64, protocol.FlagReference, -1, "R", i32(0), short(" "), short(""))),
		"an unknown remove action":              schemaOf(0, field(protocol.TypeInt64, protocol.FlagReference, -1, "R", i32(5), short("cascade"))),
		"SetNull on a NOT NULL field":           schemaOf(0, field(protocol.TypeInt64, protocol.FlagReference, -1, "R", i32(5), short("SetNull"))),
		"a pinned reference that cascades":      schemaOf(0, field(protocol.TypeInt64, protocol.FlagReference|protocol.FlagPinned, -1, "R", i32(5), short("Cascade"))),
		"match full without a reference":        schemaOf(0, field(protocol.TypeInt64, protocol.FlagMatchFull, -1, "R")),
		"a blank default":                       schemaOf(0, field(protocol.TypeInt32, protocol.FlagDefault, -1, "D", short(""))),
		"a computed field with a default":       schemaOf(0, field(protocol.TypeInt32, protocol.FlagDefault|protocol.FlagComputed, -1, "D", short("1"), short("1"), []byte{0}, i32(5), []byte{1, 0, 0, 0, 0})),
		"a computed storage byte of 2":          schemaOf(0, field(protocol.TypeInt32, protocol.FlagComputed, -1, "C", short("1"), []byte{2}, i32(5), []byte{1, 0, 0, 0, 0})),
		"a pinned DECIMAL":                      schemaOf(0, field(protocol.TypeDecimal, protocol.FlagPinned, -1, "P")),
		"a field name holding [":                schemaOf(0, field(protocol.TypeInt32, 0, -1, "a[b")),
		"a field name holding ]":                schemaOf(0, field(protocol.TypeInt32, 0, -1, "]")),
		"a field name ending with []":           schemaOf(0, field(protocol.TypeInt32, 0, -1, "Tags[]")),
		"a nested field name holding .":         schemaOf(0, field(protocol.TypeObject, protocol.FlagNullable, -1, "O", fieldList(field(protocol.TypeInt32, 0, -1, "a.b")))),
		"a pinned ARRAY of arrays of pins":      schemaOf(0, id, pinLists(true, true, false)),
		"a pinned ARRAY of arrays":              schemaOf(0, id, pinLists(true, false, false)),
		"an array of arrays whose pins pin":     schemaOf(0, id, pinLists(false, true, true)),
		"a read named by no entry":              append(schemaOf(0x0004, id), 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
		"a read-source ordinal past its level":  append(schemaOf(0x0004, id), 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 5, 0, 0, 0, 0),
	}
	for name, payload := range refused {
		_, err := protocol.DecodeResultSchema(payload)
		if _, ok := err.(*protocol.ProtocolError); !ok {
			t.Errorf("%s: not refused (%v)", name, err)
		}
	}
}

// TestAnArrayOfArraysOfPinsDecodes reads a row of an array of arrays of pins: each element of the outer ARRAY is the
// payload of an ARRAY of pins, framed as any inner array is, and each pin a key and a revision.
func TestAnArrayOfArraysOfPinsDecodes(t *testing.T) {
	schema, err := protocol.DecodeResultSchema(schemaOf(0, field(protocol.TypeInt32, protocol.FlagPrimaryKey, -1, "Id"), pinLists(false, true, false)))
	if err != nil {
		t.Fatal(err)
	}
	pin := func(key int64, revision int64) []byte {
		return binary.LittleEndian.AppendUint64(binary.LittleEndian.AppendUint64(nil, uint64(key)), uint64(revision))
	}
	inner := func(pins ...[]byte) []byte {
		b := i32(int32(len(pins)))
		for _, p := range pins {
			b = append(b, p...)
		}
		return append(i32(int32(len(b))), b...)
	}
	lists := append(i32(3), inner(pin(7, 1))...)
	lists = append(lists, inner()...)
	lists = append(lists, inner(pin(7, 1), pin(8, 2))...)
	// The null bitmap, the one variable-width field's offset, the INT32 key, then the array.
	doc := append([]byte{0}, i32(9)...)
	doc = append(append(doc, i32(1)...), lists...)
	row, err := protocol.NewRowDecoder(schema).Decode(doc)
	if err != nil {
		t.Fatal(err)
	}
	got, _ := row.Get("Lists")
	want := []any{
		[]any{protocol.PinnedReference{Key: int64(7), Revision: 1}},
		[]any{},
		[]any{protocol.PinnedReference{Key: int64(7), Revision: 1}, protocol.PinnedReference{Key: int64(8), Revision: 2}},
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("Lists decoded to %#v", got)
	}
}
