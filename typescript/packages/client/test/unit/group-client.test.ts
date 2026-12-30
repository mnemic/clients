// SPDX-License-Identifier: Apache-2.0
// A client of several servers, for what the kit's scenarios do not tell: its options, how each statement is marked, leases, batches and
// subscriptions, results that start again, what the application is told, one connection of its own, secrets, and closing.
import { inspect } from 'node:util';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createClientWith } from '../../src/client/pool.ts';
import { connectWith } from '../../src/client/connect.ts';
import type { RuntimeDefaults } from '../../src/client/connection.ts';
import { GROUP_TIMERS, type GroupTimers } from '../../src/groups/timers.ts';
import {
  MnemicBatchError,
  MnemicConnectionError,
  MnemicError,
  MnemicNoServerError,
  MnemicPoolExhaustedError,
  MnemicTransactionOutcomeUnknownError,
  type Client,
  type ClientOptions,
  type Connection,
  type ConnectOptions,
  type ServerView,
  type TransportFactory,
} from '../../src/index.ts';
import { Feature } from '../../src/protocol/connect.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import type { Answer, Marks } from '../support/fake-engine.ts';
import { GroupNetwork } from '../support/group-network.ts';
import { groupId } from '../support/group-traces.ts';
import { errorBody, idRow, ID_SCHEMA, resultEnd, resultSchema, row, sessionEnded } from '../support/server-frames.ts';
import { ThinLine } from '../support/thin-line.ts';

const PASSWORD = 'a-password-nobody-may-see';
const GUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u;
const POSITION = 77n;

/** The times of a client under test: long enough for a busy machine, short enough for a test. */
const TIMERS: GroupTimers = {
  ...GROUP_TIMERS,
  checkGapMs: 5,
  downFirstMs: 5,
  downMostMs: 20,
  refusedMs: 20,
  selectMs: 2_000,
  settleMs: 1_000,
  pauseFirstMs: 1,
  pauseMostMs: 5,
};

const clients: { close(): Promise<void> }[] = [];

function defaultsOf(network: GroupNetwork, timers: Partial<GroupTimers> = {}): RuntimeDefaults {
  return { transport: network.transport, loadTelemetry: null, timers: { ...TIMERS, ...timers } };
}

function clientOf(
  network: GroupNetwork,
  rest = 'a.test,b.test/kit',
  options: ClientOptions = {},
  timers: Partial<GroupTimers> = {},
): Client {
  const client = createClientWith(`tcp://sa:${PASSWORD}@${rest}`, options, defaultsOf(network, timers));
  clients.push(client);
  return client;
}

async function connectionOf(network: GroupNetwork, rest: string, options: ConnectOptions = {}): Promise<Connection> {
  const connection = await connectWith(`tcp://sa:${PASSWORD}@${rest}`, options, defaultsOf(network));
  clients.push(connection);
  return connection;
}

/** Every statement the machines received, in the order of their connections: the machine and the text. */
function sent(network: GroupNetwork, ...only: readonly string[]): string[] {
  return [...network.machines.values()].flatMap(({ id, engines }) =>
    engines
      .flatMap(({ statements }) => statements.map(({ mql }) => `${id} ${mql}`))
      .filter((text) => only.length === 0 || only.some((word) => text.includes(word))),
  );
}

function marksOf(network: GroupNetwork, mql: string): Marks[] {
  return [...network.machines.values()].flatMap(({ engines }) =>
    engines.flatMap(({ statements }) => statements.filter((one) => one.mql === mql)),
  );
}

/** Answers on every machine by the statement's text, a list one after another, over the whole group. */
function script(network: GroupNetwork, answers: Readonly<Record<string, Answer | readonly Answer[]>>): void {
  const seen = new Map<string, number>();
  network.script = (mql) => {
    const key = Object.keys(answers).find((text) => mql.startsWith(text));
    const answer = key === undefined ? undefined : answers[key];
    if (key === undefined || answer === undefined) {
      return undefined;
    }
    if (!Array.isArray(answer)) {
      return answer as Answer;
    }
    const each = answer as readonly Answer[];
    const at = seen.get(key) ?? 0;
    seen.set(key, at + 1);
    return each[at];
  };
}

const failed = async (work: Promise<unknown>): Promise<unknown> => {
  try {
    await work;
  } catch (error) {
    return error;
  }
  throw new Error('It did not fail.');
};

async function until(true_: () => boolean, what: string): Promise<void> {
  const began = performance.now();
  while (!true_()) {
    if (performance.now() - began > 5_000) {
      throw new Error(`Waited too long: ${what}.`);
    }
    await new Promise((resolve) => setTimeout(resolve, 1));
  }
}

const transient: Answer = { kind: 'error', errorClass: 'Transient', code: 'SHUTTING_DOWN', outcome: 0 };

/** What a declared read is sent with after what the client did before it. */
async function nextRead(network: GroupNetwork, client: Client): Promise<Marks['read']> {
  await client.query('FROM [After]', undefined, { reads: 'read-only', stalenessMs: 100 }).all();
  return marksOf(network, 'FROM [After]').at(-1)?.read ?? null;
}

afterEach(async () => {
  vi.restoreAllMocks();
  await Promise.all(clients.splice(0).map((client) => client.close()));
});

describe('the options of several servers', () => {
  const network = new GroupNetwork('a', 'b');
  const refused = (rest: string, options: ClientOptions): unknown => {
    try {
      createClientWith(`tcp://sa:${PASSWORD}@${rest}`, options, defaultsOf(network));
    } catch (error) {
      return error;
    }
    return null;
  };

  it.each([
    ['addresses', 'a.test/kit', { addresses: ['a.test', 'b.test'] }],
    ['reads', 'a.test/kit?reads=nearest', { reads: 'read-only' }],
    ['stalenessMs', 'a.test/kit?staleness=5s', { stalenessMs: 5_001 }],
    ['direct', 'a.test/kit?direct=true', { direct: false }],
    ['group', `a.test/kit?group=${groupId(1)}`, { group: groupId(2) }],
  ] as const)("'%s' in the URL and the options must agree", (name, rest, options) => {
    const error = refused(rest, options);
    expect(error).toBeInstanceOf(TypeError);
    expect((error as Error).message).toContain(`'${name}'`);
    expect((error as Error).message).not.toContain(PASSWORD);
  });

  it.each([
    ['a.test:5150,B.test/kit', { addresses: ['b.test:5150', 'A.test'] }],
    ['a.test/kit?reads=nearest&staleness=5s', { reads: 'nearest', stalenessMs: 5_000 }],
    [`a.test/kit?direct=true&group=${groupId(1)}`, { direct: true, group: groupId(1).toUpperCase() }],
  ] as const)('are the same said twice in %s', (rest, options) => {
    expect(refused(rest, options)).toBeNull();
  });

  it.each([
    [{ reads: 'primary' as 'nearest' }, TypeError],
    [{ stalenessMs: 0 }, RangeError],
    [{ stalenessMs: 1.5 }, RangeError],
    [{ stalenessMs: 3_600_001 }, RangeError],
    [{ group: 'mine' }, TypeError],
    [{ group: '00000000-0000-0000-0000-000000000000' }, TypeError],
    [{ selectTimeoutMs: 0 }, RangeError],
    [{ settleTimeoutMs: -1 }, RangeError],
    [{ addresses: [] }, TypeError],
    [{ addresses: ['a.test', 'a.test'] }, TypeError],
    [{ addresses: [`sa:${PASSWORD}@a.test`] }, TypeError],
    [{ addresses: 'a.test' as unknown as string[] }, TypeError],
  ] as const)('refuse %j', (options, type) => {
    const error = refused('a.test/kit', options);
    expect(error).toBeInstanceOf(type);
    expect((error as Error).message).not.toContain(PASSWORD);
  });

  it('refuse to stay on one address when several are given', () => {
    expect(refused('a.test,b.test/kit', { direct: true })).toBeInstanceOf(TypeError);
  });

  it('refuse a call before it needs a connection', async () => {
    const client = clientOf(new GroupNetwork('a', 'b'));
    await expect(client.execute('FROM [Things]', undefined, { reads: 'near' as 'nearest' })).rejects.toThrow(TypeError);
    await expect(client.execute('FROM [Things]', undefined, { reads: 'nearest', stalenessMs: -1 })).rejects.toThrow(RangeError);
    await expect(client.query('FROM [Things]', undefined, { after: 7 as unknown as string }).all()).rejects.toThrow(TypeError);
    await expect(client.acquire({ reads: 'near' as 'nearest' })).rejects.toThrow(TypeError);
    expect(client.stats.size).toBe(0);
  });
});

describe('a statement of a client that follows a group', () => {
  it('asks for its outcome and names its own transaction', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    await client.execute('INSERT INTO [Things] VALUES { Id: 1 }');
    await client.execute('INSERT INTO [Things] VALUES { Id: 1 }');
    await client.query('FROM [Things]').all();
    const marks = [...marksOf(network, 'INSERT INTO [Things] VALUES { Id: 1 }'), ...marksOf(network, 'FROM [Things]')];
    expect(marks.map(({ flags }) => flags)).toEqual([0x18, 0x18, 0x18]);
    expect(new Set(marks.map(({ txId }) => txId)).size).toBe(3);
    expect(marks.every(({ txId }) => txId !== null && GUID.test(txId))).toBe(true);
    expect(sent(network).every((text) => text.startsWith('a '))).toBe(true);
  });

  it('keeps the transaction the application names', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    await client.execute('INSERT', undefined, { txId: groupId(9) });
    expect(marksOf(network, 'INSERT').map(({ txId }) => txId)).toEqual([groupId(9)]);
  });

  it("is a declared read by the client's own setting for a query, and by the call's alone for execute", async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, 'a.test,b.test/kit?reads=read-only&staleness=5s', { ownWrites: false });
    await client.query('FROM [Queried]').all();
    await client.execute('FROM [Executed]');
    await client.execute('FROM [Declared]', undefined, { reads: 'read-only', stalenessMs: 7 });
    await client.query('FROM [Written]', undefined, { reads: 'writable' }).all();
    expect(sent(network)).toEqual(['a FROM [Executed]', 'a FROM [Written]', 'b FROM [Queried]', 'b FROM [Declared]']);
    expect(marksOf(network, 'FROM [Queried]')).toMatchObject([
      { flags: 0x28, txId: null, read: { maxStalenessMs: 5_000, minPosition: -1n } },
    ]);
    expect(marksOf(network, 'FROM [Declared]')).toMatchObject([{ flags: 0x28, read: { maxStalenessMs: 7 } }]);
    expect(marksOf(network, 'FROM [Executed]')).toMatchObject([{ flags: 0x18, read: null }]);
    expect(marksOf(network, 'FROM [Written]')).toMatchObject([{ flags: 0x18, read: null }]);
  });

  it('that declares a read names no transaction', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    await expect(client.execute('FROM [Things]', undefined, { reads: 'nearest', txId: groupId(9) })).rejects.toThrow(/transaction/u);
    expect(client.stats.leased).toBe(0);
  });

  it('is sent again until the time for a change is over, and fails with what failed last', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { selectMs: 300 });
    script(network, { INSERT: transient });
    const began = performance.now();
    const error = await failed(client.execute('INSERT'));
    expect(error).toMatchObject({ code: 'SHUTTING_DOWN' });
    expect(performance.now() - began).toBeGreaterThan(290);
    expect(sent(network, 'INSERT').length).toBeGreaterThan(5);
    expect(client.stats.leased).toBe(0);
  });

  it('fails with the last failure as the cause when no server takes writes until its time is over', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { selectMs: 300 });
    script(network, { INSERT: transient });
    const running = failed(client.execute('INSERT'));
    await until(() => sent(network, 'INSERT').length > 0, 'the first attempt');
    network.takeOver('nobody');
    const error = await running;
    expect(error).toMatchObject({ code: 'NO_WRITABLE_SERVER', cause: { code: 'SHUTTING_DOWN' } });
    expect((error as Error).message).not.toMatch(/Nothing was sent/u);
  });

  it('goes to the server that takes over at once, however long the pause for the one it failed on', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { pauseFirstMs: 60_000, pauseMostMs: 60_000 });
    vi.spyOn(Math, 'random').mockReturnValue(0.99);
    script(network, { INSERT: [transient] });
    const running = client.execute('INSERT');
    await until(() => sent(network, 'INSERT').length === 1, 'the first attempt');
    const began = performance.now();
    network.takeOver('b');
    await running;
    expect(performance.now() - began).toBeLessThan(2_000);
    expect(sent(network, 'INSERT')).toEqual(['a INSERT', 'b INSERT']);
  });

  it('has the last word from the server that takes writes after another refused its user', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { FROM: [{ kind: 'error', errorClass: 'User', code: 'INSUFFICIENT_PRIVILEGE', outcome: 0 }, transient] });
    const error = await failed(client.query('FROM [Things]', undefined, { reads: 'read-only' }).all());
    expect(error).toMatchObject({ code: 'SHUTTING_DOWN' });
    expect(sent(network)).toEqual(['a FROM [Things]', 'b FROM [Things]']);
  });

  it('is not sent again once cancelled', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { pauseFirstMs: 60_000, pauseMostMs: 60_000 });
    script(network, { INSERT: transient });
    const caller = new AbortController();
    const running = failed(client.execute('INSERT', undefined, { signal: caller.signal }));
    await until(() => sent(network, 'INSERT').length === 1, 'the first attempt');
    const enough = new Error('enough');
    caller.abort(enough);
    expect(await running).toBe(enough);
    expect(sent(network, 'INSERT')).toHaveLength(1);
  });
});

