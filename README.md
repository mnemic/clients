# Mnemic clients

Client libraries for [Mnemic](https://mnemic.io) in languages other than .NET. Each one sends MQL to a Mnemic server over its wire protocol, as the [Mnemic manual](https://github.com/mnemic/docs) specifies it, and passes the manual's conformance kit.

| Language | Package | Directory |
|---|---|---|
| TypeScript and JavaScript (Node.js, Bun, Deno, Cloudflare Workers) | `@mnemic/client`, and `@mnemic/codegen` for row types | [typescript/](typescript/) |
| Python (CPython 3.11 and later, blocking or asyncio) | `mnemic`, with `mnemic-codegen` for typed models | [python/](python/) |
| Go (the last two Go releases, no dependencies) | `mnemic.io/go`, and `mnemic.io/go/otel` for OpenTelemetry | [go/](go/) |
| Java (Java 21 and later, blocking, made for virtual threads) and Kotlin | `io.mnemic:mnemic-client`, `io.mnemic:mnemic-client-opentelemetry` for OpenTelemetry, `io.mnemic:mnemic-client-kotlin` for coroutines and `io.mnemic:mnemic-codegen` for typed records | [java/](java/) |
| Rust (stable Rust from 1.88, async on tokio or blocking) | `mnemic`, with `mnemic-protocol`, its sans-I/O core, `mnemic-opentelemetry` for OpenTelemetry, and the code generator `mnemic-codegen` | [rust/](rust/) |
| PHP (PHP 8.3 and later, 64-bit, blocking or on fibers) | `mnemic/client`, with its sans-I/O core `Mnemic\Protocol`, OpenTelemetry through `open-telemetry/api` when installed, and the code generator `mnemic-codegen` for typed models | [php/](php/) |

The .NET client ships with Mnemic itself.

## Licence

The clients are licensed under the [Apache License 2.0](LICENSE).
