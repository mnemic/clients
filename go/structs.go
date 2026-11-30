// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"fmt"
	"iter"
	"reflect"
	"strings"
	"sync"
	"time"

	"mnemic.io/go/internal/mql"
	"mnemic.io/go/protocol"
)

// Meta is the engine-managed Meta column a row of a stored collection carries (rows.md#meta), for a struct a row
// is scanned into.
type Meta struct {
	// ValidFrom and ValidTo bound a temporal collection's version; ValidFrom is nil on a collection that is not
	// temporal, and ValidTo for the current version.
	ValidFrom *time.Time `mnemic:"ValidFrom"`
	ValidTo   *time.Time `mnemic:"ValidTo"`
	Revision  int64      `mnemic:"Revision"`
	// CreatedBy is the version's attribution, nil when it has none.
	CreatedBy     []byte    `mnemic:"CreatedBy"`
	Sealed        bool      `mnemic:"Sealed"`
	CreatedAt     time.Time `mnemic:"CreatedAt"`
	SchemaVersion int32     `mnemic:"SchemaVersion"`
}

// RowScanner is a type that decodes itself from a whole row.
type RowScanner interface {
	ScanMnemicRow(row Row) error
}

// ValueScanner is a type that decodes itself from one value of a row.
type ValueScanner interface {
	ScanMnemicValue(value any) error
}

var (
	valueScannerType = reflect.TypeFor[ValueScanner]()
	objectType       = reflect.TypeFor[Object]()
	timeType         = reflect.TypeFor[time.Time]()
	decimalType      = reflect.TypeFor[Decimal]()
	dateOnlyType     = reflect.TypeFor[DateOnly]()
	timeOnlyType     = reflect.TypeFor[TimeOnly]()
	rowType          = reflect.TypeFor[Row]()
	variants         sync.Map // reflect.Type of an interface: func(Object) (any, error)
	rowVariants      sync.Map // reflect.Type of an interface: func(Row) (any, error)
)

// RegisterVariants makes decode the way an OBJECT value is scanned into the interface I, whose implementations are
// a polymorphic value's subtypes: decode reads the discriminator and scans the object into the subtype's type. Code
// generation registers one for each polymorphic field it writes.
func RegisterVariants[I any](decode func(Object) (I, error)) {
	t := reflect.TypeFor[I]()
	if t.Kind() != reflect.Interface {
		panic("mnemic: RegisterVariants takes an interface type, not " + t.String())
	}
	variants.Store(t, func(o Object) (any, error) { return decode(o) })
}

// RegisterRowVariants makes decode the way a row is scanned into the interface I, whose implementations are a
// polymorphic collection's subtypes. Code generation registers one for each polymorphic collection it writes.
func RegisterRowVariants[I any](decode func(Row) (I, error)) {
	t := reflect.TypeFor[I]()
	if t.Kind() != reflect.Interface {
		panic("mnemic: RegisterRowVariants takes an interface type, not " + t.String())
	}
	rowVariants.Store(t, func(r Row) (any, error) { return decode(r) })
}

// SameName reports whether two names are the same without regard to case, as MQL compares names and discriminator
// values (result-schema.md#names).
func SameName(a, b string) bool {
	return protocol.SameName(a, b)
}

// UnknownEnumValue is the error of an enum's value that no member names, which a generated enum type refuses.
func UnknownEnumValue(enum string, value any) error {
	return fmt.Errorf("mnemic: %v is no member's value of the enum %s", value, enum)
}

// Discriminator is the text of a polymorphic value's discriminator, which names its subtype as SameName compares it
// (conventions.md#decoding-rows-into-models): the field of exactly the name discriminator, or else the first field, in
// the value's order, whose name is discriminator's as MQL compares names. A value without such a field, or whose field
// holds NULL or anything but a STRING, is refused with an error naming owner. A generated decoder reads it before
// anything else of its value, so a polymorphic value is refused for its discriminator before any of its columns.
func Discriminator(o Object, owner, discriminator string) (string, error) {
	value, ok := o.Get(discriminator)
	if !ok {
		folded := protocol.FoldCase(discriminator)
		for i := range o.Len() {
			if protocol.FoldCase(o.Name(i)) == folded {
				value, ok = o.Value(i), true
				break
			}
		}
	}
	text, isText := value.(string)
	switch {
	case !ok:
		return "", fmt.Errorf("mnemic: %s has no discriminator %q", owner, discriminator)
	case value == nil:
		return "", fmt.Errorf("mnemic: the discriminator %q of %s is NULL, not a STRING", discriminator, owner)
	case !isText:
		return "", fmt.Errorf("mnemic: the discriminator %q of %s is %s, not a STRING", discriminator, owner, describeValue(value))
	}
	return text, nil
}

