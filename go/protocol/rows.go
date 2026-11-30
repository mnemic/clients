// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"encoding/binary"
	"fmt"
	"iter"
	"math"
	"slices"
	"strings"
	"unicode/utf8"
)

// Level is the shape of one document: its fields' names, which every row or object of that shape shares.
type Level struct {
	names []string
	index map[string]int
}

func newLevel(names []string) *Level {
	index := make(map[string]int, len(names))
	for i, name := range names {
		if _, dup := index[name]; !dup {
			index[name] = i
		}
	}
	return &Level{names: names, index: index}
}

// Object is an OBJECT value, a document of named values in schema order: each value is of the Go type its field's
// MQL type decodes to, or nil for NULL. A polymorphic object holds its base fields and then its subtype's own.
type Object struct {
	level  *Level
	values []any
}

// Len is the number of fields.
func (o Object) Len() int {
	return len(o.values)
}

// Name is the name of the i-th field.
func (o Object) Name(i int) string {
	return o.level.names[i]
}

// Names are the field names, in order.
func (o Object) Names() []string {
	if o.level == nil {
		return nil
	}
	return slices.Clone(o.level.names)
}

// Value is the value of the i-th field.
func (o Object) Value(i int) any {
	return o.values[i]
}

// Values are the values, in field order.
func (o Object) Values() []any {
	return slices.Clone(o.values)
}

// Get is the value of the field name, compared exactly, and whether the object has such a field.
func (o Object) Get(name string) (any, bool) {
	if o.level == nil {
		return nil, false
	}
	i, ok := o.level.index[name]
	if !ok {
		return nil, false
	}
	return o.values[i], true
}

// All yields each field's name and value, in order.
func (o Object) All() iter.Seq2[string, any] {
	return func(yield func(string, any) bool) {
		for i, v := range o.values {
			if !yield(o.level.names[i], v) {
				return
			}
		}
	}
}

// Map is the object as a map of its fields, which forgets their order.
func (o Object) Map() map[string]any {
	m := make(map[string]any, len(o.values))
	for i, v := range o.values {
		m[o.level.names[i]] = v
	}
	return m
}

// String renders the fields as name=value pairs.
func (o Object) String() string {
	var b strings.Builder
	b.WriteByte('{')
	for i, v := range o.values {
		if i > 0 {
			b.WriteString(", ")
		}
		fmt.Fprintf(&b, "%s=%v", o.level.names[i], v)
	}
	b.WriteByte('}')
	return b.String()
}

// Row is one row of a result: its columns in order, read by index or by name, and, for a row of a polymorphic
// collection, the subtype's own fields its envelope carries.
type Row struct {
	Object
	extension *Object
}

// Extension is the subtype's own fields of a polymorphic collection's row, and whether the row has them.
func (r Row) Extension() (Object, bool) {
	if r.extension == nil {
		return Object{}, false
	}
	return *r.extension, true
}

// PinnedReference is a pinned reference's key and the revision of the document it was written against.
type PinnedReference struct {
	// Key is of the Go type its key type decodes to: int8 to int64, UUID, string or []byte.
	Key      any
	Revision int64
}

type decodeState struct {
	msg string
}

func (st *decodeState) fail(format string, args ...any) {
	if st.msg == "" {
		st.msg = fmt.Sprintf(format, args...)
	}
}

// valueDecoder reads one value from exactly its bytes.
type valueDecoder func(st *decodeState, b []byte) any

type fixedSlot struct {
	index, offset, width int
	decode               valueDecoder
}

type variableSlot struct {
	index  int
	decode valueDecoder
}

// layout decodes the documents of one level: its null bitmap, offset table, fixed-width and variable-width regions.
type layout struct {
	level     *Level
	count     int
	fixed     []fixedSlot
	variable  []variableSlot
	fixedBase int
	header    int
}

