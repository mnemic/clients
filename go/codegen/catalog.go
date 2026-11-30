// SPDX-License-Identifier: Apache-2.0

// Package codegen writes Go types of a Mnemic database's collections from its catalog, which it reads only through
// MQL from [Mnemic].[Collections], [Mnemic].[Enums] and [Mnemic].[Types] (system-collections.md): a struct per row
// shape with the client's exact types, enums as defined types with their members, polymorphic values as an interface
// and a struct per subtype, and a descriptor per collection. The command mnemic-codegen runs it.
package codegen

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"sort"
	"strings"

	mnemic "mnemic.io/go"
)

// Catalog is what generation reads, in a JSON form whose names are the system collections' own columns, so a saved
// catalog generates what the server it came from does. It holds no identity or counter that differs between two
// databases of the same schema.
type Catalog struct {
	ServerVersion string       `json:"serverVersion"`
	Database      string       `json:"database"`
	SchemaLevel   int32        `json:"schemaLevel"`
	Collections   []Collection `json:"collections"`
	Enums         []Enum       `json:"enums"`
	Types         []NamedType  `json:"types"`
}

// Collection is a row of [Mnemic].[Collections].
type Collection struct {
	Name          string
	PrimaryKey    string
	IsTemporal    bool
	Discriminator *string
	SubTypes      []string
	Fields        []Field
}

// Field is an entry of a Fields list.
type Field struct {
	FieldPath              string
	SubType                *string
	FieldName              string
	FieldType              string
	IsNullable             bool
	IsPrimaryKey           bool
	EnumName               *string
	TypeName               *string
	ArrayElementType       *string
	ArrayDimensions        *int64
	VectorDimensions       *int64
	IsPolymorphic          bool
	DiscriminatorFieldName *string
	SubTypes               []string
	ReferencedCollection   *string
	IsPinned               bool
	IsComputed             bool
	IsStoredComputed       bool
	DefaultValue           *string
}

// Enum is a row of [Mnemic].[Enums].
type Enum struct {
	Name           string
	UnderlyingType string
	Values         []EnumValue
}

// EnumValue is one member: its canonical value text and its label.
type EnumValue struct {
	Value       string
	Description string
}

// NamedType is a row of [Mnemic].[Types].
type NamedType struct {
	Name   string
	Fields []Field
}

// Error is a catalog generation cannot read or generate from, or a selection that names nothing in it.
type Error struct {
	Message string
}

func (e *Error) Error() string {
	return "mnemic-codegen: " + e.Message
}

func errorf(format string, args ...any) error {
	return &Error{Message: fmt.Sprintf(format, args...)}
}

// The statements that read the catalog.
const (
	collectionsQuery = "FROM [Mnemic].[Collections] ORDER BY [Name] SELECT [Name], [PrimaryKey], [IsTemporal], [Discriminator], [SubTypes], [Fields]"
	enumsQuery       = "FROM [Mnemic].[Enums] ORDER BY [Name] SELECT [Name], [UnderlyingType], [Values]"
	typesQuery       = "FROM [Mnemic].[Types] ORDER BY [Name] SELECT [Name], [Fields]"
	attempts         = 3
)

// ReadCatalog reads the catalog of the database a connection is bound to. The three system collections are read one
// after another; a migration that lands meanwhile moves the schema level, and the catalog is read again, up to three
// times.
func ReadCatalog(ctx context.Context, conn *mnemic.Conn) (*Catalog, error) {
	return readCatalog(ctx, conn)
}

// catalogSource is what reading a catalog needs of a connection.
type catalogSource interface {
	Query(ctx context.Context, mql string, args ...any) (*mnemic.Rows, error)
	SchemaLevel() int32
	ServerVersion() string
	Config() mnemic.Config
}

