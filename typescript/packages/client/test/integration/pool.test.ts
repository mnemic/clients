// SPDX-License-Identifier: Apache-2.0
// The pool, transactions, batches and cancellation against a live server.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { createClient, MnemicBatchError, MnemicPoolExhaustedError, mql, SessionState, type Client, type Lease } from '../../src/index.ts';
import { leasedConnection } from '../../src/client/pool.ts';
import { dropDatabases, required, uniqueName, withDatabase } from './support.ts';

const database = uniqueName('kit_pool');
let client: Client;

function count(id: number): Promise<bigint | null> {
  return client
    .query(mql`FROM [Kit].[Counters] WHERE [Id] = ${id} SELECT [N]`)
    .all()
    .then((rows) => (rows[0]?.['N'] as bigint | undefined) ?? null);
}

beforeAll(async () => {
  client = createClient(withDatabase(required('MNEMIC_TEST_URL'), database), { pool: { maxConnections: 4, healthCheckBypassWindow: 0 } });
  // A migration is session state, so it runs on one lease; a lease returned with one open would roll it back.
  await using lease = await client.acquire();
  await lease.execute('BEGIN MIGRATION 0');
  await lease.execute('CREATE COLLECTION [Kit].[Counters] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [N] INT64 NOT NULL)');
  await lease.execute('COMMIT MIGRATION');
});

afterAll(async () => {
  await client.close();
  await dropDatabases(database);
});

describe('the pool against a live server', () => {
  it('resets a session that holds settings before the connection serves again', async () => {
    const first = await client.acquire();
    const connection = leasedConnection(first);
    const set = await first.execute("SET STATEMENT TIMEOUT '30s'");
    expect(set.sessionState & SessionState.Settings).toBe(SessionState.Settings);
    await first.release();
    const second = await client.acquire();
    expect(leasedConnection(second)).toBe(connection);
    expect(second.holdsSessionState).toBe(false);
    expect((await second.query('FROM SERIES 0 TO 1 [s] SELECT [Value]').summary()).sessionState).toBe(0);
    await second.release();
  });

  it('runs calls on connections it leases and gives back, within its size', async () => {
    const results = await Promise.all(
      Array.from({ length: 20 }, (_, i) => client.execute(mql`INSERT INTO [Kit].[Counters] ([Id]: ${i}, [N]: ${0n})`)),
    );
    expect(results.every((r) => r.affectedCount === 1n)).toBe(true);
    expect(client.stats.size).toBeLessThanOrEqual(4);
    expect(client.stats.leased).toBe(0);
  });

  it('sends nothing of a transaction once its lease was given back, so the next holder’s session sees none of it', async () => {
    const small = createClient(withDatabase(required('MNEMIC_TEST_URL'), database), { pool: { maxConnections: 1 } });
    const lease = await small.acquire();
    const connection = leasedConnection(lease);
    let next = null as Lease | null;
    const running = lease.transaction(async (tx) => {
      await tx.execute('INSERT INTO [Kit].[Counters] ([Id]: 300, [N]: 1)');
      await lease.release();
      next = await small.acquire();
      expect(leasedConnection(next)).toBe(connection);
      await next.execute('BEGIN TRANSACTION');
      await next.execute('INSERT INTO [Kit].[Counters] ([Id]: 301, [N]: 1)');
      await expect(Promise.resolve().then(() => tx.execute('INSERT INTO [Kit].[Counters] ([Id]: 302, [N]: 1)'))).rejects.toThrow(
        /lease was released/,
      );
    });
    // Its COMMIT is refused: sent, it would have committed the next holder's transaction.
    await expect(running).rejects.toThrow(/lease was released/);
    const held = next ?? expect.unreachable();
    expect(held.sessionState & SessionState.Transaction).toBe(SessionState.Transaction);
    await held.execute('ROLLBACK');
    await held.release();
    await small.close();
    expect([await count(300), await count(301), await count(302)]).toEqual([null, null, null]);
  });

  it('refuses an acquire once its timeout passes with every connection leased', async () => {
    const small = createClient(withDatabase(required('MNEMIC_TEST_URL'), database), { pool: { maxConnections: 1, acquireTimeout: 50 } });
    const held = await small.acquire();
    await expect(small.acquire()).rejects.toBeInstanceOf(MnemicPoolExhaustedError);
    await held.release();
    await small.close();
  });
});

