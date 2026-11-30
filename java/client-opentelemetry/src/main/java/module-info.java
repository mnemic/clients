// SPDX-License-Identifier: Apache-2.0

/**
 * OpenTelemetry for the Mnemic client: {@link io.mnemic.client.opentelemetry.MnemicTelemetry} reports each operation as
 * a client span and a duration, and each pool's connections, by the database-client semantic conventions with the
 * values the conventions page lists.
 */
@org.jspecify.annotations.NullMarked
module io.mnemic.client.opentelemetry {
    requires transitive io.mnemic.client;
    requires transitive io.opentelemetry.api;
    requires io.opentelemetry.context;

    exports io.mnemic.client.opentelemetry;
}
