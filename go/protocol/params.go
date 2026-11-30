// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"encoding/binary"
	"fmt"
	"math"
	"reflect"
	"time"
	"unicode/utf8"
)

// Tag is a parameter's type tag, which also types a change notification's key (values.md#parameter-tags).
type Tag uint8

// The parameter tags.
const (
	TagNull     Tag = 0
	TagString   Tag = 1
	TagInt32    Tag = 2
	TagInt64    Tag = 3
	TagFloat64  Tag = 4
	TagBool     Tag = 5
	TagGUID     Tag = 6
	TagDateTime Tag = 7
	TagBytes    Tag = 8
	TagDateOnly Tag = 9
	TagTimeOnly Tag = 10
	TagDecimal  Tag = 11
	TagInt8     Tag = 12
	TagInt16    Tag = 13
	TagVector   Tag = 14
)

// Type is the MQL type a tag gives its parameter; TagNull has none and returns TypeNone.
func (t Tag) Type() Type {
	switch t {
	case TagString:
		return TypeString
	case TagInt32:
		return TypeInt32
	case TagInt64:
		return TypeInt64
	case TagFloat64:
		return TypeFloat64
	case TagBool:
		return TypeBool
	case TagGUID:
		return TypeGUID
	case TagDateTime:
		return TypeDateTime
	case TagBytes:
		return TypeBytes
	case TagDateOnly:
		return TypeDateOnly
	case TagTimeOnly:
		return TypeTimeOnly
	case TagDecimal:
		return TypeDecimal
	case TagInt8:
		return TypeInt8
	case TagInt16:
		return TypeInt16
	case TagVector:
		return TypeVector
	}
	return TypeNone
}

// MaxVectorDimensions bounds a VECTOR's components.
const MaxVectorDimensions = 32_768

// Parameter is one named value of a statement, its name written without the @.
type Parameter struct {
	Name  string
	Value any
}

// BindingError is a value the client cannot bind: no tag carries its Go type, or its value lies outside the domain
// of the tag its type binds as.
type BindingError struct {
	// Name is the parameter's name, when the value was one.
	Name string
	// Message says why.
	Message string
}

// Error names the parameter and the reason.
func (e *BindingError) Error() string {
	if e.Name == "" {
		return "mnemic: " + e.Message
	}
	return "mnemic: parameter @" + e.Name + ": " + e.Message
}

func bindErrorf(format string, args ...any) *BindingError {
	return &BindingError{Message: fmt.Sprintf(format, args...)}
}

var (
	timeType     = reflect.TypeFor[time.Time]()
	decimalType  = reflect.TypeFor[Decimal]()
	dateOnlyType = reflect.TypeFor[DateOnly]()
	timeOnlyType = reflect.TypeFor[TimeOnly]()
)