describe('a caller that cancels between two attempts', () => {
  it('is told of its cancellation, and not of the failure before it', async () => {
    const network = new GroupNetwork('a', 'b');
    let controller = new AbortController();
    const client = clientOf(network, undefined, {
      onStatementAnswered: ({ mql }) => {
        if (mql.startsWith('DELETE')) {
          controller.abort();
        }
      },
    });
    script(network, { DELETE: transient });
    const text = 'DELETE FROM [T]';
    for (const run of [
      (signal: AbortSignal) => client.execute(text, undefined, { signal }),
      (signal: AbortSignal) => client.query(text, undefined, { signal }).all(),
      (signal: AbortSignal) => client.batch([text], { signal }),
      (signal: AbortSignal) => client.transaction((transaction) => transaction.execute(text), { signal }),
    ]) {
      controller = new AbortController();
      expect(await failed(run(controller.signal))).toMatchObject({ name: 'AbortError' });
    }
    expect(sent(network, 'DELETE')).toHaveLength(4);
  });
});

describe('a result of a client that follows a group', () => {
  const lostBeforeARow = { FROM: [{ kind: 'close' }, { kind: 'rows', ids: [1, 2] }] } as const;

  it('starts again before its first row, however it is read', async () => {
    const network = new GroupNetwork('a', 'b', 'c');
    const client = clientOf(network, undefined, { reads: 'read-only' });
    script(network, lostBeforeARow);
    const rows: unknown[] = [];
    for await (const row of client.query('FROM [Things]')) {
      rows.push(row);
    }
    expect(rows).toEqual([{ Id: 1 }, { Id: 2 }]);
    script(network, lostBeforeARow);
    expect(await client.query('FROM [Things]').all()).toEqual(rows);
    script(network, lostBeforeARow);
    const schema = client.query('FROM [Things]');
    expect((await schema.schema())?.fields.map(({ name }) => name)).toEqual(['Id']);
    expect(await schema.summary()).toMatchObject({ affectedCount: null });
    expect(await schema.all()).toHaveLength(2);
    expect(sent(network, 'FROM')).toHaveLength(6);
    expect(client.stats.leased).toBe(0);
  });

  /** Answers the first query with its schema and one row, and then ends the connection. */
  const oneRowThenGone = (network: GroupNetwork): void => {
    let first = true;
    network.script = (mql, engine, requestId) => {
      if (!mql.startsWith('FROM') || !first) {
        return undefined;
      }
      first = false;
      engine.server.send(Opcode.ResultSchema, resultSchema(requestId, ID_SCHEMA));
      engine.server.send(Opcode.Row, row(requestId, idRow(7)));
      return { kind: 'close' };
    };
  };

  it('fails once a row was handed out', async () => {
    const network = new GroupNetwork('a', 'b', 'c');
    const client = clientOf(network, undefined, { reads: 'read-only' });
    let first = true;
    let end = (): void => undefined;
    network.script = (mql, engine, requestId) => {
      if (!mql.startsWith('FROM') || !first) {
        return undefined;
      }
      first = false;
      engine.server.send(Opcode.ResultSchema, resultSchema(requestId, ID_SCHEMA));
      engine.server.send(Opcode.Row, row(requestId, idRow(7)));
      end = () => {
        engine.server.end();
      };
      return { kind: 'hold' };
    };
    const rows = client.query('FROM [Things]')[Symbol.asyncIterator]();
    expect(await rows.next()).toEqual({ done: false, value: { Id: 7 } });
    end();
    await expect(rows.next()).rejects.toBeInstanceOf(MnemicConnectionError);
    expect(sent(network, 'FROM')).toHaveLength(1);
  });

  it('gathered as a whole starts again after rows that nobody saw', async () => {
    const network = new GroupNetwork('a', 'b', 'c');
    const client = clientOf(network, undefined, { reads: 'read-only' });
    oneRowThenGone(network);
    expect(await client.query('FROM [Things]').all()).toEqual([{ Id: 1 }]);
    expect(sent(network, 'FROM')).toHaveLength(2);
  });

  it('gives two readers of one row the rows of the second attempt', async () => {
    const network = new GroupNetwork('a', 'b', 'c');
    const client = clientOf(network, undefined, { reads: 'read-only' });
    script(network, lostBeforeARow);
    const rows = client.query('FROM [Things]')[Symbol.asyncIterator]();
    expect(await Promise.all([rows.next(), rows.next()])).toMatchObject([{ value: { Id: 1 } }, { value: { Id: 2 } }]);
  });

  it('left early gives its connection back, whichever attempt runs', async () => {
    const network = new GroupNetwork('a', 'b', 'c');
    const client = clientOf(network, undefined, { reads: 'read-only' });
    script(network, { FROM: [{ kind: 'close' }, { kind: 'rows', ids: Array.from({ length: 5_000 }, (_, id) => id) }] });
    const rows = client.query('FROM [Things]')[Symbol.asyncIterator]();
    await rows.return?.();
    await until(() => client.stats.leased === 0 && client.stats.pending === 0, 'the connection to come back');
  });

  it.each(['the client', 'a lease'])('leaves the outcome of a write by %s unknown whose rows were on their way', async (by) => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    network.script = (mql, engine, requestId) => {
      if (!mql.startsWith('INSERT')) {
        return undefined;
      }
      engine.server.send(Opcode.ResultSchema, resultSchema(requestId, ID_SCHEMA));
      engine.server.send(Opcode.Row, row(requestId, idRow(7)));
      return { kind: 'close' };
    };
    const lease = by === 'a lease' ? await client.acquire() : null;
    const rows = (lease ?? client).query('INSERT … RETURNING')[Symbol.asyncIterator]();
    expect(await rows.next()).toEqual({ done: false, value: { Id: 7 } });
    const error = await failed(rows.next());
    expect(error).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
    expect((error as MnemicTransactionOutcomeUnknownError).txId).toBe(marksOf(network, 'INSERT … RETURNING')[0]?.txId);
    expect((error as Error).cause).toBeInstanceOf(MnemicConnectionError);
    expect(sent(network, 'INSERT')).toHaveLength(1);
    await lease?.release();
  });

  it('leaves the outcome of a statement unknown when its answer is lost', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { FROM: { kind: 'close' } });
    const error = await failed(client.query('FROM [Things]').all());
    expect(error).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
    expect((error as MnemicTransactionOutcomeUnknownError).txId).toBe(marksOf(network, 'FROM [Things]')[0]?.txId);
    expect(sent(network, 'FROM')).toHaveLength(1);
  });
});

describe('a lease of a client that follows a group', () => {
  it('goes to the server that takes writes and stays there', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, 'a.test,b.test/kit?reads=read-only');
    await using lease = await client.acquire();
    await lease.execute('INSERT 1');
    network.takeOver('b');
    await until(() => client.servers.find(({ takesWrites }) => takesWrites)?.id === 'b', 'the takeover');
    await lease.execute('INSERT 2');
    await lease.query('FROM [Things]').all();
    expect(sent(network)).toEqual(['a INSERT 1', 'a INSERT 2', 'a FROM [Things]']);
    expect(marksOf(network, 'INSERT 1')).toMatchObject([{ flags: 0x18 }]);
    expect(marksOf(network, 'FROM [Things]')).toMatchObject([{ read: null }]);
  });

  it('declares its queries when it is for reads, and sends none again', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    const lease = await client.acquire({ reads: 'read-only', stalenessMs: 100 });
    await lease.query('FROM [Things]').all();
    await lease.execute('FROM [Whole]');
    script(network, { FROM: { kind: 'close' } });
    await expect(lease.query('FROM [Lost]').all()).rejects.toBeInstanceOf(MnemicConnectionError);
    await lease.release();
    expect(sent(network)).toEqual(['b FROM [Things]', 'b FROM [Whole]', 'b FROM [Lost]']);
    expect(marksOf(network, 'FROM [Things]')).toMatchObject([{ flags: 0x28, read: { maxStalenessMs: 100 } }]);
    // The next holder of a connection asks for itself.
    script(network, {});
    await using next = await client.acquire();
    await next.query('FROM [Next]').all();
    expect(marksOf(network, 'FROM [Next]')).toMatchObject([{ read: null }]);
  });

  it('for reads leaves nothing of it to the next holder of its connection', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('b').mood = 'gone';
    const client = clientOf(network);
    const lease = await client.acquire({ reads: 'prefer-read-only' });
    await lease.query('FROM [Things]').all();
    await lease.release();
    await using next = await client.acquire();
    await next.query('FROM [Next]').all();
    expect(marksOf(network, 'FROM [Things]')).toMatchObject([{ flags: 0x28 }]);
    expect(marksOf(network, 'FROM [Next]')).toMatchObject([{ read: null }]);
    expect(network.machine('a').engines.filter(({ statements }) => statements.length > 0)).toHaveLength(1);
  });

  it('is closed once given back while its server cannot be reached, though it lives', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    const lease = await client.acquire();
    await lease.execute('INSERT 1');
    const machine = network.machine('a');
    const leased = machine.engines.find(({ statements }) => statements.length > 0);
    machine.mood = 'gone';
    for (const engine of machine.open.filter((one) => one !== leased)) {
      engine.server.end();
    }
    await until(() => client.servers.find(({ id }) => id === 'a')?.state === 'Down', 'the server to be down');
    await lease.execute('INSERT 2');
    await lease.release();
    expect(leased?.server.closed).toBe(true);
    expect(client.stats).toMatchObject({ leased: 0, idle: 0 });
  });

  it('is closed once given back when another server speaks on its connection', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    const lease = await client.acquire();
    await lease.execute('INSERT 1');
    const leased = network.machine('a').engines.find(({ statements }) => statements.length > 0);
    leased?.server.send(Opcode.ServerGroup, network.machine('b').report());
    await lease.execute('INSERT 2');
    await lease.release();
    expect(leased?.server.closed).toBe(true);
  });

  it('is closed once given back when its server takes no writes any more', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, 'a.test,b.test/kit', { ownWrites: false });
    const lease = await client.acquire();
    const [, engine] = network.machine('a').engines;
    network.machine('a').die();
    await lease.release();
    await until(() => engine?.server.closed === true, 'the connection to close');
    expect(client.stats.leased).toBe(0);
  });
});

