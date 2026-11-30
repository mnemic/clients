// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"fmt"
	"reflect"
	"slices"
	"strings"
)

// Type is an MQL type, by its byte in a result schema (result-schema.md#type-bytes).
type Type uint8

// The MQL types.
const (
	TypeBool     Type = 0x00
	TypeInt32    Type = 0x01
	TypeInt64    Type = 0x02
	TypeFloat64  Type = 0x03
	TypeDecimal  Type = 0x04
	TypeGUID     Type = 0x05
	TypeDateTime Type = 0x06
	TypeDateOnly Type = 0x07
	TypeTimeOnly Type = 0x08
	TypeInt8     Type = 0x09
	TypeInt16    Type = 0x0A
	TypeFloat32  Type = 0x0B
	TypeString   Type = 0x0C
	TypeBytes    Type = 0x0D
	TypeObject   Type = 0x0E
	TypeArray    Type = 0x0F
	TypeVector   Type = 0x10
	// TypeNone is no type: the NULL tag's.
	TypeNone Type = 0xFF
)

var typeNames = [...]string{"BOOL", "INT32", "INT64", "FLOAT64", "DECIMAL", "GUID", "DATETIME", "DATEONLY", "TIMEONLY",
	"INT8", "INT16", "FLOAT32", "STRING", "BYTES", "OBJECT", "ARRAY", "VECTOR"}

// String is the type's MQL name, such as "DATETIME".
func (t Type) String() string {
	if int(t) < len(typeNames) {
		return typeNames[t]
	}
	if t == TypeNone {
		return "NULL"
	}
	return fmt.Sprintf("Type(%d)", uint8(t))
}

// ParseType reads an MQL type's name, such as "INT64".
func ParseType(name string) (Type, bool) {
	for i, n := range typeNames {
		if n == name {
			return Type(i), true
		}
	}
	return TypeNone, false
}

// Width is the bytes a value of a fixed-width type takes in a row, or 0 for a variable-width type.
func (t Type) Width() int {
	switch t {
	case TypeBool, TypeInt8:
		return 1
	case TypeInt16:
		return 2
	case TypeInt32, TypeFloat32, TypeDateOnly:
		return 4
	case TypeInt64, TypeFloat64, TypeTimeOnly:
		return 8
	case TypeDateTime:
		return 10
	case TypeDecimal, TypeGUID:
		return 16
	}
	return 0
}

// FieldFlags is a result-schema field's flags word (result-schema.md#field-flags).
type FieldFlags uint16

// The field flags.
const (
	FlagNullable      FieldFlags = 0x0001
	FlagPrimaryKey    FieldFlags = 0x0002
	FlagPolymorphic   FieldFlags = 0x0004
	FlagReference     FieldFlags = 0x0008
	FlagDiscriminator FieldFlags = 0x0010
	FlagSubtypes      FieldFlags = 0x0020
	FlagEnum          FieldFlags = 0x0040
	FlagAutoIncrement FieldFlags = 0x0080
	FlagEngineManaged FieldFlags = 0x0100
	FlagPinned        FieldFlags = 0x0200
	FlagDefault       FieldFlags = 0x0400
	FlagComputed      FieldFlags = 0x0800
	FlagSequential    FieldFlags = 0x1000
	FlagMatchFull     FieldFlags = 0x2000
	FlagNamedType     FieldFlags = 0x4000
	FlagObjectChecks  FieldFlags = 0x8000
)

// Collection flags of a result schema's header.
const (
	collectionPolymorphic   = 0x0001
	collectionReserved      = 0x0002
	collectionReadSources   = 0x0004
	collectionExtendedFlags = 0x0008
)

// Limits of a result schema (result-schema.md#limits).
const (
	maxFields        = 1028
	maxDepth         = 32
	maxSubtypes      = 1024
	maxChecks        = 256
	maxBindings      = 4096
	maxBindingPath   = 4096
	maxBindingMember = 1024
	maxPathDepth     = 33
	maxOrdinal       = 1027
)