// UnknownSubtype is the error of a polymorphic value whose discriminator names no subtype a decoder knows.
func UnknownSubtype(owner, discriminator string) error {
	return fmt.Errorf("mnemic: %s has no subtype %q", owner, discriminator)
}

// structPlan is how a struct type receives a document's fields: each field's place and the column it takes, in the
// struct's order. No two of its columns are one name as MQL compares names, so a column finds at most one field.
type structPlan struct {
	fields []planField
	exact  map[string]int
	folded map[string]int
}

type planField struct {
	index  []int
	column string
	path   string
	// notNull refuses NULL in a field whose Go type could hold it, a slice, a map or an interface.
	notNull bool
}

// notNullOption ends a tag whose field refuses NULL: `mnemic:"Tags,notnull"`.
const notNullOption = ",notnull"

// tagColumn is the column a `mnemic` tag names and whether the field refuses NULL: a tag ending in ,notnull refuses it,
// and otherwise one comma at its end ends the name, so `mnemic:"-,"` names the column "-" as encoding/json's tags do,
// `mnemic:"x,notnull,"` the column "x,notnull" and `mnemic:"a,,"` the column "a,".
func tagColumn(tag string) (string, bool) {
	if column, notNull := strings.CutSuffix(tag, notNullOption); notNull {
		return column, true
	}
	column, _ := strings.CutSuffix(tag, ",")
	return column, false
}

var plans sync.Map // reflect.Type: *structPlan or error

// planOf reads a struct type's fields: exported ones, a field's column its `mnemic:"Name"` tag or else its name,
// `mnemic:"-"` skipped, `,notnull` at a tag's end refusing NULL and a comma there ending the name (tagColumn), and an
// embedded struct without a tag flattened into its owner. A struct whose two fields take columns of one name, exactly
// or as MQL compares names, an embedded struct's field and its owner's included, is refused before it decodes
// anything, and stays refused: so is one that holds such a struct, through a pointer, a slice or an array, since the
// plan of every struct a field decodes into as a document is made with its owner's.
func planOf(t reflect.Type) (*structPlan, error) {
	return planMaking(t, map[reflect.Type]bool{})
}

// planMaking is planOf while the plans of the types in making are being made, which a struct that holds itself
// reaches again.
func planMaking(t reflect.Type, making map[reflect.Type]bool) (*structPlan, error) {
	if cached, ok := plans.Load(t); ok {
		if err, isErr := cached.(error); isErr {
			return nil, err
		}
		return cached.(*structPlan), nil
	}
	making[t] = true
	plan := &structPlan{exact: map[string]int{}, folded: map[string]int{}}
	err := plan.add(t, t, nil, "", making)
	if err != nil {
		plans.Store(t, err)
		return nil, err
	}
	plans.Store(t, plan)
	return plan, nil
}

// documentType is the struct a field of type t decodes as a document of its own, past pointers, slices and arrays,
// and whether it has one: a value struct, a ValueScanner among them, decodes as one value.
func documentType(t reflect.Type) (reflect.Type, bool) {
	for t.Kind() == reflect.Pointer || t.Kind() == reflect.Slice || t.Kind() == reflect.Array {
		t = t.Elem()
	}
	return t, t.Kind() == reflect.Struct && !isValueStruct(t)
}

func (p *structPlan) add(root, t reflect.Type, prefix []int, owner string, making map[reflect.Type]bool) error {
	for i := range t.NumField() {
		f := t.Field(i)
		tag, tagged := f.Tag.Lookup("mnemic")
		if tag == "-" {
			continue
		}
		index := append(append([]int(nil), prefix...), i)
		if f.Anonymous && !tagged {
			ft := f.Type
			if ft.Kind() == reflect.Struct && !isValueStruct(ft) {
				if err := p.add(root, ft, index, owner+f.Name+".", making); err != nil {
					return err
				}
				continue
			}
		}
		if !f.IsExported() {
			continue
		}
		tag, notNull := tagColumn(tag)
		column := f.Name
		if tagged && tag != "" {
			column = tag
		}
		if _, dup := p.exact[column]; dup {
			return fmt.Errorf("mnemic: two fields of %s take the column %q", root, column)
		}
		folded := protocol.FoldCase(column)
		if other, dup := p.folded[folded]; dup {
			return fmt.Errorf("mnemic: the fields %s and %s of %s take the columns %q and %q, which are one name", p.fields[other].path, owner+f.Name, root,
				p.fields[other].column, column)
		}
		if document, ok := documentType(f.Type); ok && !making[document] {
			if _, err := planMaking(document, making); err != nil {
				return err
			}
		}
		p.exact[column] = len(p.fields)
		p.folded[folded] = len(p.fields)
		p.fields = append(p.fields, planField{index: index, column: column, path: owner + f.Name, notNull: notNull})
	}
	return nil
}