describe('a batch of a client that follows a group', () => {
  it('is sent again when nothing of it happened', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { BEGIN: [transient], INSERT: [{ kind: 'close' }] });
    expect(await client.batch(['INSERT 1', 'INSERT 2'])).toHaveLength(2);
    expect(sent(network, 'COMMIT')).toHaveLength(1);
    expect(sent(network, 'BEGIN')).toHaveLength(3);
  });

  it('is sent again when its ROLLBACK was lost with the connection, but not when that was answered with an error', async () => {
    for (const [rollback, begun] of [
      [{ kind: 'close' }, 2],
      [{ kind: 'error', errorClass: 'Internal', code: 'INTERNAL_ERROR', outcome: 0 }, 1],
    ] as const) {
      const network = new GroupNetwork('a', 'b');
      const client = clientOf(network);
      script(network, { INSERT: [transient], ROLLBACK: [rollback] });
      const outcome = await client.batch(['INSERT 1']).catch((error: unknown) => error);
      expect(sent(network, 'BEGIN')).toHaveLength(begun);
      if (begun === 2) {
        expect(outcome).toHaveLength(1);
      } else {
        expect(outcome).toMatchObject({ name: 'MnemicBatchError', index: 0, cause: { code: 'SHUTTING_DOWN' } });
      }
      expect(client.stats.leased).toBe(0);
    }
  });

  it('is the one its caller gave, whatever becomes of the list meanwhile', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { DELETE: [{ kind: 'close' }] });
    const statements = ['INSERT 1', 'DELETE 2'];
    const running = client.batch(statements);
    statements.length = 0;
    expect(await running).toHaveLength(2);
    // Out of JavaScript it may be something that can be read only once.
    const once = ['INSERT 1', 'DELETE 2'].values() as unknown as readonly string[];
    script(network, { DELETE: [{ kind: 'close' }] });
    expect(await client.batch(once)).toHaveLength(2);
    expect(sent(network, 'INSERT')).toHaveLength(4);
    expect(sent(network, 'COMMIT')).toHaveLength(2);
    await using lease = await client.acquire();
    expect(await lease.batch(['INSERT 1', 'DELETE 2'].values() as unknown as readonly string[])).toHaveLength(2);
  });

  it.each<[string, Answer | null]>([
    ['no answer', null],
    ['the end of the connection', { kind: 'close' }],
    ['an error after which work is sent again', transient],
    ['the end of the session', { kind: 'terminate' }],
  ])('is not sent again once its caller stopped it, also with %s after that', async (_, end) => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, { cancellationGrace: 100 });
    script(network, { INSERT: [{ kind: 'hold' }, { kind: 'ok' }] });
    const caller = new AbortController();
    const running = failed(client.batch(['INSERT 1'], { signal: caller.signal }));
    await until(() => sent(network, 'INSERT').length === 1, 'the first attempt');
    caller.abort(new Error('enough'));
    const [engine] = network.machine('a').engines.filter(({ held }) => held.size > 0);
    if (end !== null) {
      const [held] = engine?.held.keys() ?? [];
      engine?.release(held ?? -1, end);
    }
    expect(await running).toBeInstanceOf(Error);
    expect(sent(network, 'BEGIN')).toHaveLength(1);
  });

  it('is sent again or not by the statement that failed first, whatever became of those behind it', async () => {
    const own: Answer = { kind: 'error', errorClass: 'User', code: 'UNIQUE_VIOLATION' };
    for (const [insert, remove, begun] of [
      [transient, { kind: 'ok' }, 2],
      [transient, own, 2],
      [own, transient, 1],
    ] as const) {
      const network = new GroupNetwork('a', 'b');
      const client = clientOf(network);
      script(network, { INSERT: [insert], DELETE: [remove] });
      const outcome = await client.batch(['INSERT 1', 'DELETE 2']).catch((error: unknown) => error);
      expect(sent(network, 'BEGIN')).toHaveLength(begun);
      if (begun === 2) {
        expect(outcome).toHaveLength(2);
      } else {
        expect(outcome).toMatchObject({ name: 'MnemicBatchError', index: 0, cause: { code: 'UNIQUE_VIOLATION' } });
      }
    }
  });

  it('is sent again once begun only when each of its statements is one the end of a session takes back', async () => {
    const takenBack = [
      'FROM [T]',
      'with [x]',
      'Insert 1',
      'UPDATE',
      'REPLACE',
      'DELETE',
      'SEAL',
      'UNSEAL',
      '/* a /* b */ */ -- c\n INSERT',
    ];
    const others = [
      'COMMIT',
      'ROLLBACK',
      'GRANT',
      'CREATE INDEX',
      'INSERTED',
      'INSERT1',
      'POLISH [T]',
      '-- INSERT\n commit;',
      '',
      '\u00a0INSERT',
    ];
    for (const [statements, begun] of [
      ...takenBack.map((text) => [[text, 'DELETE FROM [Last]'], 2] as const),
      ...others.map((text) => [[text, 'DELETE FROM [Last]'], 1] as const),
      ...others.map((text) => [['DELETE FROM [Last]', text], 1] as const),
    ]) {
      const network = new GroupNetwork('a', 'b');
      const client = clientOf(network);
      script(network, { 'DELETE FROM [Last]': [{ kind: 'close' }] });
      const outcome = await client.batch(statements).catch((error: unknown) => error);
      expect(sent(network, 'BEGIN'), JSON.stringify(statements)).toHaveLength(begun);
      const last = statements.indexOf('DELETE FROM [Last]');
      if (last === 0 && /commit;?$/iu.test(statements[1])) {
        // The server may have run the COMMIT written behind the statement it was lost at.
        expect(outcome).toMatchObject({ name: 'MnemicConnectionError', outcome: 'unknown' });
      } else if (begun === 1) {
        expect(outcome).toMatchObject({ name: 'MnemicBatchError', index: last });
      } else {
        expect(outcome).toHaveLength(2);
      }
      await client.close();
    }
  });

  it('is not sent again for an error of its own', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { 'INSERT 2': { kind: 'error', errorClass: 'Conflict', code: 'WRITE_CONFLICT', outcome: 0 } });
    const error = await failed(client.batch(['INSERT 1', 'INSERT 2']));
    expect(error).toBeInstanceOf(MnemicBatchError);
    expect(sent(network, 'BEGIN')).toHaveLength(1);
  });

  it('has an unknown outcome when the answer to its COMMIT is lost', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { COMMIT: { kind: 'close' } });
    const error = await failed(client.batch(['INSERT 1']));
    expect(error).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
    expect((error as MnemicTransactionOutcomeUnknownError).txId).toMatch(GUID);
    expect(sent(network, 'BEGIN')).toHaveLength(1);
  });

  it('that began a second transaction names that one when the answer to its last COMMIT is lost', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { BEGIN: [{ kind: 'ok' }, { kind: 'ok', txId: groupId(2) }], COMMIT: [{ kind: 'ok' }, { kind: 'close' }] });
    const error = await failed(client.batch(['INSERT 1', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT 2']));
    expect(error).toMatchObject({ name: 'MnemicTransactionOutcomeUnknownError', txId: groupId(2) });
    expect(sent(network, 'INSERT', 'SHOW')).toEqual(['a INSERT 1', 'a INSERT 2']);
  });

  it('names no transaction when the answer to a COMMIT among its statements is lost, and is not sent again', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { COMMIT: { kind: 'close' } });
    const error = await failed(client.batch(['INSERT 1', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT 2']));
    expect(error).toMatchObject({ name: 'MnemicConnectionError', outcome: 'unknown' });
    expect(String(error)).toMatch(/outcome of the commit is unknown.*apply it twice/u);
    expect(sent(network, 'INSERT 1', 'SHOW')).toEqual(['a INSERT 1']);
  });
});

describe('a subscription of a client that follows a group', () => {
  it('lives on the server that takes writes and is never made again', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, 'a.test,b.test/kit?reads=read-only');
    const subscription = await client.subscribe('SUBSCRIBE TO [Things]');
    expect(sent(network)).toEqual(['a SUBSCRIBE TO [Things]']);
    const engine = network.machine('a').engines.find(({ statements }) => statements.length > 0);
    engine?.server.send(Opcode.SessionEnded, sessionEnded('NOT_WRITABLE'));
    engine?.server.end();
    await expect(subscription[Symbol.asyncIterator]().next()).rejects.toThrow(/session was ended/u);
    network.takeOver('b');
    await until(() => client.stats.leased === 0, 'the lease to come back');
    expect(sent(network, 'SUBSCRIBE')).toHaveLength(1);
  });

  it('ends with the client', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    await client.subscribe('SUBSCRIBE TO [Things]');
    await client.close();
    expect(network.open).toEqual([]);
  });
});

describe('a transaction of a client that follows a group', () => {
  it('runs again on the server that took over', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    let runs = 0;
    const value = await client.transaction(async (transaction) => {
      runs++;
      if (runs === 1) {
        network.machine('a').die();
        network.takeOver('b');
      }
      await transaction.execute('INSERT 1');
      return runs;
    });
    expect(value).toBe(2);
    expect(sent(network, 'COMMIT')).toEqual(['b COMMIT']);
    expect(client.stats.leased).toBe(0);
  });

  it('is rolled back before it runs again for a failure from elsewhere, and repeats nothing that took effect', async () => {
    const elsewhere = new GroupNetwork('x');
    elsewhere.machine('x').alone = true;
    const other = clientOf(elsewhere, 'x.test/kit');
    for (const kind of ['terminate', 'close'] as const) {
      const network = new GroupNetwork('a', 'b');
      const client = clientOf(network);
      script(elsewhere, { UPDATE: { kind } });
      let runs = 0;
      const error = await failed(
        client.transaction(async (transaction) => {
          runs++;
          await transaction.execute('INSERT 1');
          await other.execute('UPDATE');
        }),
      );
      expect(error).toBeInstanceOf(kind === 'close' ? MnemicConnectionError : MnemicError);
      expect(runs, kind).toBe(1);
      expect(sent(network, 'INSERT', 'COMMIT', 'ROLLBACK')).toEqual(['a INSERT 1', 'a ROLLBACK']);
    }
    // An error of a class that is repeated runs the function again, wherever it came from, once the first run was rolled back.
    for (const answer of [transient, { kind: 'end' }] as const) {
      const network = new GroupNetwork('a', 'b');
      script(elsewhere, { UPDATE: [answer] });
      await clientOf(network).transaction(async (transaction) => {
        await transaction.execute('INSERT 1');
        await other.execute('UPDATE');
      });
      expect(sent(network, 'INSERT', 'COMMIT', 'ROLLBACK')).toEqual(['a INSERT 1', 'a ROLLBACK', 'a INSERT 1', 'a COMMIT']);
    }
    // What it committed itself is done, whatever it throws then.
    const own = new GroupNetwork('a', 'b');
    script(elsewhere, { UPDATE: transient });
    const error = await failed(
      clientOf(own).transaction(async (transaction) => {
        await transaction.execute('INSERT 1');
        await transaction.execute('COMMIT');
        await other.execute('UPDATE');
      }),
    );
    expect(error).toMatchObject({ code: 'SHUTTING_DOWN' });
    expect(sent(own, 'INSERT', 'COMMIT')).toEqual(['a INSERT 1', 'a COMMIT']);
  });

  it('stays on its connection after a conflict, and runs as often as its options say', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { INSERT: { kind: 'error', errorClass: 'Conflict', code: 'WRITE_CONFLICT', outcome: 0 } });
    const work = client.transaction((transaction) => transaction.execute('INSERT 1'), {
      retry: { maxAttempts: 3, initialDelay: 0, maxDelay: 0 },
    });
    await expect(work).rejects.toMatchObject({ code: 'WRITE_CONFLICT' });
    expect(sent(network, 'BEGIN')).toHaveLength(3);
    expect(network.machine('a').engines.filter(({ statements }) => statements.length > 0)).toHaveLength(1);
  });

  it('runs again for as long as its server changes, however few conflicts its options allow', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    const conflict = { kind: 'error', errorClass: 'Conflict', code: 'WRITE_CONFLICT', outcome: 0 } as const;
    script(network, { INSERT: [transient, transient, transient, conflict, transient, transient, transient, transient] });
    const run = (maxAttempts: number): Promise<unknown> =>
      client.transaction((transaction) => transaction.execute('INSERT 1'), { retry: { maxAttempts, initialDelay: 0, maxDelay: 0 } });
    await run(2);
    expect(sent(network, 'BEGIN')).toHaveLength(9);
    // With one attempt, a function that ran never runs again, whatever ended it.
    script(network, { INSERT: [transient] });
    expect(await failed(run(1))).toMatchObject({ code: 'SHUTTING_DOWN' });
    expect(sent(network, 'BEGIN')).toHaveLength(10);
  });

  it('goes to the server that took over during the pause after a conflict', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { INSERT: [{ kind: 'error', errorClass: 'Conflict', code: 'WRITE_CONFLICT', outcome: 0 }] });
    vi.spyOn(Math, 'random').mockReturnValue(0.5);
    const running = client.transaction((transaction) => transaction.execute('INSERT 1'), { retry: { initialDelay: 400, maxDelay: 400 } });
    await until(() => sent(network, 'ROLLBACK').length === 1 || sent(network, 'INSERT').length === 1, 'the conflict');
    await new Promise((resolve) => setTimeout(resolve, 50));
    network.takeOver('b');
    await running;
    expect(sent(network, 'INSERT')).toEqual(['a INSERT 1', 'b INSERT 1']);
    expect(client.stats.leased).toBe(0);
  });

  it('waits before it runs again where it is, since no other server fits', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { INSERT: [{ kind: 'error', errorClass: 'Conflict', code: 'WRITE_CONFLICT', outcome: 0 }] });
    vi.spyOn(Math, 'random').mockReturnValue(0.5);
    const began = performance.now();
    await client.transaction((transaction) => transaction.execute('INSERT 1'), { retry: { initialDelay: 400, maxDelay: 400 } });
    expect(sent(network, 'BEGIN')).toHaveLength(2);
    expect(performance.now() - began).toBeGreaterThan(195);
  });

  it('tells how long ago it began by the wall clock when the other clock stood still', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { COMMIT: { kind: 'close' }, SHOW: { kind: 'outcome', state: 'committed', position: POSITION } });
    const now = Date.now.bind(Date);
    await client.transaction(() => {
      vi.spyOn(Date, 'now').mockImplementation(() => now() + 3_600_000);
      return Promise.resolve();
    });
    const [question = ''] = sent(network, 'SHOW');
    expect(Number(/AGE '(\d+)ms'/u.exec(question)?.[1])).toBeGreaterThanOrEqual(3_600_000);
  });

  it('asks on while every server has its places taken', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { selectMs: 500, settleMs: 20_000 });
    let commits = 0;
    network.script = (mql) => {
      if (mql.startsWith('COMMIT')) {
        commits++;
        network.machine('a').mood = network.machine('b').mood = 'crowded';
        setTimeout(() => {
          network.machine('a').mood = network.machine('b').mood = 'well';
        }, 1_200);
        return { kind: 'close' };
      }
      return mql.startsWith('SHOW') ? { kind: 'outcome', state: 'committed', position: POSITION } : undefined;
    };
    expect(await client.transaction(async () => Promise.resolve('done'))).toBe('done');
    expect(commits).toBe(1);
  });

  it('asks nothing of a transaction older than a server remembers', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { COMMIT: { kind: 'close' } });
    const now = Date.now.bind(Date);
    const running = client.transaction(() => {
      vi.spyOn(Date, 'now').mockImplementation(() => now() + 86_400_001);
      return Promise.resolve();
    });
    expect(await failed(running)).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
    expect(sent(network, 'SHOW')).toEqual([]);
  });

  it('has the next read hold what it may have written only while nobody can tell', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    const inDoubt: Answer = { kind: 'error', errorClass: 'Transient', code: 'SHUTTING_DOWN', outcome: 1 };
    script(network, { COMMIT: inDoubt, SHOW: { kind: 'outcome', state: 'not-committed' } });
    await failed(client.transaction(() => Promise.resolve(), { retry: false }));
    expect(await nextRead(network, client)).toMatchObject({ maxStalenessMs: 100 });
    script(network, { COMMIT: { kind: 'close' }, SHOW: { kind: 'outcome', state: 'unknown' } });
    await failed(client.transaction(() => Promise.resolve(), { retry: false }));
    expect(await nextRead(network, client)).toMatchObject({ maxStalenessMs: 0 });
  });

  it('does not run again without retries, but still learns what became of its COMMIT', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { COMMIT: { kind: 'close' }, SHOW: { kind: 'outcome', state: 'committed', position: POSITION } });
    expect(await client.transaction(() => Promise.resolve('value'), { retry: false })).toBe('value');
    script(network, { COMMIT: { kind: 'close' }, SHOW: { kind: 'outcome', state: 'not-committed' } });
    const error = await failed(client.transaction(() => Promise.resolve('value'), { retry: false }));
    // The connection ended, and nothing is in doubt any more.
    expect(error).toBeInstanceOf(MnemicConnectionError);
    expect(sent(network, 'BEGIN')).toHaveLength(2);
  });

  it('fails as unknown when the caller cancels while it asks', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { COMMIT: { kind: 'close' }, SHOW: { kind: 'hold' } });
    const caller = new AbortController();
    const running = failed(client.transaction(() => Promise.resolve(1), { signal: caller.signal }));
    await until(() => sent(network, 'SHOW').length === 1, 'the question');
    caller.abort(new Error('enough'));
    const error = await running;
    expect(error).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
    expect((error as MnemicTransactionOutcomeUnknownError).txId).toMatch(GUID);
  });

  it('fails as unknown when the client closes while it asks', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { settleMs: 60_000 });
    script(network, { COMMIT: { kind: 'close' }, SHOW: { kind: 'hold' } });
    const running = failed(client.transaction(() => Promise.resolve(1)));
    await until(() => sent(network, 'SHOW').length === 1, 'the question');
    await client.close();
    const error = await running;
    expect(error).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
    expect((error as MnemicTransactionOutcomeUnknownError).txId).toMatch(GUID);
    expect((error as Error).message).toContain('closed');
    expect((error as Error).cause).toMatchObject({ reason: 'pool-closed' });
    expect(network.open).toEqual([]);
  });
});