// Reference is a foreign key: the target collection's identity, or a pending target's name, and the remove action.
type Reference struct {
	// TargetID is the target's CollectionId, or 0 for a pending reference.
	TargetID int32
	// PendingTarget names a pending reference's target.
	PendingTarget string
	// RemoveAction is "", "Restrict", "Cascade" or "SetNull".
	RemoveAction string
}

// BindingKind is what a name inside a computed expression or a check refers to.
type BindingKind uint8

// The reference-binding kinds.
const (
	BindingCollection       BindingKind = 1
	BindingEnum             BindingKind = 2
	BindingNamedType        BindingKind = 3
	BindingView             BindingKind = 4
	BindingMaterializedView BindingKind = 5
	BindingEnumMember       BindingKind = 6
)

// ReferenceBinding says which catalog object a name at Path inside an expression's text refers to.
type ReferenceBinding struct {
	Path         string
	Kind         BindingKind
	CollectionID int32
	DefinitionID UUID
	Member       string
}

// Computed is a computed column's expression, whether it is stored, and its reference bindings.
type Computed struct {
	Expression string
	Stored     bool
	Bindings   []ReferenceBinding
}

// ObjectCheck is a CHECK an OBJECT carries from its named type; an empty name is an anonymous check.
type ObjectCheck struct {
	Name       string
	Expression string
	Bindings   []ReferenceBinding
}

// Subtype is one subtype of a polymorphic value: its discriminator value and its extension fields.
type Subtype struct {
	Value  string
	Fields []Field
	// ExtensionVersion is the subtype's extension version, in a collection's polymorphic mapping only.
	ExtensionVersion int32
}

// Field is one column of a result, or one nested field, element or extension field of one.
type Field struct {
	Name  string
	Type  Type
	Flags FieldFlags
	// CreatedBy is the CreatedBy marker: the field holds a row's CreatedBy attribution bytes.
	CreatedBy bool
	// Dimensions is a VECTOR's dimension.
	Dimensions int
	// Fields are an OBJECT's nested fields.
	Fields []Field
	// Element is an ARRAY's element field.
	Element *Field
	// Reference is the foreign key the reference flag declares.
	Reference *Reference
	// EnumID is the enum's identity when the enum flag is set.
	EnumID UUID
	// TypeID is the named type's identity when the named-type flag is set.
	TypeID UUID
	// Discriminator names the base field whose text selects a polymorphic value's subtype.
	Discriminator string
	// Subtypes are a polymorphic value's subtypes.
	Subtypes []Subtype
	// Default is the declared default as MQL text.
	Default string
	// Computed is a computed column's expression.
	Computed *Computed
	// Checks are the CHECK constraints an OBJECT carries from its named type.
	Checks []ObjectCheck
}

// Nullable reports whether the field may be NULL; presence itself comes from each row's null bitmap. An ARRAY's element
// field never is, since no element is ever NULL: the decoder refuses a schema whose element sets the flag.
func (f *Field) Nullable() bool { return f.Flags&FlagNullable != 0 }

// PrimaryKey reports whether the field is the primary key.
func (f *Field) PrimaryKey() bool { return f.Flags&FlagPrimaryKey != 0 }

// Polymorphic reports whether an OBJECT value, or an ARRAY's elements, are polymorphic envelopes.
func (f *Field) Polymorphic() bool { return f.Flags&FlagPolymorphic != 0 }

// Pinned reports whether each value is a pinned reference, a key and a revision, or for an ARRAY whether its elements
// are; an array's element field sets it only where it is that ARRAY itself, the inner array of an array of arrays of
// pins.
func (f *Field) Pinned() bool { return f.Flags&FlagPinned != 0 }

// EngineManaged reports whether the engine filled the field, such as Meta or Envelope.
func (f *Field) EngineManaged() bool { return f.Flags&FlagEngineManaged != 0 }

// PolymorphicMapping is a polymorphic collection's mapping: the discriminator field and the subtypes.
type PolymorphicMapping struct {
	Discriminator string
	Subtypes      []Subtype
}

// ReadMode is how a read of a statement read its collection.
type ReadMode uint8

// The read modes.
const (
	ReadCurrent ReadMode = iota
	ReadAsOf
	ReadRange
	ReadLastPer
	ReadPerRow
	ReadUnknown
)

