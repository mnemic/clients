// SPDX-License-Identifier: Apache-2.0

//go:build integration

package codegen_test

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/tls"
	"encoding/hex"
	"encoding/pem"
	"fmt"
	"iter"
	"net"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/codegen"
	"mnemic.io/go/codegen/internal/golden"
	"mnemic.io/go/internal/kit"
)

// The online tests run against the servers the environment names (go/AGENTS.md) and fail, never skip, when a
// variable is missing.
var (
	serverURL      string
	tlsURL         string
	tlsFingerprint string
)

func TestMain(m *testing.M) {
	var missing []string
	read := func(name string) string {
		value := strings.TrimSpace(os.Getenv(name))
		if value == "" {
			missing = append(missing, name)
		}
		return value
	}
	serverURL, tlsURL, tlsFingerprint = read("MNEMIC_TEST_URL"), read("MNEMIC_TEST_TLS_URL"), read("MNEMIC_TEST_TLS_FINGERPRINT")
	if len(missing) > 0 {
		fmt.Fprintf(os.Stderr, "FAIL: %s not set: the integration tests need a running Mnemic server (see go/AGENTS.md).\n", strings.Join(missing, ", "))
		os.Exit(1)
	}
	os.Exit(m.Run())
}

// goldenSetup is the statements that build the golden catalog on a fresh database: the conformance kit's setup,
// then a migration at the next level with enums, named types, subtypes and odd names. Every client's generator is
// tested on this same catalog.
func goldenSetup(t *testing.T) []string {
	var results kit.ResultsKit
	kit.Read(t, "results.json", &results)
	next := 0
	for _, statement := range results.Setup {
		if level, ok := strings.CutPrefix(statement, "BEGIN MIGRATION "); ok {
			n, err := strconv.Atoi(strings.TrimSpace(level))
			if err != nil {
				t.Fatal(err)
			}
			next = max(next, n+1)
		}
	}
	return append(slices.Clone(results.Setup),
		"BEGIN MIGRATION "+strconv.Itoa(next),
		"CREATE ENUM [Billing].[Status] (INT32) VALUES (1 = 'Pending', 2 = 'Paid', 3 = 'It''s refunded')",
		"CREATE ENUM [Big] (INT64) VALUES (9007199254740993 = 'Huge', -1 = 'Minus')",
		"CREATE ENUM [Billing].[Kind] (GUID) VALUES ('550e8400-e29b-41d4-a716-446655440000' = 'Card', '6ba7b810-9dad-11d1-80b4-00c04fd430c8' = 'Invoice')",
		"CREATE TYPE [Billing].[Money] AS ([Amount] DECIMAL NOT NULL, [Currency] STRING NOT NULL) WITH CHECK ([Amount] >= 0)",
		"CREATE TYPE [Billing].[Priced] EXTENDS [Billing].[Money] AS ([Sku] STRING, [Kind] [Billing].[Kind])",
		strings.Join([]string{
			"CREATE COLLECTION [Billing].[Invoices] WITH SCHEMA (",
			"[Id] GUID PRIMARY KEY, [Status] [Billing].[Status] NOT NULL, [Statuses] ARRAY [Billing].[Status],",
			"[Big] [Big], [Total] [Billing].[Money] NOT NULL, [Lines] ARRAY [Billing].[Priced],",
			"[Grid] ARRAY ARRAY OBJECT ([X] INT32 NOT NULL),",
			"[Part] OBJECT ([Power] INT32) WITH SUBTYPE [solar] ([Efficiency] DECIMAL)",
			"WITH SUBTYPE [wind] ([Blades] INT32),",
			"[Parts] ARRAY OBJECT ([Power] INT32) WITH SUBTYPE [battery] ([Capacity] INT32 NOT NULL),",
			"[Doubled] INT64 AS ([Big] * 2), [Note] STRING DEFAULT 'none', [Pins] ARRAY INT64 PINNED REFERENCES [Kit].[Customers],",
			"[Customer] INT64 REFERENCES [Kit].[Customers], [Embedding] VECTOR(4), [Day] DATEONLY, [At] TIMEONLY,",
			"[Flag] BOOL NOT NULL DEFAULT FALSE)",
		}, " "),
		"CREATE COLLECTION [Billing].[Payments] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Amount] [Billing].[Money] NOT NULL) WITH SUBTYPE [card] ([Last4] STRING NOT NULL) WITH SUBTYPE [invoice] ([DueDays] INT32 NOT NULL, [Kind] [Billing].[Kind])",
		"CREATE COLLECTION [Odd Names].[Line items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [unit price] DECIMAL, [2nd] STRING)",
		"COMMIT MIGRATION",
	)
}

