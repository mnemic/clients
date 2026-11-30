// SPDX-License-Identifier: Apache-2.0
// The connection against a live server: authentication, server-level connections, pipelining, every bindable type, streaming
// a large result without holding it, leaving a result early, and how numbers bind. TLS has tls.test.ts.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import {
  connect,
  DateOnly,
  DateTime,
  Decimal,
  guid,
  int16,
  int32,
  int64,
  int8,
  identifier,
  mql,
  MnemicError,
  parseIdentifier,
  PinnedReference,
  rowDecoder,
  TimeOnly,
  type Connection,
  type ParameterValue,
} from '../../src/index.ts';
import { dropDatabases, onServer, openDatabase, required, uniqueName, withCredentials, withDatabase } from './support.ts';

describe('authentication', () => {
  it('refuses a wrong password with AUTHENTICATION_FAILED', async () => {
    const url = new URL(withDatabase(required('MNEMIC_TEST_URL'), ''));
    const opening = connect(withCredentials(url.toString(), decodeURIComponent(url.username), 'not-the-password'));
    await expect(opening).rejects.toBeInstanceOf(MnemicError);
    await expect(opening).rejects.toMatchObject({ errorClass: 'User', code: 'AUTHENTICATION_FAILED' });
  });

  it('refuses a missing database to a user who is not the server administrator', async () => {
    const user = uniqueName('kit_user');
    const password = `Pw-${uniqueName('x')}`;
    await onServer((server) => server.execute(`CREATE USER [${user}] WITH PASSWORD @password`, { password }));
    try {
      const url = withCredentials(withDatabase(required('MNEMIC_TEST_URL'), uniqueName('kit_missing')), user, password);
      await expect(connect(url)).rejects.toMatchObject({ errorClass: 'User', code: 'INSUFFICIENT_PRIVILEGE' });
    } finally {
      await onServer((server) => server.execute(`DROP USER [${user}]`));
    }
  });
});

describe('a server-level connection', () => {
  it('runs server statements and refuses one that needs a database', async () => {
    await onServer(async (server) => {
      expect(server.database).toBe('');
      expect(server.serverVersion).not.toBe('');
      const databases = await server.execute('LIST DATABASE');
      expect(databases.kind).toBe('rows');
      await expect(server.execute('FROM [Kit].[Nothing]')).rejects.toMatchObject({ code: 'NO_DATABASE_SELECTED' });
    });
  });
});