// Read is one read of a statement.
type Read struct {
	Mode         ReadMode
	CollectionID int32
	// At is an AsOf read's instant, From and To a Range or LastPer read's, each in ticks.
	At, From, To int64
	// ValidFrom and ValidTo are where the read's version bounds lie in each row, as ordinal paths; empty when absent.
	ValidFrom, ValidTo []uint16
}

// ReadEntry says which reads the values at Path in the rows came from.
type ReadEntry struct {
	Path []uint16
	// Computed is false for values passed unchanged from one read, true for values computed from several.
	Computed bool
	Reads    []uint16
}

// ReadSources are the reads a statement made and which of them each column's values came from.
type ReadSources struct {
	Reads   []Read
	Entries []ReadEntry
}

// ResultSchema describes the columns of a result's rows (result-schema.md).
type ResultSchema struct {
	// Version is the collection schema version the rows were read under; informative only.
	Version int32
	// CollectionFlags is the header's flags word.
	CollectionFlags uint16
	// Fields are the top-level columns, in row order.
	Fields []Field
	// Polymorphic is a polymorphic collection's mapping, when its rows are that collection's rows.
	Polymorphic *PolymorphicMapping
	// ReadSources are present when the request asked for them.
	ReadSources *ReadSources
}

// Names are the top-level column names, in row order.
func (s *ResultSchema) Names() []string {
	names := make([]string, len(s.Fields))
	for i := range s.Fields {
		names[i] = s.Fields[i].Name
	}
	return names
}

func isKeyType(t Type) bool {
	switch t {
	case TypeInt8, TypeInt16, TypeInt32, TypeInt64, TypeGUID, TypeString, TypeBytes:
		return true
	}
	return false
}

func isEnumType(t Type) bool {
	switch t {
	case TypeInt8, TypeInt16, TypeInt32, TypeInt64, TypeGUID:
		return true
	}
	return false
}

// isEnvelope reports whether a top-level field is a polymorphic collection's row envelope.
func isEnvelope(f *Field) bool {
	return f.Name == "Envelope" && f.EngineManaged() && f.Type == TypeBytes
}

type schemaParser struct {
	r          *reader
	extended   bool
	markerSeen bool
}

// DecodeResultSchema parses a result schema payload, the body of a ResultSchema frame after its request identifier,
// refusing every payload the result-schema page calls malformed.
func DecodeResultSchema(payload []byte) (*ResultSchema, error) {
	p := &schemaParser{r: newReader(payload, "a result schema")}
	schema := p.parse()
	if !p.r.ok() {
		return nil, p.r.err
	}
	return schema, nil
}

func (p *schemaParser) parse() *ResultSchema {
	r := p.r
	if magic := r.u8("the magic"); r.ok() && magic != 0xFF {
		r.failf("it does not begin with the magic byte FF")
	}
	if format := r.u8("the format version"); r.ok() && format != 1 {
		r.failf("it is not of format version 1")
	}
	s := &ResultSchema{Version: r.i32("the schema version")}
	if s.Version < 0 {
		r.failf("it has the negative schema version %d", s.Version)
	}
	s.CollectionFlags = r.u16("the collection flags")
	if s.CollectionFlags&^0x000F != 0 || s.CollectionFlags&collectionReserved != 0 {
		r.failf("it sets undefined collection flags 0x%04x", s.CollectionFlags)
	}
	if !r.ok() {
		return nil
	}
	p.extended = s.CollectionFlags&collectionExtendedFlags != 0
	var mapping *PolymorphicMapping
	if s.CollectionFlags&collectionPolymorphic != 0 {
		mapping = &PolymorphicMapping{Discriminator: r.textI16("the polymorphic mapping's discriminator")}
		if r.ok() && IsBlank(mapping.Discriminator) {
			r.failf("its polymorphic mapping's discriminator name is blank")
		}
		mapping.Subtypes = p.subtypes(0, true, "its polymorphic mapping")
	}
	s.Fields = p.fields(0)
	if !r.ok() {
		return nil
	}
	if mapping != nil {
		checkDiscriminator(r, s.Fields, mapping.Discriminator, "its polymorphic mapping")
		checkExtensions(r, s.Fields, mapping.Subtypes, "its polymorphic mapping")
		if !slices.ContainsFunc(s.Fields, func(f Field) bool { return isEnvelope(&f) }) {
			r.failf("its polymorphic mapping comes without the engine-managed BYTES column Envelope")
		}
		s.Polymorphic = mapping
	}
	if s.CollectionFlags&collectionReadSources != 0 && r.ok() {
		s.ReadSources = readSources(r, s.Fields)
	}
	r.finish()
	if r.ok() && p.extended && !p.markerSeen {
		r.failf("it sets the extended-flags bit while no field sets the CreatedBy marker")
	}
	return s
}