// goldenRows are rows for the generated types to decode; the kit's setup writes the rest.
var goldenRows = []string{
	"INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d13-8e2a-91b7c4d05f13', [Status]: 2, [Statuses]: [1, 3], [Big]: 9007199254740993, [Total]: ([Amount]: 12.50, [Currency]: 'SEK'), [Lines]: [([Amount]: 2, [Currency]: 'SEK', [Sku]: 'A-1', [Kind]: '550e8400-e29b-41d4-a716-446655440000')], [Grid]: [[([X]: 1)], []], [Part]: SUBTYPE [wind] ([Power]: 5, [Blades]: 3), [Parts]: [SUBTYPE [battery] ([Power]: 1, [Capacity]: 100)], [Pins]: [PIN(7, 1)], [Customer]: 7, [Embedding]: VECTOR[1, 2, 3, 4], [Day]: '2024-02-29', [At]: '12:34:56.7890123')",
	"INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d14-8e2a-91b7c4d05f13', [Status]: 1, [Total]: ([Amount]: 0, [Currency]: 'EUR'))",
	"INSERT INTO [Billing].[Payments] SUBTYPE [card] ([Id]: 1, [Amount]: ([Amount]: 5, [Currency]: 'SEK'), [Last4]: '4242')",
	"INSERT INTO [Billing].[Payments] SUBTYPE [invoice] ([Id]: 2, [Amount]: ([Amount]: 9, [Currency]: 'SEK'), [DueDays]: 30, [Kind]: '6ba7b810-9dad-11d1-80b4-00c04fd430c8')",
	"INSERT INTO [Odd Names].[Line items] ([Id]: 1, [unit price]: 1.5, [2nd]: 'b')",
}

func ctxFor(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
	t.Cleanup(cancel)
	return ctx
}

func connect(t *testing.T, url, database string, fingerprint string) *mnemic.Conn {
	t.Helper()
	cfg, err := mnemic.ParseConfig(url)
	if err != nil {
		t.Fatal(err)
	}
	cfg.Database, cfg.CertificateFingerprint = database, fingerprint
	conn, err := mnemic.ConnectConfig(ctxFor(t), cfg)
	if err != nil {
		t.Fatalf("connecting to %s/%s: %v", cfg.Address(), database, err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	return conn
}

// database creates a fresh database, runs statements on it and drops it when the test ends.
func database(t *testing.T, url, fingerprint, prefix string, statements ...string) string {
	t.Helper()
	var b [6]byte
	_, _ = rand.Read(b[:])
	name := prefix + "_" + hex.EncodeToString(b[:])
	if _, err := connect(t, url, "", fingerprint).Exec(ctxFor(t), "CREATE DATABASE ["+name+"]"); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		cfg, _ := mnemic.ParseConfig(url)
		cfg.Database, cfg.CertificateFingerprint = "", fingerprint
		if drop, err := mnemic.ConnectConfig(context.Background(), cfg); err == nil {
			_, _ = drop.Exec(context.Background(), "DROP DATABASE ["+name+"]")
			_ = drop.Close()
		}
	})
	conn := connect(t, url, name, fingerprint)
	for _, statement := range statements {
		if _, err := conn.Exec(ctxFor(t), statement); err != nil {
			t.Fatalf("%s: %v", statement, err)
		}
	}
	return name
}

func goldenDatabase(t *testing.T) string {
	return database(t, serverURL, "", "go_codegen", append(goldenSetup(t), goldenRows...)...)
}

// normalized is a catalog with what differs from one server and run to the next set to what the golden files hold.
func normalized(c *codegen.Catalog) *codegen.Catalog {
	n := *c
	n.ServerVersion, n.Database = "1.0.0", "golden"
	return &n
}

