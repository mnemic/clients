# The Go client

## Context

Go applications reach Mnemic through the `mnemic.io/go` module in `go/`. The [client architecture](client-architecture.md) fixes what every client shares: a sans-I/O protocol core under thin transports, the pinned manual as the specification and its kit as the test, exact values, fail-closed decoding, and values that reach a statement only as parameters. Go adds its own forces. Its programs expect to build without cgo and without third-party code for a driver's basics. Blocking calls are idiomatic, concurrency comes from goroutines, and every call that can block takes a `context.Context` first, which a caller cancels or gives a deadline. Range-over-func iterators (`iter.Seq2`, Go 1.23) are the language's own way to stream values with an error. Errors are values tested with `errors.Is` and `errors.As`. The standard library holds `time.Time`, which keeps nanoseconds and a location, `math/big`, and from Go 1.27 a `uuid.UUID`, but no decimal and no civil date or time of day. Go has no tagged template literal, so a statement cannot keep interpolated values apart from its text the way the TypeScript and Python clients do. `database/sql` is the standard database interface, but it binds positional `driver.Value`s from a fixed set of types, pools connections by its own rules and cancels by closing them. OpenTelemetry's Go API is a set of modules a library either imports or does not; Go has no optional imports, so a client that imported it would pull it into every program that uses the client.

## Decision

### One module, the standard library only, the last two Go releases

The client is the module `mnemic.io/go`, in the repository's `go/` directory; mnemic.io serves its go-import meta tag with the subdirectory field Go 1.25 added, so the module path stays independent of the repository's layout. Its `go` directive names the older of the two Go releases it supports, and its suite builds, vets, lints and tests on both. The module depends on nothing outside the standard library, not even in its tests, which reach every tool (`staticcheck`) as a command rather than a dependency. An optional integration is a separate module in the same tree, such as `mnemic.io/go/otel` for OpenTelemetry, so importing the client never pulls it.

### A public sans-I/O core under goroutines

`mnemic.io/go/protocol` is the protocol core and is public, as the Python core is, because a proxy, a test harness or a tool that speaks the raw protocol benefits from it. Its `Conn` turns requests into the bytes to write and the bytes read into events, keeps every rule of the protocol pages and reports the fault category of every malformed frame; it starts no goroutine, opens no socket and reads no clock. Names compare as the result-schema page compares them, by Unicode 16.0's simple uppercase mappings with U+0131 and U+017F kept, from a table in the core that `protocol/internal/namecasegen` generates from the repository's shared `unicode/name-case-16.0.0.txt` and a test holds equal to it, so no Go release's own tables, of another Unicode version, decide whether two names are the same.

The root package `mnemic` runs the transport over it: one goroutine reads the socket and feeds the core, one writes what the core produced in the order it produced it, so the reader never waits for a write, and one sends the heartbeat. A `Conn` is safe for concurrent use: statements from several goroutines are pipelined within the window and run in the order they were sent, as the server runs them.

### Values decode into types that hold them exactly

| MQL type | Go |
|---|---|
| `BOOL` | `bool` |
| `INT8`, `INT16`, `INT32`, `INT64` | `int8`, `int16`, `int32`, `int64` |
| `FLOAT32`, `FLOAT64` | `float32`, `float64` |
| `DECIMAL` | `mnemic.Decimal`: the 96-bit unscaled integer, the scale and the sign exactly as the wire holds them, so `==` compares as the bytes do (`1.0` and `1.00` differ, and so do `0.00` and `-0.00`) and `Cmp` by value; exact text in and out, `big.Int` and `big.Rat` conversions, and no float path |
| `DATETIME` | `time.Time` in a fixed zone of the value's offset (`time.UTC` for offset 0) |
| `DATEONLY` | `mnemic.DateOnly`: the day number of a civil date |
| `TIMEONLY` | `mnemic.TimeOnly`: ticks of 100 ns since midnight |
| `GUID` | `mnemic.UUID`, a `[16]byte` in RFC 9562 order |
| `STRING`, `BYTES` | `string`, `[]byte` |
| `VECTOR` | `[]float32` |
| `OBJECT` | `mnemic.Object`: names and values in schema order; a polymorphic object holds its base fields and then its subtype's |
| `ARRAY` | `[]any`, empty but never nil for an empty array, and none of its elements nil, since no element is ever NULL |
| a pinned reference | `mnemic.PinnedReference`: the key and the revision |
| `NULL` | `nil` |