func (p *schemaParser) count(field string, low, high int) int {
	n := int(p.r.i16(field))
	if p.r.ok() && (n < low || n > high) {
		p.r.failf("its %s is %d, outside %d to %d", field, n, low, high)
		return 0
	}
	return n
}

func (p *schemaParser) fields(depth int) []Field {
	n := p.count("field count", 0, maxFields)
	fields := make([]Field, 0, min(n, 64))
	for range n {
		if !p.r.ok() {
			return nil
		}
		fields = append(fields, p.field(depth))
	}
	unique(p.r, len(fields), func(i int) string { return fields[i].Name }, "the field name")
	return fields
}

func unique(r *reader, n int, name func(int) string, what string) {
	if !r.ok() || n < 2 {
		return
	}
	seen := make(map[string]struct{}, n)
	for i := range n {
		folded := FoldCase(name(i))
		if _, dup := seen[folded]; dup {
			r.failf("it repeats %s %q without regard to case", what, name(i))
			return
		}
		seen[folded] = struct{}{}
	}
}

func (p *schemaParser) subtypes(depth int, withVersion bool, owner string) []Subtype {
	r := p.r
	n := p.count("subtype count", 1, maxSubtypes)
	subtypes := make([]Subtype, 0, min(n, 16))
	for range n {
		if !r.ok() {
			return nil
		}
		st := Subtype{Value: r.textI16("a discriminator value")}
		if r.ok() && IsBlank(st.Value) {
			r.failf("%s has a blank discriminator value", owner)
		}
		if withVersion {
			st.ExtensionVersion = r.i32("an extension version")
			if st.ExtensionVersion < 0 {
				r.failf("%s has the negative extension version %d", owner, st.ExtensionVersion)
			}
		}
		st.Fields = p.fields(depth)
		subtypes = append(subtypes, st)
	}
	unique(r, len(subtypes), func(i int) string { return subtypes[i].Value }, "the discriminator value")
	return subtypes
}

func (p *schemaParser) bindings() []ReferenceBinding {
	r := p.r
	length := int(r.i32("the reference bindings' length"))
	if r.ok() && (length < 5 || length > r.remaining()) {
		r.failf("its reference bindings have the length %d", length)
	}
	if !r.ok() {
		return nil
	}
	end := r.pos + length
	if format := r.u8("the reference bindings' format"); r.ok() && format != 1 {
		r.failf("its reference bindings are not of format 1")
	}
	n := int(r.i32("the reference binding count"))
	if r.ok() && (n < 0 || n > maxBindings) {
		r.failf("it has %d reference bindings, outside 0 to 4,096", n)
	}
	var out []ReferenceBinding
	paths := map[string]struct{}{}
	for i := 0; i < n && r.ok(); i++ {
		pathLength := int(r.i32("a binding path's length"))
		if r.ok() && (pathLength < 1 || pathLength > maxBindingPath) {
			r.failf("a binding path is %d bytes, outside 1 to 4,096", pathLength)
		}
		b := ReferenceBinding{Path: r.text(pathLength, "a binding path")}
		if r.ok() && !strings.HasPrefix(b.Path, "$") {
			r.failf("the binding path %q does not start with $", b.Path)
		}
		if _, dup := paths[b.Path]; dup && r.ok() {
			r.failf("a reference-binding set repeats the path %q", b.Path)
		}
		paths[b.Path] = struct{}{}
		b.Kind = BindingKind(r.u8("a binding kind"))
		if r.ok() && (b.Kind < 1 || b.Kind > 6) {
			r.failf("%d is no reference-binding kind", b.Kind)
		}
		b.CollectionID = r.i32("a binding's collection identity")
		b.DefinitionID = r.guid("a binding's definition identity")
		if r.ok() {
			if b.Kind == BindingCollection {
				if b.CollectionID <= 0 || b.DefinitionID != (UUID{}) {
					r.failf("a collection binding needs a positive collection identity and no definition")
				}
			} else if b.CollectionID != 0 || b.DefinitionID == (UUID{}) {
				r.failf("a binding other than a collection needs a definition identity and no collection")
			}
		}
		if b.Kind == BindingEnumMember {
			memberLength := int(r.i32("an enum member's length"))
			if r.ok() && (memberLength < 1 || memberLength > maxBindingMember) {
				r.failf("an enum member binding is %d bytes, outside 1 to 1,024", memberLength)
			}
			b.Member = r.text(memberLength, "an enum member")
		}
		out = append(out, b)
	}
	if r.ok() && r.pos != end {
		r.failf("its reference bindings do not fill their length exactly")
	}
	return out
}