describe('a database connection', () => {
  const database = uniqueName('kit_conn');
  let db: Connection;

  beforeAll(async () => {
    db = await openDatabase(database);
    await db.execute('BEGIN MIGRATION 0');
    await db.execute('CREATE COLLECTION [Kit].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Count] INT64, [Price] FLOAT64, [Flag] BOOL)');
    await db.execute('COMMIT MIGRATION');
  });

  afterAll(async () => {
    await db.close();
    await dropDatabases(database);
  });

  it('pipelines more statements than the pending window holds without a REQUEST_QUEUE_FULL', async () => {
    const results = await Promise.all(
      Array.from({ length: 200 }, (_, i) => db.execute(mql`INSERT INTO [Kit].[Items] ([Id]: ${i}, [Count]: ${BigInt(i)})`)),
    );
    expect(results.every((r) => r.kind === 'affected' && r.affectedCount === 1n)).toBe(true);
    const count = await db.query('FROM [Kit].[Items] SELECT COUNT(*) AS [N]').all();
    expect(count).toEqual([{ N: 200n }]);
  });

  it('reports the session state a transaction leaves', async () => {
    const begin = await db.execute('BEGIN TRANSACTION');
    expect(begin.txId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u);
    expect(begin.sessionState & 0x01).toBe(0x01);
    const rollback = await db.execute('ROLLBACK');
    expect(rollback.sessionState).toBe(0);
    expect(db.holdsSessionState).toBe(true);
  });

  it('binds a number as FLOAT64, which integer fields, keys and LIMIT take when it is whole', async () => {
    await db.execute('INSERT INTO [Kit].[Items] ([Id]: @id, [Count]: @count, [Price]: @price)', { id: 1000, count: 2 ** 60, price: 3 });
    const [stored] = await db.query(mql`FROM [Kit].[Items] WHERE [Id] = ${1000} LIMIT ${1} SELECT [Id], [Count], [Price]`).all();
    expect(stored).toEqual({ Id: 1000, Count: 2n ** 60n, Price: 3 });
    await expect(db.execute('INSERT INTO [Kit].[Items] ([Id]: @id)', { id: 1000.5 })).rejects.toMatchObject({ code: 'INVALID_VALUE' });
    const [division] = await db.query(mql`FROM SERIES 1 TO 2 [s] SELECT ${3} / 2 AS [Float], ${int64(3)} / 2 AS [Integer]`).all();
    expect(division).toEqual({ Float: 1.5, Integer: 1n });
  });

  it('sends every bindable type to the server and reads it back unchanged', async () => {
    const values: Record<string, [ParameterValue, unknown]> = {
      text: ['åäö 日本語 \u{1F600}', 'åäö 日本語 \u{1F600}'],
      float: [-0.1, -0.1],
      big: [-(2n ** 63n), -(2n ** 63n)],
      tiny: [int8(-128), -128],
      small: [int16(32_767), 32_767],
      medium: [int32(-2_147_483_648), -2_147_483_648],
      flag: [true, true],
      uid: [guid('0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13'), '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13'],
      bytes: [Uint8Array.of(0, 255, 16), Uint8Array.of(0, 255, 16)],
    };
    const names = Object.keys(values);
    const parameters = Object.fromEntries(names.map((name) => [name, values[name]![0]]));
    const projection = names.map((name) => `@${name} AS [${name}]`).join(', ');
    const [row] = await db.query(`FROM SERIES 1 TO 2 [s] SELECT ${projection}`, parameters).all();
    for (const name of names) {
      expect(row![name], name).toEqual(values[name]![1]);
    }
    const exact = await db
      .query('FROM SERIES 1 TO 2 [s] SELECT @dec AS [Dec], @at AS [At], @day AS [Day], @time AS [Time]', {
        dec: Decimal.parse('-12.3450'),
        at: DateTime.parse('2024-06-15T10:30:45.1234567+02:00'),
        day: DateOnly.parse('2024-02-29'),
        time: TimeOnly.parse('23:59:59.9999999'),
      })
      .all();
    const [row2] = exact;
    expect((row2!['Dec'] as Decimal).toString()).toBe('-12.3450');
    expect((row2!['At'] as DateTime).toString()).toBe('2024-06-15T10:30:45.1234567+02:00');
    expect((row2!['Day'] as DateOnly).toString()).toBe('2024-02-29');
    expect((row2!['Time'] as TimeOnly).toString()).toBe('23:59:59.9999999');
  });

  it('writes a VECTOR parameter into a VECTOR field and reads its components back', async () => {
    await db.execute('BEGIN MIGRATION 1');
    await db.execute('CREATE COLLECTION [Kit].[Vectors] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [E] VECTOR(3))');
    await db.execute('COMMIT MIGRATION');
    await db.execute('INSERT INTO [Kit].[Vectors] ([Id]: 1, [E]: @e)', { e: Float32Array.of(0.25, -1, 3.4028234663852886e38) });
    const [stored] = await db.query('FROM [Kit].[Vectors] SELECT [E]').all();
    expect(stored).toEqual({ E: Float32Array.of(0.25, -1, 3.4028234663852886e38) });
  });

  it('reports the rows of a RETURNING as a statement’s outcome', async () => {
    const result = await db.execute(mql`INSERT INTO [Kit].[Items] ([Id]: ${5000}) RETURNING [Id]`);
    expect(result).toMatchObject({ kind: 'rows', statementOutcome: true, rows: [{ Id: 5000 }] });
  });

  it('streams a large result without holding it whole', async () => {
    const rowCount = 60_000;
    const blob = 'x'.repeat(8 * 1024);
    (globalThis as { gc?: () => void }).gc?.();
    const baseline = process.memoryUsage().heapUsed;
    let peak = baseline;
    let seen = 0;
    let bytes = 0;
    for await (const row of db.query(mql`FROM SERIES 0 TO ${rowCount} [s] SELECT [Value], ${blob} AS [Blob]`)) {
      expect(row['Value']).toBe(BigInt(seen));
      bytes += (row['Blob'] as string).length;
      seen++;
      if (seen % 2000 === 0) {
        peak = Math.max(peak, process.memoryUsage().heapUsed);
        // A slow consumer: the server must wait for it, not the client's memory.
        await new Promise((resolve) => setTimeout(resolve, 2));
      }
    }
    expect(seen).toBe(rowCount);
    expect(bytes).toBe(rowCount * blob.length);
    expect(peak - baseline).toBeLessThan(200 * 1024 * 1024);
  });

  it('cancels the rest of a result the reader leaves, and carries on', async () => {
    let first: unknown = null;
    for await (const row of db.query('FROM SERIES 0 TO 1000000 [s] SELECT [Value]')) {
      first = row['Value'];
      break;
    }
    expect(first).toBe(0n);
    expect(await db.query('FROM SERIES 0 TO 3 [s] SELECT [Value]').all()).toEqual([{ Value: 0n }, { Value: 1n }, { Value: 2n }]);
  });

  it('answers a ping', async () => {
    expect(await db.ping()).toBeGreaterThanOrEqual(0);
  });

  it('decodes a row through a model whose fields its columns name only as MQL compares names, keyed by the model’s names', async () => {
    await db.execute('INSERT INTO [Kit].[Items] ([Id]: 900, [Count]: 5, [Price]: 1.5, [Flag]: TRUE)');
    const decode = rowDecoder<{ Id: number; Count: bigint | null; Price: number | null; Flag: boolean | null }>({
      fields: {
        Id: { type: 'INT32' },
        Count: { type: 'INT64', nullable: true },
        Price: { type: 'FLOAT64', nullable: true },
        Flag: { type: 'BOOL', nullable: true },
      },
    });
    const [row] = await db
      .query('FROM [Kit].[Items] WHERE [Id] = 900 SELECT [Flag] AS [fLAG], [id] AS [iD], [count], [Price] AS [PRICE]')
      .all();
    expect(Object.keys(row ?? {})).toEqual(['fLAG', 'iD', 'Count', 'PRICE']);
    // A row read without a model finds a column by exactly its name.
    expect(row?.['iD']).toBe(900);
    expect(row?.['Id']).toBeUndefined();
    const decoded = decode(row ?? {});
    expect(decoded).toEqual({ Flag: true, Id: 900, Count: 5n, Price: 1.5 });
    expect(Object.keys(decoded)).toEqual(['Flag', 'Id', 'Count', 'Price']);
    expect(() => decode({ ...row, flag: false })).toThrow(expect.objectContaining({ path: 'row.flag' }));
  });
});

