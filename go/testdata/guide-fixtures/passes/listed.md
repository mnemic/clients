# A listed page

Its first program reads what the README's program wrote, on the same database:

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

	count, err := mnemic.QueryAs[int64](ctx, conn, "FROM [Fixture].[Notes] SELECT COUNT(*) AS [Count]")
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println("listed", count[0], "notes")
}
```

It prints:

```text
listed 2 notes
```

A page's later programs owe no output block:

```go title="main.go"
package main

import "fmt"

func main() {
	fmt.Println("unchecked")
}
```

## Variables of its own

A variable a block exports is set for every program after it, as in a reader's terminal, and the quickstart's password stands for the test server's:

```bash
export NOTES_USER=sa
export NOTES_PASSWORD=change-this-local-password
```

```powershell
$env:NOTES_USER = "sa"
$env:NOTES_PASSWORD = "change-this-local-password"
```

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
	cfg, err := mnemic.ParseConfig(os.Getenv("MNEMIC_URL"))
	if err != nil {
		log.Fatal(err)
	}
	cfg.User, cfg.Password = os.Getenv("NOTES_USER"), os.Getenv("NOTES_PASSWORD")
	conn, err := mnemic.ConnectConfig(context.Background(), cfg)
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()
	fmt.Println("signed in as", cfg.User)
}
```

It prints:

```text
signed in as sa
```

## Files of its own

The certificate generator of Go's own source writes a key pair, `cert.pem` and `key.pem`, and the command runs as it is, in bash and PowerShell alike:

```shell
go run "$(go env GOROOT)/src/crypto/tls/generate_cert.go" --host fixture
```

A program writes a file a later program reads, here the quickstart's server's certificate, which it keeps only when its key has the fingerprint `MNEMIC_URL` carries:

```go title="main.go"
package main

import (
	"crypto/sha256"
	"crypto/tls"
	"encoding/pem"
	"errors"
	"fmt"
	"log"
	"net"
	"os"
	"strconv"

	mnemic "mnemic.io/go"
)

func main() {
	cfg, err := mnemic.ParseConfig(os.Getenv("MNEMIC_URL"))
	if err != nil {
		log.Fatal(err)
	}
	fingerprint, err := mnemic.ParseFingerprint(cfg.CertificateFingerprint)
	if err != nil {
		log.Fatal(err)
	}
	var certificate []byte
	settings := &tls.Config{
		InsecureSkipVerify: true,
		VerifyConnection: func(state tls.ConnectionState) error {
			leaf := state.PeerCertificates[0]
			if sha256.Sum256(leaf.RawSubjectPublicKeyInfo) != fingerprint {
				return errors.New("the server's certificate does not have the fingerprint")
			}
			certificate = leaf.Raw
			return nil
		},
	}
	address := net.JoinHostPort(cfg.Host, strconv.Itoa(cfg.Port))
	stream, err := tls.Dial("tcp", address, settings)
	if err != nil {
		log.Fatal(err)
	}
	stream.Close()
	saved := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: certificate})
	if err := os.WriteFile("authority.pem", saved, 0o644); err != nil {
		log.Fatal(err)
	}
	fmt.Println("saved authority.pem")
}
```

```go title="main.go"
package main

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"fmt"
	"log"
	"os"
	"strings"

	mnemic "mnemic.io/go"
)

func main() {
	certificate, err := tls.LoadX509KeyPair("cert.pem", "key.pem")
	if err != nil {
		log.Fatal(err)
	}
	authority, err := os.ReadFile("authority.pem")
	if err != nil {
		log.Fatal(err)
	}
	roots := x509.NewCertPool()
	if !roots.AppendCertsFromPEM(authority) {
		log.Fatal("authority.pem holds no certificate")
	}
	url, _, _ := strings.Cut(os.Getenv("MNEMIC_URL"), "?")
	cfg, err := mnemic.ParseConfig(url)
	if err != nil {
		log.Fatal(err)
	}
	cfg.TLSConfig = &tls.Config{RootCAs: roots, Certificates: []tls.Certificate{certificate}}
	conn, err := mnemic.ConnectConfig(context.Background(), cfg)
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()
	fmt.Println("trusted by authority.pem, with cert.pem to present")
}
```

It prints:

```text
trusted by authority.pem, with cert.pem to present
```
