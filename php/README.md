# mnemic/client

The PHP client for [Mnemic](https://mnemic.io), for PHP 8.3 and later on 64-bit builds, without runtime dependencies.

It connects over PHP's own streams and TLS, and one API serves a blocking script, an FPM request and a long-running worker as well as fibers on the Revolt event loop that AMPHP and ReactPHP run on: statements whose values are always parameters and whose rows stream as they are read, cancellation that reports a completed write's outcome, transactions that retry as every Mnemic client retries them, atomic batches, a connection pool that also works with several servers that hold the same data, subscriptions to change and plugin notifications, and OpenTelemetry spans and metrics. Every value decodes exactly into a type that holds it, and rows decode into readonly classes the application writes itself, or that `vendor/bin/mnemic-codegen` generates from a database's catalog as a PSR-4 tree of classes, enums and descriptors. Under it lies the sans-I/O protocol core `Mnemic\Protocol`, which keeps every rule of the protocol the Mnemic manual specifies and passes every vector and replayable scenario of the manual's conformance kit.

Licensed under the Apache License, Version 2.0; see `LICENSE` and `NOTICE`.
