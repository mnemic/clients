// SPDX-License-Identifier: Apache-2.0

//go:build integration

package codegen

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"os"
	"slices"
	"strconv"
	"testing"
	"time"

	mnemic "mnemic.io/go"
)

// migrating is a connection whose third query is preceded by a migration on another connection, which moves the
// schema level while the catalog is being read.
type migrating struct {
	*mnemic.Conn
	queries int
	migrate func()
}

func (m *migrating) Query(ctx context.Context, mql string, args ...any) (*mnemic.Rows, error) {
	m.queries++
	if m.queries == 3 {
		m.migrate()
	}
	return m.Conn.Query(ctx, mql, args...)
}

// TestACatalogThatMovesIsReadAgain reads the catalog again when a migration lands while it is being read, so the
// catalog it returns is one schema level's.
func TestACatalogThatMovesIsReadAgain(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
	defer cancel()
	open := func(database string) *mnemic.Conn {
		cfg, err := mnemic.ParseConfig(os.Getenv("MNEMIC_TEST_URL"))
		if err != nil {
			t.Fatal(err)
		}
		cfg.Database = database
		conn, err := mnemic.ConnectConfig(ctx, cfg)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = conn.Close() })
		return conn
	}
	run := func(conn *mnemic.Conn, statements ...string) {
		for _, statement := range statements {
			if _, err := conn.Exec(ctx, statement); err != nil {
				t.Fatalf("%s: %v", statement, err)
			}
		}
	}
	var b [6]byte
	_, _ = rand.Read(b[:])
	name := "go_codegen_moving_" + hex.EncodeToString(b[:])
	run(open(""), "CREATE DATABASE ["+name+"]")
	t.Cleanup(func() {
		cfg, _ := mnemic.ParseConfig(os.Getenv("MNEMIC_TEST_URL"))
		if server, err := mnemic.ConnectConfig(context.Background(), cfg); err == nil {
			_, _ = server.Exec(context.Background(), "DROP DATABASE ["+name+"]")
			_ = server.Close()
		}
	})
	writer := open(name)
	run(writer, "BEGIN MIGRATION 0", "CREATE COLLECTION [Early].[Bird] WITH SCHEMA ([Id] INT32 PRIMARY KEY)", "COMMIT MIGRATION")
	reader := &migrating{Conn: open(name)}
	reader.migrate = func() {
		level := reader.SchemaLevel()
		run(writer, "BEGIN MIGRATION "+strconv.Itoa(int(level)), "CREATE COLLECTION [Late].[Comer] WITH SCHEMA ([Id] INT32 PRIMARY KEY)", "COMMIT MIGRATION")
		for deadline := time.Now().Add(10 * time.Second); reader.SchemaLevel() == level; {
			if time.Now().After(deadline) {
				t.Fatal("the reading connection never learned of the migration")
			}
			time.Sleep(10 * time.Millisecond)
		}
	}
	catalog, err := readCatalog(ctx, reader)
	if err != nil {
		t.Fatal(err)
	}
	names := make([]string, 0, len(catalog.Collections))
	for _, c := range catalog.Collections {
		names = append(names, c.Name)
	}
	if !slices.Contains(names, "[Late].[Comer]") || reader.queries != 6 || catalog.SchemaLevel != reader.SchemaLevel() {
		t.Fatalf("the catalog %v at level %d after %d queries", names, catalog.SchemaLevel, reader.queries)
	}
}
