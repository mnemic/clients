# Closes

## Read

It shows the note another page wrote, which a project the README alone made lacks:

```go title="main.go"
package main

import (
	"fmt"
	"os"
)

func main() {
	note, err := os.ReadFile("note.txt")
	if err != nil {
		note = []byte("no note")
	}
	fmt.Println(string(note))
}
```

It prints:

```text
third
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
