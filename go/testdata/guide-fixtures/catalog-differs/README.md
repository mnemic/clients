# A guide whose database is not the sample

The guide test makes the module from the Install section's commands, runs each program as the module's main.go with `MNEMIC_URL` set, and compares what it printed on standard output, never on standard error, with the output block after it, where `<n>` stands for a number and a line of `...` for any number of lines. A fence's words after its language, such as `generated`, are read, and `no-run` keeps a block from running.

## Install

```shell no-run
go get mnemic.io/go
```

The test runs this block's commands as they are, its `go get` against the module cache alone, and writes the titled file after it into the module:

```shell
go mod init example.com/shop
go get mnemic.io/go
```

```text title="notes/greeting.txt" generated
hello from a titled file
```

## The examples' collections

```go title="main.go"
package main

import (
	"context"
	"fmt"
	"log"
	"os"

	mnemic "mnemic.io/go"
)

// script is the fixtures' sample database, one statement to a string.
var script = []string{
	`BEGIN MIGRATION 0;`,
	`CREATE COLLECTION [Fixture].[Notes] WITH SCHEMA (
  [Id] INT32 PRIMARY KEY,
  [Text] STRING NOT NULL
);`,
	`CREATE COLLECTION [Fixture].[Rates] (Temporal: TRUE) WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Rate] INT32 NOT NULL);`, `COMMIT MIGRATION;`,
	`INSERT INTO [Fixture].[Notes] (
  ([Id]: 1, [Text]: 'first'),
  ([Id]: 2, [Text]: 'second')
);`, `INSERT INTO [Fixture].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z');`,
	`BEGIN MIGRATION 1;`,
	`CREATE COLLECTION [Fixture].[Extra] WITH SCHEMA ([Id] INT32 PRIMARY KEY);`,
	`COMMIT MIGRATION;`,
}

func main() {
	ctx := context.Background()
	conn, err := mnemic.Connect(ctx, os.Getenv("MNEMIC_URL"))
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()

	for _, statement := range script {
		if _, err := conn.Exec(ctx, statement); err != nil {
			log.Fatal(err)
		}
	}
	notes, err := mnemic.QueryAs[string](ctx, conn, "FROM [Fixture].[Notes] ORDER BY [Id] SELECT [Text]")
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println(notes)
}
```

```shell
go run .
```

It prints:

```text
[first second]
```

## A first program

```go title="main.go"
package main

import (
	"fmt"
	"log"
	"os"
	"strings"
)

func main() {
	fmt.Fprintln(os.Stderr, "a warning, which the output block does not show")
	module, err := os.ReadFile("go.mod")
	if err != nil {
		log.Fatal(err)
	}
	first, _, _ := strings.Cut(string(module), "\n")
	fmt.Println(first)
	greeting, err := os.ReadFile("notes/greeting.txt")
	if err != nil {
		log.Fatal(err)
	}
	fmt.Print(string(greeting))
	url := os.Getenv("MNEMIC_URL")
	fmt.Printf("MNEMIC_URL: tcps %t, fingerprint %t   \n", strings.HasPrefix(url, "tcps://sa:"), strings.Contains(url, "?fingerprint="))
	fmt.Println("length", len(url))
	fmt.Println("a line the block leaves out")
	fmt.Println("another")
	fmt.Println("done")
}
```

Run it with `go run .`:

```shell
go run .
```

It prints:

```text
module example.com/shop
hello from a titled file
MNEMIC_URL: tcps true, fingerprint true
length <n>
...
done
```

A statement shown, never run:

```sql
FROM [Fixture].[Notes] SELECT [Text]
```

## Pages
