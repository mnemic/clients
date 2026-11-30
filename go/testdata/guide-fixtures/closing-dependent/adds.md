# Adds

It writes a note to a file of the project:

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
