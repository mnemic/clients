# Migrates

## Read

It shows the README's notes:

```go title="main.go"
package main

import (
	"context"
	"fmt"
	"log"
	"os"

	mnemic "mnemic.io/go"
)

func main() {
	ctx := context.Background()
	conn, err := mnemic.Connect(ctx, os.Getenv("MNEMIC_URL"))
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()

	notes, err := mnemic.QueryAs[string](ctx, conn, `
		FROM [Fixture].[Notes]
		ORDER BY [Id]
		SELECT [Text]`)
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println(notes)
}
```

It prints:

```text
[first second]
```

## Migrate

Its closing section adds a field to the notes:

```go title="main.go"
package main

import (
	"context"
	"fmt"
	"log"
	"os"

	mnemic "mnemic.io/go"
)

func main() {
	ctx := context.Background()
	conn, err := mnemic.Connect(ctx, os.Getenv("MNEMIC_URL"))
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()

	for _, statement := range []string{
		"BEGIN MIGRATION 1",
		"ALTER COLLECTION [Fixture].[Notes] ADD FIELD [Stars] INT32 DEFAULT 0",
		"COMMIT MIGRATION",
	} {
		if _, err := conn.Exec(ctx, statement); err != nil {
			log.Fatal(err)
		}
	}
	fmt.Println("level", conn.SchemaLevel())
}
```
