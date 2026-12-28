// SPDX-License-Identifier: Apache-2.0
// The servers of a pool at work (server-groups.md#pools-and-watches): a watch for each, a server for each call, which moves with the
// group until it has its connection, and nothing left behind once closed. The rules themselves are tested by the kit's traces.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { openConnection, resolveSettings, type Connection, type ConnectionSettings } from '../../src/client/connection.ts';
import { MnemicNoServerError, Servers, type Given, type ServersHost } from '../../src/client/servers.ts';
import { MnemicConnectionError, MnemicError } from '../../src/index.ts';
import type { CallAsk } from '../../src/groups/group-server.ts';
import type { GroupOptions } from '../../src/groups/rules.ts';
import { GROUP_TIMERS } from '../../src/groups/timers.ts';
import { Feature } from '../../src/protocol/connect.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { GroupNetwork } from '../support/group-network.ts';
import { sessionEnded } from '../support/server-frames.ts';

const WRITE: CallAsk = { reads: null, stalenessMs: null, after: null, database: 'kit' };
const READ: CallAsk = { ...WRITE, reads: 'read-only' };
const PASSWORD = 'a-password-nobody-may-see';

interface World {
  readonly servers: Servers;
  readonly settings: ConnectionSettings;
  readonly told: string[];
  readonly find: (ask?: CallAsk, signal?: AbortSignal) => Promise<string>;
}

function world(network: GroupNetwork, given: readonly string[], options: Partial<GroupOptions> = {}): World {
  const settings = resolveSettings(
    `tcp://sa:${PASSWORD}@${given.map((id) => `${id}.test`).join(',')}/kit`,
    { transport: network.transport },
    {
      transport: network.transport,
      loadTelemetry: null,
    },
  );
  const told: string[] = [];
  const host: ServersHost = {
    probe: ({ name }) => told.push(`probe ${name}`),
    closeIdle: ({ name }) => told.push(`close ${name}`),
    closeCarrying: ({ name }) => told.push(`close carrying ${name}`),
    forget: ({ name }) => told.push(`forget ${name}`),
    retire: ({ name }) => told.push(`retire one of ${name}`),
    keep: ({ name }, connection) => {
      told.push(`keep ${name}`);
      void connection.close();
    },
    hears: () => true,
    changed: () => told.push('changed'),
  };
  const servers = new Servers(settings, host, options);
  return {
    servers,
    settings,
    told,
    find: async (ask = WRITE, signal) => {
      const open = ({ address }: Given, moved: AbortSignal): Promise<Connection> =>
        openConnection({ ...settings, target: { ...settings.target, ...address } }, moved);
      const found = await servers.find(ask, open, (connection) => void connection.close(), { signal });
      await found.value.close();
      return found.server.name;
    },
  };
}

const watchesOf = (network: GroupNetwork): string[] =>
  [...network.machines.values()].filter((machine) => machine.open.length > 0).map(({ id }) => id);

/** Lets what the scripted servers sent be read, a moment that takes no time. */
const settle = (): Promise<unknown> => vi.advanceTimersByTimeAsync(0);

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance', 'Date'] });
});

afterEach(() => {
  vi.useRealTimers();
});