describe('the outcome of a transaction', () => {
  it('is asked of the server that takes writes, and again when the answer is lost', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, {
      SHOW: [
        { kind: 'close' },
        { kind: 'outcome', state: 'committed', position: POSITION },
        { kind: 'outcome', state: 'unknown', reason: 'NOT_KNOWN_HERE' },
        { kind: 'outcome', state: 'running' },
      ],
    });
    const committed = await client.transactionOutcome(groupId(9), 1_500.2);
    expect(committed).toMatchObject({ state: 'committed', reason: null });
    expect(committed.position).toContain('77');
    expect(await client.transactionOutcome(groupId(9))).toEqual({ state: 'unknown', position: null, reason: 'NOT_KNOWN_HERE' });
    expect(await client.transactionOutcome(groupId(9))).toEqual({ state: 'running', position: null, reason: null });
    const asked = `a SHOW TRANSACTION OUTCOME '${groupId(9)}'`;
    expect(sent(network).map((text) => text.replace(/'\d+ms'/u, "'…'"))).toEqual([
      `${asked} OPTION(AGE '…')`,
      `${asked} OPTION(AGE '…')`,
      asked,
      asked,
    ]);
  });

  it('stays unknown, by the id that was asked about, when no answer ever comes, and marks no write as lost', async () => {
    const doubtful: Answer = { kind: 'error', errorClass: 'Cancellation', code: 'COMMIT_OUTCOME_UNKNOWN', outcome: 1 };
    for (const [answer, cause] of [
      [{ kind: 'close' }, MnemicConnectionError],
      [transient, MnemicError],
      [doubtful, MnemicError],
    ] as const) {
      const network = new GroupNetwork('a', 'b');
      const client = clientOf(network, undefined, {}, { settleMs: 400, pauseFirstMs: 1, pauseMostMs: 10 });
      script(network, { INSERT: { kind: 'ok', position: POSITION }, SHOW: answer });
      await client.execute('INSERT');
      const error = await failed(client.transactionOutcome(groupId(9), 1_500));
      expect(error).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
      expect((error as MnemicTransactionOutcomeUnknownError).txId).toBe(groupId(9));
      expect((error as Error).cause).toBeInstanceOf(cause);
      if (answer !== doubtful) {
        // Until the settling time ends, however often that is.
        expect(sent(network, 'SHOW').length).toBeGreaterThan(5);
      }
      expect(await nextRead(network, client)).toMatchObject({ maxStalenessMs: 100, minPosition: POSITION });
    }
  });

  it('tells the last failure as its cause when the time ends in the middle of a question, and else that none answered', async () => {
    for (const [answers, reason] of [
      [[{ kind: 'close' }, { kind: 'hold' }], 'closed'],
      [[{ kind: 'hold' }], 'timeout'],
    ] as const) {
      const network = new GroupNetwork('a', 'b');
      const client = clientOf(network, undefined, {}, { settleMs: 500, pauseFirstMs: 1, pauseMostMs: 1 });
      script(network, { SHOW: answers });
      const error = await failed(client.transactionOutcome(groupId(9), 1_500));
      expect(error).toMatchObject({ txId: groupId(9), cause: { name: 'MnemicConnectionError', reason } });
      expect(sent(network, 'SHOW')).toHaveLength(answers.length);
    }
  });

  it('fails with what the caller or a refusal says, and as unknown when the client closes', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { settleMs: 60_000, pauseFirstMs: 60_000, pauseMostMs: 60_000 });
    script(network, { SHOW: { kind: 'error', errorClass: 'User', code: 'FEATURE_NOT_SUPPORTED', outcome: 0 } });
    expect(await failed(client.transactionOutcome(groupId(9)))).toMatchObject({ code: 'FEATURE_NOT_SUPPORTED' });
    script(network, { SHOW: transient });
    const caller = new AbortController();
    const cancelled = failed(client.transactionOutcome(groupId(9), 1_500, { signal: caller.signal }));
    await until(() => sent(network, 'SHOW').length === 2, 'the question');
    const enough = new Error('enough');
    caller.abort(enough);
    expect(await cancelled).toBe(enough);
    const closed = failed(client.transactionOutcome(groupId(9), 1_500));
    await until(() => sent(network, 'SHOW').length === 3, 'the question');
    await client.close();
    expect(await closed).toMatchObject({ code: 'COMMIT_OUTCOME_UNKNOWN', txId: groupId(9), cause: { reason: 'pool-closed' } });
    // One asked of a client that is closed already was never on its way.
    expect(await failed(client.transactionOutcome(groupId(9), 1_500))).toMatchObject({ reason: 'pool-closed' });
  });

  it('is asked of the server that takes writes next, however long none does', async () => {
    const network = new GroupNetwork('a', 'b');
    network.writer = 'nobody';
    const client = clientOf(network, undefined, {}, { selectMs: 30, settleMs: 20_000 });
    script(network, { SHOW: { kind: 'outcome', state: 'committed', position: POSITION } });
    const asked = client.transactionOutcome(groupId(9), 1_500);
    await new Promise((resolve) => setTimeout(resolve, 200));
    network.takeOver('b');
    expect(await asked).toMatchObject({ state: 'committed' });
  });

  it('is asked with the age at the call and the time the question waited', async () => {
    const network = new GroupNetwork('a', 'b');
    network.writer = 'nobody';
    const client = clientOf(network);
    script(network, { SHOW: { kind: 'outcome', state: 'running' } });
    const asked = client.transactionOutcome(groupId(9), 1_500.2);
    await new Promise((resolve) => setTimeout(resolve, 60));
    network.takeOver('b');
    await asked;
    const age = Number(/AGE '(\d+)ms'/u.exec(sent(network, 'SHOW')[0] ?? '')?.[1]);
    expect(age).toBeGreaterThanOrEqual(1_560);
    expect(age).toBeLessThan(4_000);
  });

  it('is asked without an age that has passed what a server remembers', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { SHOW: { kind: 'outcome', state: 'unknown' } });
    await client.transactionOutcome(groupId(9), 86_400_000);
    expect(sent(network, 'SHOW')).toEqual([`a SHOW TRANSACTION OUTCOME '${groupId(9)}'`]);
  });

  it.each([
    ['mine', 1, TypeError],
    ["' OPTION(AGE '1d')", 1, TypeError],
    [groupId(9), 0, RangeError],
    [groupId(9), Number.NaN, RangeError],
    [groupId(9), 86_400_001, RangeError],
  ] as const)('is not asked for %j of the age %d', async (txId, age, type) => {
    const network = new GroupNetwork('a', 'b');
    await expect(clientOf(network).transactionOutcome(txId, age)).rejects.toThrow(type);
    expect(network.opened).toEqual([]);
  });
});

describe('a full pool', () => {
  it('fails a call that still waits there when its time to choose a server is over', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, { pool: { maxConnections: 1, acquireTimeout: 60_000 } }, { selectMs: 500 });
    await using lease = await client.acquire();
    const error = await failed(client.execute('DELETE FROM [T]'));
    expect(error).toBeInstanceOf(MnemicPoolExhaustedError);
    expect(error).toMatchObject({ host: 'a.test', maxConnections: 1 });
    expect(lease.closed).toBe(false);
  });

  it('is not to blame for a call that waited for its turn to open a connection', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, { pool: { maxConnections: 50, acquireTimeout: 60_000 } }, { selectMs: 500 });
    await using lease = await client.acquire();
    network.machine('a').mood = network.machine('b').mood = 'silent';
    const calls = Array.from({ length: 6 }, () => failed(client.execute('DELETE FROM [T]')));
    await until(() => client.stats.pending === 4, 'four to wait for their turn');
    for (const error of await Promise.all(calls)) {
      expect(error).not.toBeInstanceOf(MnemicPoolExhaustedError);
      expect(error instanceof MnemicConnectionError || error instanceof MnemicNoServerError, String(error)).toBe(true);
    }
    expect(lease.closed).toBe(false);
  });

  it('keeps the reason of a call that is refused there for another', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('b').mood = 'gone';
    const client = clientOf(network, undefined, { pool: { maxConnections: 1, acquireTimeout: 60_000 } });
    await using lease = await client.acquire();
    const refused = failed(client.execute('DELETE FROM [T]'));
    await until(() => client.stats.pending === 1, 'the call waits in the pool');
    Object.assign(network.machine('b'), { mood: 'well', group: 2 });
    expect(await refused).toMatchObject({ code: 'SERVERS_NOT_ONE_GROUP' });
    expect(lease.closed).toBe(false);
  });
});

