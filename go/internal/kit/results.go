// SPDX-License-Identifier: Apache-2.0

package kit

import (
	"fmt"
	"testing"

	"mnemic.io/go/protocol"
)

// ResultCase is one case of results.json.
type ResultCase struct {
	Name       string           `json:"name"`
	MQL        string           `json:"mql"`
	Parameters []map[string]any `json:"parameters"`
	Options    map[string]any   `json:"options"`
	Schema     string           `json:"schema"`
	Rows       []string         `json:"rows"`
	End        map[string]any   `json:"end"`
	Varies     []string         `json:"varies"`
	Expected   struct {
		Schema     map[string]any   `json:"schema"`
		Rows       []map[string]any `json:"rows"`
		Extensions []any            `json:"extensions"`
	} `json:"expected"`
}

// ResultsKit is results.json.
type ResultsKit struct {
	Setup     []string     `json:"setup"`
	Cases     []ResultCase `json:"cases"`
	Malformed []struct {
		Name   string   `json:"name"`
		Schema string   `json:"schema"`
		Rows   []string `json:"rows"`
	} `json:"malformed"`
}

// CaseRows reads results.json and decodes the rows of the case it names, failing tb when no case has that name or a
// row does not decode. A test picks a case by its name, never by its place in the file, which a new case moves.
func CaseRows(tb testing.TB, name string) []protocol.Row {
	tb.Helper()
	var results ResultsKit
	Read(tb, "results.json", &results)
	for i := range results.Cases {
		c := &results.Cases[i]
		if c.Name != name {
			continue
		}
		schema, err := protocol.DecodeResultSchema(FromHex(tb, c.Schema))
		if err != nil {
			tb.Fatalf("the schema of %q: %v", name, err)
		}
		decoder := protocol.NewRowDecoder(schema)
		rows := make([]protocol.Row, 0, len(c.Rows))
		for j, hexRow := range c.Rows {
			row, err := decoder.Decode(FromHex(tb, hexRow))
			if err != nil {
				tb.Fatalf("row %d of %q: %v", j, name, err)
			}
			rows = append(rows, row)
		}
		return rows
	}
	tb.Fatalf("results.json has no case %q", name)
	return nil
}

// fieldJSON is a field in the form expected.schema writes it: its name, type and nullability, and only what
// applies to it besides.
func fieldJSON(f *protocol.Field) map[string]any {
	out := map[string]any{"name": f.Name, "type": f.Type.String(), "nullable": f.Nullable()}
	if f.PrimaryKey() {
		out["primaryKey"] = true
	}
	if f.Type == protocol.TypeVector {
		out["dimensions"] = f.Dimensions
	}
	if f.Type == protocol.TypeObject {
		out["fields"] = fieldsJSON(f.Fields)
	}
	if f.Element != nil {
		out["element"] = fieldJSON(f.Element)
	}
	if f.Pinned() {
		out["pinned"] = true
	}
	if f.Reference != nil {
		if f.Reference.TargetID == 0 {
			out["targetName"] = f.Reference.PendingTarget
		} else {
			out["targetId"] = f.Reference.TargetID
		}
	}
	if f.Flags&protocol.FlagEnum != 0 {
		out["enumId"] = f.EnumID.String()
	}
	if f.Flags&protocol.FlagNamedType != 0 {
		out["typeId"] = f.TypeID.String()
	}
	if f.Computed != nil {
		out["computed"] = map[bool]string{false: "virtual", true: "stored"}[f.Computed.Stored]
	}
	if f.Flags&protocol.FlagDiscriminator != 0 {
		out["discriminator"] = f.Discriminator
		out["subtypes"] = subtypesJSON(f.Subtypes)
	}
	return out
}

func fieldsJSON(fields []protocol.Field) []any {
	out := make([]any, len(fields))
	for i := range fields {
		out[i] = fieldJSON(&fields[i])
	}
	return out
}

func subtypesJSON(subtypes []protocol.Subtype) []any {
	out := make([]any, len(subtypes))
	for i, st := range subtypes {
		out[i] = map[string]any{"value": st.Value, "fields": fieldsJSON(st.Fields)}
	}
	return out
}

// SchemaJSON is a decoded schema in expected.schema's form.
func SchemaJSON(s *protocol.ResultSchema) map[string]any {
	out := map[string]any{"version": s.Version, "fields": fieldsJSON(s.Fields)}
	if s.Polymorphic != nil {
		out["discriminator"] = s.Polymorphic.Discriminator
		out["subtypes"] = subtypesJSON(s.Polymorphic.Subtypes)
	}
	if s.ReadSources != nil {
		out["readSources"] = readSourcesJSON(s.ReadSources)
	}
	return out
}