// TestTheLiveCatalogIsTheRecordedOne reads the golden catalog over MQL: normalized, it is the recording every client's
// generator is tested on, the Python client's, which that client's live test records and this one never writes, and
// it generates the golden file but for the header, which names the server and database it came from.
func TestTheLiveCatalogIsTheRecordedOne(t *testing.T) {
	name := goldenDatabase(t)
	conn := connect(t, serverURL, name, "")
	catalog, err := codegen.ReadCatalog(ctxFor(t), conn)
	if err != nil {
		t.Fatal(err)
	}
	recorded, err := os.ReadFile(fixture)
	if err != nil {
		t.Fatal(err)
	}
	if got := normalized(catalog).JSON(); !bytes.Equal(got, recorded) {
		t.Fatalf("the live catalog is not the recorded one:\n%s", got)
	}
	generated, err := codegen.Generate(catalog, codegen.Options{Package: "golden"})
	if err != nil {
		t.Fatal(err)
	}
	header, rest, _ := strings.Cut(string(generated), "\n")
	want := fmt.Sprintf("// Code generated by mnemic-codegen from Mnemic %s: database '%s', schema level %d. DO NOT EDIT.", conn.ServerVersion(), name, catalog.SchemaLevel)
	if header != want {
		t.Fatalf("the header %q, not %q", header, want)
	}
	goldenText, _ := os.ReadFile(goldenFile)
	if _, goldenRest, _ := strings.Cut(string(goldenText), "\n"); rest != goldenRest {
		t.Fatal("the live catalog generates other code than the golden file")
	}
}

func collect[T any](t *testing.T, rows iter.Seq2[T, error]) []T {
	t.Helper()
	var out []T
	for row, err := range rows {
		if err != nil {
			t.Fatal(err)
		}
		out = append(out, row)
	}
	return out
}

