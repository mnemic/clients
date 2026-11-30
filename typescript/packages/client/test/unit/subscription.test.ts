// SPDX-License-Identifier: Apache-2.0
// Subscriptions over an in-memory server: the subscription a SUBSCRIBE makes, its typed notifications through for await, how it
// ends (UNSUBSCRIBE, a reset, the server, a failure, a client's lease), backpressure and a cancelled SUBSCRIBE.
import { describe, expect, it } from 'vitest';
import {
  connect,
  createClient,
  DateTime,
  MnemicConnectionError,
  MnemicError,
  mql,
  type Connection,
  type Notification,
} from '../../src/index.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { FakeEngine } from '../support/fake-engine.ts';
import { changeNotification, frame, mqlOk, pluginNotification, subscriptionEnded } from '../support/server-frames.ts';

async function open(engine = new FakeEngine()): Promise<{ db: Connection; engine: FakeEngine }> {
  const db = await connect('tcp://sa:secret@fake:5150/kit', { transport: () => Promise.resolve(engine.server), heartbeatInterval: 0 });
  return { db, engine };
}

const tick = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 5));

describe('a connection’s subscription', () => {
  it('names its identifier and kind, and yields typed change notifications in the order they arrived', async () => {
    const { db, engine } = await open();
    const orders = await db.subscribe(mql`SUBSCRIBE TO [Kit].[Things] WHERE [Id] > ${1}`);
    expect(orders.id).toBe('sub_0000000000000001');
    expect(orders.kind).toBe('change');
    expect(orders.active).toBe(true);
    engine.server.send(Opcode.ChangeNotification, changeNotification(orders.id, 42));
    engine.server.send(Opcode.ChangeNotification, changeNotification(orders.id, 43, 'Delete'));
    const iterator = orders[Symbol.asyncIterator]();
    const first = (await iterator.next()).value as Notification;
    expect(first).toEqual({
      kind: 'change',
      subscriptionId: orders.id,
      collection: '[Kit].[Things]',
      key: { type: 'INT32', value: 42 },
      changeType: 'Insert',
      timestamp: DateTime.fromTicks(638540370000000000n),
      source: null,
    });
    expect(String((first as { timestamp: DateTime }).timestamp)).toBe('2024-06-15T08:30:00.0000000+00:00');
    expect((await iterator.next()).value).toMatchObject({ key: { value: 43 }, changeType: 'Delete' });
    await db.close();
  });

  it('names the referenced document a dependency push came from', async () => {
    const { db, engine } = await open();
    const lines = await db.subscribe('SUBSCRIBE TO DEPENDENCY [Kit].[Things] WHERE [Id] = @id', { id: 7 });
    expect(lines.kind).toBe('dependency');
    engine.server.send(Opcode.ChangeNotification, changeNotification(lines.id, 7, 'Update', { collection: '[Kit].[Other]', key: 3 }));
    for await (const change of lines) {
      expect(change).toMatchObject({ kind: 'dependency', key: { value: 7 }, source: { collection: '[Kit].[Other]', key: { value: 3 } } });
      break;
    }
    await db.close();
  });

  it('yields a plugin’s events with their bytes', async () => {
    const { db, engine } = await open();
    const events = await db.subscribe("SUBSCRIBE TO PLUGIN '3d9a6e21-5c47-4f0b-8e2a-91b7c4d05f13' CHANNEL 'events'");
    expect(events.kind).toBe('plugin');
    engine.server.send(Opcode.PluginNotification, pluginNotification(events.id, Uint8Array.of(1, 2)));
    const [event] = await take(events, 1);
    expect(event).toEqual({
      kind: 'plugin',
      subscriptionId: events.id,
      pluginId: '3d9a6e21-5c47-4f0b-8e2a-91b7c4d05f13',
      channel: 'events',
      payload: Uint8Array.of(1, 2),
    });
    await db.close();
  });

  it('routes a push that arrives in the same read as the answer that made the subscription', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('SUBSCRIBE') ? { kind: 'hold' } : undefined);
    const subscribing = db.subscribe('SUBSCRIBE TO [Kit].[Things]');
    await tick();
    const requestId = engine.statements[0]!.requestId;
    engine.server.sendBytes(
      concat(
        frame(Opcode.MqlOk, mqlOk(requestId, { sessionState: 0x10, subscriptionId: 'sub_9' })),
        frame(Opcode.ChangeNotification, changeNotification('sub_9', 5)),
      ),
    );
    const subscription = await subscribing;
    expect(await take(subscription, 1)).toMatchObject([{ key: { value: 5 } }]);
    await db.close();
  });

  it('sends UNSUBSCRIBE when the loop is left, and settles ended once it is answered', async () => {
    const { db, engine } = await open();
    const things = await db.subscribe('SUBSCRIBE TO [Kit].[Things]');
    engine.server.send(Opcode.ChangeNotification, changeNotification(things.id, 1));
    for await (const change of things) {
      expect(change.kind).toBe('change');
      break;
    }
    await expect(things.ended).resolves.toBeUndefined();
    expect(things.active).toBe(false);
    expect(engine.texts.at(-1)).toBe('UNSUBSCRIBE @subscriptionId');
    expect(engine.subscriptions.size).toBe(0);
    // An ended subscription sends nothing more.
    await things.unsubscribe();
    expect(engine.texts.filter((t) => t.startsWith('UNSUBSCRIBE'))).toHaveLength(1);
    await db.close();
  });

  it('stops delivering at once when unsubscribed, dropping what was not read', async () => {
    const { db, engine } = await open();
    const things = await db.subscribe('SUBSCRIBE TO [Kit].[Things]');
    engine.server.send(Opcode.ChangeNotification, changeNotification(things.id, 1));
    await tick();
    await things.unsubscribe();
    expect(await take(things, 1)).toEqual([]);
    await db.close();
  });

  it('can be unsubscribed again after an UNSUBSCRIBE failed', async () => {
    const { db, engine } = await open();
    const things = await db.subscribe('SUBSCRIBE TO [Kit].[Things]');
    let refused = false;
    engine.script = (text) => {
      if (text.startsWith('UNSUBSCRIBE') && !refused) {
        refused = true;
        return { kind: 'error', errorClass: 'Transient', code: 'BUSY' };
      }
      return undefined;
    };
    await expect(things.unsubscribe()).rejects.toMatchObject({ code: 'BUSY' });
    expect(things.active).toBe(false);
    await things.unsubscribe();
    await expect(things.ended).resolves.toBeUndefined();
    await db.close();
  });

  it('throws the server’s end after the notifications that came before it', async () => {
    const { db, engine } = await open();
    const things = await db.subscribe('SUBSCRIBE TO [Kit].[Things]');
    engine.server.send(Opcode.ChangeNotification, changeNotification(things.id, 1));
    engine.server.send(Opcode.SubscriptionEnded, subscriptionEnded(things.id));
    const seen: Notification[] = [];
    const error = await (async () => {
      try {
        for await (const change of things) {
          seen.push(change);
        }
        return null;
      } catch (thrown) {
        return thrown;
      }
    })();
    expect(seen).toHaveLength(1);
    expect(error).toBeInstanceOf(MnemicError);
    expect(error).toMatchObject({ errorClass: 'User', code: 'COLLECTION_NOT_FOUND' });
    await expect(things.ended).rejects.toBe(error);
    await things.unsubscribe();
    expect(engine.texts.some((t) => t.startsWith('UNSUBSCRIBE'))).toBe(false);
    await db.close();
  });

  it('ends quietly with a reset of the session, and with the connection closed', async () => {
    const { db } = await open();
    const reset = await db.subscribe('SUBSCRIBE TO [Kit].[Things]');
    await db.reset();
    expect(await take(reset, 1)).toEqual([]);
    await expect(reset.ended).resolves.toBeUndefined();
    const closed = await db.subscribe('SUBSCRIBE TO [Kit].[Things]');
    await db.close();
    await expect(closed.ended).resolves.toBeUndefined();
  });

  it('drops the notifications not read yet when its owner ends it with a reset', async () => {
    const { db, engine } = await open();
    const things = await db.subscribe('SUBSCRIBE TO [Kit].[Things]');
    engine.server.send(Opcode.ChangeNotification, changeNotification(things.id, 1));
    await tick();
    await db.reset();
    expect(await take(things, 1)).toEqual([]);
    await expect(things.ended).resolves.toBeUndefined();
    await db.close();
  });

  it('throws the connection’s failure when the connection fails', async () => {
    const { db, engine } = await open();
    const things = await db.subscribe('SUBSCRIBE TO [Kit].[Things]');
    engine.server.end();
    await expect(take(things, 1)).rejects.toBeInstanceOf(MnemicConnectionError);
    await expect(things.ended).rejects.toBeInstanceOf(MnemicConnectionError);
    await db.close();
  });

  it('stops the connection reading while notifications up to its buffer size wait and no request awaits an answer', async () => {
    const { db, engine } = await open();
    const things = await db.subscribe('SUBSCRIBE TO [Kit].[Things]', undefined, { bufferSize: 1 });
    engine.server.send(Opcode.ChangeNotification, changeNotification(things.id, 1));
    engine.server.send(Opcode.ChangeNotification, changeNotification(things.id, 2));
    await tick();
    // A Ping is no request: its Pong waits behind the notifications nobody read.
    let ponged = false;
    void db.ping().then(() => {
      ponged = true;
    });
    await tick();
    expect(ponged).toBe(false);
    expect(await take(things, 2)).toMatchObject([{ key: { value: 1 } }, { key: { value: 2 } }]);
    await tick();
    expect(ponged).toBe(true);
    await db.close();
  });

  it('reads on past its buffer size while a request awaits its answer, which unread notifications never hold back', async () => {
    const { db, engine } = await open();
    const things = await db.subscribe('SUBSCRIBE TO [Kit].[Things]', undefined, { bufferSize: 1 });
    engine.script = (text) => (text.startsWith('FROM') ? { kind: 'hold' } : undefined);
    const query = db.query('FROM [Kit].[Ids]').all();
    await tick();
    engine.server.send(Opcode.ChangeNotification, changeNotification(things.id, 1));
    engine.server.send(Opcode.ChangeNotification, changeNotification(things.id, 2));
    engine.release(engine.statements.at(-1)!.requestId, { kind: 'rows', ids: [9] });
    await expect(query).resolves.toEqual([{ Id: 9 }]);
    expect(await take(things, 2)).toMatchObject([{ key: { value: 1 } }, { key: { value: 2 } }]);
    await db.close();
  });

  it('reads SUBSCRIBE in any case, after a comment that ends at CR, as MQL reads its keywords', async () => {
    const { db, engine } = await open();
    const lower = await db.subscribe('subscribe to [Kit].[Things]');
    expect(lower.kind).toBe('change');
    const commented = await db.subscribe('-- the orders\rSubscribe TO [Kit].[Orders]');
    expect(commented.kind).toBe('change');
    expect(engine.texts).toEqual(['subscribe to [Kit].[Things]', '-- the orders\rSubscribe TO [Kit].[Orders]']);
    await db.close();
  });

  it('reads SUBSCRIBE past blanks and nested block comments, in any case', async () => {
    const { db, engine } = await open();
    const text = ' \t\n\v\f\r/* a /* nested */ comment */ -- and a line\r sUbScRiBe TO [Kit].[Things]';
    expect((await db.subscribe(text)).kind).toBe('change');
    expect(engine.texts).toEqual([text]);
    await db.close();
  });

  it.each([
    'INSERT INTO [Kit].[Ids] ([Id]: 1)',
    'SUBSCRIBED TO [Kit].[Things]',
    'SUBSCRIBE1 TO [Kit].[Things]',
    'subscribe_ TO [Kit].[Things]',
    "UNSUBSCRIBE 'sub_0000000000000001'",
    '-- SUBSCRIBE TO [Kit].[Things]',
    '/* SUBSCRIBE */',
    '[SUBSCRIBE] TO [Kit].[Things]',
    // White space MQL does not skip begins no word, and a line comment ends at a line feed or a carriage return alone.
    '\u00a0SUBSCRIBE TO [Kit].[Things]',
    '\u3000SUBSCRIBE TO [Kit].[Things]',
    '\u0085SUBSCRIBE TO [Kit].[Things]',
    '\u2028SUBSCRIBE TO [Kit].[Things]',
    '\ufeffSUBSCRIBE TO [Kit].[Things]',
    '/* c */\u00a0SUBSCRIBE TO [Kit].[Things]',
    '-- c\u2028SUBSCRIBE TO [Kit].[Things]',
    '-- c\u0085SUBSCRIBE TO [Kit].[Things]',
  ])('refuses %j, whose first word is not SUBSCRIBE, before sending it', async (text) => {
    const { db, engine } = await open();
    await expect(db.subscribe(text)).rejects.toThrow(TypeError);
    expect(engine.statements).toHaveLength(0);
    await db.close();
  });

  it('refuses a buffer size below 1 before sending the statement', async () => {
    const { db, engine } = await open();
    await expect(db.subscribe('SUBSCRIBE TO [Kit].[Things]', undefined, { bufferSize: 0 })).rejects.toThrow(RangeError);
    expect(engine.statements).toHaveLength(0);
    await db.close();
  });

  it('releases a subscription the server made after its SUBSCRIBE was cancelled, then reports the cancellation', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('SUBSCRIBE') ? { kind: 'hold' } : undefined);
    const controller = new AbortController();
    const subscribing = db.subscribe('SUBSCRIBE TO [Kit].[Things]', undefined, { signal: controller.signal });
    await tick();
    controller.abort(new Error('left'));
    await tick();
    expect(engine.cancelled).toEqual([engine.statements[0]!.requestId]);
    engine.release(engine.statements[0]!.requestId, { kind: 'ok' });
    await expect(subscribing).rejects.toThrow('left');
    expect(engine.texts.at(-1)).toBe('UNSUBSCRIBE @subscriptionId');
    expect(engine.subscriptions.size).toBe(0);
    await db.close();
  });
});

