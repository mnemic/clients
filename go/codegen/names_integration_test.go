// SPDX-License-Identifier: Apache-2.0

//go:build integration

package codegen_test

import (
	"go/ast"
	"go/parser"
	"go/token"
	"reflect"
	"strconv"
	"testing"

	mnemic "mnemic.io/go"
	"mnemic.io/go/codegen"
)

// TestOddNamesOnline generates a live collection whose names hold brackets, an apostrophe and the marks of a struct
// tag, then reads its rows through what the file declares: the descriptor's name, as the catalog spells it, runs as
// MQL, and the row struct's fields, built at run time with the file's types and tags, take every column.
func TestOddNamesOnline(t *testing.T) {
	name := database(t, serverURL, "", "go_codegen_odd",
		"BEGIN MIGRATION 0",
		"CREATE COLLECTION [Odd [Names]]].[O'Brien]]s] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [it's] STRING, [-] INT32, [x,notnull] INT32 NOT NULL, [trailing,] STRING NOT NULL, [1st] STRING)",
		"COMMIT MIGRATION",
		"INSERT INTO [Odd [Names]]].[O'Brien]]s] ([Id]: 1, [it's]: 'a', [-]: 2, [x,notnull]: 3, [trailing,]: 'b', [1st]: 'c')")
	conn := connect(t, serverURL, name, "")
	catalog, err := codegen.ReadCatalog(ctxFor(t), conn)
	if err != nil {
		t.Fatal(err)
	}
	generated, err := codegen.Generate(catalog, codegen.Options{Namespaces: []string{"Odd [Names]"}})
	if err != nil {
		t.Fatal(err)
	}
	file, err := parser.ParseFile(token.NewFileSet(), "catalog.go", generated, 0)
	if err != nil {
		t.Fatal(err)
	}
	types := map[string]reflect.Type{"int32": reflect.TypeFor[int32](), "*int32": reflect.TypeFor[*int32](), "string": reflect.TypeFor[string](),
		"*string": reflect.TypeFor[*string](), "mnemic.Meta": reflect.TypeFor[mnemic.Meta]()}
	var fields []reflect.StructField
	var collection string
	ast.Inspect(file, func(n ast.Node) bool {
		switch n := n.(type) {
		case *ast.TypeSpec:
			if s, ok := n.Type.(*ast.StructType); ok && n.Name.Name == "OddNamesOBrienS" {
				for _, f := range s.Fields.List {
					typ := types[typeText(f.Type)]
					tag, _ := strconv.Unquote(f.Tag.Value)
					fields = append(fields, reflect.StructField{Name: f.Names[0].Name, Type: typ, Tag: reflect.StructTag(tag)})
				}
			}
		case *ast.KeyValueExpr:
			if key, ok := n.Key.(*ast.Ident); ok && key.Name == "Name" {
				collection, _ = strconv.Unquote(n.Value.(*ast.BasicLit).Value)
			}
		}
		return true
	})
	if collection != "[Odd [Names]]].[O'Brien]]s]" || len(fields) != 7 {
		t.Fatalf("the descriptor names %q and the row struct has %d fields:\n%s", collection, len(fields), generated)
	}
	for _, f := range fields {
		if f.Type == nil {
			t.Fatalf("the field %s has a type this test does not know:\n%s", f.Name, generated)
		}
	}
	rows, err := conn.Query(ctxFor(t), "FROM "+collection)
	if err != nil {
		t.Fatal(err)
	}
	seen := 0
	for row, err := range rows.All() {
		if err != nil {
			t.Fatal(err)
		}
		seen++
		v := reflect.New(reflect.StructOf(fields))
		if err := mnemic.ScanStruct(row, v.Interface()); err != nil {
			t.Fatal(err)
		}
		s := v.Elem()
		if s.Field(0).Int() != 1 || s.Field(1).Elem().String() != "a" || s.Field(2).Elem().Int() != 2 || s.Field(3).Int() != 3 || s.Field(4).String() != "b" || s.Field(5).Elem().String() != "c" {
			t.Fatalf("the row %+v", s.Interface())
		}
	}
	if seen != 1 {
		t.Fatalf("%d rows", seen)
	}
}

// typeText is a field type of the generated file as it is written.
func typeText(e ast.Expr) string {
	switch e := e.(type) {
	case *ast.Ident:
		return e.Name
	case *ast.StarExpr:
		return "*" + typeText(e.X)
	case *ast.SelectorExpr:
		return typeText(e.X) + "." + e.Sel.Name
	}
	return ""
}