describe('a call that waits', () => {
  it('ends at once when the client closes, wherever it waits', async () => {
    for (let round = 0; round < 60; round++) {
      const network = new GroupNetwork('a', 'b');
      const client = clientOf(network, undefined, { pool: { maxConnections: 2, acquireTimeout: 60_000 } }, { selectMs: 60_000 });
      const held = round % 3 === 0 ? [] : [await client.acquire(), await client.acquire()];
      const calls = Array.from({ length: 100 }, (_, at) => (at % 2 === 0 ? client.execute('INSERT') : client.acquire()));
      const ends = Promise.allSettled(calls);
      for (let turns = 0; turns < round; turns++) {
        await Promise.resolve();
      }
      if (round % 3 === 2) {
        void held[0]?.release();
      }
      const closed = client.close();
      const began = performance.now();
      for (const end of await ends) {
        if (end.status === 'fulfilled') {
          await (end.value as { release?: () => Promise<void> }).release?.();
        } else {
          expect(end.reason).toMatchObject({ reason: 'pool-closed' });
        }
      }
      expect(performance.now() - began).toBeLessThan(1_000);
      await Promise.all(held.map((lease) => lease.release()));
      await closed;
      expect(network.open).toEqual([]);
    }
  });

  const retry = { initialDelay: 60_000, maxDelay: 60_000 };
  it.each([
    ['a statement', 'a.test,b.test/kit', (client: Client) => client.execute('UPDATE')],
    ['a transaction that goes elsewhere', 'a.test,b.test/kit', (client: Client) => client.transaction(() => client.execute('UPDATE'))],
    ['a transaction that stays', 'a.test,b.test/kit', (client: Client) => client.transaction((one) => one.execute('CONFLICT'), { retry })],
    ['a transaction of one server', 'a.test/kit', (client: Client) => client.transaction((one) => one.execute('CONFLICT'), { retry })],
  ])('ends as the client closes, in the pause before its next attempt: %s', async (_, servers, work) => {
    vi.spyOn(Math, 'random').mockReturnValue(0.99);
    const network = new GroupNetwork('a', ...(servers.includes('b.test') ? ['b'] : []));
    network.machine('a').alone = !servers.includes('b.test');
    const client = clientOf(network, servers, {}, { pauseFirstMs: 60_000, pauseMostMs: 60_000, selectMs: 60_000 });
    script(network, { UPDATE: transient, CONFLICT: { kind: 'error', errorClass: 'Conflict', code: 'WRITE_CONFLICT', outcome: 0 } });
    const running = failed(work(client));
    await until(() => sent(network, 'UPDATE', 'CONFLICT').length > 0, 'the first attempt');
    await new Promise((resolve) => setTimeout(resolve, 20));
    const began = performance.now();
    await client.close();
    expect(await running).toMatchObject({ reason: 'pool-closed' });
    expect(performance.now() - began).toBeLessThan(2_000);
    expect(sent(network, 'UPDATE', 'CONFLICT')).toHaveLength(1);
  });

  it('signs in to a server that ends each session as it begins only after growing pauses', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { selectMs: 1_000, pauseFirstMs: 20, pauseMostMs: 1_000 });
    await client.execute('INSERT');
    network.machine('a').mood = network.machine('b').mood = 'brief';
    for (const { server } of network.machine('a').open) {
      server.end();
    }
    const before = network.opened.length;
    await failed(client.execute('UPDATE'));
    expect(sent(network, 'UPDATE')).toEqual([]);
    expect(network.opened.length - before).toBeGreaterThan(2);
    expect(network.opened.length - before).toBeLessThan(60);
  });
});

describe('a call beside a server that changes', () => {
  it('opens a new connection when the client gave its opening up and the server is well again at once', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    await using lease = await client.acquire();
    await lease.execute('INSERT [T] { Id = 1 }');
    const a = network.machine('a');
    const used = a.engines.find(({ statements }) => statements.length > 0);
    // Nobody answers the sign-in of the connection the next call has to open.
    a.mood = 'silent';
    const opened = a.engines.length;
    const call = client.execute('DELETE FROM [T]');
    await until(() => a.engines.length > opened, 'the call opens a connection');
    a.mood = 'well';
    // A connection to it ends, so it is suspect, and the check that follows at once finds it well.
    used?.server.end();
    await call;
    expect(sent(network, 'DELETE')).toEqual(['a DELETE FROM [T]']);
    expect(a.engines.length).toBeGreaterThan(opened + 2);
  });

  it('is not left with a silent server that another took over from, though the group names it no more', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { heartbeatMs: 60_000, pongMs: 60_000, shortPongMs: 100, settleMs: 200 });
    network.script = (mql, engine) =>
      mql.startsWith('DELETE') && engine === network.machine('a').engines.at(-1) ? { kind: 'hold' } : undefined;
    const call = failed(client.execute('DELETE FROM [T]'));
    await until(() => sent(network, 'DELETE').length > 0, 'the statement arrives');
    network.machine('a').mood = 'silent';
    network.hosts.delete('a');
    network.revision++;
    const began = performance.now();
    network.takeOver('b');
    expect(await call).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
    expect(performance.now() - began).toBeLessThan(5_000);
    expect(sent(network, 'DELETE')).toEqual(['a DELETE FROM [T]']);
  });
});

describe('an address that leads to another server than before', () => {
  it('ends in the server that takes writes, by whichever connection finds it', async () => {
    const network = new GroupNetwork('a', 'b');
    let opened = 0;
    network.leads = (host) => (host === 'lb.test' ? (opened++ % 2 === 0 ? 'b' : 'a') : host.slice(0, 1));
    const client = clientOf(network, 'lb.test/kit');
    for (let write = 1; write <= 20; write++) {
      await client.execute(`INSERT ${write}`);
    }
    expect(sent(network, 'INSERT')).toHaveLength(20);
    expect(sent(network, 'INSERT').every((text) => text.startsWith('a '))).toBe(true);
    expect(network.opened.length).toBeLessThan(10);
  });

  it('keeps no call going round without a pause while it leads elsewhere', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, 'a.test/kit', {}, { selectMs: 1_000, checkGapMs: 100, downFirstMs: 100, downMostMs: 200 });
    const lease = await client.acquire();
    await until(() => client.servers.every(({ state }) => state === 'Up'), 'both servers');
    // Both addresses lead to the one that only reads, while the connections to the other still live.
    network.leads = () => 'b';
    const before = network.opened.length;
    const ends = await Promise.allSettled([client.execute('INSERT 1'), client.execute('INSERT 2'), client.execute('INSERT 3')]);
    // It fails in time, or the server that only reads carries it on.
    for (const end of ends) {
      expect(end.status === 'fulfilled' || (end.reason as { code?: unknown }).code === 'NO_WRITABLE_SERVER').toBe(true);
    }
    expect(network.opened.length - before).toBeLessThan(40);
    network.leads = null;
    await lease.execute('INSERT 4');
    await lease.release();
    await client.execute('INSERT 5');
    expect(sent(network, 'INSERT 4')).toEqual(['a INSERT 4']);
    expect(sent(network, 'INSERT 5')).toHaveLength(1);
  });
});

describe('a client without background work', () => {
  const worker = (network: GroupNetwork, timers: Partial<GroupTimers> = {}): Client => {
    const client = createClientWith(`tcp://sa:${PASSWORD}@a.test,b.test/kit`, {}, { ...defaultsOf(network, timers), watches: false });
    clients.push(client);
    return client;
  };

  it('signs in once for a call, whose check has the connection it runs on', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = worker(network);
    await client.execute('DELETE FROM [T]');
    await client.execute('DELETE FROM [T]');
    expect(network.opened).toEqual(['a.test:5150']);
    expect(client.stats).toMatchObject({ size: 1, idle: 1 });
  });

  it('signs in once for a single connection too, and leaves none beside it', async () => {
    const network = new GroupNetwork('a', 'b');
    network.writer = 'b';
    const connection = await connectWith(`tcp://sa:${PASSWORD}@a.test,b.test/kit`, {}, { ...defaultsOf(network), watches: false });
    clients.push(connection);
    expect(network.opened).toEqual(['a.test:5150', 'b.test:5150']);
    expect(network.machine('a').open).toEqual([]);
    expect(network.machine('b').open).toHaveLength(1);
  });

  it('asks the next server beside one that accepts connections and never answers', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('a').mood = 'silent';
    network.writer = 'b';
    const client = worker(network, { nextCheckMs: 50 });
    await client.execute('DELETE FROM [T]');
    // The check of the silent one ends with the call and says nothing of it.
    expect(network.machine('a').open).toEqual([]);
    expect(client.servers.find(({ host }) => host === 'a.test')).toMatchObject({ state: 'New', lastFailure: null });
    await client.execute('DELETE FROM [T]');
    expect(network.opened).toEqual(['a.test:5150', 'b.test:5150']);
  });

  it('leaves no connection to a silent server beside a single one', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('a').mood = 'silent';
    network.writer = 'b';
    const defaults = { ...defaultsOf(network, { nextCheckMs: 50 }), watches: false };
    const connection = await connectWith(`tcp://sa:${PASSWORD}@a.test,b.test/kit`, {}, defaults);
    clients.push(connection);
    expect(network.machine('a').open).toEqual([]);
    expect(network.machine('b').open).toHaveLength(1);
  });

  it('takes the answer of a server that is only slow', async () => {
    const network = new GroupNetwork('a', 'b');
    const { transport } = network;
    const slow: TransportFactory = async (target) => {
      if (target.host === 'a.test') {
        await until(() => network.machine('b').engines.length > 0, 'the other was asked');
        await new Promise((resolve) => setTimeout(resolve, 20));
      }
      return transport(target);
    };
    const defaults = { ...defaultsOf(network, { nextCheckMs: 50 }), transport: slow, watches: false };
    const client = createClientWith(`tcp://sa:${PASSWORD}@a.test,b.test/kit`, {}, defaults);
    clients.push(client);
    await client.execute('DELETE FROM [T]');
    expect(sent(network)).toEqual(['a DELETE FROM [T]']);
    expect(network.machine('a').engines).toHaveLength(1);
  });

  it('leaves a server whose new connection does not open, and closes that one once the call has another', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = worker(network, { nextCheckMs: 50 });
    const lease = await client.acquire();
    network.machine('a').mood = 'silent';
    network.takeOver('b');
    await client.execute('DELETE FROM [T]');
    expect(sent(network)).toEqual(['b DELETE FROM [T]']);
    expect(network.opened).toEqual(['a.test:5150', 'a.test:5150', 'b.test:5150']);
    expect(network.machine('a').open).toHaveLength(1);
    await lease.release();
  });

  it('leaves a server that answers no Ping on a connection at hand', async () => {
    const network = new GroupNetwork('a', 'b');
    const defaults = { ...defaultsOf(network, { nextCheckMs: 50 }), watches: false };
    const client = createClientWith(`tcp://sa:${PASSWORD}@a.test,b.test/kit`, { pool: { healthCheckBypassWindow: 0 } }, defaults);
    clients.push(client);
    await client.execute('DELETE FROM [Before]');
    network.machine('a').mood = 'silent';
    network.takeOver('b');
    const began = performance.now();
    await client.execute('DELETE FROM [After]');
    expect(performance.now() - began).toBeLessThan(1_000);
    expect(sent(network, 'After')).toEqual(['b DELETE FROM [After]']);
    expect(network.machine('a').open).toEqual([]);
  });

  it('is told of a database that nobody has', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('a').mood = network.machine('b').mood = 'without kit';
    expect(await failed(worker(network).execute('DELETE FROM [T]'))).toMatchObject({ code: 'DATABASE_NOT_FOUND' });
  });

  it('hears on the connections it has who takes writes, while a call waits', async () => {
    const network = new GroupNetwork('a', 'b');
    network.writer = 'nobody';
    const client = worker(network);
    const written = client.execute('DELETE FROM [T]');
    await until(() => client.stats.idle === 2, 'both were asked');
    network.takeOver('b');
    await written;
    expect(sent(network)).toEqual(['b DELETE FROM [T]']);
    expect(network.opened).toEqual(['a.test:5150', 'b.test:5150']);
  });

  it('asks a server again to which it has no connection left, while a call waits', async () => {
    const network = new GroupNetwork('a', 'b');
    network.writer = 'nobody';
    const client = worker(network);
    const written = client.execute('DELETE FROM [T]');
    await until(() => client.stats.idle === 2, 'both were asked');
    network.writer = 'b';
    network.epoch++;
    for (const { server } of network.open) {
      server.end();
    }
    await written;
    expect(sent(network)).toEqual(['b DELETE FROM [T]']);
  });
});