func newLayout(fields []Field, names []string) *layout {
	if names == nil {
		names = make([]string, len(fields))
		for i := range fields {
			names[i] = fields[i].Name
		}
	}
	l := &layout{level: newLevel(names), count: len(fields)}
	fixedSize := 0
	for i := range fields {
		f := &fields[i]
		if width := fixedWidth(f); width > 0 {
			l.fixed = append(l.fixed, fixedSlot{index: i, offset: fixedSize, width: width, decode: fixedDecoder(f)})
			fixedSize += width
		} else {
			l.variable = append(l.variable, variableSlot{index: i, decode: spanDecoder(f)})
		}
	}
	l.fixedBase = (len(fields)+7)/8 + 4*len(l.variable)
	l.header = l.fixedBase + fixedSize
	return l
}

func fixedWidth(f *Field) int {
	width := f.Type.Width()
	if width > 0 && f.Pinned() {
		return width + 8
	}
	return width
}

func isNull(doc []byte, index int) bool {
	return doc[index>>3]>>(index&7)&1 == 1
}

// offsets reads and checks the offset table, returning each variable field's start and the end of the last.
func (l *layout) spans(st *decodeState, doc []byte) []int {
	n := len(l.variable)
	if n == 0 {
		if len(doc) != l.header {
			st.fail("a document without variable-width fields is longer than its fixed-width region")
		}
		return nil
	}
	spans := make([]int, n+1)
	table := doc[l.fixedBase-4*n : l.fixedBase]
	previous := l.header
	for i := range n {
		offset := int(int32(binary.LittleEndian.Uint32(table[4*i:])))
		if i == 0 && offset != l.header {
			st.fail("the first offset is not the end of the fixed-width region")
			return nil
		}
		if offset < previous || offset > len(doc) {
			st.fail("an offset entry is out of order or past the end of its document")
			return nil
		}
		spans[i] = offset
		previous = offset
	}
	spans[n] = len(doc)
	return spans
}

// decode reads a document that is exactly doc.
func (l *layout) decode(st *decodeState, doc []byte) []any {
	if len(doc) < l.header {
		st.fail("a document is shorter than its bitmap, offset table and fixed-width region")
		return nil
	}
	spans := l.spans(st, doc)
	if st.msg != "" {
		return nil
	}
	values := make([]any, l.count)
	for i, slot := range l.variable {
		field := doc[spans[i]:spans[i+1]]
		if isNull(doc, slot.index) {
			if len(field) != 0 {
				st.fail("a NULL variable-width field holds %d bytes", len(field))
				return nil
			}
			continue
		}
		values[slot.index] = slot.decode(st, field)
		if st.msg != "" {
			return nil
		}
	}
	for _, slot := range l.fixed {
		start := l.fixedBase + slot.offset
		field := doc[start : start+slot.width]
		if isNull(doc, slot.index) {
			for _, b := range field {
				if b != 0 {
					st.fail("a NULL fixed-width field's slot holds a byte other than zero")
					return nil
				}
			}
			continue
		}
		values[slot.index] = slot.decode(st, field)
		if st.msg != "" {
			return nil
		}
	}
	return values
}

// raw is each field's own bytes, or nil for a NULL one, of a document decode accepted.
func (l *layout) raw(doc []byte) [][]byte {
	var st decodeState
	spans := l.spans(&st, doc)
	out := make([][]byte, l.count)
	for i, slot := range l.variable {
		if !isNull(doc, slot.index) {
			out[slot.index] = doc[spans[i]:spans[i+1]]
		}
	}
	for _, slot := range l.fixed {
		if !isNull(doc, slot.index) {
			start := l.fixedBase + slot.offset
			out[slot.index] = doc[start : start+slot.width]
		}
	}
	return out
}

func decodeBool(st *decodeState, b []byte) any {
	if b[0] > 1 {
		st.fail("a BOOL is %d, not 0 or 1", b[0])
		return nil
	}
	return b[0] == 1
}

