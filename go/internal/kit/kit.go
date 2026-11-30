// SPDX-License-Identifier: Apache-2.0

// Package kit reads the pinned conformance kit for the tests: its files, its canonical values and how decoded values
// compare with them (conformance.md). Only tests import it.
package kit

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"strconv"
	"testing"
	"time"

	"mnemic.io/go/protocol"
)

// Dir finds the pinned manual's conformance kit, spec/Protocol/Conformance/, above the test's directory. A
// checkout without the submodule fails the kit tests rather than skipping them.
func Dir(tb testing.TB) string {
	tb.Helper()
	dir, err := os.Getwd()
	if err != nil {
		tb.Fatal(err)
	}
	for {
		candidate := filepath.Join(dir, "spec", "Protocol", "Conformance")
		if _, err := os.Stat(filepath.Join(candidate, "frames.json")); err == nil {
			return candidate
		}
		parent := filepath.Dir(dir)
		if parent == dir {
			tb.Fatal("the conformance kit spec/Protocol/Conformance/ is missing: run git submodule update --init spec")
		}
		dir = parent
	}
}

// Read decodes one kit file, Numbers kept as json.Number so no value is rounded.
func Read(tb testing.TB, name string, into any) {
	tb.Helper()
	data, err := os.ReadFile(filepath.Join(Dir(tb), name))
	if err != nil {
		tb.Fatal(err)
	}
	decoder := json.NewDecoder(bytes.NewReader(data))
	decoder.UseNumber()
	if err := decoder.Decode(into); err != nil {
		tb.Fatalf("%s: %v", name, err)
	}
}

func FromHex(tb testing.TB, text string) []byte {
	tb.Helper()
	b, err := hex.DecodeString(text)
	if err != nil {
		tb.Fatalf("bad hex %q: %v", text, err)
	}
	return b
}

func Number(tb testing.TB, v any) int64 {
	tb.Helper()
	switch n := v.(type) {
	case json.Number:
		i, err := n.Int64()
		if err != nil {
			tb.Fatalf("%v is no integer: %v", v, err)
		}
		return i
	case string:
		i, err := strconv.ParseInt(n, 10, 64)
		if err != nil {
			tb.Fatalf("%q is no integer: %v", n, err)
		}
		return i
	}
	tb.Fatalf("%v (%T) is no Number", v, v)
	return 0
}

func parseFloat(tb testing.TB, text string, bits int) float64 {
	tb.Helper()
	f, err := strconv.ParseFloat(text, bits)
	if err != nil {
		tb.Fatalf("%q is no float: %v", text, err)
	}
	return f
}

func ParseDateTime(tb testing.TB, text string) time.Time {
	tb.Helper()
	t, err := time.Parse(time.RFC3339Nano, text)
	if err != nil {
		tb.Fatalf("%q is no DATETIME: %v", text, err)
	}
	return t
}

// ValueOf is the Go value a canonical value of an MQL type binds as.
func ValueOf(tb testing.TB, typeName string, v any) any {
	tb.Helper()
	if v == nil {
		return nil
	}
	switch typeName {
	case "NULL":
		return nil
	case "INT8":
		return int8(Number(tb, v))
	case "INT16":
		return int16(Number(tb, v))
	case "INT32":
		return int32(Number(tb, v))
	case "INT64":
		return Number(tb, v)
	case "FLOAT32":
		return float32(parseFloat(tb, v.(string), 32))
	case "FLOAT64":
		return parseFloat(tb, v.(string), 64)
	case "DECIMAL":
		d, err := protocol.ParseDecimal(v.(string))
		if err != nil {
			tb.Fatal(err)
		}
		return d
	case "BOOL":
		return v.(bool)
	case "GUID":
		return protocol.MustParseUUID(v.(string))
	case "DATETIME":
		return ParseDateTime(tb, v.(string))
	case "DATEONLY":
		d, err := protocol.ParseDateOnly(v.(string))
		if err != nil {
			tb.Fatal(err)
		}
		return d
	case "TIMEONLY":
		t, err := protocol.ParseTimeOnly(v.(string))
		if err != nil {
			tb.Fatal(err)
		}
		return t
	case "STRING":
		return v.(string)
	case "BYTES":
		return FromHex(tb, v.(string))
	case "VECTOR":
		items := v.([]any)
		out := make([]float32, len(items))
		for i, item := range items {
			out[i] = float32(parseFloat(tb, item.(string), 32))
		}
		return out
	}
	tb.Fatalf("no canonical value of type %s", typeName)
	return nil
}