describe('what the application is told of the servers', () => {
  it('comes one view at a time, the newest, and none after closing', async () => {
    const network = new GroupNetwork('a', 'b');
    const views: string[] = [];
    let running = 0;
    let most = 0;
    let go = (): void => undefined;
    const client = clientOf(network, undefined, {
      onServersChanged: async (servers: readonly ServerView[]) => {
        most = Math.max(most, ++running);
        views.push(servers.map(({ id, state, takesWrites }) => `${id} ${state}${takesWrites ? ' writes' : ''}`).join(', '));
        await new Promise<void>((resolve) => {
          go = resolve;
        });
        running--;
        throw new Error('the application failed');
      },
    });
    await client.execute('INSERT');
    await until(() => views.length === 1, 'the first view');
    network.takeOver('b');
    network.takeOver('a');
    network.takeOver('b');
    await until(() => client.servers.find(({ takesWrites }) => takesWrites)?.id === 'b', 'the takeover');
    go();
    await until(() => views.length === 2, 'the second view');
    expect(views.at(-1)).toBe('a Up, b Up writes');
    expect(most).toBe(1);
    network.takeOver('a');
    await until(() => client.servers.find(({ takesWrites }) => takesWrites)?.id === 'a', 'the last takeover');
    const closing = client.close();
    go();
    await closing;
    expect(views).toHaveLength(2);
  });

  it('comes no more once nothing changes', async () => {
    const network = new GroupNetwork('a', 'b');
    let told = 0;
    const client = clientOf(network, undefined, {
      onServersChanged: () => {
        told++;
        return new Promise((resolve) => setTimeout(resolve, 1));
      },
    });
    await client.execute('INSERT');
    await until(() => client.servers.every(({ state }) => state === 'Up'), 'both servers');
    await new Promise((resolve) => setTimeout(resolve, 20));
    const before = told;
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(before).toBeGreaterThan(0);
    expect(told).toBe(before);
  });

  it('may close the client from within', async () => {
    const network = new GroupNetwork('a', 'b');
    let closed: Promise<void> | null = null;
    const client = clientOf(network, undefined, { onServersChanged: () => (closed ??= client.close()) });
    await client.execute('INSERT').catch(() => undefined);
    await until(() => closed !== null, 'the callback');
    await client.close();
    expect(network.open).toEqual([]);
  });

  it('is there to ask for, a failure with its time', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    expect(client.servers.map(({ host, state }) => [host, state])).toEqual([
      ['a.test', 'New'],
      ['b.test', 'New'],
    ]);
    await client.execute('INSERT');
    const before = Date.now();
    network.machine('b').die();
    await until(() => client.servers.some(({ state }) => state === 'Down'), 'the failure');
    const [a, b] = client.servers;
    expect(a).toMatchObject({ id: 'a', state: 'Up', takesWrites: true, lastFailure: null });
    expect(b).toMatchObject({ id: 'b', state: 'Down', takesWrites: false });
    expect(b?.lastFailure?.error).toBeInstanceOf(Error);
    expect(Math.abs((b?.lastFailure?.at.getTime() ?? 0) - before)).toBeLessThan(5_000);
  });
});

describe('positions', () => {
  it('are told of every answer and of the client, and taken by another', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    expect(client.position).toBeNull();
    script(network, { INSERT: { kind: 'ok', position: POSITION }, FROM: { kind: 'rows', ids: [1], position: POSITION + 1n } });
    const { position } = await client.execute('INSERT');
    expect(position).toContain('77');
    expect(position).toBe(client.position);
    const result = client.query('FROM [Things]');
    await result.all();
    expect((await result.summary()).position).toBe(client.position);
    const other = clientOf(network, 'b.test/kit?reads=read-only&staleness=5s');
    await other.query('FROM [Before]').all();
    await other.query('FROM [After]', undefined, { after: position ?? '' }).all();
    expect(marksOf(network, 'FROM [After]')).toMatchObject([{ read: { minPosition: POSITION + 1n } }]);
  });

  const inDoubt: Answer = { kind: 'error', errorClass: 'Transient', code: 'SHUTTING_DOWN', outcome: 1 };
  const unmarked: Answer = { kind: 'error', errorClass: 'Cancellation', code: 'COMMIT_OUTCOME_UNKNOWN' };
  const leftEarly = async (client: Client): Promise<void> => {
    const rows = client.query('UPDATE … RETURNING', undefined, { reads: 'writable' })[Symbol.asyncIterator]();
    void rows.next().catch(() => undefined);
    await vi.waitFor(() => {
      expect(client.stats.leased).toBe(1);
    });
    await new Promise((resolve) => setTimeout(resolve, 5));
    await rows.return?.();
  };
  const all = 'a.test,b.test/kit';
  const direct = 'a.test/kit?direct=true';
  const byLease =
    (...statements: readonly string[]) =>
    async (client: Client): Promise<void> => {
      await using lease = await client.acquire();
      for (const mql of statements) {
        await lease.execute(mql).catch(() => undefined);
      }
    };
  it.each<[string, string, Readonly<Record<string, Answer>>, (client: Client) => Promise<unknown>]>([
    ['a write through the client', all, { UPDATE: { kind: 'close' } }, (client) => client.execute('UPDATE')],
    ['a write on a lease', all, { UPDATE: { kind: 'close' } }, byLease('UPDATE')],
    ['a write on a lease, in doubt', all, { UPDATE: inDoubt }, byLease('UPDATE')],
    ['a write on a lease, in doubt after its position', all, { UPDATE: { ...inDoubt, position: POSITION } }, byLease('UPDATE')],
    ['a write on a lease, broken off after its position', all, { UPDATE: { kind: 'close', position: POSITION } }, byLease('UPDATE')],
    ['a write, in doubt after its position', all, { UPDATE: { ...inDoubt, position: POSITION } }, (client) => client.execute('UPDATE')],
    [
      'a write, broken off after its position',
      all,
      { UPDATE: { kind: 'close', position: POSITION } },
      (client) => client.execute('UPDATE'),
    ],
    ['a write on a lease without a position', all, {}, byLease('UPDATE')],
    ['a COMMIT as text on a lease', all, { COMMIT: { kind: 'close' } }, byLease('BEGIN TRANSACTION', 'UPDATE', 'COMMIT')],
    [
      'a write on a lease, given up',
      all,
      { UPDATE: { kind: 'hold' } },
      async (client) => {
        await using lease = await client.acquire();
        await lease.execute('UPDATE', undefined, { signal: AbortSignal.timeout(5) });
      },
    ],
    [
      'the COMMIT of a function that sent it itself',
      all,
      { COMMIT: { kind: 'close' } },
      (client) =>
        client.transaction(async (transaction) => {
          await transaction.execute('UPDATE');
          await transaction.execute('COMMIT').catch(() => undefined);
        }),
    ],
    [
      'the rows of a write',
      all,
      { UPDATE: { kind: 'close' } },
      async (client) => {
        await using lease = await client.acquire();
        await lease.query('UPDATE … RETURNING').all();
      },
    ],
    ['the COMMIT of a batch', all, { COMMIT: { kind: 'close' } }, (client) => client.batch(['UPDATE'])],
    [
      'a write of a batch behind a COMMIT of its own',
      all,
      { COMMIT: { kind: 'ok', position: POSITION }, UPDATE: { kind: 'close' } },
      (client) => client.batch(['COMMIT', 'UPDATE']),
    ],
    [
      'a write of a batch behind a ROLLBACK of its own',
      all,
      { ROLLBACK: { kind: 'close' }, UPDATE: { kind: 'close' } },
      (client) => client.batch(['ROLLBACK', 'UPDATE']),
    ],
    [
      'a write of a batch behind a ROLLBACK of its own on a lease',
      all,
      { ROLLBACK: { kind: 'close' }, UPDATE: { kind: 'close' } },
      async (client) => {
        await using lease = await client.acquire();
        await lease.batch(['ROLLBACK', 'UPDATE']);
      },
    ],
    [
      'a write after the COMMIT a function sent itself',
      all,
      { UPDATE: { kind: 'close' } },
      (client) =>
        client.transaction(async (transaction) => {
          await transaction.execute('COMMIT');
          await transaction.execute('UPDATE').catch(() => undefined);
        }),
    ],
    [
      'a write whose lease was given back meanwhile',
      all,
      { UPDATE: { kind: 'hold' } },
      async (client) => {
        const lease = await client.acquire();
        const running = lease.execute('UPDATE').catch(() => undefined);
        await lease.release();
        await running;
      },
    ],
    ['a COMMIT of unknown outcome that nobody marked', all, { COMMIT: unmarked }, byLease('BEGIN TRANSACTION', 'UPDATE', 'COMMIT')],
    ['such a COMMIT with direct', direct, { COMMIT: unmarked }, (client) => client.transaction(() => Promise.resolve())],
    ['the rows of a write that were left early', all, { UPDATE: { kind: 'hold' } }, leftEarly],
    ['the rows of a write that were left early, with direct', direct, { UPDATE: { kind: 'hold' } }, leftEarly],
    [
      'the rows of a write whose call was cancelled',
      all,
      { UPDATE: { kind: 'hold' } },
      (client) => client.query('UPDATE … RETURNING', undefined, { reads: 'writable', signal: AbortSignal.timeout(5) }).all(),
    ],
    ['a write with direct', direct, { UPDATE: { kind: 'close' } }, (client) => client.execute('UPDATE')],
    ['a write with direct without a position', direct, {}, (client) => client.execute('UPDATE')],
    ['a write on a lease with direct', direct, { UPDATE: { kind: 'close' } }, byLease('UPDATE')],
    ['a COMMIT with direct', direct, { COMMIT: { kind: 'close' } }, (client) => client.transaction(() => Promise.resolve())],
  ])('that nobody knows after %s was lost have the next read current', async (_, servers, answers, work) => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, servers, { cancellationGrace: 5 });
    network.machine('a').engines.push = (...engines) => {
      for (const engine of engines) {
        // Nobody answers what is cancelled.
        engine.onCancel = () => undefined;
      }
      return Array.prototype.push.apply(network.machine('a').engines, engines);
    };
    script(network, { INSERT: { kind: 'ok', position: POSITION } });
    await client.execute('INSERT');
    expect(await nextRead(network, client)).toMatchObject({ maxStalenessMs: 100, minPosition: POSITION });
    script(network, answers);
    await work(client).catch(() => undefined);
    expect(await nextRead(network, client)).toMatchObject({ maxStalenessMs: 0 });
  });

  const ok: Answer = { kind: 'ok' };
  const told: Answer = { kind: 'ok', position: POSITION };
  const later: Answer = { kind: 'ok', position: POSITION + 2n };
  const own: Answer = { kind: 'error', errorClass: 'User', code: 'UNIQUE_VIOLATION', outcome: 0 };
  const passes: Answer = { kind: 'error', errorClass: 'Transient', code: 'SHUTTING_DOWN', outcome: 0 };
  /** What a read that may be 100 ms old is declared with after a batch, to whose statements the server gave each its answer. */
  const readAfterBatch = async (
    on: 'client' | 'lease',
    statements: readonly string[],
    answers: readonly Answer[],
    signal?: AbortSignal,
  ): Promise<Marks['read']> => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, all, { cancellationGrace: 5 });
    const left = [...answers];
    network.script = (mql) =>
      mql.startsWith('BEGIN') || mql.startsWith('FROM') ? undefined : (left.shift() ?? (mql === 'COMMIT' ? told : undefined));
    const lease = on === 'lease' ? await client.acquire() : null;
    await (lease ?? client).batch(statements, signal === undefined ? {} : { signal }).catch(() => undefined);
    await lease?.release();
    return nextRead(network, client);
  };

  // The statements, what the server answers to each, and the position the next read must have, or null for one that must be current.
  it.each<[readonly string[], readonly Answer[], bigint | null]>([
    [['INSERT 1', 'COMMIT', 'INSERT 2'], [ok, told, own], POSITION],
    [['INSERT 1', 'COMMIT', 'INSERT 2'], [ok, told, passes], POSITION],
    [['ROLLBACK', 'INSERT 1', 'INSERT 2'], [told, later, own], POSITION + 2n],
    [['ROLLBACK', 'INSERT 1', 'INSERT 2'], [told, own, later], POSITION + 2n],
    [['INSERT 1', 'COMMIT', 'INSERT 2'], [ok, ok, own], null],
    [['ROLLBACK', 'INSERT 1', 'INSERT 2'], [ok, ok, own], null],
    [['INSERT 1', 'COMMIT'], [ok, inDoubt], null],
    [['INSERT 1', 'GRANT'], [ok, inDoubt], null],
    [['INSERT 1', 'COMMIT'], [ok, { ...inDoubt, position: POSITION }], null],
    [['INSERT 1', 'COMMIT'], [ok, { kind: 'close', position: POSITION }], null],
    [['INSERT 1', 'COMMIT', 'INSERT 2'], [ok, told, inDoubt], null],
    [['ROLLBACK', 'INSERT 1', 'INSERT 2'], [told, own, inDoubt], null],
    [['INSERT 1', 'COMMIT'], [ok, { kind: 'close' }], null],
    [['INSERT 1', 'GRANT'], [ok, { kind: 'close' }], null],
    [['ROLLBACK', 'INSERT 1', 'INSERT 2'], [told, own, { kind: 'close' }], null],
  ])('of what a failed batch saved by itself are not missed by the next read: %j', async (statements, answers, position) => {
    for (const on of ['client', 'lease'] as const) {
      const read = await readAfterBatch(on, statements, answers);
      // A current read has every write, and needs no position.
      const holds = read?.maxStalenessMs === 0 || (position !== null && (read?.minPosition ?? -1n) >= position);
      expect(holds, `${on}: ${String(read?.maxStalenessMs)} ms, from ${String(read?.minPosition)}`).toBe(true);
    }
  });

  it('leave the next read as old as it asks after a failed batch that saved nothing', async () => {
    for (const answer of [own, { kind: 'close' }] as const) {
      for (const on of ['client', 'lease'] as const) {
        const read = await readAfterBatch(on, ['INSERT 1', 'INSERT 2'], [ok, answer]);
        // The client sends one whose connection was lost again, which then succeeds.
        expect(read).toMatchObject({ maxStalenessMs: 100, minPosition: on === 'client' && answer.kind === 'close' ? POSITION : -1n });
      }
    }
  });

  it.each([
    ['a clock that goes on', false],
    ['a clock that stands still between two answers, as in a Worker', true],
  ])('are no longer in doubt once a read sent right after the loss was current, by %s', async (_, still) => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { UPDATE: { kind: 'close' }, 'FROM [After]': { kind: 'rows', ids: [1], position: POSITION } });
    await nextRead(network, client);
    for (let round = 0; round < 10; round++) {
      // The server's connection is there again before the clock stops.
      await client.execute('INSERT');
      const clock = still ? vi.spyOn(performance, 'now').mockReturnValue(performance.now()) : null;
      await expect(client.execute('UPDATE')).rejects.toThrow();
      expect(await nextRead(network, client)).toMatchObject({ maxStalenessMs: 0 });
      expect(await nextRead(network, client), `round ${round}`).toMatchObject({ maxStalenessMs: 100, minPosition: POSITION });
      clock?.mockRestore();
    }
  });

  it('of a batch that was cancelled as a COMMIT of its own was lost are not missed by the next read', async () => {
    for (const on of ['client', 'lease'] as const) {
      const read = await readAfterBatch(on, ['INSERT 1', 'COMMIT'], [ok, { kind: 'hold' }], AbortSignal.timeout(20));
      expect(read).toMatchObject({ maxStalenessMs: 0 });
    }
  });

  it('that nobody knows after a COMMIT in doubt whose ROLLBACK was lost have the next read current', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { INSERT: { kind: 'ok', position: POSITION } });
    await client.execute('INSERT');
    network.script = (mql, engine, requestId) => {
      if (mql === 'COMMIT') {
        // It says that the session still holds the transaction, so the client sends a ROLLBACK.
        engine.server.send(Opcode.Error, errorBody(requestId, 1, 'In doubt.', 'Transient', 'SHUTTING_DOWN', groupId(8)));
        return { kind: 'hold' };
      }
      return mql === 'ROLLBACK' ? { kind: 'close' } : undefined;
    };
    await failed(client.transaction(() => Promise.resolve(), { retry: false }));
    expect(sent(network, 'ROLLBACK')).toHaveLength(1);
    expect(await nextRead(network, client)).toMatchObject({ maxStalenessMs: 0 });
  });

  it('of another group, or of none, are refused', async () => {
    const network = new GroupNetwork('a', 'b');
    const other = new GroupNetwork('c');
    other.machine('c').group = 2;
    script(other, { INSERT: { kind: 'ok', position: POSITION } });
    const { position } = await clientOf(other, 'c.test/kit').execute('INSERT');
    const client = clientOf(network, undefined, { reads: 'nearest' });
    await expect(client.query('FROM [Things]', undefined, { after: position ?? '' }).all()).rejects.toThrow(TypeError);
    await expect(client.query('FROM [Things]', undefined, { after: 'seventy-seven' }).all()).rejects.toThrow(TypeError);
    expect(sent(network, 'FROM')).toEqual([]);
  });
});

