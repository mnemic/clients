# The PHP client

## Context

PHP applications reach Mnemic through the `mnemic/client` Composer package in `php/`. The [client architecture](client-architecture.md) fixes what every client shares: a sans-I/O protocol core under thin transports, the pinned manual as the specification and its kit as the test, exact values, fail-closed decoding, and values that reach a statement only as parameters. PHP adds its own forces. Most PHP runs as a blocking process per request (FPM, the CLI) or as a long-lived worker that blocks between requests (FrankenPHP, RoadRunner), while event-loop servers (AMPHP v3, ReactPHP through Revolt) run many tasks in one process on fibers, which suspend a call without changing its signature, so PHP has no async colouring to pick between. PHP's int is a 64-bit integer only on a 64-bit build. Its float is a binary64, so no PHP type holds a binary32 apart from a binary64. Its strings are bytes, so a `STRING` and a `BYTES` value are the same PHP type. Its `\DateTimeInterface` stops at microseconds and at an offset in seconds, and PHP has no decimal, no UUID and no civil date or time of day of its own. `mbstring`, `iconv` and `intl` are extensions a PHP build may leave out, and `intl` answers with whatever ICU it was built against; `bcmath` and `gmp` are optional too. PCRE, `hash`, `json` and the stream functions are always compiled in. A Composer package is installed from Packagist, which reads a package's version from its tag. PHP's streams give a socket, TLS through OpenSSL and `stream_select`, all non-blocking on request; its name resolution blocks and takes no timeout, and only the optional `sockets` extension resolves a name to every IPv6 and IPv4 address in the resolver's order. PHP's OpenSSL streams validate a server against the Windows certificate store on Windows and against OpenSSL's default locations elsewhere, and expose no revocation list, OCSP request or stapled answer. Nothing runs in a PHP process between calls but an event loop's callbacks, and under FPM no object outlives the request that made it.

## Decision

### One package for the PHP releases with security support, on 64-bit builds

`mnemic/client` is one Composer library, the namespace `Mnemic\` autoloaded by PSR-4 from `src/`, for PHP 8.3 and later: every release php.net gives security fixes as it is built, 8.3, 8.4, 8.5 and 8.6. PHP 8.2's security support ends on 31 December 2026, before this package's first release, so the oldest supported release is 8.3, whose typed class constants the code uses. Every file declares `strict_types=1`, every class is final, and every value type is a `readonly` class. A 64-bit build is required: `src/bootstrap.php`, which Composer's `files` autoload runs, refuses to load the package where `PHP_INT_SIZE` is not 8, since an `INT64` decodes into PHP's int. The version is `Mnemic\Version::VERSION`, which `scripts/release.py` writes from `versions.json`; `composer.json` holds none, since Composer takes it from the tag.

### No runtime dependency

`composer.json` requires PHP, `ext-hash`, `ext-json` and `ext-pcre`, the extensions every PHP build compiles in, and suggests `ext-openssl` for `tcps://`, `ext-sockets` to resolve a host to every address, `revolt/event-loop` for `RevoltWaiter` and `open-telemetry/api` for `Telemetry\OpenTelemetry`, none loaded unless the application uses the class that needs it. Text is checked without `mbstring`, `iconv` or `intl`: strict UTF-8 is PCRE's `//u`, blank is Unicode's White_Space set exactly, and names compare by the repository's Unicode 16.0 table; PHPStan's disallowed calls refuse those extensions' functions throughout, the tests included, and `setlocale` everywhere but the test that holds the client to every locale. No locale changes what the client reads or writes: no pattern uses PCRE's `\d` or `\s`, whose bytes beyond ASCII follow the locale's tables, and no message the locale's `%f`. `Decimal` computes with its own unsigned integer of 32-bit limbs (`Internal\Natural`), so neither `bcmath` nor `gmp` is needed.

### A public sans-I/O core, for blocking code and fibers alike

`Mnemic\Protocol\ClientProtocol` is the protocol core and is public, as the Python, Go and Rust cores are: requests are queued, the bytes to write taken from it and the bytes read fed to it, each call returning the events it caused, and it keeps every rule of the protocol pages ([protocol](../../spec/Protocol/README.md)). It opens no socket, starts no fiber and reads no clock, and `RequestFailed::$written` says whether a request the connection's end failed had reached the stream.

### One connection runtime, two waiters