func decodeFixed(t Type) valueDecoder {
	switch t {
	case TypeBool:
		return decodeBool
	case TypeInt8:
		return func(_ *decodeState, b []byte) any { return int8(b[0]) }
	case TypeInt16:
		return func(_ *decodeState, b []byte) any { return int16(binary.LittleEndian.Uint16(b)) }
	case TypeInt32:
		return func(_ *decodeState, b []byte) any { return int32(binary.LittleEndian.Uint32(b)) }
	case TypeInt64:
		return func(_ *decodeState, b []byte) any { return int64(binary.LittleEndian.Uint64(b)) }
	case TypeFloat32:
		return func(_ *decodeState, b []byte) any { return math.Float32frombits(binary.LittleEndian.Uint32(b)) }
	case TypeFloat64:
		return func(_ *decodeState, b []byte) any { return math.Float64frombits(binary.LittleEndian.Uint64(b)) }
	case TypeDecimal:
		return func(st *decodeState, b []byte) any {
			d, msg := decodeDecimal(b)
			if msg != "" {
				st.fail("%s", msg)
				return nil
			}
			return d
		}
	case TypeGUID:
		return func(_ *decodeState, b []byte) any { return UUID(b[:16]) }
	case TypeDateTime:
		return func(st *decodeState, b []byte) any {
			t, msg := decodeDateTime(b)
			if msg != "" {
				st.fail("%s", msg)
				return nil
			}
			return t
		}
	case TypeDateOnly:
		return func(st *decodeState, b []byte) any {
			day := int32(binary.LittleEndian.Uint32(b))
			if day < 0 || day > MaxDayNumber {
				st.fail("a DATEONLY day number %d lies outside 0 to %d", day, MaxDayNumber)
				return nil
			}
			return DateOnly{day: day}
		}
	case TypeTimeOnly:
		return func(st *decodeState, b []byte) any {
			ticks := int64(binary.LittleEndian.Uint64(b))
			if ticks < 0 || ticks >= TicksPerDay {
				st.fail("a TIMEONLY of %d ticks lies outside one day", ticks)
				return nil
			}
			return TimeOnly{ticks: ticks}
		}
	}
	return nil
}

func revision(st *decodeState, b []byte) int64 {
	rev := int64(binary.LittleEndian.Uint64(b))
	if rev < 0 {
		st.fail("a pin has the negative revision %d", rev)
	}
	return rev
}

func fixedDecoder(f *Field) valueDecoder {
	decode := decodeFixed(f.Type)
	if !f.Pinned() {
		return decode
	}
	width := f.Type.Width()
	return func(st *decodeState, b []byte) any {
		key := decode(st, b[:width])
		rev := revision(st, b[width:width+8])
		if st.msg != "" {
			return nil
		}
		return PinnedReference{Key: key, Revision: rev}
	}
}

func decodeStringField(st *decodeState, b []byte) any {
	if len(b) < 4 {
		st.fail("a STRING field is shorter than its 4-byte length")
		return nil
	}
	if n := int32(binary.LittleEndian.Uint32(b)); int(n) != len(b)-4 {
		st.fail("a STRING's length %d disagrees with its field's length", n)
		return nil
	}
	return decodeText(st, b[4:])
}

func decodeText(st *decodeState, b []byte) any {
	if !utf8.Valid(b) {
		st.fail("a STRING is not strict UTF-8")
		return nil
	}
	return string(b)
}

func decodeBytes(_ *decodeState, b []byte) any {
	return append(make([]byte, 0, len(b)), b...)
}

func vectorDecoder(dimensions int) valueDecoder {
	return func(st *decodeState, b []byte) any {
		if len(b) != 4*dimensions {
			st.fail("a VECTOR(%d) is not %d bytes long", dimensions, 4*dimensions)
			return nil
		}
		v, msg := decodeVector(b)
		if msg != "" {
			st.fail("%s", msg)
			return nil
		}
		return v
	}
}

