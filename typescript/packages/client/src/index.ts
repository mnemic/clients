// SPDX-License-Identifier: Apache-2.0
// The entry for Node.js, Bun and Deno, whose connections run over node:net and node:tls.
import { connectWith } from './client/connect.ts';
import type { Connection, ConnectOptions, RuntimeDefaults } from './client/connection.ts';
import { createClientWith, type Client, type ClientOptions } from './client/pool.ts';
import { importOpenTelemetryApi } from './client/telemetry-import.ts';
import { openNodeTransport } from './transport/node.ts';

export * from './api.ts';

const defaults: RuntimeDefaults = { transport: openNodeTransport, loadTelemetry: importOpenTelemetryApi };

/**
 * Opens one connection to a Mnemic server: `tcps://user:password@host:port/database` over TLS, or `tcp://…` over plain TCP. An
 * empty database segment opens a server-level connection. The promise settles once the server accepted the `Connect`.
 */
export function connect(url: string | URL, options: ConnectOptions = {}): Promise<Connection> {
  return connectWith(url, options, defaults);
}

/**
 * Creates a client that pools connections to one server, database, user and TLS setup. It opens no connection until the first
 * call needs one.
 */
export function createClient(url: string | URL, options: ClientOptions = {}): Client {
  return createClientWith(url, options, defaults);
}