describe('a client’s subscription', () => {
  it('keeps its connection out of the pool while it lives, and gives it back, reset, once it ended', async () => {
    const engines: FakeEngine[] = [];
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      transport: () => {
        const engine = new FakeEngine();
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    const things = await client.subscribe('SUBSCRIBE TO [Kit].[Things]');
    expect(client.stats).toMatchObject({ leased: 1, idle: 0 });
    await client.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
    expect(engines).toHaveLength(2);
    await things.unsubscribe();
    await tick();
    expect(client.stats).toMatchObject({ leased: 0, idle: 2 });
    expect(engines[0]!.resets).toBe(1);
    await client.close();
  });

  it('ends quietly when its client closes, which then waits for no subscription', async () => {
    const engine = new FakeEngine();
    const client = createClient('tcp://sa:secret@fake:5150/kit', { heartbeatInterval: 0, transport: () => Promise.resolve(engine.server) });
    const things = await client.subscribe('SUBSCRIBE TO [Kit].[Things]');
    engine.server.send(Opcode.ChangeNotification, changeNotification(things.id, 1));
    await tick();
    await client.close();
    await expect(things.ended).resolves.toBeUndefined();
    expect(await take(things, 1)).toEqual([]);
    expect(engine.server.closed).toBe(true);
  });

  it.each([
    ['SUBSCRIBED TO [Kit].[Things]', undefined, TypeError],
    ['SUBSCRIBE1 TO [Kit].[Things]', undefined, TypeError],
    ["UNSUBSCRIBE 'sub_0000000000000001'", undefined, TypeError],
    ['SUBSCRIBE TO [Kit].[Things]', { bufferSize: 0 }, RangeError],
  ])('refuses %j before it leases a connection', async (text, options, refusal) => {
    let opened = 0;
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      transport: () => {
        opened++;
        return Promise.resolve(new FakeEngine().server);
      },
    });
    await expect(client.subscribe(text, undefined, options)).rejects.toThrow(refusal);
    expect(opened).toBe(0);
    expect(client.stats).toMatchObject({ leased: 0, idle: 0 });
    await client.close();
  });

  it('gives the connection back when the SUBSCRIBE fails', async () => {
    const engine = new FakeEngine();
    engine.script = (text) =>
      text.startsWith('SUBSCRIBE') ? { kind: 'error', errorClass: 'User', code: 'COLLECTION_NOT_FOUND' } : undefined;
    const client = createClient('tcp://sa:secret@fake:5150/kit', { heartbeatInterval: 0, transport: () => Promise.resolve(engine.server) });
    await expect(client.subscribe('SUBSCRIBE TO [Kit].[Gone]')).rejects.toMatchObject({ code: 'COLLECTION_NOT_FOUND' });
    expect(client.stats).toMatchObject({ leased: 0, idle: 1 });
    await client.close();
  });
});

/** Reads up to `count` notifications, or fewer when the subscription ends first, without ending it. */
async function take(subscription: AsyncIterable<Notification>, count: number): Promise<Notification[]> {
  const iterator = subscription[Symbol.asyncIterator]();
  const out: Notification[] = [];
  while (out.length < count) {
    const next = await Promise.race([iterator.next(), tick().then(() => 'idle' as const)]);
    if (next === 'idle' || next.done === true) {
      break;
    }
    out.push(next.value);
  }
  return out;
}

function concat(...parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
}
