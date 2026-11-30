// SPDX-License-Identifier: Apache-2.0
// Subscriptions against a live server: a collection, one document's key, a predicate, a dependency and a plugin channel, the
// typed notifications each receives, UNSUBSCRIBE, the end a committed drop sends, a reset and a client's lease.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import {
  createClient,
  guid,
  int32,
  MnemicError,
  mql,
  type Client,
  type Connection,
  type Notification,
  type Subscription,
} from '../../src/index.ts';
import { dropDatabases, openDatabase, required, uniqueName, withDatabase } from './support.ts';

const database = uniqueName('subscriptions');
let db: Connection;
let client: Client;

/** The next notification, or a failure when none arrives within a few seconds. */
async function next(subscription: Subscription): Promise<Notification> {
  const iterator = subscription[Symbol.asyncIterator]();
  const timeout = new Promise<never>((_, reject) => {
    setTimeout(() => {
      reject(new Error('No notification arrived within 10 seconds.'));
    }, 10_000).unref();
  });
  const result = await Promise.race([iterator.next(), timeout]);
  if (result.done === true) {
    throw new Error('The subscription ended before a notification arrived.');
  }
  return result.value;
}

beforeAll(async () => {
  db = await openDatabase(database);
  await db.execute('BEGIN MIGRATION 0');
  await db.execute('CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY, [Price] DECIMAL NOT NULL)');
  await db.execute(
    'CREATE COLLECTION [Shop].[Lines] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Sku] STRING REFERENCES [Shop].[Products] ON REMOVE Restrict, [Qty] INT32 NOT NULL)',
  );
  await db.execute('CREATE COLLECTION [Shop].[Scratch] WITH SCHEMA ([Id] GUID PRIMARY KEY)');
  await db.execute('COMMIT MIGRATION');
  await db.execute("INSERT INTO [Shop].[Products] ([Sku]: 'ELE-2001', [Price]: 2490)");
  client = createClient(withDatabase(required('MNEMIC_TEST_URL'), database), { heartbeatInterval: 0 });
});

afterAll(async () => {
  await client.close();
  await db.close();
  await dropDatabases(database);
});

describe('subscriptions against a live server', () => {
  it('receive a collection’s changes with typed keys, and end with UNSUBSCRIBE', async () => {
    const lines = await client.subscribe('SUBSCRIBE TO [Shop].[Lines]');
    expect(lines.kind).toBe('change');
    expect(client.stats.leased).toBe(1);
    await client.execute(mql`INSERT INTO [Shop].[Lines] ([Id]: ${int32(1)}, [Sku]: ${'ELE-2001'}, [Qty]: ${int32(2)})`);
    const change = await next(lines);
    expect(change).toMatchObject({
      kind: 'change',
      collection: '[Shop].[Lines]',
      key: { type: 'INT32', value: 1 },
      changeType: 'Insert',
      source: null,
    });
    expect(change.kind === 'change' && Math.abs(change.timestamp.toDate({ roundingMode: 'trunc' }).getTime() - Date.now())).toBeLessThan(
      60_000,
    );
    await lines.unsubscribe();
    await expect(lines.ended).resolves.toBeUndefined();
    expect(client.stats.leased).toBe(0);
  });

  it('receive only one document’s changes when the key names it, and only those a predicate matches', async () => {
    await using key = await db.subscribe('SUBSCRIBE TO [Shop].[Lines] WHERE [Id] = @id', { id: int32(2) });
    await using big = await client.subscribe(mql`SUBSCRIBE TO [Shop].[Lines] WHERE [Qty] >= ${int32(10)}`);
    await client.execute("INSERT INTO [Shop].[Lines] (([Id]: 3, [Sku]: 'ELE-2001', [Qty]: 1), ([Id]: 2, [Sku]: 'ELE-2001', [Qty]: 50))");
    expect(await next(key)).toMatchObject({ key: { value: 2 }, changeType: 'Insert' });
    expect(await next(big)).toMatchObject({ key: { value: 2 } });
    await client.execute('UPDATE [Shop].[Lines] SET ([Qty]: 60) WHERE [Id] = 3');
    expect(await next(big)).toMatchObject({ key: { value: 3 }, changeType: 'Update' });
  });

  it('name the referenced document a dependency push came from', async () => {
    await using dependency = await client.subscribe('SUBSCRIBE TO DEPENDENCY [Shop].[Lines] WHERE [Id] = @id', { id: int32(1) });
    expect(dependency.kind).toBe('dependency');
    await client.execute("UPDATE [Shop].[Products] SET ([Price]: 2390) WHERE [Sku] = 'ELE-2001'");
    expect(await next(dependency)).toMatchObject({
      kind: 'dependency',
      collection: '[Shop].[Lines]',
      key: { type: 'INT32', value: 1 },
      source: { collection: '[Shop].[Products]', key: { type: 'STRING', value: 'ELE-2001' } },
    });
  });

  it('make a plugin channel subscription by its kind', async () => {
    await using events = await db.subscribe('SUBSCRIBE TO PLUGIN @plugin CHANNEL @channel', {
      plugin: guid('0f8c6e2a-5b1d-4a3e-9c7f-2d4b6a8e1c30'),
      channel: 'task_ready',
    });
    expect(events.kind).toBe('plugin');
    expect(events.active).toBe(true);
  });

  it('end with COLLECTION_NOT_FOUND when a committed drop removes the collection', async () => {
    const scratch = await client.subscribe('SUBSCRIBE TO [Shop].[Scratch]');
    await using session = await client.acquire();
    await session.execute('BEGIN MIGRATION 1');
    await session.execute('DROP COLLECTION [Shop].[Scratch]');
    await session.execute('COMMIT MIGRATION');
    const error = await next(scratch).catch((thrown: unknown) => thrown);
    expect(error).toBeInstanceOf(MnemicError);
    expect(error).toMatchObject({ errorClass: 'User', code: 'COLLECTION_NOT_FOUND' });
    await expect(scratch.ended).rejects.toBe(error);
  });

  it('end quietly with a reset of the session', async () => {
    const lines = await db.subscribe('SUBSCRIBE TO [Shop].[Lines]');
    await db.reset();
    await expect(lines.ended).resolves.toBeUndefined();
    expect(lines.active).toBe(false);
  });
});
