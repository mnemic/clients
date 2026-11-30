// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"fmt"
	"reflect"
	"strconv"
	"strings"
	"time"

	"mnemic.io/go/protocol"
)

// Scan copies the current row's columns, in order, into the values dest points at; see ScanRow.
func (rs *Rows) Scan(dest ...any) error {
	return ScanRow(rs.current, dest...)
}

// ScanRow copies a row's columns, in order, into the values dest points at, one destination per column. A
// destination is a pointer to the Go type its column's MQL type decodes to (*int32 for INT32, *Decimal for DECIMAL,
// *time.Time for DATETIME, *[]any for an ARRAY, *Object for an OBJECT), to a type defined over that type, or to a
// wider integer or float that holds every value exactly (an INT32 into an *int64, a FLOAT32 into a *float64); *any
// takes any value. A NULL needs a destination that holds one: a pointer to a pointer, which it sets to nil, *any, or
// a slice or map. Nothing is converted with a loss.
func ScanRow(row Row, dest ...any) error {
	if len(dest) != row.Len() {
		return fmt.Errorf("mnemic: the row has %s, and Scan was given %s", counted(row.Len(), "column"), counted(len(dest), "destination"))
	}
	for i, d := range dest {
		if err := assign(d, row.Value(i)); err != nil {
			return fmt.Errorf("mnemic: column %d (%s): %w", i, row.Name(i), err)
		}
	}
	return nil
}

func assign(dest, value any) error {
	if d, ok := dest.(*any); ok {
		*d = value
		return nil
	}
	pointer := reflect.ValueOf(dest)
	if pointer.Kind() != reflect.Pointer || pointer.IsNil() {
		return fmt.Errorf("the destination is %s, not a non-nil pointer", describeGoValue(dest))
	}
	return assignValue(pointer.Elem(), value)
}

func assignValue(target reflect.Value, value any) error {
	if target.CanAddr() && target.Addr().Type().Implements(valueScannerType) {
		return target.Addr().Interface().(ValueScanner).ScanMnemicValue(value)
	}
	if value == nil {
		switch target.Kind() {
		case reflect.Pointer, reflect.Interface, reflect.Slice, reflect.Map:
			target.SetZero()
			return nil
		}
		return fmt.Errorf("the value is NULL, which %s cannot hold; scan into a pointer to one", describeGoType(target.Type()))
	}
	v := reflect.ValueOf(value)
	if v.Type().AssignableTo(target.Type()) && !(target.Kind() == reflect.Interface && target.NumMethod() > 0) {
		target.Set(v)
		return nil
	}
	if target.Kind() == reflect.Pointer {
		fresh := reflect.New(target.Type().Elem())
		if err := assignValue(fresh.Elem(), value); err != nil {
			return err
		}
		target.Set(fresh)
		return nil
	}
	switch value := value.(type) {
	case Object:
		// An OBJECT fills a struct field by field, or an interface its registered decoder chooses a subtype for.
		if target.Kind() == reflect.Interface {
			decode, ok := variants.Load(target.Type())
			if !ok {
				return fmt.Errorf("no decoder is registered for the interface %s", target.Type())
			}
			decoded, err := decode.(func(Object) (any, error))(value)
			if err != nil {
				return err
			}
			target.Set(reflect.ValueOf(decoded))
			return nil
		}
		if target.Kind() == reflect.Struct && !isValueStruct(target.Type()) {
			return scanDocument(value.Names(), value.Values(), target)
		}
	case []any:
		// An ARRAY fills a slice element by element, an empty one an empty slice, never nil, since only a NULL ARRAY is
		// nil. No element is NULL (rows.md#arrays), which the result-schema decoder holds every element field to, so an
		// element that is one is refused rather than read as a nil pointer, slice, map or interface.
		if target.Kind() == reflect.Slice {
			out := reflect.MakeSlice(target.Type(), len(value), len(value))
			for i, element := range value {
				if element == nil {
					return fmt.Errorf("element %d is NULL, which no array element is", i)
				}
				if err := assignValue(out.Index(i), element); err != nil {
					return fmt.Errorf("element %d: %w", i, err)
				}
			}
			target.Set(out)
			return nil
		}
	}
	if v.Type().AssignableTo(target.Type()) {
		target.Set(v)
		return nil
	}
	if v.Type().ConvertibleTo(target.Type()) {
		if lossless(v.Type(), target.Type()) {
			target.Set(v.Convert(target.Type()))
			return nil
		}
		if numeric(v.Kind()) && numeric(target.Kind()) {
			return fmt.Errorf("%s cannot be scanned into %s without a loss", describeValue(value), describeGoType(target.Type()))
		}
	}
	return fmt.Errorf("%s cannot be scanned into %s", describeValue(value), describeGoType(target.Type()))
}

