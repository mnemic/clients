// SPDX-License-Identifier: Apache-2.0
// One connection of the application's own. Of several servers it is opened to the one that fits, found as a pool finds it, and stays
// there: nothing follows the group for it afterwards.
import { openConnection, resolveSettings, type Connection, type ConnectOptions, type RuntimeDefaults } from './connection.ts';
import { askOf, isPlain } from './server-options.ts';
import { Servers, type ServersHost } from './servers.ts';

const nothing = (): void => undefined;

/** A connection alone keeps none beside it, so nothing the rules decide of a pool's concerns it. */
const NO_POOL: ServersHost = {
  probe: nothing,
  closeIdle: nothing,
  closeCarrying: nothing,
  forget: nothing,
  retire: nothing,
  changed: nothing,
};

/**
 * Opens a connection to a Mnemic server with an entry's defaults: `tcps://user:password@host:port/database` over TLS, or
 * `tcp://…` over plain TCP. An empty database segment opens a server-level connection.
 */
export async function connectWith(url: string | URL, options: ConnectOptions, defaults: RuntimeDefaults): Promise<Connection> {
  const settings = resolveSettings(url, options, defaults);
  const { signal } = options;
  if (isPlain(settings.servers)) {
    return openConnection(settings, signal);
  }
  const { reads, stalenessMs } = settings.servers;
  const servers = new Servers(settings, NO_POOL);
  try {
    const { value: connection } = await servers.find(
      askOf(settings.servers, settings.target.database, undefined),
      async (given, moved) => {
        const opened = await servers.open(given, moved);
        if (opened.server !== given.server) {
          await opened.connection.close();
          throw Servers.elsewhere(opened.server);
        }
        return opened.connection;
      },
      (unused) => void unused.close(),
      { signal },
    );
    connection.onServerReport = null;
    if (reads !== 'writable' && connection.serverReport !== null) {
      // It stays on its server, whose data is as old as the application allows, and current when it allows nothing.
      connection.declares = () => ({ maxStalenessMs: stalenessMs ?? 0, minPosition: -1n });
    }
    return connection;
  } finally {
    await servers.close();
  }
}