func readCatalog(ctx context.Context, conn catalogSource) (*Catalog, error) {
	for range attempts {
		level := conn.SchemaLevel()
		catalog := &Catalog{ServerVersion: conn.ServerVersion(), Database: conn.Config().Database, SchemaLevel: level}
		if err := readRows(ctx, conn, collectionsQuery, func(o mnemic.Row) error {
			c := Collection{Name: text(o.Object, "Name"), PrimaryKey: text(o.Object, "PrimaryKey"), IsTemporal: boolean(o.Object, "IsTemporal"),
				Discriminator: optional(o.Object, "Discriminator"), SubTypes: texts(o.Object, "SubTypes")}
			fields, err := fieldsOf(o.Object)
			c.Fields = fields
			catalog.Collections = append(catalog.Collections, c)
			return err
		}); err != nil {
			return nil, err
		}
		if err := readRows(ctx, conn, enumsQuery, func(o mnemic.Row) error {
			e := Enum{Name: text(o.Object, "Name"), UnderlyingType: text(o.Object, "UnderlyingType"), Values: []EnumValue{}}
			values, _ := o.Get("Values")
			items, _ := values.([]any)
			for _, item := range items {
				value, _ := item.(mnemic.Object)
				e.Values = append(e.Values, EnumValue{Value: text(value, "Value"), Description: text(value, "Description")})
			}
			catalog.Enums = append(catalog.Enums, e)
			return nil
		}); err != nil {
			return nil, err
		}
		if err := readRows(ctx, conn, typesQuery, func(o mnemic.Row) error {
			fields, err := fieldsOf(o.Object)
			catalog.Types = append(catalog.Types, NamedType{Name: text(o.Object, "Name"), Fields: fields})
			return err
		}); err != nil {
			return nil, err
		}
		if conn.SchemaLevel() == level {
			catalog.sort()
			return catalog, nil
		}
	}
	return nil, errorf("the catalog kept changing while it was read: run the generator again once migrations end")
}

func readRows(ctx context.Context, conn catalogSource, query string, each func(mnemic.Row) error) error {
	rows, err := conn.Query(ctx, query)
	if err != nil {
		return err
	}
	for row, err := range rows.All() {
		if err != nil {
			return err
		}
		if err := each(row); err != nil {
			return err
		}
	}
	return nil
}

func value(o mnemic.Object, key string) any {
	v, _ := o.Get(key)
	return v
}

func text(o mnemic.Object, key string) string {
	s, _ := value(o, key).(string)
	return s
}

func optional(o mnemic.Object, key string) *string {
	if s, ok := value(o, key).(string); ok {
		return &s
	}
	return nil
}

func boolean(o mnemic.Object, key string) bool {
	b, _ := value(o, key).(bool)
	return b
}

func texts(o mnemic.Object, key string) []string {
	out := []string{}
	items, _ := value(o, key).([]any)
	for _, item := range items {
		if s, ok := item.(string); ok {
			out = append(out, s)
		}
	}
	return out
}

func integer(o mnemic.Object, key string) *int64 {
	var n int64
	switch v := value(o, key).(type) {
	case int8:
		n = int64(v)
	case int16:
		n = int64(v)
	case int32:
		n = int64(v)
	case int64:
		n = v
	default:
		return nil
	}
	return &n
}

func fieldsOf(o mnemic.Object) ([]Field, error) {
	out := []Field{}
	items, _ := value(o, "Fields").([]any)
	for _, item := range items {
		entry, ok := item.(mnemic.Object)
		if !ok {
			return nil, errorf("a Fields entry of %s is no object", text(o, "Name"))
		}
		out = append(out, Field{
			FieldPath: text(entry, "FieldPath"), SubType: optional(entry, "SubType"), FieldName: text(entry, "FieldName"),
			FieldType: text(entry, "FieldType"), IsNullable: boolean(entry, "IsNullable"), IsPrimaryKey: boolean(entry, "IsPrimaryKey"),
			EnumName: optional(entry, "EnumName"), TypeName: optional(entry, "TypeName"), ArrayElementType: optional(entry, "ArrayElementType"),
			ArrayDimensions: integer(entry, "ArrayDimensions"), VectorDimensions: integer(entry, "VectorDimensions"),
			IsPolymorphic: boolean(entry, "IsPolymorphic"), DiscriminatorFieldName: optional(entry, "DiscriminatorFieldName"),
			SubTypes: texts(entry, "SubTypes"), ReferencedCollection: optional(entry, "ReferencedCollection"), IsPinned: boolean(entry, "IsPinned"),
			IsComputed: boolean(entry, "IsComputed"), IsStoredComputed: boolean(entry, "IsStoredComputed"), DefaultValue: optional(entry, "DefaultValue"),
		})
	}
	return out, nil
}

