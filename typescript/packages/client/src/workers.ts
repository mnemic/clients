// SPDX-License-Identifier: Apache-2.0
// The entry for Cloudflare Workers, whose connections run over cloudflare:sockets. It never imports node:net, so a Workers
// bundler resolves no Node module.
import { connectWith, type Connection, type ConnectOptions, type RuntimeDefaults } from './client/connection.ts';
import { createClientWith, type Client, type ClientOptions } from './client/pool.ts';
import { openWorkersTransport } from './transport/workers.ts';

export * from './api.ts';

const defaults: RuntimeDefaults = { transport: openWorkersTransport, loadTelemetry: null };

/**
 * Opens one connection to a Mnemic server: `tcps://user:password@host:port/database` over TLS, which Workers validates against
 * the public authorities, or `tcp://…` over plain TCP. The promise settles once the server accepted the `Connect`.
 */
export function connect(url: string | URL, options: ConnectOptions = {}): Promise<Connection> {
  return connectWith(url, options, defaults);
}

/** Creates a client that pools connections to one server, database, user and TLS setup. */
export function createClient(url: string | URL, options: ClientOptions = {}): Client {
  return createClientWith(url, options, defaults);
}
