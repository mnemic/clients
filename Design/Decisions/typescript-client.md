# TypeScript client

## Context

The [client architecture](client-architecture.md) asks every client for exact values, a sans-I/O protocol core and no runtime dependencies. JavaScript runs in several runtimes that differ in what they offer beneath the language: Node.js, Bun and Deno provide `node:net` and `node:tls`, Cloudflare Workers runs no native module and opens sockets only through its own API, and the packaging ecosystems are npm, which publishes compiled JavaScript, and JSR, which publishes TypeScript source. The language has one number type, an IEEE 754 binary64, so it cannot hold every `INT64` and has no integer type to bind with; `bigint` holds any integer exactly but does not mix with `number` in arithmetic. It has no decimal type, its `Date` holds whole milliseconds without an offset, and Temporal, which holds nanoseconds, a fixed offset and plain dates and times, is shipping runtime by runtime.

## Decision

### One package, ESM, in strict TypeScript, with no runtime dependency

The client is one package, `@mnemic/client`, an ECMAScript module written in strict TypeScript that ships its declarations. It lives in an npm workspace at `typescript/`, the package in `typescript/packages/client/`. Its source imports its own modules with their `.ts` names, which the compiler rewrites to `.js` for npm, so the same source is the JSR package, and its declarations are written without inference across files (`isolatedDeclarations`), as JSR requires. It runs on Node.js 22.12 and later, Bun, Deno and Cloudflare Workers, and depends on no package at run time.

### A core of plain ECMAScript under replaceable transports

The protocol core, the value types and the public connection use only ECMAScript and `TextEncoder`/`TextDecoder`; lint rules keep the core and the values free of I/O, timers, clocks and process state. A transport is the one seam beneath them: it opens a byte stream to a host and port, plain or inside TLS, and the connection reads from it only when it wants more bytes, which is how a slow consumer slows the server. The package has two entries with the same API, chosen by export conditions: `workerd` and `worker` resolve to the Workers entry, whose transport runs over `cloudflare:sockets`, and `node`, `bun`, `deno` and `default` to the entry whose transport runs over `node:net` and `node:tls`; neither entry reaches the other's socket module, so a Workers bundle resolves no Node module. JSR exports the two entries as `.` and `./workers`.

TLS is 1.2 or 1.3 only. Over `node:tls`, a `tcps://` connection trusts the operating system's roots where the runtime exposes them, or the certificate authorities the caller names, or a certificate fingerprint, from `tls.fingerprint` or the URL's `?fingerprint=`, as the conventions' [certificate fingerprints](../../spec/Clients/conventions.md#certificate-fingerprints) say; a client certificate serves mutual TLS. The client cuts the bytes it hashes out of `getPeerCertificate().raw` by walking its DER, never through `KeyObject.export`, which encodes the key anew and would hash an RSA AlgorithmIdentifier without its NULL, or a curve given by explicit parameters, otherwise than the certificate writes it. Workers runs TLS itself and validates the certificate against the public authorities for the host it connects to; it exposes no certificate to its caller, so a fingerprint cannot be checked there, nor another authority trusted, nor a client certificate presented, and the Workers transport refuses those options rather than ignore them. A server with a self-signed certificate is reachable from Workers only through a certificate a public authority issued for it or a path that terminates TLS for it.

### Values decode into types that hold them exactly

| MQL type | JavaScript |
|---|---|
| `BOOL` | `boolean` |
| `INT8`, `INT16`, `INT32`, `FLOAT32`, `FLOAT64` | `number`, which holds each exactly |
| `INT64` | `bigint`, whatever the value |
| `DECIMAL` | `Decimal`: an unscaled `bigint` and a scale, the scale and the sign of a zero kept, so `-0.00` prints as `-0.00`; text in and out, `equals` by value, scale and the sign of a zero, as the bytes, `compare` by value |
| `DATETIME` | `DateTime`: UTC ticks of 100 ns as a `bigint` and the offset in minutes |
| `DATEONLY` | `DateOnly`: the day number |
| `TIMEONLY` | `TimeOnly`: ticks since midnight as a `bigint` |
| `GUID` | its lowercase hyphenated text |
| `STRING` | `string` |
| `BYTES` | `Uint8Array` |
| `VECTOR` | `Float32Array` |
| `OBJECT`, a row | a plain object of its fields in schema order |
| `ARRAY` | an array |
| a pinned reference | `PinnedReference`: the key and the revision |
| `NULL` | `null` |

