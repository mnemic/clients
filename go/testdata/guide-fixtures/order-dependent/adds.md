# Adds

It writes a third note to a file of the module, which the database never holds:

```go title="main.go"
package main

import (
	"fmt"
	"log"
	"os"
)

func main() {
	if err := os.WriteFile("note.txt", []byte("third"), 0o644); err != nil {
		log.Fatal(err)
	}
	fmt.Println("added")
}
```

It prints:

```text
added
```