describe('one address', () => {
  it('of a server that belongs to no group is as ever: no watch, no mark, no second try', async () => {
    const network = new GroupNetwork('a');
    network.machine('a').alone = true;
    const client = clientOf(network, 'a.test/kit?reads=read-only');
    await client.query('FROM [Things]').all();
    await client.execute('INSERT');
    expect(network.opened).toEqual(['a.test:5150']);
    expect(marksOf(network, 'FROM [Things]')).toMatchObject([{ flags: 0, txId: null, read: null }]);
    expect(marksOf(network, 'INSERT')).toMatchObject([{ flags: 0, txId: null }]);
    script(network, { INSERT: transient });
    await expect(client.execute('INSERT')).rejects.toMatchObject({ code: 'SHUTTING_DOWN' });
    expect(sent(network, 'INSERT')).toHaveLength(2);
    script(network, { DELETE: [{ kind: 'close' }] });
    await expect(client.batch(['DELETE 1', 'DELETE 2'])).rejects.toMatchObject({ name: 'MnemicBatchError', index: 0 });
    expect(sent(network, 'BEGIN')).toHaveLength(1);
    expect(client.position).toBeNull();
    expect(client.servers).toMatchObject([{ id: null, state: 'Up' }]);
  });

  it('of such a server asks for outcomes where the application wants them', async () => {
    const network = new GroupNetwork('a');
    network.machine('a').alone = true;
    await clientOf(network, 'a.test/kit', { reportUnknownCommitOutcomes: true }).execute('INSERT 1');
    await clientOf(network, 'a.test/kit').execute('INSERT 2');
    expect(marksOf(network, 'INSERT 1')).toMatchObject([{ flags: 0x18 }]);
    expect(marksOf(network, 'INSERT 2')).toMatchObject([{ flags: 0 }]);
  });

  it('follows the group its server tells of', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, 'b.test/kit');
    await client.execute('INSERT');
    expect(sent(network)).toEqual(['a INSERT']);
  });

  it('is the only one used when the client is to stay on it', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, 'b.test/kit?direct=true');
    await client.query('FROM [Things]', undefined, { reads: 'read-only' }).all();
    await client.execute('FROM [Things]', undefined, { reads: 'read-only', stalenessMs: 9 });
    await client.execute('INSERT');
    script(network, { UPDATE: transient });
    await expect(client.execute('UPDATE')).rejects.toMatchObject({ code: 'SHUTTING_DOWN' });
    expect(network.opened).toEqual(['b.test:5150']);
    expect(marksOf(network, 'FROM [Things]')).toMatchObject([{ read: { maxStalenessMs: 0 } }, { read: { maxStalenessMs: 9 } }]);
    expect(marksOf(network, 'INSERT')).toMatchObject([{ flags: 0, read: null }]);
    expect(sent(network, 'UPDATE')).toHaveLength(1);
    expect(client.servers).toMatchObject([{ id: 'b', state: 'Up', takesWrites: false }]);
  });

  it('of a server of another group than the one accepted is refused', async () => {
    const network = new GroupNetwork('a');
    const error = await failed(clientOf(network, `a.test/kit?group=${groupId(2)}`).execute('INSERT'));
    expect(error).toMatchObject({ code: 'SERVERS_NOT_ONE_GROUP', errorClass: 'User' });
    expect(sent(network)).toEqual([]);
  });
});

describe('a single connection', () => {
  it('opens to the server that takes writes, stays there and leaves nothing beside it', async () => {
    const network = new GroupNetwork('a', 'b', 'c');
    const connection = await connectionOf(network, 'b.test,c.test/kit');
    expect(connection.host).toBe('a.test');
    expect(network.open).toHaveLength(1);
    network.takeOver('b');
    await connection.execute('INSERT');
    expect(sent(network)).toEqual(['a INSERT']);
    expect(marksOf(network, 'INSERT')).toMatchObject([{ flags: 0, read: null }]);
  });

  it('declares its queries when it is for reads', async () => {
    const network = new GroupNetwork('a', 'b');
    const connection = await connectionOf(network, 'a.test,b.test/kit', { reads: 'read-only', stalenessMs: 9 });
    expect(connection.host).toBe('b.test');
    await connection.query('FROM [Things]').all();
    await connection.execute('INSERT');
    expect(marksOf(network, 'FROM [Things]')).toMatchObject([{ read: { maxStalenessMs: 9, minPosition: -1n } }]);
    expect(marksOf(network, 'INSERT')).toMatchObject([{ read: null }]);
  });

  it('declares nothing inside a transaction', async () => {
    const network = new GroupNetwork('a', 'b');
    const connection = await connectionOf(network, 'a.test,b.test/kit?reads=nearest');
    await connection.execute('BEGIN TRANSACTION');
    await connection.query('FROM [Inside]').all();
    await connection.execute('COMMIT');
    await connection.query('FROM [Outside]').all();
    expect(marksOf(network, 'FROM [Inside]')).toMatchObject([{ read: null }]);
    expect(marksOf(network, 'FROM [Outside]')).toMatchObject([{ read: { maxStalenessMs: 0 } }]);
  });

  it('fails when no server fits, and leaves nothing behind', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('a').die();
    network.machine('b').die();
    const error = await failed(connectionOf(network, 'a.test,b.test/kit', { selectTimeoutMs: 30 }));
    expect(error).toMatchObject({ name: 'MnemicNoServerError', code: 'NO_SERVER_ANSWERED' });
    expect(network.open).toEqual([]);
  });

  it('of one address asks nothing but what it always asked', async () => {
    const network = new GroupNetwork('a');
    await connectionOf(network, 'a.test/kit');
    expect(network.machine('a').features).toHaveLength(1);
    expect((network.machine('a').features[0] ?? 0) & Feature.ServedHere).toBe(0);
  });
});