No conversion passes a `DECIMAL` through a binary float. A conversion to a type that holds less, a `DateTime` to a `Date` or from a Temporal value with nanoseconds, a `Decimal` to a smaller scale, a number to a `FLOAT32`, refuses a value it would change unless the caller names a rounding mode, in Temporal's names. Temporal conversions use the runtime's `globalThis.Temporal`; their signatures name Temporal's own types where the program declares them and the few members the client reads where it does not, so a program compiles whether or not its TypeScript knows Temporal.

### A number binds as a FLOAT64

A parameter's MQL type follows its JavaScript type and never its value: a `number` binds as `FLOAT64`, a `bigint` as `INT64`, a `string` as `STRING`, a `boolean` as `BOOL`, a `Date` or `DateTime` as `DATETIME`, a `Decimal` as `DECIMAL`, a `DateOnly` or `TimeOnly` as its type, a `Uint8Array` as `BYTES`, a `Float32Array` as `VECTOR` and `null` as the NULL tag. `int8`, `int16`, `int32`, `int64`, `float32`, `float64` and `guid` bind a value with an explicit type, and each checks its value when it is made; `float32` sends the `FLOAT32` value it holds as the `FLOAT64` that holds it exactly, since no parameter tag carries a `FLOAT32`.

A number is binary64 whatever digits it was written with, so `FLOAT64` is the type that holds every number exactly and the one a number reads back as: a value round-trips with its type. MQL takes an integer-valued `FLOAT64` wherever an integer goes, in an integer field or key, `LIMIT` and `SKIP`, and a function's count, and refuses a fractional one there with `INVALID_VALUE`; a key compared with an integer-valued `FLOAT64` still uses its index. Arithmetic with a `FLOAT64` parameter is the binary64 arithmetic the JavaScript expression would do, so `${3} / 2` is 1.5 on the server as in JavaScript, where an `INT64` 3 divides to 1.

### Names compare by Unicode 16.0

The client compares names without regard to case, a result schema's field names and discriminator values, by Unicode 16.0's simple uppercase mappings with U+0131 and U+017F kept, from the repository's shared table `unicode/name-case-16.0.0.txt`, which `scripts/generate-name-case.ts` embeds as `src/protocol/name-case.ts`, and never by the runtime's own case functions, whose Unicode version varies by runtime and release. `sameName` exports that comparison, which the code generator matches catalog names and selections by. The client compares, hashes, sorts and keys no STRING value without regard to case, so it embeds no table of the value fold.

### Every value is a parameter

A statement reaches the server as text and parameters, and a value only as a parameter. The `mql` tagged template turns each interpolation into a named parameter as the conventions' [statements from templates](../../spec/Clients/conventions.md#statements-from-templates) number them, skipping every `@pN` the template's own code uses by its exact name, since parameter names are case-sensitive, and composes an interpolated `mql` statement into its own with its values still parameters. It reads its text by the lexer's rules and the syntax page's five rules for what a `[` opens, so an interpolation may stand inside an array literal; it refuses one where no parameter can stand, and a composed statement whose tokens where it stands are not the tokens it reads as alone, such as a name a `[` after `:` would open as an array or text a `-` before it would turn into a comment. `identifier(...parts)` writes names into a template as text, and `parseIdentifier` reads such text back into its parts, never splitting at a `.` or `]` inside a name; the code generator reads the catalog's names and writes its descriptors' through the two. Text with `@name` parameters and an object or map of their values is the other form.

### White space by the rule of its reader

The client reads white space by the two rules of the conventions' [white space](../../spec/Clients/conventions.md#white-space), each through one function. Statement text is read by one scanner, which the template, what a `[` opens, the telemetry's operation name and the subscription's check read through, and the client splits and trims no statement. Text a page calls blank is blank by Unicode's White_Space set alone through `isBlank`, never by JavaScript's `\s` or `trim`, which add U+FEFF and leave out U+0085.

### The connection