// SameValue reports why a decoded value differs from a canonical one, or "" when they are the same value
// (conformance.md#canonical-values): floats by their bits, any NaN matching any NaN; a DECIMAL by sign, unscaled
// integer and scale; a DATETIME by instant and offset.
func SameValue(tb testing.TB, t protocol.Type, got, want any) string {
	tb.Helper()
	if want == nil || got == nil {
		if want == nil && got == nil {
			return ""
		}
		return fmt.Sprintf("got %#v, want %#v", got, want)
	}
	differ := func() string { return fmt.Sprintf("got %#v (%T), want %v", got, got, want) }
	switch t {
	case protocol.TypeInt8, protocol.TypeInt16, protocol.TypeInt32, protocol.TypeInt64:
		var g int64
		switch n := got.(type) {
		case int8:
			g = int64(n)
		case int16:
			g = int64(n)
		case int32:
			g = int64(n)
		case int64:
			g = n
		default:
			return differ()
		}
		if expected := map[protocol.Type]string{protocol.TypeInt8: "int8", protocol.TypeInt16: "int16", protocol.TypeInt32: "int32", protocol.TypeInt64: "int64"}[t]; fmt.Sprintf("%T", got) != expected {
			return differ()
		}
		if g != Number(tb, want) {
			return differ()
		}
	case protocol.TypeFloat32:
		g, ok := got.(float32)
		w := float32(parseFloat(tb, want.(string), 32))
		if !ok || !(math.Float32bits(g) == math.Float32bits(w) || (g != g && w != w)) {
			return differ()
		}
	case protocol.TypeFloat64:
		g, ok := got.(float64)
		w := parseFloat(tb, want.(string), 64)
		if !ok || !(math.Float64bits(g) == math.Float64bits(w) || (g != g && w != w)) {
			return differ()
		}
	case protocol.TypeDecimal:
		g, ok := got.(protocol.Decimal)
		if !ok || g != ValueOf(tb, "DECIMAL", want).(protocol.Decimal) || g.String() != want.(string) {
			return differ()
		}
	case protocol.TypeBool:
		if got != want {
			return differ()
		}
	case protocol.TypeGUID:
		g, ok := got.(protocol.UUID)
		if !ok || g.String() != want.(string) {
			return differ()
		}
	case protocol.TypeDateTime:
		g, ok := got.(time.Time)
		if !ok {
			return differ()
		}
		gt, go1, err1 := protocol.DateTimeTicks(g)
		wt, wo, err2 := protocol.DateTimeTicks(ParseDateTime(tb, want.(string)))
		if err1 != nil || err2 != nil || gt != wt || go1 != wo || protocol.FormatDateTime(g) != want.(string) {
			return differ()
		}
	case protocol.TypeDateOnly:
		g, ok := got.(protocol.DateOnly)
		if !ok || g.String() != want.(string) {
			return differ()
		}
	case protocol.TypeTimeOnly:
		g, ok := got.(protocol.TimeOnly)
		if !ok || g.String() != want.(string) {
			return differ()
		}
	case protocol.TypeString:
		if got != want {
			return differ()
		}
	case protocol.TypeBytes:
		g, ok := got.([]byte)
		if !ok || hex.EncodeToString(g) != want.(string) {
			return differ()
		}
	case protocol.TypeVector:
		g, ok := got.([]float32)
		items, _ := want.([]any)
		if !ok || len(g) != len(items) {
			return differ()
		}
		for i := range g {
			if msg := SameValue(tb, protocol.TypeFloat32, g[i], items[i]); msg != "" {
				return fmt.Sprintf("component %d: %s", i, msg)
			}
		}
	default:
		return fmt.Sprintf("no scalar comparison for %s", t)
	}
	return ""
}

// canonical is a decoded value in the kit's canonical JSON form, for the session scenarios' outcomes, whose rows
// hold no floating-point value.
func Canonical(field *protocol.Field, v any) any {
	if v == nil {
		return nil
	}
	if pin, ok := v.(protocol.PinnedReference); ok {
		return map[string]any{"Id": Canonical(&protocol.Field{Type: keyType(field)}, pin.Key), "Revision": strconv.FormatInt(pin.Revision, 10)}
	}
	switch x := v.(type) {
	case int8, int16, int32, bool, string:
		return x
	case int64:
		return strconv.FormatInt(x, 10)
	case protocol.Decimal, protocol.UUID, protocol.DateOnly, protocol.TimeOnly:
		return fmt.Sprint(x)
	case time.Time:
		return protocol.FormatDateTime(x)
	case []byte:
		return hex.EncodeToString(x)
	case float32:
		return strconv.FormatFloat(float64(x), 'g', -1, 32)
	case float64:
		return strconv.FormatFloat(x, 'g', -1, 64)
	case []float32:
		out := make([]any, len(x))
		for i, c := range x {
			out[i] = strconv.FormatFloat(float64(c), 'g', -1, 32)
		}
		return out
	case protocol.Object:
		out := map[string]any{}
		for name, inner := range x.All() {
			out[name] = Canonical(FieldNamed(field, x, name), inner)
		}
		return out
	case []any:
		out := make([]any, len(x))
		for i, item := range x {
			element := field.Element
			if element == nil {
				element = &protocol.Field{}
			}
			if field.Pinned() {
				element = &protocol.Field{Type: element.Type, Flags: protocol.FlagPinned}
			}
			out[i] = Canonical(element, item)
		}
		return out
	}
	return fmt.Sprintf("<%T>", v)
}

func keyType(f *protocol.Field) protocol.Type {
	if f.Element != nil {
		return f.Element.Type
	}
	return f.Type
}

// FieldNamed is the field of an object's value by name, among its base fields and every subtype's.
func FieldNamed(owner *protocol.Field, _ protocol.Object, name string) *protocol.Field {
	if owner == nil {
		return &protocol.Field{}
	}
	for i := range owner.Fields {
		if owner.Fields[i].Name == name {
			return &owner.Fields[i]
		}
	}
	for _, st := range owner.Subtypes {
		for i := range st.Fields {
			if st.Fields[i].Name == name {
				return &st.Fields[i]
			}
		}
	}
	return &protocol.Field{}
}

// SameJSON compares two JSON-able values as canonical JSON text, object keys sorted.
func SameJSON(tb testing.TB, got, want any) (string, string, bool) {
	tb.Helper()
	g, err := json.Marshal(got)
	if err != nil {
		tb.Fatal(err)
	}
	w, err := json.Marshal(want)
	if err != nil {
		tb.Fatal(err)
	}
	// Round-trip through UseNumber so both sides hold Numbers the same way.
	norm := func(b []byte) string {
		decoder := json.NewDecoder(bytes.NewReader(b))
		decoder.UseNumber()
		var v any
		if err := decoder.Decode(&v); err != nil {
			tb.Fatal(err)
		}
		out, _ := json.Marshal(v)
		return string(out)
	}
	gs, ws := norm(g), norm(w)
	return gs, ws, gs == ws
}