// TestTheGoldenTypesDecodeEveryCollectionsRows reads every collection of the golden catalog through its descriptor.
func TestTheGoldenTypesDecodeEveryCollectionsRows(t *testing.T) {
	conn := connect(t, serverURL, goldenDatabase(t), "")
	ctx := ctxFor(t)
	counts := map[string]int{
		golden.KitCatalogCollection.Name:        len(collect(t, golden.KitCatalogCollection.Query(ctx, conn, "ORDER BY [Id]"))),
		golden.KitCustomersCollection.Name:      len(collect(t, golden.KitCustomersCollection.Query(ctx, conn, "ORDER BY [Id]"))),
		golden.KitFleetCollection.Name:          len(collect(t, golden.KitFleetCollection.Query(ctx, conn, "ORDER BY [Id]"))),
		golden.KitGridsCollection.Name:          len(collect(t, golden.KitGridsCollection.Query(ctx, conn, "ORDER BY [Id]"))),
		golden.KitNestedCollection.Name:         len(collect(t, golden.KitNestedCollection.Query(ctx, conn, "ORDER BY [Id]"))),
		golden.KitOrdersCollection.Name:         len(collect(t, golden.KitOrdersCollection.Query(ctx, conn, "ORDER BY [Id]"))),
		golden.KitKeywordsCollection.Name:       len(collect(t, golden.KitKeywordsCollection.Query(ctx, conn, "ORDER BY [Id]"))),
		golden.KitScalarsCollection.Name:        len(collect(t, golden.KitScalarsCollection.Query(ctx, conn, "ORDER BY [Id]"))),
		golden.KitVehiclesCollection.Name:       len(collect(t, golden.KitVehiclesCollection.Query(ctx, conn, "ORDER BY [Id]"))),
		golden.OddNamesLineItemsCollection.Name: len(collect(t, golden.OddNamesLineItemsCollection.Query(ctx, conn, "ORDER BY [Id]"))),
	}
	want := map[string]int{"[Kit].[Catalog]": 1, "[Kit].[Customers]": 1, "[Kit].[Fleet]": 2, "[Kit].[Grids]": 1, "[Kit].[Keywords]": 1, "[Kit].[Nested]": 2,
		"[Kit].[Orders]": 2, "[Kit].[Scalars]": 5, "[Kit].[Vehicles]": 2, "[Odd Names].[Line items]": 1}
	for name, n := range want {
		if counts[name] != n {
			t.Errorf("%s: %d rows, not %d", name, counts[name], n)
		}
	}
	// Fields of the built-in types a bare keyword names, beside one of the user type [String] (syntax.md#identifiers).
	keywords := collect(t, golden.KitKeywordsCollection.Query(ctx, conn, "ORDER BY [Id]"))
	if len(keywords) != 1 || keywords[0].S == nil || *keywords[0].S != "x" || keywords[0].I == nil || *keywords[0].I != 5 ||
		keywords[0].Named == nil || keywords[0].Named.Some == nil || *keywords[0].Named.Some != 7 {
		t.Errorf("the keywords %+v", keywords)
	}
	// An array of arrays, an empty inner array included, decodes into a slice of slices.
	orders := collect(t, golden.KitOrdersCollection.Query(ctx, conn, "ORDER BY [Id]"))
	if len(orders) != 2 || !reflect.DeepEqual(orders[0].Groups, [][]int64{{1}, {}}) || !reflect.DeepEqual(orders[1].Groups, [][]int64{{1}}) ||
		len(orders[1].Pins) != 0 || orders[1].Pins == nil || orders[1].CustomerId != nil || orders[1].Pin != nil || orders[1].Total.String() != "5" {
		t.Errorf("the orders %+v", orders)
	}

	invoices := collect(t, golden.BillingInvoicesCollection.Query(ctx, conn, "ORDER BY [Id]"))
	if len(invoices) != 2 {
		t.Fatalf("%d invoices", len(invoices))
	}
	full, bare := invoices[0], invoices[1]
	if full.Status != golden.BillingStatusPaid || !slices.Equal(full.Statuses, []golden.BillingStatus{golden.BillingStatusPending, golden.BillingStatusItsRefunded}) || *full.Big != golden.BigHuge {
		t.Errorf("the enums %v %v %v", full.Status, full.Statuses, full.Big)
	}
	if full.Total.Amount.String() != "12.50" || full.Total.Currency != "SEK" {
		t.Errorf("the named type %+v", full.Total)
	}
	if len(full.Lines) != 1 || full.Lines[0].Amount.String() != "2" || *full.Lines[0].Sku != "A-1" || *full.Lines[0].Kind != golden.BillingKindCard {
		t.Errorf("the extended named type %+v", full.Lines)
	}
	if len(full.Grid) != 2 || len(full.Grid[0]) != 1 || full.Grid[0][0].X != 1 || len(full.Grid[1]) != 0 {
		t.Errorf("the grid %+v", full.Grid)
	}
	if wind, ok := full.Part.(*golden.BillingInvoicesPartWind); !ok || *wind.Power != 5 || wind.Type != "wind" || *wind.Blades != 3 {
		t.Errorf("the polymorphic field %#v", full.Part)
	}
	if battery, ok := full.Parts[0].(*golden.BillingInvoicesPartsBattery); len(full.Parts) != 1 || !ok || battery.Capacity != 100 {
		t.Errorf("the polymorphic elements %#v", full.Parts)
	}
	if *full.Doubled != 2*9007199254740993 || *full.Note != "none" || !slices.Equal(full.Pins, []mnemic.PinnedReference{{Key: int64(7), Revision: 1}}) || *full.Customer != 7 {
		t.Errorf("computed, default and references %v %v %v %v", *full.Doubled, *full.Note, full.Pins, *full.Customer)
	}
	if !slices.Equal(full.Embedding, []float32{1, 2, 3, 4}) || full.Day.String() != "2024-02-29" || full.At.String() != "12:34:56.7890123" || full.Flag {
		t.Errorf("the vector and the dates %v %v %v %v", full.Embedding, full.Day, full.At, full.Flag)
	}
	if bare.Statuses != nil || bare.Part != nil || bare.Parts != nil || bare.Embedding != nil || bare.Big != nil || bare.Meta.Revision != 1 {
		t.Errorf("NULL fields %+v", bare)
	}

	payments := collect(t, golden.BillingPaymentsCollection.Query(ctx, conn, "ORDER BY [Id]"))
	card, ok1 := payments[0].(*golden.BillingPaymentsCard)
	invoice, ok2 := payments[1].(*golden.BillingPaymentsInvoice)
	if !ok1 || !ok2 || card.Type != "card" || card.Last4 != "4242" || invoice.DueDays != 30 || *invoice.Kind != golden.BillingKindInvoice || invoice.Base().Amount.Amount.String() != "9" {
		t.Errorf("the polymorphic collection %#v %#v", payments[0], payments[1])
	}
	odd := collect(t, golden.OddNamesLineItemsCollection.Query(ctx, conn, ""))
	if odd[0].UnitPrice.String() != "1.5" || *odd[0].X2nd != "b" {
		t.Errorf("odd names %+v", odd[0])
	}
	bikes := collect(t, golden.KitVehiclesCollection.Query(ctx, conn, "WHERE SUBTYPE IS [Bike]"))
	if len(bikes) != 1 {
		t.Fatalf("%d bikes", len(bikes))
	}
	if _, ok := bikes[0].(*golden.KitVehiclesBike); !ok {
		t.Errorf("a bike %#v", bikes[0])
	}
}