func pinnedKey(st *decodeState, t Type, b []byte) any {
	if t == TypeString {
		return decodeText(st, b)
	}
	return append(make([]byte, 0, len(b)), b...)
}

func pinSpan(t Type) valueDecoder {
	return func(st *decodeState, b []byte) any {
		if len(b) < 12 {
			st.fail("a pinned key is shorter than its length and revision")
			return nil
		}
		n := int(int32(binary.LittleEndian.Uint32(b)))
		if n < 0 || n != len(b)-12 {
			st.fail("a pinned key's length disagrees with its field's length")
			return nil
		}
		key := pinnedKey(st, t, b[4:4+n])
		rev := revision(st, b[4+n:])
		if st.msg != "" {
			return nil
		}
		return PinnedReference{Key: key, Revision: rev}
	}
}

// envelope reads polymorphic values: [4 baseLength][base document][extension document].
type envelope struct {
	base          *layout
	discriminator int
	extensions    map[string]*layout
	merged        map[string]*Level
}

func newEnvelope(fields []Field, discriminator string, subtypes []Subtype) *envelope {
	e := &envelope{base: newLayout(fields, nil), extensions: map[string]*layout{}, merged: map[string]*Level{}}
	folded := FoldCase(discriminator)
	for i := range fields {
		if FoldCase(fields[i].Name) == folded {
			e.discriminator = i
			break
		}
	}
	for _, st := range subtypes {
		key := FoldCase(st.Value)
		e.extensions[key] = newLayout(st.Fields, nil)
		names := slices.Clone(e.base.level.names)
		for i := range st.Fields {
			names = append(names, st.Fields[i].Name)
		}
		e.merged[key] = newLevel(names)
	}
	return e
}

// read checks an envelope and decodes its base and extension documents; a nil discriminator takes the base's own.
func (e *envelope) read(st *decodeState, b []byte, discriminator any) (base []any, ext []any, key string) {
	if len(b) < 4 {
		st.fail("a polymorphic envelope is shorter than 4 bytes")
		return nil, nil, ""
	}
	baseLength := int(int32(binary.LittleEndian.Uint32(b)))
	if baseLength < 1 || baseLength > len(b)-4 {
		st.fail("an envelope's base length %d does not fit it", baseLength)
		return nil, nil, ""
	}
	baseEnd := 4 + baseLength
	base = e.base.decode(st, b[4:baseEnd])
	if st.msg != "" {
		return nil, nil, ""
	}
	if discriminator == nil {
		discriminator = base[e.discriminator]
	}
	text, ok := discriminator.(string)
	if !ok {
		st.fail("a polymorphic value's discriminator is NULL")
		return nil, nil, ""
	}
	key = FoldCase(text)
	extension, ok := e.extensions[key]
	if !ok {
		st.fail("the discriminator %q names no subtype", text)
		return nil, nil, ""
	}
	if baseEnd == len(b) && extension.count > 0 {
		st.fail("the envelope of a %q has no extension document for its subtype's fields", text)
		return nil, nil, ""
	}
	ext = extension.decode(st, b[baseEnd:])
	return base, ext, key
}

func (e *envelope) decodeValue(st *decodeState, b []byte) any {
	base, ext, key := e.read(st, b, nil)
	if st.msg != "" {
		return nil
	}
	return Object{level: e.merged[key], values: append(base, ext...)}
}

func objectDecoder(f *Field) valueDecoder {
	if f.Polymorphic() {
		return newEnvelope(f.Fields, f.Discriminator, f.Subtypes).decodeValue
	}
	l := newLayout(f.Fields, nil)
	return func(st *decodeState, b []byte) any {
		values := l.decode(st, b)
		if st.msg != "" {
			return nil
		}
		return Object{level: l.level, values: values}
	}
}

func arrayCount(st *decodeState, b []byte) int {
	if len(b) < 4 {
		st.fail("an array payload is shorter than its 4-byte count")
		return -1
	}
	n := int(int32(binary.LittleEndian.Uint32(b)))
	if n < 0 {
		st.fail("an array has the negative count %d", n)
		return -1
	}
	return n
}