A `time.Time` holds every `DATETIME` exactly: nanoseconds hold every 100 ns tick, a fixed zone holds every offset to ±14:00, and years 1 to 9999 lie well inside its range. Binding a `time.Time` refuses one the type cannot hold, so rounding is a call the program writes (`t.Round(100)`, `t.In(zone)`). `mnemic.UUID` is the client's own `[16]byte` while Go 1.26 is supported, since the standard library's `uuid.UUID` arrives in 1.27; the two convert by a plain conversion, any `[16]byte` array binds as a `GUID`, and its methods are named as the standard library names them. Conversions that can lose refuse what they would change.

### A Go type decides the tag

| Go value | Binds as |
|---|---|
| `nil`, a nil pointer, a nil slice | NULL |
| `bool` | `BOOL` |
| `int8`, `int16`, `int32`, `int64` | the integer tag of that width |
| `int` | `INT64`, whatever the platform's width |
| `uint8`, `uint16`, `uint32` | `INT16`, `INT32`, `INT64`: the smallest signed type that holds every value |
| `uint`, `uint64` | `DECIMAL` of scale 0, which holds every value |
| `float32` | `FLOAT64` holding the same value exactly, since no tag carries a `FLOAT32` |
| `float64` | `FLOAT64` |
| `string` | `STRING`; text that is not valid UTF-8 is refused |
| `[]byte` | `BYTES`; an empty non-nil slice is the empty value |
| `Decimal`, `UUID` or any `[16]byte`, `time.Time`, `DateOnly`, `TimeOnly`, `[]float32` | `DECIMAL`, `GUID`, `DATETIME`, `DATEONLY`, `TIMEONLY`, `VECTOR` |
| a pointer | its element |
| a defined type | its underlying kind, so an enum declared over `int32` binds as `INT32`, its member's underlying value |
| anything else | refused with a `*BindingError`: objects, arrays and pins are MQL text with parameters for their scalars |

The tag never depends on the value: a `uint64` is a `DECIMAL` even when it is small, so a column projected from it has one type.

### Statements bind every value as a parameter