func (c *Catalog) sort() {
	sort.SliceStable(c.Collections, func(i, j int) bool { return c.Collections[i].Name < c.Collections[j].Name })
	sort.SliceStable(c.Enums, func(i, j int) bool { return c.Enums[i].Name < c.Enums[j].Name })
	sort.SliceStable(c.Types, func(i, j int) bool { return c.Types[i].Name < c.Types[j].Name })
}

// LoadCatalog reads a catalog saved in its JSON form.
func LoadCatalog(data []byte) (*Catalog, error) {
	decoder := json.NewDecoder(bytes.NewReader(data))
	decoder.DisallowUnknownFields()
	var c Catalog
	if err := decoder.Decode(&c); err != nil {
		return nil, errorf("the catalog's JSON: %v", err)
	}
	c.sort()
	return &c, nil
}

// JSON is the catalog in its saved form, two spaces indented and ending in a newline.
func (c *Catalog) JSON() []byte {
	var b bytes.Buffer
	encoder := json.NewEncoder(&b)
	encoder.SetIndent("", "  ")
	encoder.SetEscapeHTML(false)
	_ = encoder.Encode(c)
	return b.Bytes()
}

// node is one field of a collection or a named type, with the fields beneath it.
type node struct {
	Field
	children   []*node
	extensions map[string][]*node
	order      []string
}

// innermost is the field's type, or an array's innermost elements'.
func (n *node) innermost() (string, error) {
	if n.FieldType == "ARRAY" {
		if n.ArrayElementType == nil {
			return "", errorf("the catalog gives the array %s no element type", n.FieldPath)
		}
		return *n.ArrayElementType, nil
	}
	return n.FieldType, nil
}

func (n *node) dimensions() int {
	if n.FieldType != "ARRAY" {
		return 0
	}
	if n.ArrayDimensions == nil || *n.ArrayDimensions < 1 {
		return 1
	}
	return int(*n.ArrayDimensions)
}

// fieldTree reads a flat Fields list into its top-level fields and the fields each collection-level subtype adds.
// Each entry follows its parent: Address.City is a field of Address, Lines[].Sku of Lines's object elements and
// Groups[][].Name of Groups's, and an entry with a SubType belongs to that subtype.
func fieldTree(fields []Field, owner string) (top []*node, extensions map[string][]*node, order []string, err error) {
	extensions = map[string][]*node{}
	byPath := map[string]*node{}
	for _, f := range fields {
		n := &node{Field: f, extensions: map[string][]*node{}}
		var children *[]*node
		var ext map[string][]*node
		var extOrder *[]string
		if f.FieldPath == f.FieldName {
			children, ext, extOrder = &top, extensions, &order
		} else {
			suffix := "." + f.FieldName
			if !strings.HasSuffix(f.FieldPath, suffix) {
				return nil, nil, nil, errorf("%s: the field path %q does not end with its name %q", owner, f.FieldPath, f.FieldName)
			}
			prefix := strings.TrimSuffix(f.FieldPath, suffix)
			for strings.HasSuffix(prefix, "[]") {
				prefix = strings.TrimSuffix(prefix, "[]")
			}
			parent := byPath[prefix]
			if parent == nil {
				return nil, nil, nil, errorf("%s: the field %q follows no field %q", owner, f.FieldPath, prefix)
			}
			children, ext, extOrder = &parent.children, parent.extensions, &parent.order
		}
		if f.SubType == nil {
			*children = append(*children, n)
		} else {
			if _, seen := ext[*f.SubType]; !seen {
				*extOrder = append(*extOrder, *f.SubType)
			}
			ext[*f.SubType] = append(ext[*f.SubType], n)
		}
		byPath[f.FieldPath] = n
	}
	return top, extensions, order, nil
}