func (p *schemaParser) field(depth int) Field {
	r := p.r
	if depth > maxDepth {
		r.failf("it nests deeper than depth 32")
		return Field{}
	}
	typeByte := r.u8("a field type")
	if r.ok() && typeByte > uint8(TypeVector) {
		r.failf("0x%02x is no field type", typeByte)
	}
	f := Field{Type: Type(typeByte), Flags: FieldFlags(r.u16("a field's flags"))}
	if p.extended {
		extended := r.u8("a field's extended flags")
		if extended&0xFE != 0 {
			r.failf("a field sets undefined extended flags 0x%02x", extended)
		}
		f.CreatedBy = extended&1 != 0
		if f.CreatedBy {
			p.markerSeen = true
		}
	}
	f.Name = r.textI16("a field name")
	// A field path reads . as its separator and [ and ] as its element markers, so no field name holds them.
	if r.ok() && (IsBlank(f.Name) || strings.ContainsAny(f.Name, ".[]")) {
		r.failf("%q is no field name", f.Name)
	}
	if !r.ok() {
		return f
	}
	switch f.Type {
	case TypeVector:
		f.Dimensions = int(r.i32("a VECTOR's dimensions"))
		if r.ok() && (f.Dimensions < 1 || f.Dimensions > MaxVectorDimensions) {
			r.failf("a VECTOR has %d dimensions, outside 1 to 32,768", f.Dimensions)
		}
	case TypeObject:
		f.Fields = p.fields(depth + 1)
	case TypeArray:
		element := p.field(depth + 1)
		f.Element = &element
		switch {
		case !r.ok():
		case element.Nullable():
			// No element is ever NULL (rows.md#arrays), so no element field, at any depth and in any shape, is nullable;
			// every inner array is an element field read here too.
			r.failf("the element of the ARRAY %q sets the nullable flag, which no element sets", f.Name)
		case element.Pinned() && element.Type != TypeArray:
			// The pinned flag sits on the ARRAY whose elements are the pins: an element field sets it only where it is
			// that ARRAY itself, the inner array of an array of arrays of pins.
			r.failf("the element of the ARRAY %q sets the pinned flag, which only the ARRAY sets", f.Name)
		}
	}
	if f.Flags&FlagReference != 0 {
		ref := &Reference{TargetID: r.i32("a reference's target")}
		if ref.TargetID < 0 {
			r.failf("a reference has the negative target identity %d", ref.TargetID)
		}
		if ref.TargetID == 0 && r.ok() {
			ref.PendingTarget = r.textI16("a pending reference's target")
			if r.ok() && IsBlank(ref.PendingTarget) {
				r.failf("a pending reference names a blank target")
			}
		}
		ref.RemoveAction = r.textI16("a reference's remove action")
		switch ref.RemoveAction {
		case "", "Restrict", "Cascade", "SetNull":
		default:
			r.failf("%q is no remove action", ref.RemoveAction)
		}
		f.Reference = ref
	}
	if f.Flags&FlagEnum != 0 {
		f.EnumID = r.nonzeroGUID("an enum identity")
	}
	if f.Flags&FlagNamedType != 0 {
		f.TypeID = r.nonzeroGUID("a named-type identity")
	}
	if f.Flags&FlagDiscriminator != 0 {
		f.Discriminator = r.textI16("a discriminator")
	}
	if f.Flags&FlagSubtypes != 0 && r.ok() {
		f.Subtypes = p.subtypes(depth+1, false, fmt.Sprintf("the field %q", f.Name))
	}
	if f.Flags&FlagDefault != 0 {
		f.Default = r.textI16("a default")
		if r.ok() && IsBlank(f.Default) {
			r.failf("the field %q has a blank default", f.Name)
		}
	}
	if f.Flags&FlagComputed != 0 {
		c := &Computed{Expression: r.textI16("a computed expression")}
		if r.ok() && IsBlank(c.Expression) {
			r.failf("the field %q has a blank computed expression", f.Name)
		}
		storage := r.u8("a computed column's storage")
		if storage > 1 {
			r.failf("%d is no computed-column storage", storage)
		}
		c.Stored = storage == 1
		if r.ok() {
			c.Bindings = p.bindings()
		}
		f.Computed = c
	}
	if f.Flags&FlagObjectChecks != 0 {
		n := p.count("object check count", 1, maxChecks)
		for i := 0; i < n && r.ok(); i++ {
			check := ObjectCheck{Name: r.textI16("a check's name"), Expression: r.textI16("a check's expression")}
			if r.ok() && IsBlank(check.Expression) {
				r.failf("the field %q has a check with a blank expression", f.Name)
			}
			if r.ok() {
				check.Bindings = p.bindings()
			}
			f.Checks = append(f.Checks, check)
		}
	}
	if r.ok() {
		validateField(r, &f)
	}
	return f
}