describe('names and arrays the server reads as the template does', () => {
  const database = uniqueName('kit_names');
  let db: Connection;

  beforeAll(async () => {
    db = await openDatabase(database);
  });

  afterAll(async () => {
    await db.close();
    await dropDatabases(database);
  });

  it('writes names holding an apostrophe and brackets, places values in array literals and edits, and copies a field in parentheses', async () => {
    const items = identifier('Sales [EU]', "O'Brien]s");
    const note = identifier("it's");
    await db.execute('BEGIN MIGRATION 0');
    await db.execute(
      mql`CREATE COLLECTION ${items} WITH SCHEMA ([Id] INT32 PRIMARY KEY, ${note} STRING, [Tags] ARRAY STRING, [TRUE] BOOL, [Copy] BOOL)`,
    );
    await db.execute('COMMIT MIGRATION');
    expect((await db.query('FROM [Mnemic].[Collections] WHERE [Name] = @name SELECT [Name]', { name: items.text }).all()).length).toBe(1);
    expect(parseIdentifier(items.text)).toEqual(['Sales [EU]', "O'Brien]s"]);

    await db.execute(
      mql`INSERT INTO ${items} ([Id]: ${int32(1)}, ${note}: ${"O'Brien"}, [Tags]: [${'b'}, ${'c'}], [TRUE]: ${true}, [Copy]: ${false})`,
    );
    await db.execute(
      mql`UPDATE ${items} SET (ALTER [Tags] (APPEND [${'d'}], INSERT [${'a'}] AT ${int32(0)}, REPLACE [${'C'}] AT 2)) WHERE ${note} = ${"o'brien"}`,
    );
    // After ':' a [ that begins as a value does opens an array, so a copy of the field [TRUE] is written in parentheses.
    await db.execute(mql`UPDATE ${items} SET ([Copy]: (${identifier('TRUE')})) WHERE [Id] = ${int32(1)}`);
    const [row] = await db.query(mql`FROM ${items} WHERE ${note} = ${"O'Brien"} SELECT ${note}, [Tags], [Copy]`).all();
    expect(row).toEqual({ "it's": "O'Brien", Tags: ['a', 'b', 'C', 'd'], Copy: true });
  });

  it('decodes an array of arrays of pins, which COLLECT_ARRAY gives over a pinned array', async () => {
    await db.execute('BEGIN MIGRATION 1');
    await db.execute('CREATE COLLECTION [Pins].[Targets] (Temporal: TRUE) WITH SCHEMA ([Id] INT64 PRIMARY KEY)');
    await db.execute(
      'CREATE COLLECTION [Pins].[Lists] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [G] INT32, [L] ARRAY INT64 PINNED REFERENCES [Pins].[Targets])',
    );
    await db.execute('COMMIT MIGRATION');
    await db.execute('INSERT INTO [Pins].[Targets] ([Id]: 7)');
    await db.execute('INSERT INTO [Pins].[Lists] (([Id]: 1, [G]: 1, [L]: [PIN(7, 1)]), ([Id]: 2, [G]: 1, [L]: [PIN(7, 1), PIN(7, 1)]))');
    const result = db.query('FROM [Pins].[Lists] GROUP BY [G] SELECT [G], COLLECT_ARRAY([L] ORDER BY [Id]) AS [All]');
    const rows = await result.all();
    const all = (await result.schema())?.fields[1];
    expect(all?.pinned).toBe(false);
    expect(all?.element?.pinned).toBe(true);
    expect(rows).toEqual([{ G: 1, All: [[new PinnedReference(7n, 1n)], [new PinnedReference(7n, 1n), new PinnedReference(7n, 1n)]] }]);
  });
});