describe('transactions against a live server', () => {
  it('commits the work, and rolls back work that throws', async () => {
    await client.transaction(async (tx) => {
      await tx.execute('INSERT INTO [Kit].[Counters] ([Id]: 100, [N]: 1)');
    });
    expect(await count(100)).toBe(1n);
    await expect(
      client.transaction(async (tx) => {
        await tx.execute('INSERT INTO [Kit].[Counters] ([Id]: 101, [N]: 1)');
        throw new Error('changed my mind');
      }),
    ).rejects.toThrow('changed my mind');
    expect(await count(101)).toBeNull();
  });

  it('runs a transaction again after a write-write conflict, so both increments land', async () => {
    await client.execute('INSERT INTO [Kit].[Counters] ([Id]: 200, [N]: 0)');
    const aWrote = Promise.withResolvers<undefined>();
    const bFailed = Promise.withResolvers<undefined>();
    let bAttempts = 0;
    const a = client.transaction(async (tx) => {
      await tx.execute('UPDATE [Kit].[Counters] SET ([N]: [N] + 1) WHERE [Id] = 200');
      aWrote.resolve(undefined);
      await Promise.race([bFailed.promise, new Promise((resolve) => setTimeout(resolve, 5_000))]);
    });
    const b = client.transaction(
      async (tx) => {
        bAttempts++;
        if (bAttempts === 1) {
          await aWrote.promise;
        }
        try {
          await tx.execute('UPDATE [Kit].[Counters] SET ([N]: [N] + 1) WHERE [Id] = 200');
        } catch (error) {
          bFailed.resolve(undefined);
          throw error;
        }
      },
      { retry: { maxAttempts: 10, initialDelay: 20, maxDelay: 200 } },
    );
    await Promise.all([a, b]);
    expect(bAttempts).toBeGreaterThanOrEqual(2);
    expect(await count(200)).toBe(2n);
  });
});

describe('batches against a live server', () => {
  it('commits every statement, or none when one fails', async () => {
    const results = await client.batch([
      'INSERT INTO [Kit].[Counters] ([Id]: 300, [N]: 1)',
      mql`INSERT INTO [Kit].[Counters] ([Id]: ${301}, [N]: ${1n})`,
      ['INSERT INTO [Kit].[Counters] ([Id]: @id, [N]: 1)', { id: 302 }],
    ]);
    expect(results.map((r) => r.affectedCount)).toEqual([1n, 1n, 1n]);
    const failure = await client
      .batch([
        'INSERT INTO [Kit].[Counters] ([Id]: 310, [N]: 1)',
        'INSERT INTO [Kit].[Counters] ([Id]: 300, [N]: 1)',
        'INSERT INTO [Kit].[Counters] ([Id]: 311, [N]: 1)',
      ])
      .then(
        () => null,
        (error: unknown) => error,
      );
    expect(failure).toBeInstanceOf(MnemicBatchError);
    expect((failure as MnemicBatchError).index).toBe(1);
    expect(await count(310)).toBeNull();
    expect(await count(311)).toBeNull();
  });
});

describe('cancellation against a live server', () => {
  it('stops a long statement with the signal’s reason and leaves the connection serving', async () => {
    const lease = await client.acquire();
    const controller = new AbortController();
    const started = performance.now();
    const running = lease
      .query('FROM SERIES 0 TO 2000000000 [s] WHERE [Value] < 0 SELECT COUNT(*) AS [N]', undefined, { signal: controller.signal })
      .all();
    setTimeout(() => {
      controller.abort();
    }, 100);
    await expect(running).rejects.toMatchObject({ name: 'AbortError' });
    expect(performance.now() - started).toBeLessThan(4_000);
    expect(lease.closed).toBe(false);
    expect(await lease.query('FROM SERIES 0 TO 2 [s] SELECT [Value]').all()).toEqual([{ Value: 0n }, { Value: 1n }]);
    await lease.release();
  });

  it('reports a statement timeout as a Cancellation error', async () => {
    const lease = await client.acquire();
    await lease.execute("SET STATEMENT TIMEOUT '100ms'");
    await expect(lease.query('FROM SERIES 0 TO 2000000000 [s] WHERE [Value] < 0 SELECT COUNT(*) AS [N]').all()).rejects.toMatchObject({
      name: 'MnemicError',
      errorClass: 'Cancellation',
    });
    await lease.release();
  });
});