func validateField(r *reader, f *Field) {
	flags, name, t := f.Flags, f.Name, f.Type
	switch {
	case flags&FlagPrimaryKey != 0 && (flags&(FlagNullable|FlagComputed|FlagEngineManaged|FlagPinned|FlagDefault) != 0 || !isKeyType(t)):
		r.failf("the primary key %q is nullable, computed, engine-managed, pinned, defaulted or of no key type", name)
	case flags&FlagAutoIncrement != 0 && (flags&FlagPrimaryKey == 0 || (t != TypeInt32 && t != TypeInt64)):
		r.failf("auto-increment is on %q, which is no INT32 or INT64 primary key", name)
	case flags&FlagSequential != 0 && (flags&FlagPrimaryKey == 0 || t != TypeGUID):
		r.failf("sequential is on %q, which is no GUID primary key", name)
	case flags&FlagAutoIncrement != 0 && flags&FlagSequential != 0:
		r.failf("the field %q is both auto-increment and sequential", name)
	case flags&FlagComputed != 0 && flags&(FlagDefault|FlagPinned|FlagReference) != 0:
		r.failf("the computed field %q declares a default, a pin or a reference", name)
	case flags&FlagPinned != 0 && flags&FlagDefault != 0:
		r.failf("the pinned field %q declares a default", name)
	case f.Reference != nil && flags&FlagPinned != 0 && f.Reference.RemoveAction == "Cascade":
		r.failf("the pinned reference %q uses the remove action Cascade", name)
	case f.Reference != nil && f.Reference.RemoveAction == "SetNull" && flags&FlagNullable == 0:
		r.failf("SetNull is on %q, which is not nullable", name)
	case flags&FlagMatchFull != 0 && flags&FlagReference == 0:
		r.failf("match full is set without a reference on %q", name)
	case flags&(FlagPinned|FlagReference) != 0 && !isKeyType(keyTypeOf(f)):
		r.failf("the pinned or reference field %q has no key type", name)
	case flags&FlagEnum != 0 && (!isEnumType(t) || flags&FlagNamedType != 0):
		r.failf("an enum identity is on %q, which is no integer or GUID, or also has a named type", name)
	case flags&FlagNamedType != 0 && t != TypeObject:
		r.failf("a named-type identity is on %q, which is no OBJECT", name)
	case flags&FlagObjectChecks != 0 && t != TypeObject:
		r.failf("object checks are on %q, which is no OBJECT", name)
	case f.CreatedBy && (t != TypeBytes || flags&(FlagPinned|FlagReference|FlagComputed) != 0):
		r.failf("the CreatedBy marker is on %q, which is no plain BYTES field", name)
	}
	if !r.ok() {
		return
	}
	polymorphism := flags & (FlagPolymorphic | FlagDiscriminator | FlagSubtypes)
	if t != TypeObject && t != TypeArray {
		if polymorphism != 0 {
			r.failf("the %s field %q carries a polymorphic mapping", t, name)
		}
		return
	}
	element := f.Element
	if flags&FlagPolymorphic == 0 {
		if polymorphism != 0 {
			r.failf("the field %q carries a discriminator or subtypes without the polymorphic flag", name)
		} else if element != nil && element.Type == TypeObject && element.Polymorphic() {
			r.failf("the ARRAY %q holds polymorphic elements without the polymorphic flag", name)
		}
		return
	}
	owner := fmt.Sprintf("the field %q", name)
	if t == TypeObject {
		if flags&FlagDiscriminator == 0 || len(f.Subtypes) == 0 {
			r.failf("the polymorphic OBJECT %q lacks a discriminator or subtypes", name)
			return
		}
		checkDiscriminator(r, f.Fields, f.Discriminator, owner)
		checkExtensions(r, f.Fields, f.Subtypes, owner)
		return
	}
	switch {
	case element == nil || element.Type != TypeObject || !element.Polymorphic():
		r.failf("the polymorphic ARRAY %q does not hold polymorphic OBJECT elements", name)
	case flags&FlagSubtypes != 0 && flags&FlagDiscriminator == 0:
		r.failf("the polymorphic ARRAY %q repeats subtypes without a discriminator", name)
	case flags&FlagDiscriminator != 0 && f.Discriminator != element.Discriminator:
		r.failf("the polymorphic ARRAY %q repeats a discriminator that differs from its element's", name)
	case len(f.Subtypes) > 0 && !reflect.DeepEqual(f.Subtypes, element.Subtypes):
		r.failf("the polymorphic ARRAY %q repeats subtypes that differ from its element's", name)
	}
}