// TestASelectWithoutMetaIsAnotherShape refuses a SELECT list's rows as a collection's whole rows, at the first field
// in the struct's order that no column fills, or before that at a column no field takes, and reads a SELECT list
// whose aliases name the fields in another case, as the server writes an alias, into a struct of its own, as MQL
// compares names (conventions.md#decoding-rows-into-models).
func TestASelectWithoutMetaIsAnotherShape(t *testing.T) {
	conn := connect(t, serverURL, goldenDatabase(t), "")
	from := golden.KitOrdersCollection.From()
	for _, c := range []struct{ selection, want string }{
		{" SELECT [Id], [Total]", "mnemic: the field CustomerId of golden.KitOrders receives no column"},
		{" SELECT [Id] AS [iD], [Total] AS [tOTAL], [Id] AS [Extra]", `mnemic: the column "Extra" has no field in golden.KitOrders`},
	} {
		if _, err := mnemic.QueryAs[golden.KitOrders](ctxFor(t), conn, from+c.selection); err == nil || err.Error() != c.want {
			t.Errorf("the rows of%s: %v", c.selection, err)
		}
	}
	type total struct {
		ID    mnemic.UUID `mnemic:"Id"`
		Total mnemic.Decimal
	}
	totals, err := mnemic.QueryAs[total](ctxFor(t), conn, from+" SELECT [Id] AS [iD], [Total] AS [tOTAL]")
	if err != nil || len(totals) == 0 || totals[0].ID == (mnemic.UUID{}) {
		t.Fatalf("aliases of the fields' names in another case: %+v %v", totals, err)
	}
}

// TestTheCommandWritesAFileAndChecksIt writes a namespace's file, finds it current, then stale once edited or
// missing, and fails a selection that names nothing.
func TestTheCommandWritesAFileAndChecksIt(t *testing.T) {
	url := serverURL + goldenDatabase(t)
	dir := filepath.Join(t.TempDir(), "billing")
	out := filepath.Join(dir, "catalog.go")
	code, stdout, stderr := run(nil, "--url", url, "--out", out, "--namespace", "Billing")
	if code != 0 || stdout != "Wrote "+out+".\n" || stderr != "" {
		t.Fatalf("exit %d, stdout %q, stderr %q", code, stdout, stderr)
	}
	text, _ := os.ReadFile(out)
	if !strings.Contains(string(text), "\npackage billing\n") || !strings.Contains(string(text), "type BillingInvoices struct {") || strings.Contains(string(text), "KitOrders") {
		t.Fatalf("the file:\n%s", text)
	}
	if code, _, stderr := run(nil, "--url", url, "--out", out, "--namespace", "Billing", "--check"); code != 0 || stderr != "" {
		t.Fatalf("a current file: exit %d, %q", code, stderr)
	}
	if err := os.WriteFile(out, append(text, "// edited\n"...), 0o644); err != nil {
		t.Fatal(err)
	}
	if code, _, stderr := run(nil, "--url", url, "--out", out, "--namespace", "Billing", "--check"); code != 1 || !strings.Contains(stderr, "stale") {
		t.Fatalf("an edited file: exit %d, %q", code, stderr)
	}
	if code, _, _ := run(nil, "--url", url, "--out", filepath.Join(dir, "missing.go"), "--check"); code != 1 {
		t.Fatalf("a missing file: exit %d", code)
	}
	if code, _, stderr := run(nil, "--url", url, "--out", out, "--collection", "[Kit].[Nope]"); code != 1 || !strings.Contains(stderr, "[Kit].[Nope]") {
		t.Fatalf("an unknown collection: exit %d, %q", code, stderr)
	}
}

