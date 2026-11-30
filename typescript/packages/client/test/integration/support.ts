// SPDX-License-Identifier: Apache-2.0
// The live server the integration tests run against, named by environment variables (AGENTS.md, testing against a server).
// A missing variable fails the tests, never skips them.
import { randomBytes } from 'node:crypto';
import { connect, type Connection, type ConnectOptions } from '../../src/index.ts';

export function required(name: string): string {
  const value = process.env[name];
  if (value === undefined || value === '') {
    throw new Error(`Set ${name} to run the integration tests against a live Mnemic server (see the repository's AGENTS.md).`);
  }
  return value;
}

/** A name unique to this run, usable as a database or user name. */
export function uniqueName(prefix: string): string {
  return `${prefix}_${Date.now().toString(36)}_${randomBytes(4).toString('hex')}`;
}

/** The server URL with another database segment. */
export function withDatabase(base: string, database: string): string {
  const url = new URL(base);
  url.pathname = `/${encodeURIComponent(database)}`;
  return url.toString();
}

/** The server URL with other credentials. */
export function withCredentials(base: string, user: string, password: string): string {
  const url = new URL(base);
  url.username = encodeURIComponent(user);
  url.password = encodeURIComponent(password);
  return url.toString();
}

/** Opens a connection to a database of the plaintext test server, which its sa user creates when it does not exist. */
export function openDatabase(database: string, options?: ConnectOptions): Promise<Connection> {
  return connect(withDatabase(required('MNEMIC_TEST_URL'), database), options);
}

/** Runs work on a server-level connection of the plaintext test server. */
export async function onServer<T>(work: (server: Connection) => Promise<T>): Promise<T> {
  const server = await connect(withDatabase(required('MNEMIC_TEST_URL'), ''));
  try {
    return await work(server);
  } finally {
    await server.close();
  }
}

/** Drops databases a test created. */
export async function dropDatabases(...names: string[]): Promise<void> {
  await onServer(async (server) => {
    for (const name of names) {
      await server.execute(`DROP DATABASE [${name}]`);
    }
  });
}