func keyTypeOf(f *Field) Type {
	if f.Element != nil {
		return f.Element.Type
	}
	return f.Type
}

func findField(fields []Field, name string) *Field {
	folded := FoldCase(name)
	for i := range fields {
		if FoldCase(fields[i].Name) == folded {
			return &fields[i]
		}
	}
	return nil
}

func checkDiscriminator(r *reader, fields []Field, name, owner string) {
	if !r.ok() {
		return
	}
	target := findField(fields, name)
	if target == nil || target.Type != TypeString || target.Flags&(FlagComputed|FlagEngineManaged|FlagDefault) != 0 {
		r.failf("%s names the discriminator %q, which is no plain STRING field", owner, name)
	}
}

func checkExtensions(r *reader, fields []Field, subtypes []Subtype, owner string) {
	if !r.ok() {
		return
	}
	base := make(map[string]struct{}, len(fields))
	for i := range fields {
		base[FoldCase(fields[i].Name)] = struct{}{}
	}
	for _, st := range subtypes {
		for i := range st.Fields {
			if _, dup := base[FoldCase(st.Fields[i].Name)]; dup {
				r.failf("%s has a subtype %q that repeats the base field %q", owner, st.Value, st.Fields[i].Name)
				return
			}
		}
	}
}

func resolvePath(r *reader, path []uint16, fields []Field) *Field {
	level := fields
	var target *Field
	for i, ordinal := range path {
		if int(ordinal) >= len(level) {
			r.failf("a read-source path names ordinal %d, which its level does not have", ordinal)
			return nil
		}
		target = &level[ordinal]
		if i+1 < len(path) {
			if target.Type != TypeObject {
				r.failf("a read-source path passes through a field that is no OBJECT")
				return nil
			}
			level = target.Fields
		}
	}
	return target
}