`Mnemic\Connection` runs the core over a PHP stream through an internal `Link`. Nothing reads in the background: a call that needs the connection to progress, an answer, the next row or the next notification, runs it until what it waits for arrived, routing every frame it reads on the way. Between reads and writes, which never block, the connection waits through its `Transport\Waiter`, the one thing that differs between a process and an event loop: `SelectWaiter`, the default, blocks the process in `stream_select`; `RevoltWaiter` suspends the calling fiber on the Revolt event loop, which AMPHP v3 runs on and ReactPHP reaches through its adapter, other fibers running meanwhile, on other connections or on the same one, whose statements pipeline. Both run the same calls over the same core, so a statement is one blocking-looking call everywhere PHP runs and no API comes in a second, asynchronous form. A waiter is an interface an application may implement for another loop.

The client reads nothing in a destructor or a generator's cleanup, under every waiter and on every PHP release, since PHP 8.3 corrupts memory while the client decodes in a generator's cleanup that a destructor runs, and nothing shows the fault needs a fiber. A row loop left early, rows dropped, a transaction dropped open, a lease given back and a subscription's loop left early write what they must, without reading; their answers are read by whatever runs the connection next, by the pool before it leases the connection again, or, under a waiter that runs a loop, by the loop at once through `Waiter::defer`. PHP 8.3 lets no fiber switch while a destructor runs, so the Revolt waiter blocks there through a fallback waiter, the select waiter by default. The heartbeat pings whenever a call waits, and under `RevoltWaiter` an unreferenced timer pings a connection nothing waits on; under `SelectWaiter`, which runs no timers, an idle connection the server closed is found by the pool's probe or by the next statement's read before it writes.

### Connections and TLS