describe('a client that follows a group', () => {
  it('checks the certificate of every server by the one name its options give, or by the host it connects to', async () => {
    const names = async (options: ClientOptions): Promise<unknown[]> => {
      const network = new GroupNetwork('a', 'b');
      const seen = new Map<string, unknown>();
      const transport: TransportFactory = (target) => {
        seen.set(target.host, target.tls?.serverName ?? null);
        return network.transport(target);
      };
      const client = createClientWith('tcps://sa:x@a.test/kit', options, { ...defaultsOf(network), transport });
      clients.push(client);
      await client.execute('DELETE FROM [T]');
      await until(() => seen.size === 2, 'the told server is watched');
      return [...seen];
    };
    expect(await names({ tls: { serverName: 'db.test' } })).toEqual([
      ['a.test', 'db.test'],
      ['b.test', 'db.test'],
    ]);
    expect(await names({})).toEqual([
      ['a.test', null],
      ['b.test', null],
    ]);
  });

  it('shows no password, whatever is printed of it', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, { selectTimeoutMs: 500 });
    await client.execute('INSERT');
    const lease = await client.acquire();
    const shown: unknown[] = [client, client.servers, lease];
    network.machine('a').die();
    network.machine('b').die();
    await lease.release();
    shown.push(await failed(client.execute('INSERT')));
    for (const one of shown) {
      const json = JSON.stringify(one, (_, value: unknown) => (typeof value === 'bigint' ? String(value) : value));
      const text = `${inspect(one, { depth: 12, showHidden: true })} ${one instanceof Error ? String(one) : ''} ${json}`;
      expect(text).not.toContain(PASSWORD);
    }
  });

  it('keeps no connection and no timer once closed, whatever was going on', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'performance', 'Date'] });
    try {
      const network = new GroupNetwork('a', 'b', 'c');
      const client = clientOf(network);
      await client.execute('INSERT');
      await client.query('FROM [Things]', undefined, { reads: 'read-only' }).all();
      network.machine('a').die();
      const waiting = failed(client.execute('INSERT'));
      await vi.advanceTimersByTimeAsync(3);
      await client.close();
      expect(await waiting).toMatchObject({ reason: 'pool-closed' });
      expect(network.open).toEqual([]);
      expect(vi.getTimerCount()).toBe(0);
      await expect(client.execute('INSERT')).rejects.toMatchObject({ reason: 'pool-closed' });
    } finally {
      vi.useRealTimers();
    }
  });

  it('closes the connections to a server that left the group once they are given back', async () => {
    const network = new GroupNetwork('a', 'b', 'c');
    const client = clientOf(network, 'a.test/kit');
    await client.execute('INSERT');
    const lease = await client.acquire({ reads: 'read-only' });
    await lease.query('FROM [Things]').all();
    const left = network.machine(sent(network, 'FROM')[0]?.slice(0, 1) ?? '');
    network.leave(left.id);
    await until(() => client.servers.length === 2, 'the server to be forgotten');
    await lease.query('FROM [Things]').all();
    expect(client.stats.leased).toBe(0);
    await lease.release();
    await until(() => left.open.length === 0, 'its connections to close');
  });

  it('gives a connection that another server answered to that server', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    const lease = await client.acquire();
    // The call opens a connection to a server whose others live, so no watch has noticed yet.
    network.swap('a', 'b');
    await client.execute('INSERT 2');
    expect(sent(network, 'INSERT 2')).toEqual(['a INSERT 2']);
    expect(client.stats).toMatchObject({ leased: 1, idle: 2 });
    await client.query('FROM [Things]', undefined, { reads: 'read-only' }).all();
    expect(sent(network, 'FROM')).toEqual(['b FROM [Things]']);
    expect(client.stats).toMatchObject({ leased: 1, idle: 2 });
    await lease.execute('INSERT 3');
    expect(sent(network, 'INSERT 3')).toEqual(['a INSERT 3']);
    await lease.release();
  });

  it('closes such a connection when that server has all it may have', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, { pool: { maxConnections: 1 } });
    const lease = await client.acquire({ reads: 'read-only' });
    network.swap('a', 'b');
    await client.execute('INSERT');
    expect(sent(network, 'INSERT')).toEqual(['a INSERT']);
    expect(client.stats).toMatchObject({ leased: 1, idle: 1 });
    await lease.release();
  });

  it('has a server carry its writes on while it cannot reach the one that takes them, and no longer', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('a').mood = 'gone';
    const client = clientOf(network);
    await client.execute('INSERT 1');
    const lease = await client.acquire();
    await lease.execute('INSERT 2');
    expect(sent(network)).toEqual(['b INSERT 1', 'b INSERT 2']);
    const carrying = network.machine('b').engines.filter(({ statements }) => statements.length > 0);
    expect(carrying).toHaveLength(1);
    expect(network.machine('b').features.filter((features) => (features & Feature.ServedHere) === 0)).toHaveLength(1);
    network.machine('a').mood = 'well';
    await until(() => client.servers.find(({ takesWrites }) => takesWrites)?.state === 'Up', 'the server that takes writes');
    await client.execute('INSERT 3');
    expect(sent(network, 'INSERT 3')).toEqual(['a INSERT 3']);
    expect(carrying[0]?.server.closed).toBe(false);
    await lease.release();
    expect(carrying[0]?.server.closed).toBe(true);
  });

  it('opens at most two connections to a server at once, and still serves every call', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    await client.execute('INSERT');
    const machine = network.machine('a');
    script(network, { INSERT: { kind: 'hold' } });
    const running = Array.from({ length: 8 }, () => client.execute('INSERT'));
    let answered = 0;
    while (answered < 8) {
      await until(() => machine.engines.some(({ held }) => held.size > 0), 'a statement');
      for (const engine of machine.engines) {
        for (const id of [...engine.held.keys()]) {
          engine.release(id, { kind: 'ok' });
          answered++;
        }
      }
    }
    await Promise.all(running);
    expect(client.stats.leased).toBe(0);
    expect(network.mostOpening).toBeLessThanOrEqual(2);
  });

  it('counts a server that does not answer a Ping as gone, but not one that still sends', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { heartbeatMs: 20, pongMs: 60 });
    await client.execute('INSERT');
    const engine = network.machine('a').engines.find(({ statements }) => statements.length > 0);
    script(network, { FROM: { kind: 'hold' } });
    const result = client.query('FROM [Things]');
    const rows = result[Symbol.asyncIterator]();
    await until(() => (engine?.held.size ?? 0) > 0, 'the query');
    const [requestId] = [...(engine?.held.keys() ?? [])];
    network.machine('a').deaf = true;
    engine?.server.send(Opcode.ResultSchema, resultSchema(requestId ?? 0, ID_SCHEMA));
    for (let id = 0; id < 15; id++) {
      await new Promise((resolve) => setTimeout(resolve, 10));
      engine?.server.send(Opcode.Row, row(requestId ?? 0, idRow(id)));
      expect(await rows.next()).toMatchObject({ value: { Id: id } });
    }
    const error = await failed(rows.next());
    expect(error).toMatchObject({ name: 'MnemicTransactionOutcomeUnknownError' });
    expect((error as Error).cause).toMatchObject({ reason: 'timeout' });
  });

  it('waits for a slow reader, whose connection reads no Pong either', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, {}, { heartbeatMs: 10, pongMs: 40 });
    await client.execute('INSERT');
    const engine = network.machine('a').engines.find(({ statements }) => statements.length > 0);
    script(network, { FROM: { kind: 'hold' } });
    const result = client.query('FROM [Things]');
    await until(() => (engine?.held.size ?? 0) > 0, 'the query');
    const [requestId = 0] = [...(engine?.held.keys() ?? [])];
    network.machine('a').deaf = true;
    engine?.server.send(Opcode.ResultSchema, resultSchema(requestId, ID_SCHEMA));
    for (let id = 0; id < 1_100; id++) {
      engine?.server.send(Opcode.Row, row(requestId, idRow(id)));
    }
    await new Promise((resolve) => setTimeout(resolve, 200));
    expect(engine?.server.closed).toBe(false);
    engine?.server.send(Opcode.ResultEnd, resultEnd(requestId, 0));
    expect(await result.all()).toHaveLength(1_100);
  });

  it('does not take the time a long statement needs to leave for silence, but does when nothing leaves', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'performance', 'Date'] });
    try {
      const network = new GroupNetwork('a', 'b');
      const lines: ThinLine[] = [];
      const transport: TransportFactory = async (target) => {
        const line = new ThinLine(await network.transport(target), 50);
        lines.push(line);
        return line;
      };
      const client = createClientWith(
        `tcp://sa:${PASSWORD}@a.test,b.test/kit`,
        {},
        { transport, loadTelemetry: null, timers: GROUP_TIMERS },
      );
      clients.push(client);
      const text = 'x'.repeat(2_000_000);
      const running = client.execute('INSERT @text', { text });
      await vi.advanceTimersByTimeAsync(39_000);
      expect(sent(network)).toEqual([]);
      await vi.advanceTimersByTimeAsync(4_000);
      expect(sent(network)).toEqual(['a INSERT @text']);
      await running;
      const stuck = failed(client.execute('INSERT @text', { text }));
      await vi.advanceTimersByTimeAsync(12_000);
      for (const line of lines) {
        line.stuck = true;
      }
      await vi.advanceTimersByTimeAsync(17_000);
      expect(await stuck).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
      expect(sent(network, 'INSERT')).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it('gives a long statement the system holds the time to leave, and only the first Pong after it', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'performance', 'Date'] });
    try {
      const network = new GroupNetwork('a', 'b');
      const transport: TransportFactory = async (target) => new ThinLine(await network.transport(target), 300, true);
      const client = createClientWith(`tcp://sa:${PASSWORD}@a.test/kit`, {}, { transport, loadTelemetry: null, timers: GROUP_TIMERS });
      clients.push(client);
      const opening = client.acquire();
      await vi.advanceTimersByTimeAsync(1_000);
      const lease = await opening;
      // It has the line before it for 20 s, while the Ping behind it goes out after 10 s and all of it seems to have left at once.
      const text = 'x'.repeat(6_000_000);
      const running = lease.execute('INSERT @text', { text });
      await vi.advanceTimersByTimeAsync(19_000);
      expect(sent(network, 'INSERT')).toEqual([]);
      await vi.advanceTimersByTimeAsync(4_000);
      await running;
      const shorter = lease.execute('INSERT @text', { text: 'x'.repeat(2_000_000) });
      await vi.advanceTimersByTimeAsync(9_000);
      await shorter;
      // What was answered lies no more before a Ping, so a server that dies now is found out in the time for a Pong alone.
      network.machine('a').deaf = true;
      script(network, { SELECT: { kind: 'hold' } });
      const silent = failed(lease.execute('SELECT 1'));
      await vi.advanceTimersByTimeAsync(16_000);
      expect(lease.closed).toBe(true);
      await silent;
      await lease.release();
      // One that dies with a long statement before it is found out too, once that had its time, 16 s more, after a Ping of the
      // connection's own or as soon as the watch misses its Pong.
      const again = client.acquire();
      network.machine('a').deaf = false;
      await vi.advanceTimersByTimeAsync(3_000);
      const last = await again;
      network.machine('a').deaf = true;
      const lost = failed(last.execute('SELECT @text', { text: 'x'.repeat(8_500_000) }));
      await vi.advanceTimersByTimeAsync(20_000);
      expect(last.closed).toBe(false);
      await vi.advanceTimersByTimeAsync(13_000);
      expect(last.closed).toBe(true);
      await lost;
      await last.release();
    } finally {
      vi.useRealTimers();
    }
  });

  it('gives a server its whole time for a Pong from the last thing it sent, whatever was sent behind the Ping', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'performance', 'Date'] });
    try {
      const network = new GroupNetwork('a', 'b');
      const client = clientOf(network, undefined, {}, GROUP_TIMERS);
      const opening = client.acquire();
      await vi.advanceTimersByTimeAsync(1_000);
      const lease = await opening;
      script(network, { SELECT: { kind: 'hold' } });
      const held = failed(lease.execute('SELECT 1'));
      await vi.advanceTimersByTimeAsync(0);
      const asked = network.machine('a').engines.find((one) => one.held.size > 0);
      network.machine('a').deaf = true;
      await vi.advanceTimersByTimeAsync(10_200);
      const [requestId] = [...(asked?.held.keys() ?? [])];
      asked?.release(requestId ?? 0, { kind: 'error', errorClass: 'User', code: 'TYPE_MISMATCH', outcome: 0 });
      await held;
      const long = lease.execute('INSERT @text', { text: 'x'.repeat(3_000_000) });
      await vi.advanceTimersByTimeAsync(400);
      await long;
      await vi.advanceTimersByTimeAsync(2_000);
      const { closed } = lease;
      await lease.release();
      expect(closed).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it('finds out a server that answers nothing though more is being sent to it', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'performance', 'Date'] });
    try {
      const network = new GroupNetwork('a', 'b');
      const transport: TransportFactory = async (target) => new ThinLine(await network.transport(target), 50);
      const client = createClientWith(
        `tcp://sa:${PASSWORD}@a.test,b.test/kit`,
        {},
        { transport, loadTelemetry: null, timers: GROUP_TIMERS },
      );
      clients.push(client);
      const opening = client.acquire();
      await vi.advanceTimersByTimeAsync(1_000);
      const lease = await opening;
      script(network, { INSERT: { kind: 'hold' } });
      network.machine('a').deaf = network.machine('b').deaf = true;
      const running: Promise<unknown>[] = [];
      for (let second = 0; second < 25 && !lease.closed; second++) {
        running.push(lease.execute('INSERT').catch(() => undefined));
        await vi.advanceTimersByTimeAsync(1_000);
      }
      expect(lease.closed).toBe(true);
      await Promise.all(running);
      await lease.release();
    } finally {
      vi.useRealTimers();
    }
  });

  it('does not take it for silence when the process stood still, with bytes waiting to be read', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance', 'Date'] });
    try {
      const network = new GroupNetwork('a', 'b');
      const client = clientOf(network, undefined, {}, GROUP_TIMERS);
      await client.execute('INSERT');
      script(network, { FROM: { kind: 'hold' } });
      const rows = client.query('FROM [Things]').all();
      await vi.advanceTimersByTimeAsync(0);
      const engine = network.machine('a').engines.find(({ held }) => held.size > 0);
      const [requestId = 0] = [...(engine?.held.keys() ?? [])];
      const open = network.open.length;
      network.machine('a').deaf = network.machine('b').deaf = true;
      await vi.advanceTimersByTimeAsync(10_000);
      // Every timer that is due by then fires once, all before a byte is read, as after a sleep of the machine.
      (setTimeout as unknown as { clock: { jump: (milliseconds: number) => void } }).clock.jump(60_000);
      for (const machine of network.machines.values()) {
        machine.deaf = false;
        machine.push();
      }
      engine?.server.send(Opcode.ResultSchema, resultSchema(requestId, ID_SCHEMA));
      await vi.advanceTimersByTimeAsync(4_000);
      expect(network.open).toHaveLength(open);
      engine?.server.send(Opcode.ResultEnd, resultEnd(requestId, 0));
      expect(await rows).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('thinks no less of a server for a connection the client closed itself over the rows of a cancelled statement', async () => {
    const network = new GroupNetwork('a', 'b');
    const states = new Set<string>();
    const client = clientOf(network, undefined, {
      cancelledRowsLimit: 0,
      onServersChanged: (servers) => {
        servers.forEach(({ id, state }) => states.add(`${id} ${state}`));
      },
    });
    await client.execute('INSERT');
    await until(() => client.servers.every(({ state }) => state === 'Up'), 'both servers');
    const engine = network.machine('a').engines.find(({ statements }) => statements.length > 0);
    script(network, { FROM: { kind: 'hold' } });
    const caller = new AbortController();
    const running = failed(client.query('FROM [Things]', undefined, { signal: caller.signal }).all());
    await until(() => (engine?.held.size ?? 0) > 0, 'the query');
    if (engine !== undefined) {
      engine.onCancel = (requestId) => {
        engine.release(requestId, { kind: 'rows', ids: [1, 2] });
      };
    }
    states.clear();
    caller.abort();
    await running;
    expect(engine?.server.closed).toBe(true);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect([...states].filter((state) => !state.endsWith(' Up'))).toEqual([]);
  });

  it('refuses the credentials at once when every server does', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('a').mood = 'refusing';
    network.machine('b').mood = 'refusing';
    const error = await failed(clientOf(network).execute('INSERT'));
    expect(error).toBeInstanceOf(MnemicError);
    expect(error).toMatchObject({ code: 'AUTHENTICATION_FAILED' });
    expect(error).not.toBeInstanceOf(MnemicNoServerError);
  });
});