func readPath(r *reader, what string) []uint16 {
	depth := int(r.u8(what + "'s depth"))
	if depth > maxPathDepth {
		r.failf("a read-source path is %d ordinals deep, above 33", depth)
		return nil
	}
	if depth == 0 {
		return nil
	}
	path := make([]uint16, depth)
	for i := range path {
		path[i] = r.u16(what + "'s ordinal")
		if path[i] > maxOrdinal {
			r.failf("a read-source path ordinal is above 1,027")
		}
	}
	return path
}

func readTicks(r *reader, what string) int64 {
	v := r.i64(what)
	if r.ok() && (v < 0 || v > MaxTicks) {
		r.failf("a read source's %s %d lies outside the DATETIME range", what, v)
	}
	return v
}

func versionPath(r *reader, fields []Field, what string) []uint16 {
	path := readPath(r, what)
	if len(path) > 0 && r.ok() {
		if target := resolvePath(r, path, fields); target != nil && target.Type != TypeDateTime {
			r.failf("a read's %s path does not end at a DATETIME field", what)
		}
	}
	return path
}

func comparePaths(a, b []uint16) int {
	return slices.Compare(a, b)
}

func readSources(r *reader, fields []Field) *ReadSources {
	rs := &ReadSources{}
	readCount := int(r.u16("the read count"))
	for i := 0; i < readCount && r.ok(); i++ {
		read := Read{Mode: ReadMode(r.u8("a read's mode"))}
		if read.Mode > ReadUnknown {
			r.failf("%d is no read mode", read.Mode)
		}
		read.CollectionID = r.i32("a read's collection")
		if read.CollectionID < 0 {
			r.failf("a read names the negative collection %d", read.CollectionID)
		}
		switch read.Mode {
		case ReadAsOf:
			read.At = readTicks(r, "instant")
		case ReadRange, ReadLastPer:
			read.From = readTicks(r, "start")
			read.To = readTicks(r, "end")
			if r.ok() && read.From >= read.To {
				r.failf("a read's range does not start before it ends")
			}
		}
		read.ValidFrom = versionPath(r, fields, "ValidFrom")
		read.ValidTo = versionPath(r, fields, "ValidTo")
		for _, earlier := range rs.Reads {
			if reflect.DeepEqual(earlier, read) && r.ok() {
				r.failf("two reads of its read sources hold the same values")
			}
		}
		rs.Reads = append(rs.Reads, read)
	}
	entryCount := int(r.u16("the entry count"))
	next := 0
	var previous []uint16
	for i := 0; i < entryCount && r.ok(); i++ {
		path := readPath(r, "an entry path")
		if r.ok() && len(path) == 0 {
			r.failf("a read-source entry has an empty path")
		}
		if r.ok() {
			resolvePath(r, path, fields)
		}
		if r.ok() && previous != nil && (comparePaths(path, previous) <= 0 || (len(path) >= len(previous) && slices.Equal(path[:len(previous)], previous))) {
			r.failf("its read-source entries are not in strictly ascending order of paths that do not nest")
		}
		previous = path
		entry := ReadEntry{Path: path}
		kind := r.u8("an entry kind")
		if kind > 1 {
			r.failf("%d is no read-source entry kind", kind)
		}
		entry.Computed = kind == 1
		if !entry.Computed {
			entry.Reads = []uint16{r.u16("an entry's read")}
		} else {
			n := int(r.u16("an entry's read count"))
			if r.ok() && n < 1 {
				r.failf("a computed read-source entry names no read")
			}
			for j := 0; j < n && r.ok(); j++ {
				entry.Reads = append(entry.Reads, r.u16("an entry's read"))
				if j > 0 && entry.Reads[j] <= entry.Reads[j-1] {
					r.failf("a computed read-source entry's reads are not in strictly ascending order")
				}
			}
		}
		for _, index := range entry.Reads {
			switch {
			case !r.ok():
			case int(index) >= len(rs.Reads):
				r.failf("a read-source entry names read %d of %d", index, len(rs.Reads))
			case int(index) == next:
				next++
			case int(index) > next:
				r.failf("its reads are not numbered in the order the entries first name them")
			}
		}
		rs.Entries = append(rs.Entries, entry)
	}
	if r.ok() && next != len(rs.Reads) {
		r.failf("a read of its read sources is named by no entry")
	}
	return rs
}