// readSourcesJSON is a schema's read sources in expected.schema.readSources' form: its reads, each with its mode, its
// collection and the instants its mode has, and its entries, each with its path, its kind and its reads.
func readSourcesJSON(rs *protocol.ReadSources) map[string]any {
	modes := [...]string{"Current", "AsOf", "Range", "LastPer", "PerRow", "Unknown"}
	path := func(p []uint16) any {
		if len(p) == 0 {
			return nil
		}
		out := make([]any, len(p))
		for i, ordinal := range p {
			out[i] = int64(ordinal)
		}
		return out
	}
	instant := func(ticks int64) any {
		t, err := protocol.TimeFromTicks(ticks, 0)
		if err != nil {
			return ticks
		}
		return protocol.FormatDateTime(t)
	}
	reads := make([]any, len(rs.Reads))
	for i, r := range rs.Reads {
		read := map[string]any{"mode": modes[r.Mode], "collectionId": int64(r.CollectionID), "validFrom": path(r.ValidFrom), "validTo": path(r.ValidTo)}
		switch r.Mode {
		case protocol.ReadAsOf:
			read["at"] = instant(r.At)
		case protocol.ReadRange, protocol.ReadLastPer:
			read["from"], read["to"] = instant(r.From), instant(r.To)
		}
		reads[i] = read
	}
	entries := make([]any, len(rs.Entries))
	for i, e := range rs.Entries {
		kind := "Row"
		if e.Computed {
			kind = "Computed"
		}
		indices := make([]any, len(e.Reads))
		for j, index := range e.Reads {
			indices[j] = int64(index)
		}
		entries[i] = map[string]any{"path": path(e.Path), "kind": kind, "reads": indices}
	}
	return map[string]any{"reads": reads, "entries": entries}
}

// CompareValue compares a decoded value with its canonical form, field by field and element by element, returning
// where and how they differ.
func CompareValue(tb testing.TB, path string, f *protocol.Field, got, want any) string {
	tb.Helper()
	if want == nil || got == nil {
		if want == nil && got == nil {
			return ""
		}
		return fmt.Sprintf("%s: got %v, want %v", path, got, want)
	}
	if f.Pinned() && f.Type != protocol.TypeArray {
		pin, ok := got.(protocol.PinnedReference)
		w, _ := want.(map[string]any)
		if !ok || w == nil {
			return fmt.Sprintf("%s: got %v, want the pin %v", path, got, want)
		}
		if msg := CompareValue(tb, path+".Id", &protocol.Field{Type: f.Type}, pin.Key, w["Id"]); msg != "" {
			return msg
		}
		if fmt.Sprint(pin.Revision) != fmt.Sprint(w["Revision"]) {
			return fmt.Sprintf("%s: revision %d, want %v", path, pin.Revision, w["Revision"])
		}
		return ""
	}
	switch f.Type {
	case protocol.TypeObject:
		object, ok := got.(protocol.Object)
		w, _ := want.(map[string]any)
		if !ok || w == nil {
			return fmt.Sprintf("%s: got %v, want an object %v", path, got, want)
		}
		if object.Len() != len(w) {
			return fmt.Sprintf("%s: %d fields %v, want %d %v", path, object.Len(), object.Names(), len(w), w)
		}
		for name, value := range object.All() {
			expected, present := w[name]
			if !present {
				return fmt.Sprintf("%s: the field %s is not expected", path, name)
			}
			if msg := CompareValue(tb, path+"."+name, FieldNamed(f, object, name), value, expected); msg != "" {
				return msg
			}
		}
		return ""
	case protocol.TypeArray:
		// An ARRAY that is not NULL is a slice even when it is empty, and none of its elements is NULL (rows.md#arrays).
		items, ok := got.([]any)
		w, _ := want.([]any)
		if !ok || items == nil || len(items) != len(w) {
			return fmt.Sprintf("%s: got %#v, want %v", path, got, want)
		}
		element := f.Element
		if f.Pinned() {
			element = &protocol.Field{Name: element.Name, Type: element.Type, Flags: protocol.FlagPinned}
		}
		for i := range items {
			if items[i] == nil || w[i] == nil {
				return fmt.Sprintf("%s[%d]: got %v, want %v, and no array element is NULL", path, i, items[i], w[i])
			}
			if msg := CompareValue(tb, fmt.Sprintf("%s[%d]", path, i), element, items[i], w[i]); msg != "" {
				return msg
			}
		}
		return ""
	}
	if msg := SameValue(tb, f.Type, got, want); msg != "" {
		return path + ": " + msg
	}
	return ""
}

// CompareRow compares a decoded row with its canonical form, column by column, and its extension with the
// expected extension, nil for a row that has none.
func CompareRow(tb testing.TB, schema *protocol.ResultSchema, row protocol.Row, want map[string]any, extension any, hasExtension bool) string {
	tb.Helper()
	if row.Len() != len(want) {
		return fmt.Sprintf("%d columns %v, want %d", row.Len(), row.Names(), len(want))
	}
	for i := range schema.Fields {
		f := &schema.Fields[i]
		expected, present := want[f.Name]
		if !present {
			return fmt.Sprintf("the column %s is not expected", f.Name)
		}
		if msg := CompareValue(tb, f.Name, f, row.Value(i), expected); msg != "" {
			return msg
		}
	}
	if !hasExtension {
		return ""
	}
	ext, has := row.Extension()
	if extension == nil {
		if has {
			return fmt.Sprintf("an extension %v, want none", ext)
		}
		return ""
	}
	w := extension.(map[string]any)
	if !has || ext.Len() != len(w) {
		return fmt.Sprintf("the extension %v, want %v", ext, w)
	}
	subtypeFields := map[string]*protocol.Field{}
	for _, st := range schema.Polymorphic.Subtypes {
		for i := range st.Fields {
			subtypeFields[st.Fields[i].Name] = &st.Fields[i]
		}
	}
	for name, value := range ext.All() {
		f := subtypeFields[name]
		if f == nil {
			return fmt.Sprintf("the extension field %s is in no subtype", name)
		}
		if msg := CompareValue(tb, "extension."+name, f, value, w[name]); msg != "" {
			return msg
		}
	}
	return ""
}
