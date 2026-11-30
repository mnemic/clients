# Changes

It changes the second note, and leaves it changed:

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

	_, err = conn.Exec(ctx, `
		UPDATE [Fixture].[Notes]
		SET ([Text]: 'changed')
		WHERE [Id] = 2`)
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println("changed")
}
```

It prints:

```text
changed
```
