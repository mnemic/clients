// SPDX-License-Identifier: Apache-2.0

//go:build integration

package mnemic_test

import (
	"reflect"
	"slices"
	"testing"

	mnemic "mnemic.io/go"
)

func build(t *testing.T, b *mnemic.Builder) (string, []any) {
	t.Helper()
	text, args, err := b.Build()
	if err != nil {
		t.Fatal(err)
	}
	return text, args
}

func execBuilt(t *testing.T, conn *mnemic.Conn, b *mnemic.Builder) {
	t.Helper()
	text, args := build(t, b)
	exec(t, conn, text, args...)
}

// TestNamesAndArraysOnline writes a collection whose names hold brackets and apostrophes through the builder, which
// the catalog spells as the builder writes them, places values inside array literals and array edits, copies a field
// whose name begins as a value does, and decodes the array of pinned arrays COLLECT_ARRAY gathers.
func TestNamesAndArraysOnline(t *testing.T) {
	conn := connect(t, configFor(t, serverURL, database(t, "go_names")))
	collection := []string{"Sales [EU]", "O'Brien]s"}
	exec(t, conn, "BEGIN MIGRATION 0")
	exec(t, conn, "CREATE COLLECTION [Shop].[Customers] (Temporal: TRUE) WITH SCHEMA ([Id] INT64 PRIMARY KEY)")
	execBuilt(t, conn, new(mnemic.Builder).Text("CREATE COLLECTION ").Name(collection...).
		Text(" WITH SCHEMA ([Id] INT32 PRIMARY KEY, ").Name("it's").Text(" STRING, ").Name("1st").Text(" STRING, [Copy] STRING, [Tags] ARRAY STRING, [Pins] ARRAY INT64 PINNED REFERENCES [Shop].[Customers])"))
	exec(t, conn, "COMMIT MIGRATION")

	written, _ := build(t, new(mnemic.Builder).Name(collection...))
	if written != "[Sales [EU]]].[O'Brien]]s]" {
		t.Fatalf("the collection's name written as %s", written)
	}
	catalog, err := conn.Query(ctxFor(t), "FROM [Mnemic].[Collections] WHERE [Name] = @name SELECT [Name]", mnemic.Named("name", written))
	if err != nil {
		t.Fatal(err)
	}
	spelled, err := mnemic.CollectRows[string](catalog)
	if err != nil || !slices.Equal(spelled, []string{written}) {
		t.Fatalf("the catalog spells the collection %q (%v)", spelled, err)
	}

	exec(t, conn, "INSERT INTO [Shop].[Customers] ([Id]: 7)")
	execBuilt(t, conn, new(mnemic.Builder).Text("INSERT INTO ").Name(collection...).Text(" ([Id]: 1, ").Name("it's").Text(": ").Value("o'clock").
		Text(", ").Name("1st").Text(": ").Value("first").Text(", [Tags]: [").Value("b").Text(", ").Value("c").Text("], [Pins]: [PIN(7, 1), PIN(7, 1)])"))
	execBuilt(t, conn, new(mnemic.Builder).Text("UPDATE ").Name(collection...).Text(" SET ([Copy]: ").Name("1st").
		Text(", ALTER [Tags] (APPEND [").Value("d").Text("], INSERT [").Value("a").Text("] AT 0, REPLACE [").Value("B").Text("] AT 1)) WHERE [Id] = ").Value(1))

	text, args := build(t, new(mnemic.Builder).Text("FROM ").Name(collection...).Text(" [t] WHERE [t].").Name("it's").Text(" = ").Value("o'clock").
		Text(" SELECT [t].").Name("it's").Text(" AS [Quote], [t].[Copy] AS [Copy], [t].[Tags] AS [Tags]"))
	rows, err := conn.Query(ctxFor(t), text, args...)
	if err != nil {
		t.Fatal(err)
	}
	type item struct {
		Quote, Copy string
		Tags        []string
	}
	items, err := mnemic.CollectRows[item](rows)
	if err != nil {
		t.Fatal(err)
	}
	if want := []item{{"o'clock", "first", []string{"a", "B", "c", "d"}}}; !reflect.DeepEqual(items, want) {
		t.Fatalf("read back %+v, want %+v", items, want)
	}

	// COLLECT_ARRAY over a pinned array is an array of arrays of pins, its inner ARRAY carrying the pinned flag.
	text, _ = build(t, new(mnemic.Builder).Text("FROM ").Name(collection...).Text(" SELECT COLLECT_ARRAY([Pins]) AS [Lists]"))
	rows, err = conn.Query(ctxFor(t), text)
	if err != nil {
		t.Fatal(err)
	}
	lists, err := mnemic.CollectRows[[][]mnemic.PinnedReference](rows)
	if err != nil {
		t.Fatal(err)
	}
	pin := mnemic.PinnedReference{Key: int64(7), Revision: 1}
	if want := [][][]mnemic.PinnedReference{{{pin, pin}}}; !reflect.DeepEqual(lists, want) {
		t.Fatalf("the collected pins %+v", lists)
	}
}