// AppendValue appends a value's tag and its bytes, by the binding rules of its Go type: the type alone decides the
// tag, never the value.
//
//	nil, a nil pointer, a nil slice  NULL
//	bool                            BOOL
//	int8, int16, int32, int64       INT8, INT16, INT32, INT64
//	int                             INT64
//	uint8, uint16, uint32           INT16, INT32, INT64, the smallest signed type holding every value
//	uint, uint64                    DECIMAL of scale 0, which holds every value
//	float32                         FLOAT64 holding the same value exactly; no tag carries a FLOAT32
//	float64                         FLOAT64
//	string                          STRING; text that is not valid UTF-8 is refused
//	[]byte                          BYTES
//	Decimal                         DECIMAL with its scale
//	UUID, any [16]byte array        GUID
//	time.Time                       DATETIME with its offset; a fraction below 100 ns or a non-minute offset is refused
//	DateOnly, TimeOnly              DATEONLY, TIMEONLY
//	[]float32                       VECTOR; empty, over 32,768 components, NaN or infinite is refused
//	a pointer                       its element, or NULL when nil
//
// A named type binds as its underlying kind, so an enum declared as an int32 type binds as INT32. Anything else is
// refused: an OBJECT, an ARRAY or a pinned reference is MQL text, with parameters for its scalars.
func AppendValue(b []byte, value any) ([]byte, error) {
	switch v := value.(type) {
	case nil:
		return append(b, byte(TagNull)), nil
	case bool:
		return appendBool(b, v), nil
	case int8:
		return append(b, byte(TagInt8), byte(v)), nil
	case int16:
		return binary.LittleEndian.AppendUint16(append(b, byte(TagInt16)), uint16(v)), nil
	case int32:
		return binary.LittleEndian.AppendUint32(append(b, byte(TagInt32)), uint32(v)), nil
	case int64:
		return binary.LittleEndian.AppendUint64(append(b, byte(TagInt64)), uint64(v)), nil
	case int:
		return binary.LittleEndian.AppendUint64(append(b, byte(TagInt64)), uint64(int64(v))), nil
	case uint8:
		return binary.LittleEndian.AppendUint16(append(b, byte(TagInt16)), uint16(v)), nil
	case uint16:
		return binary.LittleEndian.AppendUint32(append(b, byte(TagInt32)), uint32(v)), nil
	case uint32:
		return binary.LittleEndian.AppendUint64(append(b, byte(TagInt64)), uint64(v)), nil
	case uint64:
		return appendDecimal(append(b, byte(TagDecimal)), Decimal{lo: v}), nil
	case uint:
		return appendDecimal(append(b, byte(TagDecimal)), Decimal{lo: uint64(v)}), nil
	case float32:
		return binary.LittleEndian.AppendUint64(append(b, byte(TagFloat64)), math.Float64bits(float64(v))), nil
	case float64:
		return binary.LittleEndian.AppendUint64(append(b, byte(TagFloat64)), math.Float64bits(v)), nil
	case string:
		return appendString(b, v)
	case []byte:
		if v == nil {
			return append(b, byte(TagNull)), nil
		}
		return appendBytes(b, v)
	case Decimal:
		return appendDecimal(append(b, byte(TagDecimal)), v), nil
	case UUID:
		return append(append(b, byte(TagGUID)), v[:]...), nil
	case time.Time:
		return appendDateTime(b, v)
	case DateOnly:
		return binary.LittleEndian.AppendUint32(append(b, byte(TagDateOnly)), uint32(v.day)), nil
	case TimeOnly:
		return binary.LittleEndian.AppendUint64(append(b, byte(TagTimeOnly)), uint64(v.ticks)), nil
	case []float32:
		if v == nil {
			return append(b, byte(TagNull)), nil
		}
		return appendVector(b, v)
	}
	return appendReflected(b, reflect.ValueOf(value))
}

// appendReflected binds a value of a type the switch does not name by its kind: a pointer by its element, a named
// type by its underlying kind, a [16]byte array as a GUID.
func appendReflected(b []byte, v reflect.Value) ([]byte, error) {
	switch v.Kind() {
	case reflect.Pointer:
		if v.IsNil() {
			return append(b, byte(TagNull)), nil
		}
		return AppendValue(b, v.Elem().Interface())
	case reflect.Bool:
		return appendBool(b, v.Bool()), nil
	case reflect.Int8:
		return AppendValue(b, int8(v.Int()))
	case reflect.Int16:
		return AppendValue(b, int16(v.Int()))
	case reflect.Int32:
		return AppendValue(b, int32(v.Int()))
	case reflect.Int64, reflect.Int:
		return AppendValue(b, v.Int())
	case reflect.Uint8:
		return AppendValue(b, uint8(v.Uint()))
	case reflect.Uint16:
		return AppendValue(b, uint16(v.Uint()))
	case reflect.Uint32:
		return AppendValue(b, uint32(v.Uint()))
	case reflect.Uint64, reflect.Uint:
		return AppendValue(b, v.Uint())
	case reflect.Float32:
		return AppendValue(b, float32(v.Float()))
	case reflect.Float64:
		return AppendValue(b, v.Float())
	case reflect.String:
		return appendString(b, v.String())
	case reflect.Slice:
		switch v.Type().Elem().Kind() {
		case reflect.Uint8:
			if v.IsNil() {
				return append(b, byte(TagNull)), nil
			}
			return appendBytes(b, v.Bytes())
		case reflect.Float32:
			if v.IsNil() {
				return append(b, byte(TagNull)), nil
			}
			return appendVector(b, v.Convert(reflect.TypeFor[[]float32]()).Interface().([]float32))
		}
	case reflect.Array:
		if v.Len() == 16 && v.Type().Elem().Kind() == reflect.Uint8 {
			var u UUID
			reflect.Copy(reflect.ValueOf(&u).Elem(), v)
			return append(append(b, byte(TagGUID)), u[:]...), nil
		}
	case reflect.Struct:
		// A type defined over one of the value types keeps their tag.
		switch {
		case v.Type().ConvertibleTo(timeType):
			return AppendValue(b, v.Convert(timeType).Interface())
		case v.Type().ConvertibleTo(decimalType):
			return AppendValue(b, v.Convert(decimalType).Interface())
		case v.Type().ConvertibleTo(dateOnlyType):
			return AppendValue(b, v.Convert(dateOnlyType).Interface())
		case v.Type().ConvertibleTo(timeOnlyType):
			return AppendValue(b, v.Convert(timeOnlyType).Interface())
		}
	case reflect.Invalid:
		return append(b, byte(TagNull)), nil
	}
	return nil, bindErrorf("a %s has no parameter encoding; an OBJECT, an ARRAY or a pinned reference is written in the statement's text, with parameters for its scalars", v.Type())
}