// lookup is the field a column takes: the field of exactly its name, or else the one of its name as MQL compares
// names, which the plan holds at most one of.
func (p *structPlan) lookup(column string) (int, bool) {
	if i, ok := p.exact[column]; ok {
		return i, true
	}
	i, ok := p.folded[protocol.FoldCase(column)]
	return i, ok
}

// isValueStruct reports whether a struct type is a value of one column, not a document of several: a value type of
// the client, or a type that decodes itself as a ValueScanner.
func isValueStruct(t reflect.Type) bool {
	switch t {
	case timeType, decimalType, dateOnlyType, timeOnlyType, objectType, rowType, reflect.TypeFor[PinnedReference]():
		return true
	}
	return reflect.PointerTo(t).Implements(valueScannerType)
}

// scanDocument copies named values into a struct, strictly, in the model decoder's order
// (conventions.md#decoding-rows-into-models): every name before any value, so a struct of another shape is refused at
// the first place it differs rather than half filled. Each column, in order, takes the field lookup finds, and is
// refused when no field takes it or an earlier column already took its field, which keeps the first; then the first
// field, in the struct's order, that no column fills is refused; and only then are the values copied, field by field
// in the struct's order, a nested OBJECT or an array's elements by these same steps before the next field.
func scanDocument(names []string, values []any, target reflect.Value) error {
	plan, err := planOf(target.Type())
	if err != nil {
		return err
	}
	columns := make([]int, len(plan.fields))
	for at := range columns {
		columns[at] = -1
	}
	for i, name := range names {
		at, ok := plan.lookup(name)
		if !ok {
			return fmt.Errorf("mnemic: the column %q has no field in %s", name, target.Type())
		}
		if earlier := columns[at]; earlier >= 0 {
			return fmt.Errorf("mnemic: the column %q lands in the field %s of %s, which the column %q took", name, plan.fields[at].path, target.Type(), names[earlier])
		}
		columns[at] = i
	}
	for at, i := range columns {
		if i < 0 {
			return fmt.Errorf("mnemic: the field %s of %s receives no column", plan.fields[at].path, target.Type())
		}
	}
	for at, i := range columns {
		field := plan.fields[at]
		if values[i] == nil && field.notNull {
			return fmt.Errorf("mnemic: the column %q is NULL, which the field %s of %s refuses", names[i], field.path, target.Type())
		}
		if err := assignValue(fieldByIndex(target, field.index), values[i]); err != nil {
			return fmt.Errorf("mnemic: column %q: %w", names[i], err)
		}
	}
	return nil
}

func fieldByIndex(v reflect.Value, index []int) reflect.Value {
	for _, i := range index {
		v = v.Field(i)
	}
	return v
}

// ScanStruct copies a row's columns into the struct dest points at, and a polymorphic collection's row's subtype
// fields after them: each column into the field whose `mnemic:"Name"` tag names it, or else whose name is the
// column's, compared exactly first and then as MQL compares names. It is strict, and refuses a row at the first place
// it differs, naming that one: a column, in the row's order, whose field an earlier column took or that no field
// takes; then the first field, in the struct's order, that no column fills; then a value, field by field in the
// struct's order, NULL in a field that cannot hold it or whose tag ends in ,notnull, or one the field cannot hold.
// A struct whose two fields take one name is refused before any row. A dest that implements RowScanner decodes
// itself, and a pointer to an interface that RegisterRowVariants registered decodes through its decoder.
func ScanStruct(row Row, dest any) error {
	if scanner, ok := dest.(RowScanner); ok {
		return scanner.ScanMnemicRow(row)
	}
	pointer := reflect.ValueOf(dest)
	if pointer.Kind() != reflect.Pointer || pointer.IsNil() {
		return fmt.Errorf("mnemic: ScanStruct takes a non-nil pointer, not %s", describeGoValue(dest))
	}
	target := pointer.Elem()
	if target.Kind() == reflect.Interface {
		decode, ok := rowVariants.Load(target.Type())
		if !ok {
			return fmt.Errorf("mnemic: no decoder is registered for the interface %s", target.Type())
		}
		v, err := decode.(func(Row) (any, error))(row)
		if err != nil {
			return err
		}
		target.Set(reflect.ValueOf(v))
		return nil
	}
	if target.Kind() != reflect.Struct || isValueStruct(target.Type()) {
		return fmt.Errorf("mnemic: ScanStruct takes a pointer to a struct, not %s", describeGoValue(dest))
	}
	names, values := row.Names(), row.Values()
	if ext, ok := row.Extension(); ok {
		names = append(names, ext.Names()...)
		values = append(values, ext.Values()...)
	}
	return scanDocument(names, values, target)
}