`Query` and `Exec` take MQL text sent as written and its parameters as arguments: `mnemic.Named(name, value)`, `mnemic.NamedArgs`, a map sent in the order of its names so the same map writes the same bytes, and one `RequestOptions`. Any other argument is refused, since MQL names every parameter. A statement composed from parts goes through `Builder`, Go's stand-in for a tagged template: `Text` appends MQL, `Name` bracketed names and `Value` a parameter, numbered as the conventions' [statements from templates](../../spec/Clients/conventions.md#statements-from-templates) do. The builder lays the statement out with a placeholder the lexer reads as it reads every parameter and scans it once, by the reference implementation's scanner rules, so a value stands wherever a parameter can, an array literal included, and a value or a name where MQL reads none is refused. One package, `internal/mql`, owns that scanner and the name reader, which the code generator, the operation name and `Subscribe` read through, and a test finds a comment's delimiters spelled anywhere else in the tree. White space follows the conventions' two rules ([white space](../../spec/Clients/conventions.md#white-space)): every reader of statement text skips the six characters MQL skips (`mql.IsSpace`, `mql.TrimSpace`), and text a page calls blank is judged by Unicode's White_Space set through `protocol.IsBlank`; a test finds any other space test in the module's production files.

### Rows stream with backpressure

`Query` returns once the answer began, with the result schema; its `Rows` yield each row through `Next`, `Scan` and `Err`, or through `All()`, an `iter.Seq2[Row, error]` that ends with the error that ended the rows. `Exec` returns the `Result` of any statement, reading and counting any rows it answers with. Each result buffers its unread rows up to `RowBufferBytes`, 4 MiB by default, with at least one row always admitted; a full buffer stops the reader goroutine, so the connection stops reading the socket and the server waits for a slow reader. Leaving `All()` early, or `Close`, cancels the rest of the answer. `Scan` copies columns into destinations of the type a column decodes to, a defined type over it, or a wider integer or float that holds every value, and a NULL only into a pointer, a slice, a map or `*any`.

### Rows decode into structs strictly

`ScanStruct` copies a row into a struct, `ScanObject` an `OBJECT` value, and `QueryAs`, `CollectRows` and `RowsAs` read a statement's rows into a `[]T` or an `iter.Seq2[T, error]`, by the conventions' [decoding rows into models](../../spec/Clients/conventions.md#decoding-rows-into-models), names compared through `protocol.FoldCase`. A column lands in the field whose `mnemic:"Name"` tag names it, or else whose name is the column's; the tag's forms are such that every column name has one. A struct whose two fields take columns of one name is refused when its field plan is made, so a struct of another shape, such as a collection's row type read from a `SELECT` list, is an error rather than a struct half of zero values. A type that decodes itself implements `ValueScanner` for one value or `RowScanner` for a whole row. Go cannot find an interface's implementations at run time, so a polymorphic value decodes into an interface through a decoder registered for that interface's type, `RegisterRowVariants` for a collection's rows and `RegisterVariants` for a field's objects, which a program registers for an interface of its own and generated code for its interfaces when its package loads ([Go code generation](go-codegen.md)). `Meta` is the engine-managed column's struct, and `Collection[T, F]` describes a collection for typed rows.

### Cancellation follows the committed-outcome rule

The context a statement takes cancels it, and the client settles it by the conventions' [cancellation](../../spec/Clients/conventions.md#cancellation): a cancellation is a `*CanceledError` that unwraps to the context's cause and to the server's error. Rows the caller drops unclosed are read to their terminal frame in the background once the garbage collector finds them, within the cancellation grace, through a `runtime.AddCleanup` on the `Rows`, their outcome lost. A `Connect` cannot be cancelled: a context that ends before its answer closes the connection, and so does one that ends before a `Conn.Reset` is answered.

### Errors are values

`*mnemic.Error` is what the server reported, with its class, code, message and session state; `ErrorClass` is itself an error, so `errors.Is(err, mnemic.ClassConflict)` tests a class, and `Retryable` names the classes a retried transaction runs again on, by class alone. `*ProtocolError` is a server that broke the protocol, with the kit's fault category; `*ConnectionError` is the transport, the end of the server's stream or a closed connection; both, on a request they failed, say whether it was never sent or its outcome is unknown and unwrap to the connection's failure. `*RefusedError` is a request the client refused before writing it on a connection that had not ended, so the connection takes the next request as before; a request refused because the connection had ended fails with that end's error instead, and after a SessionTerminated notice with the notice's `*Error` itself ([session termination](../../spec/Protocol/connection.md#session-termination)). `*URLError`, `*FingerprintError` and `*BindingError` refuse a URL, a certificate and a value, and a bound of the client's that passes fails with an error for which `errors.Is(err, ErrTimeout)` holds.

A commit whose outcome the client cannot know is a `*mnemic.TxOutcomeUnknownError` ([unknown commit outcomes](../../spec/Clients/conventions.md#unknown-commit-outcomes)). It is a wrapper rather than a field a program must remember to read, and unwraps to the server's `*mnemic.Error`, so `errors.As` still finds the class and the code. That error's `Retryable` says no when it left a commit in doubt, whatever its class, since the wrapper alone would leave a program that asks the inner error with the wrong answer. A batch returns it in place of its `*mnemic.BatchError`, which says that nothing committed. The error of a session a server plugin ended is a `*mnemic.Error` too, with the plugin's `Reason`.

### Connections

`ParseConfig` reads a URL by the connection page's grammar into a `Config` that also carries what no URL does, a base `*tls.Config`, the conventions' defaults ([defaults](../../spec/Clients/conventions.md#defaults)), the row buffer and a dialer; `Connect` takes a URL and `ConnectConfig` a `Config`. Without a dialer of the caller's, a connection races the addresses the host resolves to as RFC 8305 has it, each attempt on a goroutine of its own. TLS is 1.2 or 1.3 with the system roots, or the authorities the base configuration names, and a client certificate for mutual TLS from it; a base configuration that allows less than TLS 1.2, or skips verification without a fingerprint, is refused. A server that runs its own certificate is trusted by its fingerprint, as the conventions' [certificate fingerprints](../../spec/Clients/conventions.md#certificate-fingerprints) say, through `CertificateFingerprint`, which `ParseConfig` sets to the URL's `fingerprint` in its canonical text and an application may set itself, read by `ParseFingerprint`; the `Config` keeps the URL's fingerprint beside the field, so a field that names other bytes is refused, and a fingerprint beside the base configuration's own `VerifyConnection`, `VerifyPeerCertificate` or `RootCAs`, each of which would decide alone whom to trust, is refused rather than dropped. The client hashes the bytes the certificate holds, never a re-encoded key: `VerifyConnection`, which runs on a resumed session too, walks the DER of the leaf the server presented to its `subjectPublicKeyInfo`, by a strict DER reader of the module's own, and checks the validity period by the base configuration's `Time` when it sets one. Go's standard library checks no revocation, neither a revocation list nor OCSP nor a stapled answer, and the client takes no dependency that would, so it checks none, which the guide says in those words.

The `Connect` asks for every feature the core reads, `protocol.FeaturesRead`, which the kit tests read too, so a feature the core gains is asked for and tested at once. The core sends a `Connect` again when a server predates something it carries, and reports it as `ConnectRepeated`, so the fallbacks are replayed from the kit with the rest of the protocol. Session parameters are a slice of `SessionParameter` in the `Config`, where `ParseConfig` puts a URL's, rather than a map, since each says whether it is optional. The configuration a connection or a pool keeps is a copy.

`Config.StatementAnswered` is a function field, as `DialContext` is, called before the answer reaches its caller, so the value a next statement needs is there when the call returns. It runs on a goroutine of its own, which the reading waits for only while the statement's caller does, so a handler that blocks holds nobody past a context, and one that panics or ends its goroutine loses no answer.

### A native pool with the conventions' lease guarantees

`Pool` (`NewPool`, `NewPoolConfig`) holds connections of one `PoolConfig`, the `Config` it embeds and the pool's sizing, and gives every lease the conventions' guarantees ([connection pools](../../spec/Clients/conventions.md#connection-pools)), with the conventions' defaults; nothing is pooled behind `Connect`, and two pools share nothing. `Acquire` leases a connection until `Lease.Release`, failing with a `*PoolExhaustedError` once its wait ran out, and `Exec`, `Query`, `RunTx`, `Batch` and `Subscribe` run on the pool directly, a query holding its lease until the answer ended and a subscription until it ended. A `Lease` hands out no connection, refuses everything with `ErrLeaseReleased` once released, and its `Tx`'s `Rollback` then sends nothing and returns `ErrTxDone`. `Release` is atomic with every request made through the lease, since both are decided under the connection's mutex, and waits for no answer.

### Several servers: rules without I/O, carried out outside their lock

A pool works with a [server group](../../spec/Clients/server-groups.md) by itself: one address, or several in the URL or in `Config.Addresses`, is all it is given. What it decides is a machine of its own, `internal/group`, without I/O, clock, goroutine or randomness, as the protocol core is: reports, failures, Pongs, positions, calls and the passing of time go in, and what to do comes out. After each event it works its whole state out again (`Rules.settle`) rather than changing it step by step, so no order of events reaches a state another order would not. `group-rules.json` is played against it and `TestWorlds` holds it to what must always be true in random groups whose servers take over, stop, move, lie and refuse.

`fleet` ties the machine to connections. One mutex guards the rules and is held over no I/O, no channel and no other lock; what the rules decide is carried out after it is released, in order, by one goroutine at a time. Each server has a watch, a connection of its own without a database, and a `serverPool` bounded by `MaxConnections`, which opens at most two connections at once, so a takeover brings no crowd to one sign-in. A server's silence is counted in steps, none for more than its length, so a pause of the process, whose reader paused too, is no silence of the server. Nor is the time a long statement takes to send: while the bytes in front of the Ping leave, the connection lives. So that it sees them leave, the system may hold few of them. A connection belongs to the server that answered on it, not to its address, which may lead elsewhere by then. A server without a group gets neither a watch nor any of what follows, so a pool on it is what it was. `Close` returns once no connection, timer or goroutine is left, and ends every wait at once, also one for an answer about a lost `COMMIT`, whose outcome is then unknown.

`group.Work.After` is the one table of what is sent again, by the kind of work and how an attempt ended, `Rules.Ended` says how often, and `work.run` is the one loop. Attempts are counted only after a conflict or a lack of resources. One that a change of its server ended has a time instead, so a call hides the change. The pause after a conflict is slept in the loop, since no server is better than another then. The pause after a change belongs to the server the work failed on and is the rules' to keep, so any other that fits takes the call at once, also meanwhile. At a server that ends each session as it begins, the second attempt in a row waits too, not to sign in thousands of times a second. Each attempt is an operation of its own in telemetry. In a group `Query` returns once the first row or the end arrived, so a query cut before its first row is sent again inside it. A `Batch` is sent again until its `COMMIT` was written. One that ends its transaction itself, by a `COMMIT` or a `ROLLBACK`, may have saved something, so it goes again only when nothing of it was written. A call that after an attempt finds no server, or opens no connection in time, fails with that. It wraps the attempt's failure, and `ErrorType` names the outer one.

A `COMMIT` that got no answer is settled with `SHOW TRANSACTION OUTCOME` on whichever server takes writes then. Its `AGE` is the longer of what the monotonic clock and the wall clock say, since the first may stand still while the machine sleeps and the second may be set back; an age too short could make the server's answer wrong, one too long only unknown. The `SettleTimeout` alone bounds these questions and the application's own, also while one is on its way: each runs on a goroutine of its own that is left to end by itself, since a question changes nothing. A context that ends meanwhile leaves the outcome unknown, a `*TxOutcomeUnknownError` that is also the context's error.

Once another server takes over the writes, the one before has 2 s for its Pong instead of 5, on its watch and on every connection in use, also for a Ping that is on its way already.

A write whose position nobody knows makes the next declared reads current ones. It is noted at the connection, whoever sent it, and at once when a caller closes rows before their end, since it goes on before the answer.

A declared read is chosen by `RequestOptions.Reads`, `Staleness` and `After`, or by the pool's `Reads` for its own `Query`; `Exec`, transactions and `Acquire` go to the server that takes writes, and `AcquireRead` leases one for reads. On a connection, a lease or a transaction nothing changes the server, so there these options only declare the read, and in a transaction they are refused.

### Transactions retry by class, and batches follow the recipe

`Conn.Begin` sends `BEGIN TRANSACTION`, with `ISOLATION SNAPSHOT` or `ISOLATION SERIALIZABLE` when asked, and returns a `Tx` once it was answered; its statements are sent only behind that answer. A `Tx` remembers the first failure of a statement it sent, one the caller handled included, and its `Commit` then rolls back and returns that failure, joined with the rollback's when that `ROLLBACK` failed. `RunTx`, on a connection, a lease or a pool, retries as the conventions' [retrying transactions](../../spec/Clients/conventions.md#retrying-transactions) decide: first is by the order the statements were written, not by when the `Tx` learns of each failure. A pool's `RunTx` keeps its lease across attempts and opens another connection, a fresh lease, only where the deciding failure says; a connection's and a lease's return the failure instead. A `ROLLBACK` answered with an error closes the connection, ends the attempts and is reported joined with the attempt's failure. One lost with its connection is no failure of its own, since the end of the session rolled back, and a function's own `Rollback` lost so counts as the connection's end. Only a transaction begun by hand reports it, since nothing of it runs again. `Batch` follows the requests page's recipe and the conventions' [batches](../../spec/Clients/conventions.md#batches), its statements checked first as `protocol.CheckExecute` checks them, and returns a `*BatchError` naming the position (-1 for `BEGIN`, the statement count for `COMMIT`) with the results before it; only a pool of a server group sends one again.

### Subscriptions are an iterator over the routed pushes

`Subscribe`, on a connection, a lease or a pool, runs a `SUBSCRIBE` statement, refusing before it is sent, and on a pool before a connection is leased, one whose [first word](../../spec/Clients/conventions.md#a-statements-first-word) is not `SUBSCRIBE`, and returns a `Subscription` registered on the reader goroutine as its MqlOk is dispatched, before the next frame's events, so its first push is never lost. Its notifications arrive through `Next(ctx)` or `All(ctx)`, an `iter.Seq2[Notification, error]`, a change's instant a `time.Time`, the commit's or, for a version that took effect or ended, the temporal boundary's. It ends and holds its notifications as the conventions' [subscriptions](../../spec/Clients/conventions.md#subscriptions) say, `Next` returning `io.EOF` once the application ended it, and a `SUBSCRIBE` whose context ended but which the server made all the same is ended with `UNSUBSCRIBE` before the call returns the cancellation.

### Telemetry is an interface, implemented by a module of its own

The client module defines `Telemetry`, the hooks it calls: `StartOperation` for each statement and batch, with the conventions' attributes as an `Operation` whose `SpanName` is the conventions' span name ([telemetry](../../spec/Clients/conventions.md#telemetry)), and `Pool`, which reports a pool's connections through a `PoolStats` reader and its create, wait and use times and timeouts, and what the pool met with its servers: the wait for one that fits, the moves between them, the changes of the one that takes writes and the unknown outcomes. Their metrics name no server, database or pool, so every pool counts in the same series. They are methods of the one `PoolTelemetry`, not of an optional second interface, so an implementation that forgot them does not compile. `Config.Telemetry` and `PoolConfig.Telemetry` take an implementation; nil, the default, costs one comparison per statement. `ErrorType` names `error.type` and `db.response.status_code` the same for every implementation. The module `mnemic.io/go/otel`, in `go/otel/`, is the only module that depends on `go.opentelemetry.io/otel`: `otel.New` reports under the instrumentation scope `mnemic.io/go`, whose version is the client's release as the build records it (`mnemic.Version`), to the global providers or the ones its options name.

## Consequences

- A program imports one package for everyday use and reaches the protocol core only when it speaks the raw protocol.
- Statements on one `Conn` from many goroutines share its pipeline: they run one at a time on the server, in order, and an unread result holds up the answers behind it; parallel work opens more connections.
- Every `INT64` is an `int64`, every `DECIMAL` a `Decimal`, and a `DATETIME` a `time.Time` an application can use at once; a `time.Time` from `time.Now()` binds only after `Round(100)`, since it carries nanoseconds.
- A `uint64` parameter is a `DECIMAL`, so a program that binds counts as unsigned integers sees decimal arithmetic on the server; one that wants `INT64` binds an `int64`.
- A `Decimal` holds what the wire holds and no more: arithmetic goes through `Rat` or `Unscaled`, and a result that leaves the type's range is refused when it is made into a `Decimal` again.
- Statements compose through `Builder`, a little more verbose than a tagged template, with the same guarantee that no value becomes text.
- A certificate trusted by its fingerprint is checked for its key's fingerprint and its validity period only, since Go's standard library checks no revocation, and the fingerprint holds through the server's renewals.
- A Go client cannot connect to a server whose certificate holds a key `crypto/tls` cannot use, even when the fingerprint names that key: `crypto/tls` parses every certificate the server presents with `x509` and refuses most such keys before `VerifyConnection` runs. The connection then fails with `crypto/tls`'s own error, never a `*FingerprintError`, which the guide lists for every supported Go release. The server's own certificate, ECDSA on P-256 or RSA of 2048 bits, is never one of them.
- `work` given to `RunTx` may run more than once, so effects outside the database belong after it returns; a statement that failed inside it rolls the whole transaction back, a handled one included, so a read that may fail runs outside it.
- Session state belongs to a lease: a `SET` sent with the pool's own `Exec` is reset when the call returns, so work that spans statements, a migration included, leases a connection.
- A subscription or a result that nobody reads stops its connection reading once its buffer fills, so a pool gives each subscription a connection of its own.
- `MaxConnections` bounds the connections to one server, so a pool of a group of three may hold three times as many, and one watch for each.
- A statement of a pool that follows a group may be sent twice when the first sending certainly did nothing, never when it may have done something; that one is reported as a `*TxOutcomeUnknownError`.
- A program that wants OpenTelemetry imports `mnemic.io/go/otel` and sets `Telemetry`; one that does not compiles no OpenTelemetry code.
- A struct scanned from a `SELECT` list has exactly its columns as fields, so a collection's whole-row type and a projection's type are two types.
- An interface a program declares for a polymorphic value of its own decodes only once a decoder is registered for it; a generated package registers its own.

## Rejected alternatives

- **`database/sql` as the client's API.** Rejected because its arguments are positional `driver.Value`s from a fixed set of types that holds no `DECIMAL` with its scale, no `DATEONLY` or `TIMEONLY` and no `VECTOR`; its pool resets and validates connections by its own rules rather than the conventions page's lease guarantees; and it cancels a statement by closing its connection, which loses a write that completed.
- **A `Conn` that is not safe for concurrent use, as pgx's.** Rejected because the protocol pipelines requests on one connection; serializing them in the client would waste it, and the core already orders them.
- **A `chan Row` per result.** Rejected because a channel bounds rows by count, and rows can be up to 16 MiB each; the buffer bounds them by bytes.
- **A `DECIMAL` as a `*big.Int` and a scale.** Rejected because it allocates for every value and cannot be compared with `==`, while the wire's own form, 96 bits, a scale and a sign, is small, comparable and exact.
- **An own `DateTime` type for `DATETIME`.** Rejected because `time.Time` in a fixed zone holds every value exactly, as the tests verify across the range and every offset, and is what Go programs use.
- **The standard library's `uuid.UUID`.** Not available in Go 1.26, the older release supported; the client's `UUID` converts to it by a plain conversion.
- **Binding a `uint64` as `INT64` when it fits and as `DECIMAL` beyond.** Rejected because the type would follow the value, as the TypeScript client's ADR rejects for numbers.
- **A `Lease` that embeds the `*Conn`.** Rejected because every method of the connection, `Close` included, would stay callable after `Release`, on a connection another holder then leases; a `Lease` forwards the statements and refuses them once released.
- **`Lease.Conn()`, the connection for what a lease does not offer.** Rejected because the `*Conn` it returns outlives the lease and refuses nothing after `Release`, so a program that kept it sends into the next holder's session; the lease offers what the connection offers a holder instead.
- **A gate of the lease's own, a read-write lock or a count of sends in flight that `Release` waits for.** Rejected because its region must reach the handing of the request to the core, which the connection's mutex already guards, so a second lock adds an ordering to keep without adding safety, and a `Release` waiting on it deadlocks behind a hook that releases the lease from inside a send; the holder checked under the connection's own mutex needs no wait.
- **The rules of several servers inside the pool, under its lock.** Rejected because they could then be tested only through connections and timing; as a machine of their own they are played through a million random steps in seconds.
- **A channel to one goroutine that owns the rules, in place of a mutex.** Rejected because an acquire on a server without a group would then cross two goroutines for nothing, and a closed pool would need a protocol of its own to stop the owner.
- **A type of its own for a pool of several servers.** Rejected because whether a server has a group is known only once it answers, and a program should not change when its server gets one.
- **A callback per notification, as the .NET client runs handlers on its read loop.** Rejected for the reason the Python client rejects it: a callback runs on the reader goroutine and holds up every answer of the connection while it runs; an iterator lets the application read where and when it chooses.
- **Dropping notifications, or ending the subscription, when they pile up.** Rejected because losing a notification silently would hide a change the server delivered; stopping the reads hands the pressure back to the server, as a result's rows do.
- **Importing OpenTelemetry in the client module.** Rejected because Go has no optional dependency: every program using the client would pull the OpenTelemetry modules.
- **`golang.org/x/crypto/cryptobyte` for the walk to a certificate's key.** Rejected because it would be the module's first dependency outside the standard library; the walk reads six DER elements, and a reader of its own, as strict as cryptobyte's about lengths, is shorter than the dependency.
- **The fingerprint of `x509.Certificate.RawSubjectPublicKeyInfo`.** Rejected because `x509.ParseCertificate` refuses two of the kit's certificates, an RSA key without the NULL parameters of its AlgorithmIdentifier and a curve given by explicit parameters, before it gives their bytes, and a client passes `fingerprints.json` only when it computes every certificate's fingerprint.
- **The URL's fingerprint apart from `CertificateFingerprint`, read through a method.** Rejected because every other part of a URL is a field of the `Config` it parses into, which a program reads and changes; the field holds the URL's fingerprint, and the URL's own value, kept unexported beside it, is what a changed field is compared with.
- **Lenient struct scanning that leaves unmatched fields at zero and ignores unmatched columns, as `encoding/json` decodes.** Rejected because a column a statement no longer returns would read as a zero value, a loss no error shows, and a renamed field would scan nothing; refusing every mismatch keeps "nothing is lost silently".
- **A method on each polymorphic interface that names its subtypes' types.** Rejected because decoding starts with no value of the interface to call it on, so the decoder is found by the interface's type in a registry instead.
- **The Go release's own `unicode.ToUpper` for names.** Rejected because Go 1.26 carries Unicode 15.0 and Go 1.27 Unicode 17.0, so the same two names would compare differently by release and differently from the server's Unicode 16.0; the core's table does not move with the toolchain.
- **A format-string template, `{}` or `%v`, for statements.** Rejected because a placeholder inside a string literal or a comment would have to be refused or escaped, and an escape is a second syntax inside MQL; the builder's parts need neither.

## Implementation

- `protocol.Conn` (`protocol/conn.go`) and its events (`protocol/events.go`): the state machine, with `protocol.CheckExecute`, a statement's refusal before it is sent; the `Connect`, its features and its session parameters (`protocol/connect.go`); `ServerError`, `ProtocolError`, `ConnectionError` and `RefusedError` (`protocol/errors.go`): its failures.
- `protocol.DecodeResultSchema`, `protocol.NewRowDecoder` (`protocol/schema.go`, `protocol/rows.go`): the result decoders; `protocol.AppendValue`, `protocol.DecodeValue` (`protocol/params.go`): the binding rules and every tag; the frame codecs in `protocol/frames.go`; the framing in `protocol/framing.go`.
- `Decimal`, `DateOnly`, `TimeOnly`, `UUID`, `TimeFromTicks`, `DateTimeTicks` (`protocol/decimal.go`, `protocol/temporal.go`, `protocol/uuid.go`).
- `FoldCase` and the generated `nameCase` table (`protocol/fold.go`, `protocol/namecase_table.go`, `protocol/internal/namecasegen`): names by Unicode 16.0; `protocol.IsBlank` (`protocol/fold.go`): text a page calls blank.
- `mnemic.Conn`, `Connect`, `ConnectConfig` (`conn.go`): the transport goroutines, the heartbeat, cancellation, the row buffer and the routing of pushes in `Conn.dispatch`; `Query`, `Exec`, `Rows`, `Result`, `CanceledError` (`query.go`).
- `Config`, `ParseConfig`, `URLError`, `ErrTimeout` (`config.go`); `ParseFingerprint` and the walk to a certificate's `subjectPublicKeyInfo` (`fingerprint.go`); the TLS setup and `FingerprintError` (`tls.go`); `QuoteName`, `Builder` (`statement.go`); `Scan`, `ScanRow` and the assignment rules (`scan.go`).
- `internal/mql`: bracketed names, what each `[` of a statement opens, and the white space MQL skips.
- `ScanStruct`, `ScanObject`, `QueryAs`, `CollectRows`, `RowsAs`, `RegisterVariants`, `RegisterRowVariants`, `Discriminator`, `Meta`, `Collection` (`structs.go`): rows into structs.
- `Pool`, `PoolConfig`, `Lease`, `PoolStats`, `PoolExhaustedError` (`pool.go`): the pool; `Tx`, `Isolation`, `TxOptions`, `RetryPolicy`, `Batch`, `BatchError` (`tx.go`): transactions, retries and batches; `TxOutcomeUnknownError` (`outcome.go`): unknown commit outcomes; `Subscription`, `Notification` (`subscription.go`): subscriptions.
- `internal/group`: the rules of several servers; `fleet` (`fleet.go`), `serverPool` (`serverpool.go`) and `work` (`again.go`): what carries them out; `Reads`, `ServerAddress` (`servers.go`), `Server`, `NoServerError` (`noserver.go`), `TransactionOutcome` (`again.go`): what a program sees of them.
- `Telemetry`, `Operation`, `PoolInfo`, `PoolTelemetry`, `ErrorType`, `Version` (`telemetry.go`): the hooks; `mnemic.io/go/otel` (`otel/otel.go`): OpenTelemetry.
- `internal/kit`: the conformance kit's loader, comparisons and session replay, for the tests.

## References

- Go, *Go 1.25 Release Notes*: the go-import meta tag's subdirectory. <https://go.dev/doc/go1.25>
- Go, *Range Over Function Types* (Go 1.23) and package `iter`. <https://go.dev/blog/range-functions>
- Go, package `context`, `AfterFunc`. <https://pkg.go.dev/context#AfterFunc>
- Go, package `uuid` (Go 1.27). <https://pkg.go.dev/uuid>
- Go, package `database/sql/driver`, `Value`. <https://pkg.go.dev/database/sql/driver#Value>
- Jack Christensen, *pgx: PostgreSQL Driver and Toolkit*, `Rows`, `Scan`, `NamedArgs`, `CollectRows` and `RowToStructByName`. <https://github.com/jackc/pgx>
- Go, *Fuzzing*. <https://go.dev/doc/security/fuzz/>
- Jack Christensen, *pgxpool*, a native connection pool for Go. <https://pkg.go.dev/github.com/jackc/pgx/v5/pgxpool>
- Marc Brooker, *Exponential Backoff And Jitter*, AWS Architecture Blog, 2015: full jitter. <https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/>
- OpenTelemetry, *Semantic conventions for database client spans and metrics*, version 1.45.0. <https://opentelemetry.io/docs/specs/semconv/database/>
- Unicode Consortium, *Unicode 16.0.0 Character Database*, `UnicodeData.txt`, simple uppercase mappings. <https://www.unicode.org/Public/16.0.0/ucd/>
- Microsoft, *Delimited identifiers*, SQL Server: a `]` inside a bracketed identifier is written `]]`. <https://learn.microsoft.com/sql/relational-databases/databases/database-identifiers>
- Go, package `encoding/json`, `Marshal`: the tag `"-,"` names a field `-`. <https://pkg.go.dev/encoding/json#Marshal>
- OpenTelemetry, *OpenTelemetry-Go*. <https://github.com/open-telemetry/opentelemetry-go>
- Cory Benfield, *Writing I/O-Free (Sans-I/O) Protocol Implementations*. <https://sans-io.readthedocs.io/>
- RFC 9562, *Universally Unique IDentifiers (UUIDs)*. <https://www.rfc-editor.org/rfc/rfc9562>
- C. Evans, C. Palmer and R. Sleevi, RFC 7469, *Public Key Pinning Extension for HTTP*, 2015, section 2.4: the SPKI fingerprint, the SHA-256 of a certificate's `subjectPublicKeyInfo`. <https://www.rfc-editor.org/rfc/rfc7469#section-2.4>
- D. Cooper et al., RFC 5280, *Internet X.509 Public Key Infrastructure Certificate and CRL Profile*, 2008, section 4.1: the elements of `tbsCertificate`. <https://www.rfc-editor.org/rfc/rfc5280#section-4.1>
- ITU-T Recommendation X.690, *ASN.1 encoding rules: BER, CER and DER*, sections 8.1 and 10.1: identifier and length octets, and DER's definite, minimal lengths. <https://www.itu.int/rec/T-REC-X.690>
