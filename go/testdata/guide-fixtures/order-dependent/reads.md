# Reads

It shows the note the page before it wrote, which a module the README alone made lacks:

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