func appendBool(b []byte, v bool) []byte {
	if v {
		return append(b, byte(TagBool), 1)
	}
	return append(b, byte(TagBool), 0)
}

func appendString(b []byte, v string) ([]byte, error) {
	if !utf8.ValidString(v) {
		return nil, bindErrorf("a STRING is strict UTF-8, and this string is not")
	}
	if len(v) > math.MaxInt32 {
		return nil, bindErrorf("a STRING of %d bytes is longer than its 32-bit length holds", len(v))
	}
	b = binary.LittleEndian.AppendUint32(append(b, byte(TagString)), uint32(len(v)))
	return append(b, v...), nil
}

func appendBytes(b []byte, v []byte) ([]byte, error) {
	if len(v) > math.MaxInt32 {
		return nil, bindErrorf("a BYTES value of %d bytes is longer than its 32-bit length holds", len(v))
	}
	b = binary.LittleEndian.AppendUint32(append(b, byte(TagBytes)), uint32(len(v)))
	return append(b, v...), nil
}

func appendVector(b []byte, v []float32) ([]byte, error) {
	if len(v) < 1 || len(v) > MaxVectorDimensions {
		return nil, bindErrorf("a VECTOR has 1 to 32,768 components, not %d", len(v))
	}
	for _, c := range v {
		if math.IsNaN(float64(c)) || math.IsInf(float64(c), 0) {
			return nil, bindErrorf("a VECTOR's components are finite; NaN and the infinities are refused")
		}
	}
	b = binary.LittleEndian.AppendUint32(append(b, byte(TagVector)), uint32(len(v)))
	for _, c := range v {
		b = binary.LittleEndian.AppendUint32(b, math.Float32bits(c))
	}
	return b, nil
}

func appendDateTime(b []byte, t time.Time) ([]byte, error) {
	ticks, offset, err := DateTimeTicks(t)
	if err != nil {
		return nil, &BindingError{Message: err.Error()[len("mnemic: "):]}
	}
	b = binary.LittleEndian.AppendUint64(append(b, byte(TagDateTime)), uint64(ticks))
	return binary.LittleEndian.AppendUint16(b, uint16(offset)), nil
}

// appendParameters writes an ExecuteMql's parameter count and entries, refusing more than 65,535, a name that is not
// UTF-8 or longer than 255 bytes, a name twice, and every value AppendValue refuses.
func appendParameters(b []byte, params []Parameter) ([]byte, error) {
	if len(params) > math.MaxUint16 {
		return nil, bindErrorf("a request carries at most 65,535 parameters, not %d", len(params))
	}
	b = binary.LittleEndian.AppendUint16(b, uint16(len(params)))
	var seen map[string]struct{}
	if len(params) > 1 {
		seen = make(map[string]struct{}, len(params))
	}
	for _, p := range params {
		if !utf8.ValidString(p.Name) {
			return nil, &BindingError{Message: "a parameter's name is not UTF-8"}
		}
		if len(p.Name) > 255 {
			return nil, &BindingError{Name: p.Name, Message: "a parameter's name is at most 255 bytes of UTF-8"}
		}
		if seen != nil {
			if _, dup := seen[p.Name]; dup {
				return nil, &BindingError{Name: p.Name, Message: "the statement binds this name twice"}
			}
			seen[p.Name] = struct{}{}
		}
		b = append(b, byte(len(p.Name)))
		b = append(b, p.Name...)
		var err error
		if b, err = AppendValue(b, p.Value); err != nil {
			if be, ok := err.(*BindingError); ok {
				be.Name = p.Name
			}
			return nil, err
		}
	}
	return b, nil
}