// elementContent decodes what an array element's [4 n] frame holds.
func elementContent(element *Field) valueDecoder {
	switch element.Type {
	case TypeString:
		return decodeText
	case TypeVector:
		return vectorDecoder(element.Dimensions)
	}
	return spanDecoder(element)
}

func arrayDecoder(f *Field) valueDecoder {
	element := f.Element
	width := element.Type.Width()
	pinned := f.Pinned()
	switch {
	case pinned && width > 0:
		key := decodeFixed(element.Type)
		pinWidth := width + 8
		return func(st *decodeState, b []byte) any {
			n := arrayCount(st, b)
			if n < 0 {
				return nil
			}
			if (len(b)-4)/pinWidth != n || (len(b)-4)%pinWidth != 0 {
				st.fail("a pinned array's length disagrees with its count")
				return nil
			}
			out := make([]any, n)
			for i := range n {
				at := 4 + i*pinWidth
				k := key(st, b[at:at+width])
				rev := revision(st, b[at+width:at+pinWidth])
				if st.msg != "" {
					return nil
				}
				out[i] = PinnedReference{Key: k, Revision: rev}
			}
			return out
		}
	case pinned:
		return func(st *decodeState, b []byte) any {
			n := arrayCount(st, b)
			if n < 0 {
				return nil
			}
			if n > (len(b)-4)/12 {
				st.fail("a pinned array's count exceeds what its payload holds")
				return nil
			}
			out := make([]any, n)
			at := 4
			for i := range n {
				if len(b)-at < 12 {
					st.fail("a pin runs past its array")
					return nil
				}
				length := int(int32(binary.LittleEndian.Uint32(b[at:])))
				if length < 0 || length > len(b)-at-12 {
					st.fail("a pin's key length runs past its array")
					return nil
				}
				k := pinnedKey(st, element.Type, b[at+4:at+4+length])
				rev := revision(st, b[at+4+length:at+12+length])
				if st.msg != "" {
					return nil
				}
				out[i] = PinnedReference{Key: k, Revision: rev}
				at += 12 + length
			}
			if at != len(b) {
				st.fail("bytes follow the last pin of an array")
				return nil
			}
			return out
		}
	case width > 0:
		decode := decodeFixed(element.Type)
		return func(st *decodeState, b []byte) any {
			n := arrayCount(st, b)
			if n < 0 {
				return nil
			}
			if (len(b)-4)/width != n || (len(b)-4)%width != 0 {
				st.fail("a fixed-width array's length is not 4 + count × width")
				return nil
			}
			out := make([]any, n)
			for i := range n {
				at := 4 + i*width
				out[i] = decode(st, b[at:at+width])
				if st.msg != "" {
					return nil
				}
			}
			return out
		}
	}
	content := elementContent(element)
	return func(st *decodeState, b []byte) any {
		n := arrayCount(st, b)
		if n < 0 {
			return nil
		}
		if n > (len(b)-4)/4 {
			st.fail("an array's count exceeds what its payload holds")
			return nil
		}
		out := make([]any, n)
		at := 4
		for i := range n {
			if len(b)-at < 4 {
				st.fail("an array element's frame runs past its array")
				return nil
			}
			length := int(int32(binary.LittleEndian.Uint32(b[at:])))
			if length < 0 || length > len(b)-at-4 {
				st.fail("an array element's length runs past its array")
				return nil
			}
			out[i] = content(st, b[at+4:at+4+length])
			if st.msg != "" {
				return nil
			}
			at += 4 + length
		}
		if at != len(b) {
			st.fail("bytes follow the last element of an array")
			return nil
		}
		return out
	}
}

