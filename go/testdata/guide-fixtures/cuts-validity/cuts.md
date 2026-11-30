# Cuts

It schedules a rate for 2099 and calls it off without giving the rate before it back its open end, so the current rate now ends in 2099:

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
		`UPDATE [Fixture].[Rates]
SET ([Rate]: 6)
WHERE [Id] = 1
VALID FROM '2099-01-01T00:00:00Z'`,
		`CANCEL VERSION AT '2099-01-01T00:00:00Z' FROM [Fixture].[Rates]
WHERE [Id] = 1`,
	} {
		if _, err := conn.Exec(ctx, statement); err != nil {
			log.Fatal(err)
		}
	}
	fmt.Println("called off, the rate ending in 2099")
}
```

It prints:

```text
called off, the rate ending in 2099
```