`connect(url, options)` opens a `tcp://` or `tcps://` URL by the grammar every client shares, an absent user or password `null` beside an empty one, and refuses a URL that breaks the grammar before any socket opens, with a `MnemicUrlError`, a `TypeError` naming the rule it breaks as the kit's `urls.json` names them; `parseConnectionUrl` reads a URL, its fingerprint as its 64 digits in upper case. It opens within the conventions' bounds ([defaults](../../spec/Clients/conventions.md#defaults)) and settles once the server accepted the `Connect`. The `node:net` transport races the addresses a host name resolves to as RFC 8305 has it; Workers resolves the name, opens the TCP connection and runs TLS in one step, a single attempt that the first two bounds together bound. The URL's host is the TLS server name, and a host that is an IP address is sent as none, unless `tls.serverName` names another, which the certificate is then checked for and which Workers, validating for the host it connects to, refuses. The client checks no certificate's revocation, neither a CRL nor OCSP nor a stapled response, which Node.js, Bun and Deno offer no way to check without an added dependency; Workers validates the certificate itself and does not say what it checks.

A connection runs `query`, whose rows stream as an async iterator from a bounded buffer with the result schema and the end beside them, and `execute`, which returns the whole answer. Leaving a query's iteration early cancels the rest of its answer. `query<R>` types its rows as the `R` the caller names, which the client does not check, an index of values by default; `rowDecoder` holds each row to an application's own type ([rows decode into an application's own types](#rows-decode-into-an-applications-own-types-through-a-decoder-that-checks-their-shape)), the same types [TypeScript code generation](typescript-codegen.md) can write from the catalog. The connection closes with `close()` or at the end of an `await using` block.

### Rows decode into an application's own types through a decoder that checks their shape

`rowDecoder` makes the model decoder of an application's own type from the shape of its rows, a `RowShape`: each column's MQL type, whether it may be NULL, an enum's member values and, for an object, an array or a polymorphic value, the shapes of what it holds, with a polymorphic collection's discriminator and each subtype's own fields; `metaShape` is the shape of the `Meta` column every collection's row has. The descriptors the [generator](typescript-codegen.md) writes decode through it too. It decodes by the conventions' [decoding rows into models](../../spec/Clients/conventions.md#decoding-rows-into-models), names compared by the client's `foldCase`, and refuses another row with a `MnemicRowShapeError` naming the first place it differs. The decoder returns a row whose every column, at every depth, has its field's exact name as it is, typed as the model, and any other as a copy keyed by the model's names, leaving the row it was given unchanged, so a model's keys are its fields' names whatever case the columns had. The row's order and the shape's order are their objects' orders of keys, in which JavaScript puts integer-like keys, such as `0` or `12`, before the others whatever order they were set in. No element is ever NULL, so the type `FieldShape` refuses a nullable element and `rowDecoder` refuses a shape that declares one at any depth.

### Cancellation follows the committed-outcome rule

Every statement takes an `AbortSignal`, and the client settles a cancelled statement by the conventions' [cancellation](../../spec/Clients/conventions.md#cancellation), the protocol core marking the answer it reports as cancellation: rows of a query and an error of class `Cancellation` reject with the signal's reason, and a statement withdrawn unwritten by leaving its query's iteration early rejects with an `AbortError`, the client's own failure, since no server answered it. A promise the caller abandons without cancelling settles nothing on the wire: `execute` and `all()` read their answer to its end in the background and the connection stays usable, while a query stream nobody reads or closes holds its connection once its buffer is full, as a slow reader's does.

### One pool per client

`createClient(url, options)` makes a `Client` that pools connections for that one URL and set of options and gives every lease the conventions' guarantees ([connection pools](../../spec/Clients/conventions.md#connection-pools)), with the conventions' defaults; two clients share no connection, and no pool exists that a client did not make. `acquire()` leases a connection to one holder until it is released, at the end of an `await using` block or with `release()`, and `query`, `execute`, `transaction` and `batch` on the client lease one for their call. A `Lease` is a handle of its own beside its connection and hands out no connection, and the client's own calls run on the connection they leased without reading it from the lease. A transaction or a batch run on a lease reads whether its lease was given back right before it sends, in the same turn of the event loop, which is what makes the lease's return atomic with every request made through it, as the conventions grant a client whose tasks take turns. The pool's release also ends the transaction or batch scope the connection held, so the next holder may start one of its own while the one given back still settles.

### Subscriptions are an async iterator over the routed pushes

`subscribe(statement)`, on a connection, a lease or a client, runs a `SUBSCRIBE` statement, refusing one whose [first word](../../spec/Clients/conventions.md#a-statements-first-word) is not `SUBSCRIBE` before it is sent and before a client's pool leases a connection for it, and returns a `Subscription`: the core routes the identifier with the kind its `MqlOk` names before it reads the next frame, and the subscription is registered in the same step, so the first push can follow the answer at once. Its notifications, typed by kind, arrive through `for await`, a change's instant a `DateTime`; leaving the loop early, `unsubscribe()` and the end of an `await using` block send `UNSUBSCRIBE`, which stays retryable when it fails, and `ended` settles as the iteration ends. It ends and holds its notifications as the conventions' [subscriptions](../../spec/Clients/conventions.md#subscriptions) say. A `SUBSCRIBE` cancelled by its signal whose subscription the server made all the same is ended with `UNSUBSCRIBE` before the call rejects.

### Transactions and batches run as the requests page prescribes

`transaction(work, { isolation, retry, signal })`, on a connection, a lease or a client, sends `BEGIN TRANSACTION` with the isolation asked for and runs `work` only once it was answered. It sends `COMMIT` only after `work` resolved and every statement `work` sent, awaited or not, succeeded, and sends `ROLLBACK` otherwise, so a statement failure rolls the transaction back even when `work` caught it. It retries as the conventions' [retrying transactions](../../spec/Clients/conventions.md#retrying-transactions) decide; a statement the client never sent decides by where the client stopped it (`Delivery`), never by whether the connection had ended meanwhile, a signal's withdrawal of it counting as `work`'s own failure. A client's `transaction` keeps its lease between attempts while the connection lives. What the transaction throws once it stops is the error `work` threw, when it threw one, and otherwise the failure that decided. A written `ROLLBACK` that failed closes the connection and throws a `MnemicRollbackFailedError`, an `AggregateError`, JavaScript's own form for several failures, whose `errors` hold the attempt's failure first and whose `cause` is that failure, and which answers as that failure would, its `errorClass` and `code` the failure's, `null` when the failure is no `MnemicError`, as the conventions require of the error a failed `ROLLBACK` returns.

`batch(statements)` follows the requests page's recipe and the conventions' [batches](../../spec/Clients/conventions.md#batches): the first failure, or the batch's signal, cancels the statements written and unanswered, withdraws those not written, reads the answers, rolls back when the session still holds the transaction and throws a `MnemicBatchError` naming the failing position (-1 for `BEGIN`, the statement count for `COMMIT`) with the answers before it, or the signal's reason. A batch does not retry.

### OpenTelemetry is an optional peer

`@opentelemetry/api` is an optional peer dependency. The client imports it, by a name no bundler resolves, when the options do not pass it and do not turn telemetry off; where the package is absent it records nothing and makes no attribute or span, and a Workers bundle passes the API in the options, since it has no package to import at run time. Telemetry follows the conventions' [telemetry](../../spec/Clients/conventions.md#telemetry), under the instrumentation scope `@mnemic/client` with the client's release as its version, each statement a span that is the child of the active context. An application's signal that aborted with a `TimeoutError`, such as `AbortSignal.timeout()`, settled without a server error is `Timeout`, and any other abort `Cancelled`; a transport of the application's that rejects with an error of its own is wrapped in a `MnemicConnectionError` and reports `ConnectionFailed`. A statement refused on a lease given back, or on a transaction or batch it made, is recorded on the leased connection's telemetry, and a call the pool did lease for has the span of the statement its connection sends, so the pool's wait is `db.client.connection.wait_time`, never part of an operation. `db.query.text` is recorded only when the options ask for it.

### Errors

A failure the server reports is a `MnemicError` with its class, code and session state. A refused URL is a `MnemicUrlError`, and a row that does not have the shape a model's decoder holds it to a `MnemicRowShapeError`, both `TypeError`s. A protocol fault is a `MnemicProtocolError`, whose `category` names the rule the frame broke in the conformance kit's terms, and a failure of the socket, TLS or the connection's end a `MnemicConnectionError`; on a request either says whether it was never sent or whether its outcome is unknown. A transaction's failure whose `ROLLBACK` failed too is a `MnemicRollbackFailedError`, which answers with the failure's class and code ([transactions and batches](#transactions-and-batches-run-as-the-requests-page-prescribes)).

### A session's start, its answers and a commit in doubt

`sessionParameters` is a list of `{ name, value, optional }` rather than a record, since each says whether it is optional, and joins the URL's when the settings are resolved, before a socket opens, so a pool's connections all give the same ones and a later change to the list reaches none. `onStatementAnswered` is a function in the options, as a Worker has no emitter every runtime shares. The connection calls it synchronously as it reads an answer's terminal frame, so a value is there when the promise the caller awaits settles, and an async handler's rejection is dropped as what a handler throws is. `MnemicTransactionOutcomeUnknownError` and `MnemicSessionEndedError` are `MnemicError`s, so code that decides by `errorClass` and `code` goes on deciding so; `isRetryableError` says no for an unknown outcome whatever its class. What a Connect goes with once more after a refusal is the core's decision, reported as an event, so the session scenarios test it.

## Consequences

- Statements type the same however their values change: a parameter that is a whole number one call and a fraction the next is a `FLOAT64` both times.
- Arithmetic between an `INT64` column and a number parameter is `FLOAT64` arithmetic, which rounds above 2^53; a caller who needs exact integer arithmetic binds a `bigint` or `int64(n)`. `EXPECTED REVISION` takes no `FLOAT64`, so a revision binds as the `bigint` the client read it as.
- Every `INT64`, counts and revisions included, is a `bigint`, and does not mix with `number` without a conversion the caller writes.
- A result that nobody reads stops its connection reading once its buffer fills, the answers behind it included; a reader reads a result to its end or leaves it.
- A program that wants Temporal on a runtime without it installs one as `globalThis.Temporal`.
- The core and every test that needs no server run on any of the runtimes.
- `work` given to `transaction` may run more than once, so effects outside the database belong after it returns; a statement failure the server answered inside it rolls back the whole transaction, a caught one included, so a read that may fail runs outside it, while a statement the client refused before sending it, caught, leaves the transaction to commit.
- Session state belongs to a lease: a migration or `SET` sent with a client's own `execute` is reset when the call returns, so work that spans statements leases a connection.
- A Workers application reaches a server only through a certificate a public authority issued, or over plain TCP.
- A transaction on a connection or a lease whose connection fails is not run again, since it has no other connection; a client's runs again on a new one when the connection ended before its `COMMIT` was written, and keeps its lease between attempts that a retryable error decided while the connection lives.
- A subscription that is not read stops its connection reading once its buffer fills, so a client gives each subscription a connection of its own; one made on a lease holds up that lease's other answers.

## Rejected alternatives

- **A safe integer as `INT64`, any other number as `FLOAT64`.** Rejected because the type would follow the value: the same parameter divides as an integer when it happens to be whole (`3 / 2` is 1) and as a float when it does not, a projection of it decodes to a `bigint` or a `number` by its value, and `-0` would lose its sign. MongoDB's Node.js driver binds a whole number as `Int32` and any other as `Double`, and users meet schema validations that refuse the whole value of a `double` field and `$type` queries that miss them. With MQL taking an integer-valued `FLOAT64` wherever an integer goes, `FLOAT64` costs nothing at those places.
- **Neo4j's split, in which a number binds as a float and an integer needs a wrapper.** That is the rule taken here; Neo4j users met it as Cypher refusing a float for `LIMIT` and other integer positions, which MQL does not refuse. Its other half, decoding every integer into an `Integer` object, is rejected for `bigint`, which the language now has.
- **Untyped parameters the server types from their context, as postgres.js sends a number.** Not available: every Mnemic parameter carries its tag.
- **An `INT64` as a `number` when it is safe and a `bigint` otherwise.** Rejected because a column's values would decode into two types, and code written against the small values breaks on the large ones.
- **A decimal library such as decimal.js or big.js.** Rejected because it would be a runtime dependency, and those libraries normalize away the scale the protocol keeps as part of the value.
- **A process-wide pool keyed by connection options, as the .NET client's `TcpTransportPool.Default`.** Rejected because it is state no caller owns: two bundles of one program would hold two pools anyway, and a pool its owner made is one a request handler or a Worker can close with it.
- **Committing when `work` caught a statement's failure.** MQL leaves a transaction committable after a failed read, but the requests page sends `COMMIT` only after a successful answer to every statement, and the client cannot tell a failed read from a failed write; it rolls back.
- **Throwing the attempt's own error after a failed `ROLLBACK`, with the rollback's attached**, so `instanceof MnemicError` would still hold. Rejected because JavaScript has no form for attaching one error to another already made: `cause` is the error's own and may be taken, and `SuppressedError` names the cleanup's failure first and is missing from Node.js 22; an `AggregateError` that answers with the attempt's class and code keeps both as they are, as the Python and PHP clients' combined errors do.
- **Importing `@opentelemetry/api` statically.** Rejected because a bundler would then require the package, which is optional.
- **A CommonJS build beside the module.** Rejected because every supported runtime loads ECMAScript modules, and a dual package can load twice and split its classes, so an `instanceof` check fails.

## Implementation

- `ProtocolConnection` (`src/protocol/connection.ts`): the sans-I/O state machine.
- `decodeResultSchema`, `compileRowPlan` and `decodeRow` (`src/protocol/schema.ts`, `src/protocol/rows.ts`): the result decoders.
- `writeParameterValue` (`src/protocol/parameters.ts`): the number rule and every tag.
- `Decimal`, `DateTime`, `DateOnly`, `TimeOnly`, the typed parameters (`src/values/`).
- `mql` and `Statement` (`src/client/statement.ts`); `connect` and `Connection` (`src/client/connection.ts`).
- `bracketName`, `parseIdentifier`, `sameName`, `tokensOf`, `scanTokens` and `leadingWord` (`src/client/brackets.ts`): names in brackets, what each `[` opens, and the client's one scanner of MQL text; `isBlank` (`src/protocol/fold.ts`): blank by the protocol's white space.
- `runTransaction`, `retryTransaction` and `runBatch` (`src/client/transaction.ts`): transactions, retries and batches; `Delivery` (`src/client/connection.ts`): whether a statement was sent and, when not, why, which an attempt is decided by.
- `Client` and `Lease` (`src/client/pool.ts`): the pool.
- `Subscription` (`src/client/subscription.ts`): subscriptions and their notifications.
- `parseConnectionUrl` and `MnemicUrlError` (`src/client/url.ts`): the URL grammar.
- `foldCase` (`src/protocol/fold.ts`) over `NAME_CASE_16_0` (`src/protocol/name-case.ts`): names by Unicode 16.0.
- `rowDecoder` and `metaShape` (`src/client/decode.ts`): the decoders an application's own types and generated models, subtypes included, decode through.
- `Telemetry` (`src/client/telemetry.ts`): spans and metrics.
- `openNodeTransport` (`src/transport/node.ts`) and `openWorkersTransport` (`src/transport/workers.ts`) behind the `Transport` contract (`src/transport/transport.ts`), bound by the entries `src/index.ts` and `src/workers.ts`.
- `normalizeFingerprint` and `subjectPublicKeyInfoOf` (`src/transport/fingerprint.ts`): the fingerprint grammar and the walk to the bytes it hashes; `certificateFingerprint` (`src/transport/node.ts`): their SHA-256; `trustOf` (`src/client/connection.ts`): the URL's fingerprint and the options' combined.

## References

- Neo4j, *JavaScript Driver Manual: Data types*, numbers and `neo4j.int`. <https://neo4j.com/docs/javascript-manual/current/data-types/>
- MongoDB, *js-bson*, how a JavaScript number serializes as `Int32` or `Double`. <https://github.com/mongodb/js-bson>
- postgres.js, *Types*: parameters the server types from their context. <https://github.com/porsager/postgres#types>
- TC39, *Temporal*. <https://tc39.es/proposal-temporal/docs/>
- JSR, *About slow types*. <https://jsr.io/docs/about-slow-types>
- TypeScript 5.7, *Path rewriting for relative paths* (`rewriteRelativeImportExtensions`). <https://www.typescriptlang.org/docs/handbook/release-notes/typescript-5-7.html>
- Cloudflare, *TCP sockets* (`cloudflare:sockets`). <https://developers.cloudflare.com/workers/runtime-apis/tcp-sockets/>
- C. Evans, C. Palmer and R. Sleevi, *Public Key Pinning Extension for HTTP*, RFC 7469, 2015, section 2.4: the SHA-256 of a certificate's `subjectPublicKeyInfo`, the fingerprint `src/transport/fingerprint.ts` cuts out. <https://www.rfc-editor.org/rfc/rfc7469#section-2.4>
- D. Cooper et al., *Internet X.509 Public Key Infrastructure Certificate and CRL Profile*, RFC 5280, 2008, section 4.1: the `tbsCertificate` fields the walk passes. <https://www.rfc-editor.org/rfc/rfc5280#section-4.1>
- OpenTelemetry, *Semantic conventions for database client spans and metrics*. <https://opentelemetry.io/docs/specs/semconv/database/>
- Marc Brooker, *Exponential Backoff And Jitter*, AWS Architecture Blog, 2015: full jitter. <https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/>