func spanDecoder(f *Field) valueDecoder {
	switch {
	case f.Pinned() && (f.Type == TypeString || f.Type == TypeBytes):
		return pinSpan(f.Type)
	case f.Type == TypeString:
		return decodeStringField
	case f.Type == TypeBytes:
		return decodeBytes
	case f.Type == TypeVector:
		return vectorDecoder(f.Dimensions)
	case f.Type == TypeObject:
		return objectDecoder(f)
	case f.Type == TypeArray:
		return arrayDecoder(f)
	}
	// A fixed-width value inside an element frame fills the frame exactly.
	decode := fixedDecoder(f)
	width := fixedWidth(f)
	return func(st *decodeState, b []byte) any {
		if len(b) != width {
			st.fail("a %s value is not %d bytes long", f.Type, width)
			return nil
		}
		return decode(st, b)
	}
}

// RowDecoder decodes the row documents of one result by its schema, refusing every row the rows page calls
// malformed.
type RowDecoder struct {
	schema *ResultSchema
	layout *layout
	poly   *polymorphicRows
}

// polymorphicRows checks a polymorphic collection's rows against their envelopes.
type polymorphicRows struct {
	envelope      int
	discriminator int
	base          []int
	envelopes     *envelope
	extensions    map[string]*Level
}

// NewRowDecoder compiles a schema's layout once for all its rows.
func NewRowDecoder(schema *ResultSchema) *RowDecoder {
	d := &RowDecoder{schema: schema, layout: newLayout(schema.Fields, nil)}
	mapping := schema.Polymorphic
	if mapping == nil {
		return d
	}
	poly := &polymorphicRows{envelope: -1, extensions: map[string]*Level{}}
	var baseFields []Field
	folded := FoldCase(mapping.Discriminator)
	for i := range schema.Fields {
		f := &schema.Fields[i]
		if isEnvelope(f) && poly.envelope < 0 {
			poly.envelope = i
		}
		if FoldCase(f.Name) == folded {
			poly.discriminator = i
		}
		if !f.EngineManaged() {
			poly.base = append(poly.base, i)
			baseFields = append(baseFields, *f)
		}
	}
	poly.envelopes = newEnvelope(baseFields, mapping.Discriminator, mapping.Subtypes)
	for key, extension := range poly.envelopes.extensions {
		poly.extensions[key] = extension.level
	}
	d.poly = poly
	return d
}

// Schema is the schema the decoder lays rows out by.
func (d *RowDecoder) Schema() *ResultSchema {
	return d.schema
}

// Decode reads one row document, the body of a Row frame after its request identifier.
func (d *RowDecoder) Decode(doc []byte) (Row, error) {
	var st decodeState
	values := d.layout.decode(&st, doc)
	if st.msg != "" {
		return Row{}, faultf(FaultBody, "a row: %s", st.msg)
	}
	row := Row{Object: Object{level: d.layout.level, values: values}}
	if p := d.poly; p != nil {
		stored, _ := values[p.envelope].([]byte)
		if values[p.envelope] == nil {
			return Row{}, faultf(FaultBody, "a row: a polymorphic collection's row has a NULL Envelope")
		}
		discriminator := values[p.discriminator]
		if discriminator == nil {
			return Row{}, faultf(FaultBody, "a row: a polymorphic collection's row has a NULL discriminator")
		}
		_, ext, key := p.envelopes.read(&st, stored, discriminator)
		if st.msg != "" {
			return Row{}, faultf(FaultBody, "a row: %s", st.msg)
		}
		columns := d.layout.raw(doc)
		baseLength := int(int32(binary.LittleEndian.Uint32(stored)))
		storedBase := p.envelopes.base.raw(stored[4 : 4+baseLength])
		for i, index := range p.base {
			a, b := columns[index], storedBase[i]
			if (a == nil) != (b == nil) || string(a) != string(b) {
				return Row{}, faultf(FaultBody, "a row: a polymorphic row's envelope disagrees with its own column %q", d.schema.Fields[index].Name)
			}
		}
		row.extension = &Object{level: p.extensions[key], values: ext}
	}
	return row, nil
}