// numeric reports whether a kind is an integer's or a float's, between which Go converts with a loss where a value
// does not fit.
func numeric(k reflect.Kind) bool {
	switch k {
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64, reflect.Uint, reflect.Uint8, reflect.Uint16,
		reflect.Uint32, reflect.Uint64, reflect.Uintptr, reflect.Float32, reflect.Float64:
		return true
	}
	return false
}

// lossless reports whether converting from one type to the other keeps every value: the same kind under another
// name, a wider signed integer, or a float64 for a float32.
func lossless(from, to reflect.Type) bool {
	fk, tk := from.Kind(), to.Kind()
	if fk == tk {
		return true
	}
	width := map[reflect.Kind]int{reflect.Int8: 8, reflect.Int16: 16, reflect.Int32: 32, reflect.Int64: 64, reflect.Int: strconv.IntSize}
	if fw, ok := width[fk]; ok {
		if tw, ok := width[tk]; ok {
			return tw >= fw
		}
	}
	return fk == reflect.Float32 && tk == reflect.Float64
}

// describeValue names a value a row holds by the MQL type it decodes from, with the article English gives that name,
// as a refusal names it: "an INT32 value", "a DECIMAL value", "a pinned reference". A value of no MQL type, which no
// row holds, is named as describeGoValue names it.
func describeValue(value any) string {
	var t protocol.Type
	switch value.(type) {
	case bool:
		t = protocol.TypeBool
	case int8:
		t = protocol.TypeInt8
	case int16:
		t = protocol.TypeInt16
	case int32:
		t = protocol.TypeInt32
	case int64:
		t = protocol.TypeInt64
	case float32:
		t = protocol.TypeFloat32
	case float64:
		t = protocol.TypeFloat64
	case Decimal:
		t = protocol.TypeDecimal
	case time.Time:
		t = protocol.TypeDateTime
	case DateOnly:
		t = protocol.TypeDateOnly
	case TimeOnly:
		t = protocol.TypeTimeOnly
	case UUID:
		t = protocol.TypeGUID
	case string:
		t = protocol.TypeString
	case []byte:
		t = protocol.TypeBytes
	case []float32:
		t = protocol.TypeVector
	case Object:
		t = protocol.TypeObject
	case []any:
		t = protocol.TypeArray
	case PinnedReference:
		return "a pinned reference"
	default:
		return describeGoValue(value)
	}
	// Every MQL type's name that begins with a vowel letter begins with its sound: INT8 to INT64, OBJECT and ARRAY.
	name := t.String()
	if strings.ContainsRune("AEIOU", rune(name[0])) {
		return "an " + name + " value"
	}
	return "a " + name + " value"
}

// describeGoValue names a Go value by its type, as a refusal names a destination or an argument: "a Go value of type
// int", which needs no article chosen for the type's own name; nil is named as itself.
func describeGoValue(value any) string {
	if value == nil {
		return "nil"
	}
	return fmt.Sprintf("a Go value of type %T", value)
}

// describeGoType names a variable by its Go type, as describeGoValue names a value: "a Go value of type int32".
func describeGoType(t reflect.Type) string {
	return "a Go value of type " + t.String()
}

// counted writes a count of a noun, in the plural unless it is one: "1 column", "14 columns".
func counted(n int, noun string) string {
	if n == 1 {
		return "1 " + noun
	}
	return strconv.Itoa(n) + " " + noun + "s"
}
