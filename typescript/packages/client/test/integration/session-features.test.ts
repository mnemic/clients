// SPDX-License-Identifier: Apache-2.0
// Session parameters at connect, statement answers, unknown commit outcomes and a pool's ended connections, against a live server.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import {
  createClient,
  MnemicTransactionOutcomeUnknownError,
  type Connection,
  type Lease,
  type SessionParameter,
  type StatementAnswer,
} from '../../src/index.ts';
import { dropDatabases, onServer, openDatabase, required, uniqueName, withDatabase } from './support.ts';

const database = uniqueName('kit_features');
const given: readonly SessionParameter[] = [
  { name: 'slow_query_threshold', value: '250ms' },
  { name: 'kit.unknown', value: 'x', optional: true },
];

/** The value and the source `SHOW` reports of `slow_query_threshold`. */
async function shown(session: Connection | Lease): Promise<unknown[]> {
  const [row] = await session.query('SHOW slow_query_threshold').all();
  return [row?.['Value'], row?.['Source']];
}

beforeAll(async () => {
  const db = await openDatabase(database);
  await db.execute('BEGIN MIGRATION 0');
  await db.execute('CREATE COLLECTION [Kit].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY)');
  await db.execute('COMMIT MIGRATION');
  await db.close();
});

afterAll(async () => {
  await dropDatabases(database);
});

describe('session parameters at connect', () => {
  it('are what a pool returns each session to, an optional one the server does not know left out', async () => {
    const client = createClient(withDatabase(required('MNEMIC_TEST_URL'), database), {
      sessionParameters: given,
      pool: { maxConnections: 1 },
    });
    for (let i = 0; i < 2; i++) {
      await using lease = await client.acquire();
      expect(await shown(lease)).toEqual(['250ms', 'connect']);
      await lease.execute("SET slow_query_threshold = '1s'");
      expect(await shown(lease)).not.toEqual(['250ms', 'connect']);
    }
    await client.close();
  });

  it.each([
    [{ name: 'kit.unknown', value: 'x' }, 'UNKNOWN_OBJECT'],
    [{ name: 'slow_query_threshold', value: 'soon' }, 'INVALID_VALUE'],
  ])('fail the connect where a required one, %o, is refused with %s', async (parameter, code) => {
    await expect(openDatabase(database, { sessionParameters: [parameter] })).rejects.toMatchObject({ errorClass: 'User', code });
  });
});

describe('statement answers and unknown commit outcomes', () => {
  it('leave every kind of work as it was, each answer told of and no values from a server without plugins', async () => {
    const seen: StatementAnswer[] = [];
    const db = await openDatabase(database, {
      reportUnknownCommitOutcomes: true,
      onStatementAnswered: (answer) => {
        seen.push(answer);
      },
    });
    const insert = 'INSERT INTO [Kit].[Items] ([Id]: @id)';
    await db.execute(insert, { id: 1n });
    await db.transaction((transaction) => transaction.execute(insert, { id: 2n }));
    await db.batch([[insert, { id: 3n }]]);
    const failure = await db.execute(insert, { id: 1n }).catch((error: unknown) => error);
    expect(failure).toMatchObject({ code: 'UNIQUE_VIOLATION' });
    expect(failure).not.toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
    const own = ['BEGIN TRANSACTION true', `${insert} true`, 'COMMIT true'];
    expect(seen.map(({ mql, succeeded }) => `${mql} ${succeeded}`)).toEqual([`${insert} true`, ...own, ...own, `${insert} false`]);
    expect(seen.every(({ annotations }) => annotations.size === 0)).toBe(true);
    await db.close();
  });
});

describe('a pooled connection whose session the server ended while idle', () => {
  it('is never leased: a transaction function commits on another, after at most one run that met the end', async () => {
    const client = createClient(withDatabase(required('MNEMIC_TEST_URL'), database), { pool: { maxConnections: 1 } });
    {
      await using lease = await client.acquire();
      await shown(lease);
    }
    await onServer((server) => server.execute(`REOPEN DATABASE [${database}]`));
    let runs = 0;
    await client.transaction(async (transaction) => {
      runs++;
      await transaction.execute('SHOW slow_query_threshold');
    });
    expect(runs).toBeGreaterThanOrEqual(1);
    expect(runs).toBeLessThanOrEqual(2);
    await client.close();
  });
});
