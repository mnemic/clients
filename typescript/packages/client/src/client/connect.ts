// SPDX-License-Identifier: Apache-2.0
// One connection of the application's own. Of several servers it is opened to the one that fits, found as a pool finds it, and stays
// there: nothing follows the group for it afterwards.
import type { GroupServer } from '../groups/group-server.ts';
import { openConnection, resolveSettings, type Connection, type ConnectOptions, type RuntimeDefaults } from './connection.ts';
import { askOf, isPlain } from './server-options.ts';
import { Servers, type ServersHost } from './servers.ts';

const nothing = (): void => undefined;

/** A connection alone keeps none beside it, but for those that checks opened until it is found: one of them may be it. */
function hostOf(kept: Map<GroupServer, Connection>): ServersHost {
  return {
    probe: nothing,
    closeIdle: nothing,
    closeCarrying: nothing,
    forget: nothing,
    retire: nothing,
    changed: nothing,
    keep: (server, connection) => {
      void kept.get(server)?.close();
      kept.set(server, connection);
    },
    hears: (server) => kept.get(server)?.closed === false,
  };
}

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
  const kept = new Map<GroupServer, Connection>();
  const servers = new Servers(settings, hostOf(kept));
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
      {
        signal,
        ready: ({ server, through }) => {
          const connection = through ? undefined : kept.get(server);
          return connection?.closed === false ? connection : null;
        },
      },
    );
    kept.forEach((other, server) => {
      if (other === connection) {
        kept.delete(server);
      }
    });
    connection.onServerReport = null;
    if (reads !== 'writable' && connection.serverReport !== null) {
      // It stays on its server, whose data is as old as the application allows, and current when it allows nothing.
      connection.declares = () => ({ maxStalenessMs: stalenessMs ?? 0, minPosition: -1n });
    }
    return connection;
  } finally {
    await servers.close();
    await Promise.all([...kept.values()].map((unused) => unused.close()));
  }
}
