# After

It shows the schema level, which the README's migration left at 1:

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
	conn, err := mnemic.Connect(context.Background(), os.Getenv("MNEMIC_URL"))
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()
	fmt.Println("level", conn.SchemaLevel())
}
```

It prints:

```text
level 1
```