describe('the servers of a pool', () => {
  it('are found from one address, each with a watch', async () => {
    const network = new GroupNetwork('a', 'b', 'c');
    const { servers, find } = world(network, ['b', 'a']);
    expect(await find()).toBe('a');
    expect(await find(READ)).not.toBe('a');
    await settle();
    expect(watchesOf(network)).toEqual(['a', 'b', 'c']);
    expect(servers.view().map(({ id, state, takesWrites }) => [id, state, takesWrites])).toEqual([
      ['b', 'Up', false],
      ['a', 'Up', true],
      ['c', 'Up', false],
    ]);
    await servers.close();
    expect(network.open).toEqual([]);
    expect(vi.getTimerCount()).toBe(0);
  });

  it('open nothing before the first call', async () => {
    const network = new GroupNetwork('a', 'b');
    const { servers } = world(network, ['a', 'b']);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(network.opened).toEqual([]);
    await servers.close();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('are followed when another takes over', async () => {
    const network = new GroupNetwork('a', 'b');
    const { servers, find } = world(network, ['a', 'b']);
    expect(await find()).toBe('a');
    network.machine('a').die();
    network.takeOver('b');
    expect(await find()).toBe('b');
    await servers.close();
  });

  it('keep a call waiting until one takes writes', async () => {
    const network = new GroupNetwork('a', 'b');
    network.writer = 'nobody';
    const { servers, find } = world(network, ['a', 'b']);
    const found = find();
    await vi.advanceTimersByTimeAsync(3_000);
    network.takeOver('b');
    expect(await found).toBe('b');
    await servers.close();
  });

  it('say of each why none was found, and no secret', async () => {
    const network = new GroupNetwork('a', 'b');
    network.writer = 'nobody';
    network.machine('b').mood = 'gone';
    const { servers, find } = world(network, ['a', 'b']);
    const failed = find().catch((error: unknown) => error);
    await vi.advanceTimersByTimeAsync(15_000);
    const error = await failed;
    expect(error).toBeInstanceOf(MnemicNoServerError);
    expect(error).toMatchObject({ code: 'NO_WRITABLE_SERVER', errorClass: 'Transient', waited: 15_000 });
    expect(String(error)).toMatch(
      /No server takes writes: a\.test:5150 reads only, b\.test:5150 did not answer \(.*refused, \d+ s ago\)\. Waited 15 s\. Nothing was sent\.$/u,
    );
    expect(`${String(error)} ${JSON.stringify(error)}`).not.toContain(PASSWORD);
    await servers.close();
  });

  it('end a call at once when every one refuses the user', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('a').mood = network.machine('b').mood = 'refusing';
    const { servers, find } = world(network, ['a', 'b']);
    const error: unknown = await find().catch((reason: unknown) => reason);
    expect(error).toBeInstanceOf(MnemicError);
    expect(error).toMatchObject({ code: 'AUTHENTICATION_FAILED' });
    await servers.close();
  });

  it('end a call at once when one refuses what it asks, which says nothing of the server', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('a').mood = 'without kit';
    const { servers, find, told } = world(network, ['a', 'b']);
    const error: unknown = await find().catch((reason: unknown) => reason);
    expect(error).toMatchObject({ code: 'DATABASE_NOT_FOUND' });
    expect(told).not.toContain('probe a');
    expect(servers.view()[0]).toMatchObject({ id: 'a', state: 'Up', takesWrites: true });
    await servers.close();
  });

  it('take a read a reader refuses, without a word about the user, to the next one and last to the one that takes writes', async () => {
    const network = new GroupNetwork('a', 'b', 'c');
    network.machine('b').mood = 'without kit';
    const { servers, find, told } = world(network, ['a', 'b', 'c']);
    await find();
    await settle();
    for (let i = 0; i < 20; i++) {
      expect(await find(READ)).toBe('c');
      expect(await find({ ...READ, reads: 'nearest' })).not.toBe('b');
    }
    network.machine('c').mood = 'without kit';
    expect(await find(READ)).toBe('a');
    expect(told.filter((what) => what.startsWith('probe'))).toEqual([]);
    expect(servers.view().map(({ state }) => state)).toEqual(['Up', 'Up', 'Up']);
    await servers.close();
  });

  it('fail such a read with the first refusal when none takes writes in time', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('b').mood = 'without kit';
    const { servers, find } = world(network, ['a', 'b'], { timers: { ...GROUP_TIMERS, selectMs: 1_000 } });
    await find();
    network.writer = 'nobody';
    network.epoch++;
    network.machine('a').push();
    network.machine('b').push();
    network.machine('a').mood = 'without kit';
    await settle();
    const before = network.opened.length;
    const failed = find(READ).catch((reason: unknown) => reason);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(await failed).toMatchObject({ code: 'DATABASE_NOT_FOUND' });
    // Each was asked once, though both stay up.
    expect(network.opened.length - before).toBe(2);
    await servers.close();
  });

  it('are asked again after a pause while their places are taken, and fail a call with the last refusal once its time is over', async () => {
    const network = new GroupNetwork('a', 'b');
    const { servers, find, told } = world(network, ['a', 'b']);
    await find();
    await settle();
    network.machine('a').mood = 'full';
    const found = find();
    await vi.advanceTimersByTimeAsync(3_000);
    network.machine('a').mood = 'well';
    await vi.advanceTimersByTimeAsync(1_000);
    expect(await found).toBe('a');

    network.machine('a').mood = 'full';
    const before = network.opened.length;
    const failed = find().catch((error: unknown) => error);
    await vi.advanceTimersByTimeAsync(15_000);
    expect(await failed).toMatchObject({ code: 'TOO_MANY_SESSIONS', message: 'Every place of a is taken.' });
    // The pauses double to a second, so there are neither few nor many.
    expect(network.opened.length - before).toBeGreaterThan(15);
    expect(network.opened.length - before).toBeLessThan(40);
    expect(told.filter((what) => what.startsWith('probe'))).toEqual([]);
    expect(servers.view()[0]).toMatchObject({ id: 'a', state: 'Up', takesWrites: true });
    await servers.close();
    expect(vi.getTimerCount()).toBe(0);
  });

  it.each([
    ['silent', { reason: 'timeout', message: 'a.test:5150 did not open a connection within the 1000 ms to find a server.' }],
    // The last refusal says more than that the next try had no answer yet.
    ['full', { code: 'TOO_MANY_SESSIONS' }],
  ] as const)('fail a call whose connection is not open in time, to a server that was %s', async (mood, expected) => {
    const network = new GroupNetwork('a', 'b');
    const { servers, find } = world(network, ['a', 'b'], { timers: { ...GROUP_TIMERS, selectMs: 1_000 } });
    await find();
    await settle();
    network.machine('a').mood = mood;
    const failed = find().catch((error: unknown) => error);
    await settle();
    network.machine('a').mood = 'silent';
    await vi.advanceTimersByTimeAsync(1_000);
    expect(await failed).toMatchObject(expected);
    await servers.close();
  });

  it('stay up while they have no place for a watch, and get it later', async () => {
    const network = new GroupNetwork('a', 'b');
    const { servers, find } = world(network, ['a', 'b']);
    await find();
    await settle();
    network.machine('b').mood = 'full';
    network.machine('b').open[0]?.server.end();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(watchesOf(network)).toEqual(['a']);
    expect(servers.view()[1]).toMatchObject({ id: 'b', state: 'Up' });
    network.machine('b').mood = 'well';
    await vi.advanceTimersByTimeAsync(10_000);
    expect(watchesOf(network)).toEqual(['a', 'b']);
    await servers.close();
  });

  it.each(['terminating', 'ending'] as const)('are asked anew when one ends the session in place of an answer, %s', async (mood) => {
    const network = new GroupNetwork('a', 'b');
    const { servers, find, told } = world(network, ['a', 'b']);
    await find();
    await settle();
    network.machine('a').mood = mood;
    const found = find();
    await settle();
    expect(told).toContain('probe a');
    network.takeOver('b');
    expect(await found).toBe('b');
    await servers.close();
  });

  it('are each asked to tell of statements they end as they stop, on a watch too', async () => {
    const network = new GroupNetwork('a', 'b');
    const { servers, find } = world(network, ['a', 'b']);
    await find();
    await settle();
    const features = [...network.machines.values()].flatMap((machine) => machine.features);
    expect(features).toHaveLength(3);
    expect(features.filter((asked) => (asked & Feature.StatementDrained) === 0)).toEqual([]);
    await servers.close();
  });

  it('end a call at once when they are of two groups', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('b').group = 2;
    const { servers, find } = world(network, ['a', 'b'], { group: null });
    await settle();
    const error: unknown = await Promise.all([find(), find(READ)]).catch((reason: unknown) => reason);
    expect(error).toMatchObject({ code: 'SERVERS_NOT_ONE_GROUP', errorClass: 'User' });
    await servers.close();
  });

  it('have a watch that answers no Ping opened again', async () => {
    const network = new GroupNetwork('a', 'b');
    const { servers, find, told } = world(network, ['a', 'b']);
    await find();
    await settle();
    const [watch] = network.machine('b').open;
    network.machine('b').mood = 'silent';
    await vi.advanceTimersByTimeAsync(15_000);
    expect(told).toContain('probe b');
    expect(watch?.server.closed).toBe(true);
    network.machine('b').mood = 'well';
    await vi.advanceTimersByTimeAsync(60_000);
    expect(servers.view().find(({ id }) => id === 'b')).toMatchObject({ state: 'Up' });
    await servers.close();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('tell a watch that ended idle from one whose session was ended', async () => {
    const network = new GroupNetwork('a', 'b');
    const { servers, find, told } = world(network, ['a', 'b']);
    await find();
    await settle();
    network.machine('b').open[0]?.server.end();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(told).not.toContain('probe b');
    expect(watchesOf(network)).toEqual(['a', 'b']);
    const [watch] = network.machine('b').open;
    watch?.server.send(Opcode.SessionEnded, sessionEnded());
    await vi.advanceTimersByTimeAsync(1_000);
    expect(told).toContain('probe b');
    await servers.close();
  });

  it('give up a call its caller cancels', async () => {
    const network = new GroupNetwork('a', 'b');
    network.writer = 'nobody';
    const { servers, find } = world(network, ['a', 'b']);
    const caller = new AbortController();
    const failed = find(WRITE, caller.signal).catch((error: unknown) => error);
    await settle();
    const reason = new Error('enough');
    caller.abort(reason);
    expect(await failed).toBe(reason);
    await servers.close();
    expect(vi.getTimerCount()).toBe(0);
  });

  it('fail a call that waits when they are closed, with a check still under way', async () => {
    const network = new GroupNetwork('a', 'b');
    network.machine('a').mood = network.machine('b').mood = 'silent';
    const { servers, find } = world(network, ['a', 'b']);
    const failed = find().catch((error: unknown) => error);
    await settle();
    await servers.close();
    const error = await failed;
    expect(error).toBeInstanceOf(MnemicConnectionError);
    expect(error).toMatchObject({ reason: 'pool-closed' });
    expect(network.open).toEqual([]);
    expect(vi.getTimerCount()).toBe(0);
    await expect(find()).rejects.toMatchObject({ reason: 'pool-closed' });
  });

  it('keep no watch and no timer where nothing runs in the background', async () => {
    const network = new GroupNetwork('a', 'b');
    const { servers, find } = world(network, ['a', 'b'], { watches: false });
    expect(await find()).toBe('a');
    await settle();
    expect(network.open).toEqual([]);
    expect(vi.getTimerCount()).toBe(0);
    await servers.close();
  });
});
