// SPDX-License-Identifier: Apache-2.0

// Command mnemic-codegen writes, or with --check verifies, the Go types of a Mnemic database's collections, read from
// its catalog over MQL.
//
//	mnemic-codegen --url tcps://app:secret@db.example.com:5150/shop --out shop/catalog.go
//
// It exits with 0 when every file was written or is current, with 1 when --check found one missing or stale, a
// server refused or could not be reached, or a selection names nothing in the catalog, and with 2 for a usage error.
package main

import (
	"context"
	"os"

	"mnemic.io/go/codegen"
)

func main() {
	os.Exit(codegen.Main(context.Background(), os.Args[1:], os.LookupEnv, os.Stdout, os.Stderr))
}
