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
  MnemicTransactionOutcomeUnknownError,
  type Client,
  type ClientOptions,
  type Connection,
  type ConnectOptions,
  type ServerView,
} from '../../src/index.ts';
import { Feature } from '../../src/protocol/connect.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import type { Answer, Marks } from '../support/fake-engine.ts';
import { GroupNetwork } from '../support/group-network.ts';
import { groupId } from '../support/group-traces.ts';
import { idRow, ID_SCHEMA, resultEnd, resultSchema, row, sessionEnded } from '../support/server-frames.ts';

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

  it('is sent five times at most', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network);
    script(network, { INSERT: transient });
    const error = await failed(client.execute('INSERT'));
    expect(error).toMatchObject({ code: 'SHUTTING_DOWN' });
    expect(sent(network, 'INSERT')).toHaveLength(5);
    expect(client.stats.leased).toBe(0);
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
    expect(await running).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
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
    const asked = `SHOW TRANSACTION OUTCOME '${groupId(9)}'`;
    expect(sent(network)).toEqual([`a ${asked} OPTION(AGE '1501ms')`, `a ${asked} OPTION(AGE '1501ms')`, `a ${asked}`, `a ${asked}`]);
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
  it('shows no password, whatever is printed of it', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = clientOf(network, undefined, { selectTimeoutMs: 30 });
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