// TestTheCommandGeneratesSeveralDatabases writes one file per --database from a server-level MNEMIC_URL.
func TestTheCommandGeneratesSeveralDatabases(t *testing.T) {
	var results kit.ResultsKit
	kit.Read(t, "results.json", &results)
	goldenName, kitName := goldenDatabase(t), database(t, serverURL, "", "go_codegen_kit", results.Setup...)
	dir := t.TempDir()
	code, _, stderr := run(map[string]string{"MNEMIC_URL": serverURL}, "--out", filepath.Join(dir, "{database}", "models.go"), "--database", goldenName, "--database", kitName)
	if code != 0 || stderr != "" {
		t.Fatalf("exit %d, %q", code, stderr)
	}
	goldenText, _ := os.ReadFile(filepath.Join(dir, goldenName, "models.go"))
	kitText, _ := os.ReadFile(filepath.Join(dir, kitName, "models.go"))
	if !strings.Contains(string(goldenText), "type BillingPayments interface") || !strings.Contains(string(kitText), "type KitScalars struct") || strings.Contains(string(kitText), "Billing") {
		t.Fatal("the files of two databases")
	}
	if !strings.Contains(string(goldenText), "\npackage "+goldenName+"\n") {
		t.Fatal("a file's package is not its folder's name")
	}
}

// TestTheCommandTrustsATLSServerByItsFingerprint refuses a self-signed server without its fingerprint and by the
// SHA-256 of its whole certificate, and generates with --fingerprint, MNEMIC_TLS_FINGERPRINT or the URL's fingerprint
// alone.
func TestTheCommandTrustsATLSServerByItsFingerprint(t *testing.T) {
	name := database(t, tlsURL, tlsFingerprint, "go_codegen_tls",
		"BEGIN MIGRATION 0", "CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY)", "COMMIT MIGRATION")
	url := tlsURL + name
	out := filepath.Join(t.TempDir(), "shop", "catalog.go")
	if code, _, stderr := run(nil, "--url", url, "--out", out); code != 1 || stderr == "" {
		t.Fatalf("without the fingerprint: exit %d, %q", code, stderr)
	}
	cfg, _ := mnemic.ParseConfig(url)
	probe, err := tls.Dial("tcp", net.JoinHostPort(cfg.Host, strconv.Itoa(cfg.Port)), &tls.Config{InsecureSkipVerify: true})
	if err != nil {
		t.Fatal(err)
	}
	certificate := probe.ConnectionState().PeerCertificates[0]
	_ = probe.Close()
	whole := sha256.Sum256(certificate.Raw)
	if code, _, stderr := run(nil, "--url", url, "--out", out, "--fingerprint", hex.EncodeToString(whole[:])); code != 1 || !strings.Contains(stderr, "fingerprint") {
		t.Fatalf("by the whole certificate's SHA-256: exit %d, %q", code, stderr)
	}
	if code, _, stderr := run(nil, "--url", url, "--out", out, "--fingerprint", tlsFingerprint); code != 0 || stderr != "" {
		t.Fatalf("with --fingerprint: exit %d, %q", code, stderr)
	}
	text, _ := os.ReadFile(out)
	if !strings.Contains(string(text), "var ShopProductsCollection = mnemic.Collection[ShopProducts, ShopProductsFields]{") {
		t.Fatalf("the file:\n%s", text)
	}
	if code, _, stderr := run(map[string]string{"MNEMIC_TLS_FINGERPRINT": tlsFingerprint}, "--url", url, "--out", out, "--check"); code != 0 || stderr != "" {
		t.Fatalf("with MNEMIC_TLS_FINGERPRINT: exit %d, %q", code, stderr)
	}
	if code, _, stderr := run(nil, "--url", url+"?fingerprint="+tlsFingerprint, "--out", out, "--check"); code != 0 || stderr != "" {
		t.Fatalf("with the URL's fingerprint: exit %d, %q", code, stderr)
	}
	// The server's own certificate, trusted as the authority that issued it, verifies its chain and host name.
	authority := filepath.Join(t.TempDir(), "authority.pem")
	if err := os.WriteFile(authority, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: certificate.Raw}), 0o644); err != nil {
		t.Fatal(err)
	}
	if code, _, stderr := run(nil, "--url", url, "--out", out, "--check", "--ca-file", authority); code != 0 || stderr != "" {
		t.Fatalf("with --ca-file: exit %d, %q", code, stderr)
	}
}