// ScanObject copies an OBJECT value's fields into the struct dest points at, as ScanStruct copies a row's.
func ScanObject(o Object, dest any) error {
	pointer := reflect.ValueOf(dest)
	if pointer.Kind() != reflect.Pointer || pointer.IsNil() || pointer.Elem().Kind() != reflect.Struct {
		return fmt.Errorf("mnemic: ScanObject takes a pointer to a struct, not %s", describeGoValue(dest))
	}
	return scanDocument(o.Names(), o.Values(), pointer.Elem())
}

// scanAs decodes a row into dest: through RowScanner or a registered interface, as a struct by ScanStruct, or as the
// one column of a row into any other type.
func scanAs(row Row, dest any) error {
	t := reflect.TypeOf(dest).Elem()
	if _, ok := dest.(RowScanner); ok || t.Kind() == reflect.Interface || (t.Kind() == reflect.Struct && !isValueStruct(t)) {
		return ScanStruct(row, dest)
	}
	return ScanRow(row, dest)
}

// Querier runs a statement and streams its rows: a *Conn, a *Pool, a *Lease or a *Tx.
type Querier interface {
	Query(ctx context.Context, mql string, args ...any) (*Rows, error)
}

// RowsAs yields each row decoded into a T, a struct by ScanStruct, an interface registered by RegisterRowVariants, or
// for a result of one column that column's value, and then the failure that ended the rows, if any. Leaving the loop
// early closes the rows.
func RowsAs[T any](rows *Rows) iter.Seq2[T, error] {
	return func(yield func(T, error) bool) {
		for row, err := range rows.All() {
			var v T
			if err == nil {
				err = scanAs(row, &v)
			}
			if !yield(v, err) || err != nil {
				return
			}
		}
	}
}

// CollectRows reads every row of rows into a []T, as RowsAs decodes them.
func CollectRows[T any](rows *Rows) ([]T, error) {
	var out []T
	for v, err := range RowsAs[T](rows) {
		if err != nil {
			return out, err
		}
		out = append(out, v)
	}
	return out, nil
}

// QueryAs runs a statement on q and reads every row into a []T, as RowsAs decodes them.
func QueryAs[T any](ctx context.Context, q Querier, mql string, args ...any) ([]T, error) {
	rows, err := q.Query(ctx, mql, args...)
	if err != nil {
		return nil, err
	}
	return CollectRows[T](rows)
}

// Collection describes a collection for typed rows, as code generation writes one per collection
// (conventions.md#code-generation). T is a row of it.
type Collection[T, F any] struct {
	// Name is the collection's name as MQL writes it, bracketed, such as [Shop].[Orders].
	Name string
	// PrimaryKey is the primary key's plain name, such as Id, which indexes the fields.
	PrimaryKey string
	Temporal   bool
	// Discriminator is a polymorphic collection's discriminator's plain name, such as _type, and empty for any other.
	Discriminator string
	// Fields holds the bracketed names of the collection's fields, as a statement writes them.
	Fields F
}

// From is the statement whose rows a T holds: FROM and the collection's name.
func (c Collection[T, F]) From() string {
	return "FROM " + c.Name
}

// Query runs FROM the collection followed by clauses, such as a WHERE and an ORDER BY whose values are parameters,
// and yields each row as a T. A SELECT among the clauses gives rows of another shape, which T refuses. The clauses
// are trimmed of the white space MQL skips, U+0020 and U+0009 to U+000D, and of no other (syntax.md#white-space).
func (c Collection[T, F]) Query(ctx context.Context, q Querier, clauses string, args ...any) iter.Seq2[T, error] {
	return func(yield func(T, error) bool) {
		text := c.From()
		if clauses = mql.TrimSpace(clauses); clauses != "" {
			text += " " + clauses
		}
		rows, err := q.Query(ctx, text, args...)
		if err != nil {
			var zero T
			yield(zero, err)
			return
		}
		for v, err := range RowsAs[T](rows) {
			if !yield(v, err) {
				return
			}
		}
	}
}
