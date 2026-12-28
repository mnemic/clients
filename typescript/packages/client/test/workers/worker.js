// SPDX-License-Identifier: Apache-2.0
// A Worker that runs the client's Workers entry inside workerd against the test server, one scenario per path, and answers
// with what it saw as JSON.
import { connect, createClient, DateTime, Decimal, int32, MnemicBatchError, mql } from '../../dist/workers.js';

function json(value) {
  return new Response(
    JSON.stringify(value, (_, v) => (typeof v === 'bigint' ? `${v}n` : v)),
    { headers: { 'content-type': 'application/json' } },
  );
}

function withDatabase(base, database) {
  const url = new URL(base);
  url.pathname = `/${encodeURIComponent(database)}`;
  return url.toString();
}

const scenarios = {
  async connection(env) {
    const database = `kit_workers_${Date.now().toString(36)}_c`;
    const db = await connect(withDatabase(env.MNEMIC_TEST_URL, database));
    try {
      const ping = await db.ping();
      const databases = await db.execute('LIST DATABASE');
      const rows = await db
        .query(
          mql`FROM SERIES 0 TO 3 [s] SELECT [Value], ${int32(7)} AS [Seven], ${Decimal.parse('1.50')} AS [Dec], ${DateTime.parse('2024-06-15T10:00:00+02:00')} AS [At]`,
        )
        .all();
      return {
        serverVersion: db.serverVersion,
        ping: ping >= 0,
        listKind: databases.kind,
        rows: rows.map((r) => ({ Value: r.Value, Seven: r.Seven, Dec: String(r.Dec), At: String(r.At) })),
      };
    } finally {
      await db.close();
      const server = await connect(withDatabase(env.MNEMIC_TEST_URL, ''));
      await server.execute(`DROP DATABASE [${database}]`);
      await server.close();
    }
  },

  async pool(env) {
    const database = `kit_workers_${Date.now().toString(36)}`;
    const client = createClient(withDatabase(env.MNEMIC_TEST_URL, database), { pool: { maxConnections: 2 } });
    try {
      {
        await using lease = await client.acquire();
        await lease.execute('BEGIN MIGRATION 0');
        await lease.execute('CREATE COLLECTION [Kit].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [N] INT64 NOT NULL)');
        await lease.execute('COMMIT MIGRATION');
      }
      await client.transaction(async (tx) => {
        await tx.execute('INSERT INTO [Kit].[Items] ([Id]: 1, [N]: 1)');
      });
      const batch = await client.batch([
        'INSERT INTO [Kit].[Items] ([Id]: 2, [N]: 2)',
        mql`INSERT INTO [Kit].[Items] ([Id]: ${3}, [N]: ${3n})`,
      ]);
      let batchFailure = null;
      try {
        await client.batch(['INSERT INTO [Kit].[Items] ([Id]: 4, [N]: 4)', 'INSERT INTO [Kit].[Items] ([Id]: 1, [N]: 1)']);
      } catch (error) {
        batchFailure = error instanceof MnemicBatchError ? { index: error.index, code: error.cause.code } : String(error);
      }
      const controller = new AbortController();
      const long = client
        .query('FROM SERIES 0 TO 2000000000 [s] WHERE [Value] < 0 SELECT COUNT(*) AS [N]', undefined, { signal: controller.signal })
        .all();
      setTimeout(() => controller.abort(), 100);
      let cancelled = null;
      try {
        await long;
      } catch (error) {
        cancelled = error.name;
      }
      const ids = (await client.query('FROM [Kit].[Items] ORDER BY [Id] SELECT [Id]').all()).map((r) => r.Id);
      return { batch: batch.map((r) => r.affectedCount), batchFailure, cancelled, ids, stats: client.stats };
    } finally {
      await client.close();
      const server = await connect(withDatabase(env.MNEMIC_TEST_URL, ''));
      await server.execute(`DROP DATABASE [${database}]`);
      await server.close();
    }
  },

  /** Two calls to the servers that `url` names, and how long each took. */
  async severalServers(env, url) {
    const client = createClient(url);
    try {
      const took = [];
      for (let i = 0; i < 2; i++) {
        const began = Date.now();
        await client.execute('WORK');
        took.push(Date.now() - began);
      }
      return { took };
    } finally {
      await client.close();
    }
  },

  async fingerprint(env) {
    try {
      await connect(withDatabase(env.MNEMIC_TEST_TLS_URL, ''), { tls: { fingerprint: '00'.repeat(32) } });
      return { refused: false };
    } catch (error) {
      return { refused: true, name: error.name, message: error.message };
    }
  },

  async urlFingerprint(env) {
    try {
      await connect(`${withDatabase(env.MNEMIC_TEST_TLS_URL, '')}?fingerprint=${'00'.repeat(32)}`);
      return { refused: false };
    } catch (error) {
      return { refused: true, name: error.name, message: error.message };
    }
  },

  async selfSigned(env) {
    try {
      await connect(withDatabase(env.MNEMIC_TEST_TLS_URL, ''));
      return { refused: false };
    } catch (error) {
      return { refused: true, name: error.name, reason: error.reason };
    }
  },
};

export default {
  async fetch(request, env) {
    const { pathname, searchParams } = new URL(request.url);
    const name = pathname.slice(1);
    const scenario = scenarios[name];
    if (scenario === undefined) {
      return new Response(`No scenario ${name}.`, { status: 404 });
    }
    try {
      return json({ ok: true, value: await scenario(env, searchParams.get('url')) });
    } catch (error) {
      return json({ ok: false, name: error?.name, message: String(error?.message ?? error), stack: String(error?.stack ?? '') });
    }
  },
};