`Connection::connect` reads the URL by the connection page's grammar and opens within the conventions' bounds ([defaults](../../spec/Clients/conventions.md#defaults)), each a `ConnectionFailedException` caused by a `TimeoutException` when it passes. PHP resolves a name only by a call that takes no timeout, so the connect timeout bounds the attempts to connect and not a lookup that hangs, which the guide says. A name is resolved through ext-sockets' `getaddrinfo` to every address, and the addresses race as RFC 8305 has it, each attempt an asynchronous connect; without ext-sockets PHP's own connect resolves the name and tries its addresses in turn. TLS is 1.2 or 1.3 alone, asked for and checked after the handshake, through PHP's OpenSSL streams. Without a fingerprint the chain is validated for the URL's host or the options' `serverName`: on Windows against the Windows certificate store, unless `php.ini`'s `openssl.cafile` or `openssl.capath` names authorities, which OpenSSL then validates against; elsewhere by OpenSSL's default locations, and where a build's OpenSSL finds no certificate there, by the first CA bundle of the distributions' places Go's `crypto/x509` lists, so the default verifies the server on every build; `caFile` or `caPath` replace the system's authorities. A host that is an address sends no server name and is checked by the client against the certificate's IP addresses, never its common name, which PHP's own check falls back to.

A fingerprint follows the conventions ([certificate fingerprints](../../spec/Clients/conventions.md#certificate-fingerprints)): `Internal\CertificateFingerprint` walks the DER of the certificate the server presented, which `openssl_x509_export` writes as PEM, to its `subjectPublicKeyInfo`, never hashing the key `openssl_pkey_get_details` writes again, and `Internal\TlsTrust` alone decides, for a connection, a pool and the code generator, what the URL's fingerprint and the options give together. A client certificate and its key, PEM files with an optional passphrase, serve mutual TLS. Revocation is checked as far as PHP can check it without a dependency, which the guide states: a certificate validated through the Windows certificate store is checked along its chain, its root excepted, online, since PHP asks `CertGetCertificateChain` for revocation checking and keeps every error `CertVerifyCertificateChainPolicy` reports, so a revoked certificate and one whose revocation cannot be determined are both refused, as the .NET client refuses them; every other certificate, validated against a CA file or path, on another platform or trusted by its fingerprint, is checked for none, since PHP's OpenSSL streams expose no CRL, OCSP or stapled answer.

### Statements, rows and templates

`Session` is what a `Connection` and a pool's `Lease` share: `execute` returns a statement's `Outcome`, and `query` its `Rows` once the answer began, an `IteratorAggregate` read once whose `as` decodes each row into a model as it streams ([models](#rows-decode-into-models-through-a-decoder-that-checks-their-shape)). The client offers no first-row or scalar helper, as no other client does beyond its typed rows. PHP has no tagged template, so a statement composed of parts goes through `StatementBuilder` (`Statement::builder()`), as Go's `Builder` and Java's `Statement.builder()`: it numbers its values as the conventions' [statements from templates](../../spec/Clients/conventions.md#statements-from-templates) do and reads the statement once through the client's one `Scanner`, refusing a value where no parameter can stand and a name where MQL reads no name. Every value stays a parameter; no value is ever text.

### Cancellation follows the committed-outcome rule

A statement is cancelled by its timeout, by its `CancelHandle`, which another fiber, a timer or a signal handler cancels, or by leaving its rows' iteration early, and the client settles it by the conventions' [cancellation](../../spec/Clients/conventions.md#cancellation) and the requests page's table, a cancellation reported as a `CancelledException`, or a `RequestTimeoutException` for a timeout. `Rows::close` reads the answer to its terminal frame before it returns; a loop left by `break` or an exception, which PHP ends in a generator's cleanup, reads nothing there, leaving the answer to the waiter's loop or to whatever runs the connection next, whose grace starts then, and `outcome` reports what the server did. Rows dropped unread are read to their terminal frame and dropped the same way, their outcome lost.

### Transactions retry as the deciding failure says, and batches follow the recipe

`begin` returns a `Transaction` once its `BEGIN TRANSACTION` was answered, with `Isolation::Snapshot` or `Isolation::Serializable` when asked; `commit` after a failed statement rolls back and throws that failure, and a transaction dropped open is rolled back by a `ROLLBACK` written as it is dropped. `runTransaction` retries exactly as the conventions' [retrying transactions](../../spec/Clients/conventions.md#retrying-transactions) decide, as the Go and Java functions do, its full-jitter backoff suspending only its fiber. A `ROLLBACK` answered with an error, or one by hand that is lost, is thrown as a `RollbackFailedException`, which holds the attempt's failure, named first and its previous, and the rollback's, and answers with the attempt's error class and code, read through its previous exceptions as the retry reads them. `batch` follows the requests page's recipe and the conventions' [batches](../../spec/Clients/conventions.md#batches): a failure is a `BatchException` at its index, and a batch its own timeout or handle cancelled throws the `CancelledException` itself, as the Java and Python clients throw it, until a `COMMIT` is in doubt or something is saved.

### A pool with the conventions' lease guarantees

`Pool` holds connections of one URL and one `PoolOptions` and gives every lease the conventions' guarantees ([connection pools](../../spec/Clients/conventions.md#connection-pools)), with the conventions' defaults; a `Transaction` begun on a lease holds it, so a lease nothing else holds is released only with the transaction. Giving a lease back reads nothing, since a lease dropped in a destructor gives it back: the ResetSession is written then and read by the pool before it leases the connection again, on the loop at once under `RevoltWaiter` and otherwise by the next acquire. Under a waiter that runs no other fiber nothing could give a connection back meanwhile, so an acquire of an exhausted pool fails at once rather than waiting out its timeout, and idle connections are evicted as the pool is used, every eviction interval by an unreferenced timer under `RevoltWaiter`. The pool lives in its process: under PHP-FPM it lives one request, opening connections as that request needs them, while a long-running worker keeps its pool across requests.

### Subscriptions are an iterator over the routed pushes

`subscribe` runs a `SUBSCRIBE` statement, refusing before it is sent, and on a pool before a connection is leased, one whose [first word](../../spec/Clients/conventions.md#a-statements-first-word) is not `SUBSCRIBE`, and returns a `Subscription` routed as its MqlOk is read, before the next frame's events. Its notifications are the core's `ChangeNotification` and `PluginNotification`, read by `next` with a timeout, which leaves the subscription open when the wait ends first, or by iterating, and it ends and holds its notifications as the conventions' [subscriptions](../../spec/Clients/conventions.md#subscriptions) say. A fiber that sends a request, or reads a subscription at its bound, wakes the fiber that runs the connection with its reads paused, so under `RevoltWaiter` one fiber consumes a subscription while others run statements on the same connection.

### Telemetry is an interface, implemented over the OpenTelemetry API

`Telemetry\Telemetry` receives each operation, with the conventions' attributes and values ([telemetry](../../spec/Clients/conventions.md#telemetry)), and each pool's `PoolTelemetry`; `ErrorType::of` names `error.type` and `db.response.status_code` the same for every implementation, as the Go client's `ErrorType` does. `Telemetry\OpenTelemetry` implements it over the `open-telemetry/api` package, to the global providers or the ones given, under the instrumentation scope `mnemic/client` at `Version::VERSION`. A connection without telemetry costs one comparison per statement and loads no OpenTelemetry class.

### Values decode into types that hold them exactly

| MQL type | PHP |
|---|---|
| `BOOL` | `bool` |
| `INT8`, `INT16`, `INT32`, `INT64` | `int` |
| `FLOAT32`, `FLOAT64` | `float`, which holds every binary32 value exactly, its bits as the wire gives them |
| `DECIMAL` | `Mnemic\Decimal`: the unscaled magnitude below 2^96, the scale and the sign, so `1.0` and `1.00` differ and so do `0.00` and `-0.00`; `equals` as the bytes, `compareTo` by value; exact text both ways, `rescale` and `toInt` refusing what they would change unless given a `RoundingMode` |
| `GUID` | `Mnemic\Uuid`: 16 bytes in RFC 9562 order, ordered as its bytes |
| `DATETIME` | `Mnemic\DateTime`: UTC ticks of 100 ns and the offset in minutes; `equals` by both, `sameInstant` and `compareTo` by the instant first |
| `DATEONLY`, `TIMEONLY` | `Mnemic\DateOnly`, the day number; `Mnemic\TimeOnly`, ticks since midnight |
| `STRING` | `string`, strict UTF-8 |
| `BYTES` | `Mnemic\Bytes`, the bytes unchanged |
| `VECTOR` | `Mnemic\Vector`: 1 to 32,768 finite binary32 components held in floats |
| `OBJECT` | an array of the fields in schema order; a polymorphic object holds its base fields and then its subtype's |
| `ARRAY` | a list, empty for an empty array and never null for one; no element is ever null |
| a pinned reference | `Mnemic\PinnedReference`: the key (an int, a string, a `Uuid` or `Bytes`) and the revision |
| NULL | `null` |

A row is a `Row`, its values by column name or position, with `extension`, a polymorphic collection's subtype fields read from its envelope. Conversions to and from PHP's own types are explicit and exact, each refusing what it would change unless given a `RoundingMode`, whose cases are PHP 8.4's `\RoundingMode`'s.

### A PHP type decides the tag

| PHP value | Binds as |
|---|---|
| `null` | NULL |
| `bool` | `BOOL` |
| `int` | `INT64`, PHP's one integer type |
| `float` | `FLOAT64` |
| `string` | `STRING`; text that is not strict UTF-8 is refused |
| `Bytes` | `BYTES` |
| `Decimal`, `Uuid`, `DateTime`, `DateOnly`, `TimeOnly`, `Vector` | `DECIMAL`, `GUID`, `DATETIME`, `DATEONLY`, `TIMEONLY`, `VECTOR` |
| any `\DateTimeInterface` | `DATETIME`, when `DateTime` holds it exactly |
| `Typed` | the type it names, refusing a value no exact conversion makes of it; `float32` sends the `FLOAT64` holding the same value |
| anything else | refused with `ValueException`: arrays, objects and pinned references are MQL text with parameters for their scalars, and a program binds a PHP enum's `value`, never the enum |

The tag never depends on the value: an int is an `INT64` however small.

### Names, text and the Unicode tables

Names compare as the result-schema page compares them, by Unicode 16.0's simple uppercase mappings with U+0131 and U+017F kept, from `src/Protocol/NameCaseTable.php`, which `scripts/generate-name-case.php` writes from the repository's shared `unicode/name-case-16.0.0.txt` and a unit test holds equal to it. The client compares, hashes, sorts and keys no `STRING` value without regard to case, so it folds no value, as the TypeScript client folds none; only the code generator lowers names, by its own table ([PHP code generation](php-codegen.md#names-php-reads-as-written)). `Mnemic\Mql\BracketedName` writes and reads bracketed names, and `Mnemic\Mql\Scanner` is the client's one reader of MQL text; every rule they follow is of ASCII characters, so they read UTF-8 byte by byte. `Mnemic\ConnectionUrl` reads a URL by the connection page's grammar, a bracketed host by the client's own parser of RFC 4291's text forms.

### Rows decode into models through a decoder that checks their shape

A model is a class whose constructor's parameters are its fields: one an application writes itself, whose parameters need no attribute their own name and type do not already give, or the final readonly class of promoted parameters the [generator](php-codegen.md) writes. `Mnemic\Model\Decoder` reads it once per process by reflection and decodes rows, `OBJECT` values and a query's rows as they stream by the conventions' [decoding rows into models](../../spec/Clients/conventions.md#decoding-rows-into-models), refusing with a `ShapeException` that names where a row differs. A parameter's PHP type gives its field, and `#[Field]` what the type leaves open, such as an integer narrower than `INT64` or an `ARRAY`'s levels. Values are held to their types by their PHP values, as the Python client's decoder holds them, since PHP decodes every integer type to `int` and both float types to `float`, and a `Row` carries no schema. A polymorphic model is an interface, or an abstract class, carrying `#[Variants]`, which lists its classes, since PHP cannot list an interface's implementations, each carrying `#[Subtype]` with its subtype's name. `#[Collection]` names a model's collection, and `Mnemic\Model\Meta` is the model of the `Meta` column.

### A session's start, its answers and a commit in doubt

`Internal\ConnectPlan` alone joins the session parameters of the URL and the options and refuses them, or a Connect that fits no frame, before a socket opens, for a pool when it is made. `onStatementAnswered` is a closure in the options, so no answer comes before it is there; it runs as the connection reads, which refuses its statements. `TransactionOutcomeUnknownException` is one class whatever class was answered, since PHP inherits from one class: no `catch` of a class's own exception takes it, and `isRetryable` says no. The core decides what a refused Connect goes again without, so the kit tests it.

### Errors

Every exception the client throws for a database reason implements `Mnemic\Exception\MnemicException`, so one `catch` takes them all. A server's answer is a `ServerException` with its `errorClass`, `errorCode` and `sessionState`, one subclass per error class, `SessionTerminatedException` a `CancellationException` and `SessionEndedException` a `TransientException`, so a retry catches a class alone. The connection's failures tell what a request's outcome is: `ConnectionLostException` a written request whose outcome is unknown, `ConnectionClosedException` one that never reached the server, `ConnectionFailedException` a connection that could not be opened, with `CertificateException` for a certificate refused, and `ProtocolException` a server that broke the protocol. A Connect the server refuses, a wrong password among the reasons it does not tell apart, is the `UserException` of `AUTHENTICATION_FAILED`, since the server was reached and answered. `InvalidOperationException` refuses a call the connection's state does not allow, and `ValueException`, `UrlException` and `NameException` refuse values, URLs and names before anything is sent, the latter two with the kit's rule.

### Tooling and conformance

The dev tools are Composer dev dependencies: PHPUnit, PHPStan at level max with bleeding edge, its strict, deprecation and PHPUnit rules and spaze's disallowed calls, PHP-CS-Fixer with PER Coding Style 3.0 and its risky rules, and `revolt/event-loop` and `open-telemetry/api` for the tests that need them. `composer.lock` is committed and names each tool's commit, and the tools are installed from their repositories at those commits, which git checks against their hashes, since the archives Packagist names carry no checksum; PHPStan, for which Packagist names no repository, is compared with its commit after its archive is installed. The lock is resolved on PHP 8.3, so PHPUnit 12 runs the tests on every release, and the published package leaves it out. PHPStan remembers no getter's answer across a call, since a connection's state changes while a call waits, and analyses for PHP 8.3 to 8.6 from one run. Its suite tests every supported release, with ext-sockets and on 8.3 without it, and checks and installs the Composer archive of `php/`; the package is released through the mirror `mnemic/client-php` ([releases](releases.md)). The kit tests read `spec/Protocol/Conformance/` when they run. The offline tests run the runtime against an in-process server whose statements are commands, as the Go tests' engine is, under both waiters; the integration suite fails, never skips, without its servers, and runs the guide's examples, the manual's `Clients/PHP/` pages, as written; the fuzz tests are seeded, so they replay from their seed on every supported release.

## Consequences

- One core serves a blocking process and a fiber-based server, so a protocol fix lands once, and a program moving to an event loop changes its waiter, not its calls.
- A 32-bit PHP cannot load the package at all, rather than lose `INT64` values.
- `Decimal`, `DateTime`, `DateOnly`, `TimeOnly`, `Bytes`, `Vector` and `Uuid` are types an application meets where it expected PHP's own; converting is one explicit call, which refuses rather than rounds unless asked.
- A byte string binds as `BYTES` only wrapped in `Bytes`, and a float is held to a `FLOAT32`'s value only through `Typed::float32`, which sends it as the `FLOAT64` of that value, since no parameter tag carries a `FLOAT32`; a plain string is `STRING` and a plain float `FLOAT64`.
- The client answers the same on every PHP build and under every locale: no Unicode table, case function, address parser or locale of the platform decides anything, but the statement builder's judgement of a letter or a digit touching a value, which PCRE's Unicode properties make, as each other client's builder takes its runtime's.
- Every row is decoded and validated in PHP as it arrives, so throughput is what the interpreter decodes.
- Every run of the suite uses the same code of every dev tool, on every PHP release, until someone renews the lock; PHPUnit 13 waits until PHP 8.3 is dropped.
- A source install clones each tool's whole history, which some keep binaries in, so the first one is slow.
- A statement is one blocking call wherever PHP runs; on an event loop a connection given the Revolt waiter suspends only its fiber, while one left on the default waiter blocks the whole loop for its waits.
- Rows are read as they are iterated, so a result read slowly holds the server, not the memory; a wait for a later answer on the same connection reads, and holds, an earlier result's unread rows.
- Under the default waiter nothing runs between an application's calls: an idle connection sends no heartbeat, a pool evicts idle connections as it is used, and an acquire of an exhausted pool fails at once rather than waiting for a release that cannot come.
- A query's iteration left early by `break` or an exception costs no round trip before the code after the loop runs, while `Rows::close` costs it before it returns; a dropped transaction's `ROLLBACK`, a lease's reset and a subscription's `UNSUBSCRIBE` are read after their destructor returned too.
- Without a loop, the rows of a pool's query dropped unsettled close their connection, whose answer is still pending when its lease goes back, and so does a lease given back with a transaction's `ROLLBACK` unanswered; a pool reuses neither.
- On Windows a certificate an authority vouches for is refused when its revocation cannot be determined, so a client behind a firewall that blocks the authorities' CRL and OCSP endpoints passes the authority as a `caFile`, which OpenSSL validates without revocation, as it validates against `php.ini`'s `openssl.cafile` or `openssl.capath` when either is set; elsewhere, and for a certificate trusted by its fingerprint, nothing checks revocation.
- The lookup of a host name blocks, and an event loop with it, and one that hangs holds the connect past `connectTimeout`, which PHP cannot bound. Without ext-sockets PHP lists only a name's IPv4 addresses, so of its IPv6 ones no more than the first is tried, the one PHP's own connect takes. The attempts themselves never block.
- On PHP 8.3 what the application itself waits for in a destructor, an acquire or a statement, blocks the event loop for its round trip rather than suspend its fiber; the client's own cleanups wait for nothing there.
- Under PHP-FPM the pool reuses connections within a request, not across requests.
- A program that wants OpenTelemetry installs `open-telemetry/api` and passes `new Telemetry\OpenTelemetry()`; one that does not loads no OpenTelemetry code.

## Rejected alternatives

- **PHP 8.2 as the oldest release.** Rejected: its security support ends on 31 December 2026, before this package's first release, and the code uses 8.3's typed class constants.
- **PHP 8.4 as the oldest release**, for PHPUnit 13, property hooks and asymmetric visibility. Rejected: 8.3 has security support to the end of 2027, and the readonly classes and methods do what hooks would.
- **Reading the answers of the client's cleanups in the destructor or the generator's cleanup**, blocking on PHP 8.3 and suspending the fiber from 8.4, or only under the select waiter. Rejected: on PHP 8.3 a cleanup that a destructor ran decoded a 64 KiB read into a frame reader whose buffer PHP had freed, while the bytes on the wire and those `fread` returned were whole; nothing shows the fault needs a fiber.
- **Draining a connection given back with a request awaiting its answer before its next lease.** Rejected: the conventions close it, so that nothing one user sent reaches the next, and only a lease given back with state, whose reset the pool reads before the next lease, is kept.
- **A second, asynchronous API of promises or futures** (ReactPHP promises, AMPHP futures). Rejected: fibers suspend a blocking-looking call inside an event loop, so a promise API would split every call in two and colour the application's functions for nothing.
- **`mbstring`, `iconv` or `intl` for text.** Rejected: each is an extension a PHP build may lack, and `intl`'s and `mbstring`'s case tables follow the Unicode version they were built with; PCRE's strict UTF-8 check and the repository's table answer the same everywhere.
- **`bcmath`, `gmp` or a decimal library for `DECIMAL`.** Rejected: the extensions are optional and a library is a runtime dependency, while a magnitude below 2^96 at a scale of at most 28 needs only limb arithmetic.
- **`\DateTimeImmutable` for `DATETIME` and `TIMEONLY`.** Rejected: it holds microseconds, so reading a value and writing it back would change it, and its offset may carry seconds.
- **A plain string for `BYTES`.** Rejected: a PHP string is bytes either way, so the binding could not tell `BYTES` from `STRING`, and a decoded value would bind back as text.
- **A list of floats for `VECTOR`.** Rejected: a list could equally be an `ARRAY`, which no parameter carries, and a binary64 component that is no binary32 value would round silently.
- **The SHA-256 of the certificate's whole DER encoding as its fingerprint.** Rejected for the conventions' hash of the `subjectPublicKeyInfo`: the whole certificate's hash changes at every renewal, while the key's stays until the operator rotates it.
- **The key `openssl_pkey_get_details` writes, hashed as the fingerprint's bytes.** Rejected: OpenSSL writes the key it parsed again, which may differ from the bytes the certificate holds, such as an RSA AlgorithmIdentifier without its NULL or a curve given by explicit parameters, and the kit's `fingerprints.json` holds such certificates; the DER walk hashes what the certificate holds.
- **`filter_var` or `inet_pton` for the IPv6 host.** Rejected: both answer as the platform's C library does, so two machines could read one URL differently.
- **nikic/php-fuzzer for coverage-guided fuzzing.** Rejected: it runs as a campaign outside the test gate, and under its instrumenting include interceptor every run of each target crashed on PHP 8.6, while the seeded fuzz tests run inside PHPUnit on every supported release.
- **No `composer.lock`, so each PHP resolves its newest tools.** Rejected: it would run PHPUnit 13 from PHP 8.4, but two runs could use different code, and nothing would check what was downloaded.
- **PHPStan's `reportPossiblyNonexistentGeneralArrayOffset`.** Rejected: the decoders index lists by positions their compiled layouts prove, and proving each again would cost a check per value of every row.
- **A reader fiber or loop callback per connection that reads in the background.** Rejected: it exists only on an event loop, so a blocking process would need a second transport, and reading ahead of the application fills memory with rows nobody asked for yet; reading when a call waits gives backpressure on both waiters with one transport.
- **Persistent sockets (`STREAM_CLIENT_PERSISTENT`) to keep connections across FPM requests.** Rejected: the socket outlives the core that knows its request identifiers, session state and routes, so a later request would reuse identifiers on a connection whose session it cannot see, which the protocol closes the connection for.
- **Choosing the Revolt waiter whenever the Revolt package is installed or a fiber is running.** Rejected: neither says an event loop is running the fiber, and a waiter chosen behind the application's back could suspend a fiber nothing resumes; the application names its waiter, once, in its options.
- **`amphp/socket`, `react/socket` or `amphp/dns` for the transport.** Rejected: each is a runtime dependency, and each ties the client to one loop, while PHP's streams under a waiter serve the blocking process and every loop Revolt drives.
- **Waiting out the acquire timeout of an exhausted pool under the default waiter.** Rejected: no other code runs while the process blocks, so the wait could only end in `PoolExhaustedException`, ten seconds later.
- **The OpenTelemetry SDK as a dev dependency for the telemetry tests.** Rejected: it requires a PSR-18 HTTP client and HTTP discovery, a dozen packages for tests that need only what the API's interfaces receive, which doubles of them record.
- **Models matched to their columns exactly.** Rejected for MQL's own comparison of names, which every client's decoder follows by the conventions: a column MQL calls the same name as a field fills it.
- **Holding values to the result schema's types rather than to their PHP values.** Rejected because a `Row` carries no schema and an `OBJECT` value is an array, so a decoder of rows and values alike checks what it is given, as the Python client's does.
- **A model's fields declared by a static descriptor method rather than by its constructor's parameters and attributes.** Rejected because a hand-written model would repeat every field twice, and PHP's attributes on promoted parameters are where PHP's own libraries declare what a field maps to.
- **A first-row or scalar helper on `Rows`.** Rejected: no other client offers one beyond its typed rows, which decode into a model an application writes or generates, and `toList()[0]` and a column read say the same.
- **Throwing a `BatchException` for a batch the caller's timeout or handle cancelled.** Rejected for the Java and Python clients' form: the cancellation is the caller's own, thrown as itself, when nothing of the batch committed.
- **A format string with placeholders, `sprintf`-like or `{}`, for statements.** Rejected for the reason the Go client rejects it: a placeholder inside a string literal or a comment would need an escape, a second syntax inside MQL; the builder's parts need none.
- **Throwing the attempt's own exception after a failed `ROLLBACK`, with the rollback's attached**, so a `catch` of its class would still take it. Rejected: a PHP exception takes its previous exception only when it is made, and `ServerException`'s constructor is final, so the attempt's exception can neither be given the rollback's afterwards nor be remade without losing its trace; `RollbackFailedException` holds both, as the Python and TypeScript clients' combined errors do.
- **Enum cases named in PascalCase for `MqlType` and `ParameterTag`.** Rejected: naming each case as MQL names the type (`MqlType::DATETIME`) makes the case's name the type's MQL name, with no second spelling.

## Implementation

- `Mnemic\Protocol\ClientProtocol`, with `FrameReader`, `ClientFrames`, one class per server frame, the events under `Event\`, `Parameters`, `Schema\SchemaDecoder`, `RowDecoder` and `Text` over `NameCaseTable` — the sans-I/O core.
- `Mnemic\Decimal` over `Internal\Natural`, `Uuid`, `DateTime`, `DateOnly` and `TimeOnly` over `Internal\Calendar`, `Bytes`, `Vector`, `PinnedReference` and `Typed` — the value types; `Mnemic\Version` and `src/bootstrap.php` — the version and the 64-bit check.
- `Mnemic\ConnectionUrl` — the URL grammar; `Mnemic\Mql\BracketedName` and `Scanner` — MQL's name and statement-text rules.
- `Mnemic\Connection`, `ConnectionOptions`, `SessionParameter`, `StatementAnswer`, `TlsOptions`, `Session`, `Outcome`, `Rows`, `CancelHandle`, `Statement` and `StatementBuilder` — the connection and its statements; `Internal\Link` and `Pending` — the I/O over the core and the cancellation table; `Internal\Socket` — the stream, the addresses and TLS; `Internal\TlsTrust` and `Internal\CertificateFingerprint` — whom a connection trusts and the fingerprint's walk.
- `Transport\Waiter`, `SelectWaiter` and `RevoltWaiter` — the waiters.
- `Transaction`, `RetryPolicy`, `Internal\TransactionRunner`, `Attempt` and `Failures` — transactions and the retry rules; `Pool`, `PoolOptions`, `Lease` and `Internal\PoolWait` — the pool; `Subscription` — subscriptions.
- `Telemetry\Telemetry`, `ErrorType` and `Telemetry\OpenTelemetry` — telemetry.
- `Mnemic\Model\Decoder` and its attributes — models; `Mnemic\Exception\*` — the exceptions; `Mnemic\Codegen\*` and `bin/mnemic-codegen` — the code generator ([PHP code generation](php-codegen.md)).
- `tests/Support/Engine` and `EngineWaiter` — the in-process server of the offline tests; `tests/Guide/GuideTest` — the guide's examples.

## References

- PHP, *Supported Versions*. <https://www.php.net/supported-versions.php>
- PHP RFC, *Fibers*. <https://wiki.php.net/rfc/fibers>
- Revolt, *The event loop for PHP*: `EventLoop::getSuspension`, `onReadable`, `onWritable`, `delay`, `repeat` and `unreference`. <https://revolt.run/>
- Cory Benfield, *Writing I/O-Free (Sans-I/O) Protocol Implementations*. <https://sans-io.readthedocs.io/>
- PHP-FIG, *PSR-4: Autoloader*. <https://www.php-fig.org/psr/psr-4/>
- PHP-FIG, *PER Coding Style 3.0*. <https://www.php-fig.org/per/coding-style/>
- PHPStan, *Rule Levels* and *Config Reference*. <https://phpstan.org/user-guide/rule-levels>
- RFC 9562, *Universally Unique IDentifiers (UUIDs)*. <https://www.rfc-editor.org/rfc/rfc9562>
- RFC 4291, *IP Version 6 Addressing Architecture*, section 2.2, the text forms of an address. <https://www.rfc-editor.org/rfc/rfc4291#section-2.2>
- Howard Hinnant, *chrono-Compatible Low-Level Date Algorithms*: `days_from_civil` and `civil_from_days`. <https://howardhinnant.github.io/date_algorithms.html>
- Unicode, *UnicodeData.txt* of Unicode 16.0.0. <https://www.unicode.org/Public/16.0.0/ucd/UnicodeData.txt>
- PHP, *Socket context options* and *SSL context options*: `tcp_nodelay`, `verify_peer`, `peer_name`, `SNI_enabled`, `capture_peer_cert`, `local_cert`, `crypto_method`. <https://www.php.net/manual/en/context.ssl.php>
- PHP source, `ext/openssl/xp_ssl.c`: the Windows certificate store's verification with `CERT_CHAIN_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT`, the default verify paths elsewhere, and the SNI and peer-name rules. <https://github.com/php/php-src/blob/PHP-8.3/ext/openssl/xp_ssl.c>
- Microsoft, *CertVerifyCertificateChainPolicy*: revocation errors of the SSL policy without the ignore flags. <https://learn.microsoft.com/windows/win32/api/wincrypt/nf-wincrypt-certverifycertificatechainpolicy>
- Go, `crypto/x509` `root_linux.go`: the CA bundles of the Linux distributions. <https://go.dev/src/crypto/x509/root_linux.go>
- RFC 6066, *Transport Layer Security (TLS) Extensions*, section 3: no server name for an address. <https://www.rfc-editor.org/rfc/rfc6066#section-3>
- C. Evans, C. Palmer and R. Sleevi, RFC 7469, *Public Key Pinning Extension for HTTP*, 2015, section 2.4: the SHA-256 of the DER `SubjectPublicKeyInfo`, which `Internal\CertificateFingerprint` computes. <https://www.rfc-editor.org/rfc/rfc7469#section-2.4>
- RFC 5280, *Internet X.509 Public Key Infrastructure Certificate and CRL Profile*, section 4.1: the `tbsCertificate` fields the DER walk passes over. <https://www.rfc-editor.org/rfc/rfc5280#section-4.1>
- Marc Brooker, *Exponential Backoff And Jitter*, AWS Architecture Blog, 2015: full jitter. <https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/>
- OpenTelemetry, *Semantic conventions for database client spans and metrics*, version 1.45.0, and *OpenTelemetry PHP*, the `open-telemetry/api` package. <https://opentelemetry.io/docs/specs/semconv/database/>