// DecodeValue reads the value bytes of tag, with every range rule of its type: the value a parameter or a change
// notification's key carries, as the Go type the row decoder gives that MQL type, or nil for TagNull. It reports the
// bytes it read.
func DecodeValue(tag Tag, data []byte) (any, int, error) {
	r := newReader(data, "a "+tagName(tag)+" value")
	v := decodeValue(tag, r)
	if !r.ok() {
		return nil, 0, r.err
	}
	return v, r.pos, nil
}

func tagName(tag Tag) string {
	if t := tag.Type(); t != TypeNone {
		return t.String()
	}
	return "NULL"
}

func decodeValue(tag Tag, r *reader) any {
	switch tag {
	case TagNull:
		return nil
	case TagString:
		return r.text(r.lengthI32("its length"), "a STRING")
	case TagInt32:
		return r.i32("an INT32")
	case TagInt64:
		return r.i64("an INT64")
	case TagFloat64:
		b := r.take(8, "a FLOAT64")
		if b == nil {
			return nil
		}
		return math.Float64frombits(binary.LittleEndian.Uint64(b))
	case TagBool:
		return r.marker("a BOOL")
	case TagGUID:
		return r.guid("a GUID")
	case TagDateTime:
		b := r.take(10, "a DATETIME")
		if b == nil {
			return nil
		}
		v, msg := decodeDateTime(b)
		if msg != "" {
			r.failf("%s", msg)
		}
		return v
	case TagBytes:
		b := r.take(r.lengthI32("its length"), "a BYTES value")
		if b == nil {
			return nil
		}
		return append([]byte{}, b...)
	case TagDateOnly:
		day := r.i32("a DATEONLY")
		d, err := DateOnlyFromDayNumber(day)
		if err != nil && r.ok() {
			r.failf("a DATEONLY's day number %d lies outside 0 to %d", day, MaxDayNumber)
		}
		return d
	case TagTimeOnly:
		ticks := r.i64("a TIMEONLY")
		t, err := TimeOnlyFromTicks(ticks)
		if err != nil && r.ok() {
			r.failf("a TIMEONLY of %d ticks lies outside one day", ticks)
		}
		return t
	case TagDecimal:
		b := r.take(16, "a DECIMAL")
		if b == nil {
			return nil
		}
		d, msg := decodeDecimal(b)
		if msg != "" {
			r.failf("%s", msg)
		}
		return d
	case TagInt8:
		return int8(r.u8("an INT8"))
	case TagInt16:
		return r.i16("an INT16")
	case TagVector:
		n := r.i32("a VECTOR's dimension")
		if n < 1 || n > MaxVectorDimensions {
			r.failf("a VECTOR has %d components, outside 1 to 32,768", n)
			return nil
		}
		b := r.take(4*int(n), "a VECTOR's components")
		if b == nil {
			return nil
		}
		v, msg := decodeVector(b)
		if msg != "" {
			r.failf("%s", msg)
		}
		return v
	}
	r.failf("%d is no parameter tag", tag)
	return nil
}

func decodeDateTime(b []byte) (time.Time, string) {
	ticks := int64(binary.LittleEndian.Uint64(b))
	offset := int(int16(binary.LittleEndian.Uint16(b[8:])))
	if msg := checkDateTime(ticks, offset); msg != "" {
		return time.Time{}, msg
	}
	return timeOf(ticks, offset), ""
}

func decodeVector(b []byte) ([]float32, string) {
	v := make([]float32, len(b)/4)
	for i := range v {
		c := math.Float32frombits(binary.LittleEndian.Uint32(b[4*i:]))
		if math.IsNaN(float64(c)) || math.IsInf(float64(c), 0) {
			return nil, "a VECTOR component is NaN or infinite"
		}
		v[i] = c
	}
	return v, ""
}
