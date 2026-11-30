// SPDX-License-Identifier: Apache-2.0
// The connection state machine against the rules of the protocol pages: the handshake, request identifiers, the pending
// window, each request's answer grammar, the session-state byte, the heartbeat, push routing, termination, faults and the end
// of the stream.
import { describe, expect, it } from 'vitest';
import { MnemicConnectionError, MnemicError, MnemicProtocolError, int32 } from '../../src/index.ts';
import { MAX_REQUEST_ID, Opcode } from '../../src/protocol/constants.ts';
import { ProtocolConnection, type ProtocolEvent, type SubscriptionKind } from '../../src/protocol/connection.ts';
import { connectedSession, ScenarioHarness } from '../support/harness.ts';
import {
  changeNotification,
  connectOk,
  errorBody,
  frame,
  ID_SCHEMA,
  idRow,
  mqlOk,
  pluginNotification,
  resetOk,
  resultEnd,
  resultSchema,
  row,
  schemaChanged,
  sessionTerminated,
  subscriptionEnded,
} from '../support/server-frames.ts';
import { toHex } from '../support/kit.ts';

function types(events: readonly ProtocolEvent[]): string[] {
  return events.map((e) => e.type);
}

function faultOf(events: readonly ProtocolEvent[]): MnemicProtocolError | undefined {
  const fault = events.find((e) => e.type === 'fault');
  return fault?.type === 'fault' ? fault.error : undefined;
}

function subscribe(session: ScenarioHarness, subscriptionId: string, subscriptionKind: SubscriptionKind = 'change'): void {
  const id = session.connection.execute({ mql: 'SUBSCRIBE TO [Kit].[Things]' });
  session.serverSends(Opcode.MqlOk, mqlOk(id, { sessionState: 0x10, subscriptionId, subscriptionKind }));
  session.clear();
}

describe('the handshake', () => {
  it('writes a Connect first and is ready after its Connect-Ok', () => {
    const session = new ScenarioHarness();
    const id = session.connection.connect({ dbName: 'shop', user: 'app', password: 's3cret' });
    expect(id).toBe(1);
    const [connect] = session.writtenFrames();
    expect(connect?.opcode).toBe(Opcode.Connect);
    expect(session.connection.phase).toBe('unauthenticated');
    session.serverSends(Opcode.Ok, connectOk(id, 3, '1.0.0'));
    expect(session.connection.phase).toBe('ready');
    expect(session.connection.schemaLevel).toBe(3);
    expect(session.connection.serverVersion).toBe('1.0.0');
    expect(types(session.events())).toEqual(['connected']);
  });

  it('runs no statement before a Connect succeeded', () => {
    const session = new ScenarioHarness();
    expect(() => session.connection.execute({ mql: 'LIST DATABASE' })).toThrow(MnemicConnectionError);
  });

  it('keeps the connection unauthenticated when the Connect is refused, and accepts another Connect', () => {
    const session = new ScenarioHarness();
    const first = session.connection.connect({ dbName: 'shop', user: 'app', password: 'wrong' });
    session.serverSends(Opcode.Error, errorBody(first, 0, 'Authentication failed.', 'User', 'AUTHENTICATION_FAILED'));
    expect(session.connection.phase).toBe('unauthenticated');
    const [event] = session.events();
    expect(event).toMatchObject({ type: 'error', requestId: first, frame: { code: 'AUTHENTICATION_FAILED', errorClass: 'User' } });
    const second = session.connection.connect({ dbName: 'shop', user: 'app', password: 'right' });
    expect(second).toBe(2);
    session.serverSends(Opcode.Ok, connectOk(second));
    expect(session.connection.phase).toBe('ready');
  });

  it('refuses a Connect over 16,384 bytes before a Connect succeeded, without spending an identifier', () => {
    const session = new ScenarioHarness();
    expect(() => session.connection.connect({ dbName: 'x'.repeat(16_400), user: 'u', password: 'p' })).toThrow(RangeError);
    expect(session.connection.connect({ dbName: 'shop', user: 'u', password: 'p' })).toBe(1);
  });

  it('allows a frame over 16,384 bytes once a Connect succeeded', () => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: `FROM [Kit].[Things] WHERE [Name] = '${'x'.repeat(20_000)}'` });
    expect(session.writtenFrames()[0]?.payload.length).toBeGreaterThan(20_000);
    expect(id).toBe(2);
  });

  it('faults on a Connect-Ok of another protocol version', () => {
    const session = new ScenarioHarness();
    const id = session.connection.connect({ dbName: 'shop', user: 'u', password: 'p' });
    const ok = connectOk(id);
    ok[8] = 2;
    session.serverSends(Opcode.Ok, ok);
    expect(faultOf(session.events())?.message).toMatch(/protocol version 2/u);
  });

  it('writes one request at a time until a Connect succeeded', () => {
    const session = new ScenarioHarness();
    session.connection.connect({ dbName: 'a', user: 'u', password: 'p' });
    session.connection.connect({ dbName: 'b', user: 'u', password: 'p' });
    expect(session.writtenFrames()).toHaveLength(1);
    expect(session.connection.queued).toBe(1);
    session.clear().serverSends(Opcode.Error, errorBody(1, 0, 'no', 'User', 'AUTHENTICATION_FAILED'));
    expect(session.writtenFrames()).toHaveLength(1);
  });
});

describe('request identifiers', () => {
  it('count up from 1 across Connect, ResetSession and ExecuteMql, never reusing one', () => {
    const session = connectedSession();
    const ids = [session.connection.execute({ mql: 'A' }), session.connection.reset(), session.connection.execute({ mql: 'B' })];
    expect(ids).toEqual([2, 3, 4]);
  });

  it('are spent only by a request whose frame could be built', () => {
    const session = connectedSession();
    expect(() => session.connection.execute({ mql: 'A', parameters: { bad: '\uD800' } })).toThrow(TypeError);
    expect(session.connection.execute({ mql: 'A' })).toBe(2);
  });

  it('run out after 0xFFFFFFFF, and a connection that ran out is not reusable', () => {
    const session = connectedSession({ firstRequestId: MAX_REQUEST_ID - 1 });
    expect(session.connection.execute({ mql: 'A' })).toBe(MAX_REQUEST_ID);
    expect(() => session.connection.execute({ mql: 'B' })).toThrow(expect.objectContaining({ reason: 'request-ids-exhausted' }));
    expect(session.connection.reusable).toBe(false);
  });
});

describe('the pending-request window', () => {
  it('keeps at most 64 requests in flight and writes the next as an answer frees room', () => {
    const session = connectedSession();
    const ids = Array.from({ length: 70 }, (_, i) => session.connection.execute({ mql: `Q${i}` }));
    expect(session.writtenFrames()).toHaveLength(64);
    expect(session.connection.inFlight).toBe(64);
    expect(session.connection.queued).toBe(6);
    session.clear().serverSends(Opcode.MqlOk, mqlOk(ids[0]!));
    const written = session.writtenFrames();
    expect(written).toHaveLength(1);
    expect(new DataView(written[0]!.payload.buffer, written[0]!.payload.byteOffset).getUint32(0, true)).toBe(ids[64]);
  });

  it('keeps the bodies in flight within 16 MiB, and always writes one request to an empty window', () => {
    const session = connectedSession();
    const big = 'x'.repeat(9 * 1024 * 1024);
    const first = session.connection.execute({ mql: big });
    session.connection.execute({ mql: big });
    expect(session.connection.inFlight).toBe(1);
    expect(session.connection.queued).toBe(1);
    session.serverSends(Opcode.MqlOk, mqlOk(first));
    expect(session.connection.inFlight).toBe(1);
    expect(session.connection.queued).toBe(0);
  });

  it('keeps arrival order: a small request waits behind a large one that does not fit', () => {
    const session = connectedSession({ maxPendingRequestBytes: 100 });
    session.connection.execute({ mql: 'x'.repeat(60) });
    const large = session.connection.execute({ mql: 'y'.repeat(60) });
    const small = session.connection.execute({ mql: 'z' });
    expect(session.connection.inFlight).toBe(1);
    expect(session.connection.queued).toBe(2);
    expect([large, small]).toEqual([3, 4]);
  });
});

describe('the answer grammar', () => {
  it('reads a ResultSchema, rows and a ResultEnd', () => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: 'FROM [Kit].[Ids]' });
    session.serverSends(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA));
    session.serverSends(Opcode.Row, row(id, idRow(7)));
    session.serverSends(Opcode.Row, row(id, idRow(8)));
    session.serverSends(Opcode.ResultEnd, resultEnd(id));
    const events = session.events();
    expect(types(events)).toEqual(['resultSchema', 'row', 'row', 'resultEnd']);
    expect(events[1]).toMatchObject({ row: { Id: 7 } });
    expect(session.connection.inFlight).toBe(0);
  });

  it('ends an answer with an Error after rows', () => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: 'FROM [Kit].[Ids]' });
    session.serverSends(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA));
    session.serverSends(Opcode.Row, row(id, idRow(7)));
    session.serverSends(Opcode.Error, errorBody(id, 0, 'Statement cancelled.', 'Cancellation', 'CANCELLED'));
    expect(types(session.events())).toEqual(['resultSchema', 'row', 'error']);
    expect(session.connection.phase).toBe('ready');
  });

  it.each([
    ['an answer for a request never sent', (s: ScenarioHarness) => s.serverSends(Opcode.MqlOk, mqlOk(99))],
    [
      'an answer for a request already answered',
      (s: ScenarioHarness) => {
        const id = s.connection.execute({ mql: 'A' });
        s.serverSends(Opcode.MqlOk, mqlOk(id)).serverSends(Opcode.MqlOk, mqlOk(id));
      },
    ],
    [
      'a Row before the ResultSchema',
      (s: ScenarioHarness) => {
        const id = s.connection.execute({ mql: 'A' });
        s.serverSends(Opcode.Row, row(id, idRow(1)));
      },
    ],
    [
      'a ResultEnd before the ResultSchema',
      (s: ScenarioHarness) => {
        const id = s.connection.execute({ mql: 'A' });
        s.serverSends(Opcode.ResultEnd, resultEnd(id));
      },
    ],
    [
      'a second ResultSchema',
      (s: ScenarioHarness) => {
        const id = s.connection.execute({ mql: 'A' });
        s.serverSends(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA)).serverSends(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA));
      },
    ],
    [
      'an MqlOk after the ResultSchema',
      (s: ScenarioHarness) => {
        const id = s.connection.execute({ mql: 'A' });
        s.serverSends(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA)).serverSends(Opcode.MqlOk, mqlOk(id));
      },
    ],
    [
      'an Ok answering an ExecuteMql',
      (s: ScenarioHarness) => {
        const id = s.connection.execute({ mql: 'A' });
        s.serverSends(Opcode.Ok, resetOk(id));
      },
    ],
    [
      'a ResultSchema answering a ResetSession',
      (s: ScenarioHarness) => {
        const id = s.connection.reset();
        s.serverSends(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA));
      },
    ],
    [
      'an MqlOk answering a ResetSession',
      (s: ScenarioHarness) => {
        const id = s.connection.reset();
        s.serverSends(Opcode.MqlOk, mqlOk(id));
      },
    ],
    [
      'a Row that does not fit the schema',
      (s: ScenarioHarness) => {
        const id = s.connection.execute({ mql: 'A' });
        s.serverSends(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA)).serverSends(Opcode.Row, row(id, Uint8Array.of(0, 1, 2)));
      },
    ],
    ['a correlated frame too short for a request id', (s: ScenarioHarness) => s.serverSends(Opcode.MqlOk, Uint8Array.of(1, 0))],
    ['a client opcode from the server', (s: ScenarioHarness) => s.serverSends(Opcode.ExecuteMql, Uint8Array.of(1, 0, 0, 0))],
    ['a Ping from the server', (s: ScenarioHarness) => s.serverSends(Opcode.Ping, new Uint8Array(8))],
    ['an opcode no page defines', (s: ScenarioHarness) => s.serverSends(0x99, new Uint8Array(4))],
  ])('faults the connection on %s', (_, act) => {
    const session = connectedSession();
    const pending = session.connection.execute({ mql: 'PENDING' });
    act(session);
    const events = session.events();
    expect(faultOf(events)).toBeInstanceOf(MnemicProtocolError);
    expect(events).toContainEqual(expect.objectContaining({ type: 'requestFailed', requestId: pending, outcome: 'unknown' }));
    expect(session.connection.phase).toBe('faulted');
    expect(session.connection.reusable).toBe(false);
    expect(() => session.connection.execute({ mql: 'LATER' })).toThrow(MnemicConnectionError);
  });

  it('ignores every byte after a fault', () => {
    const session = connectedSession();
    session.serverSends(Opcode.MqlOk, mqlOk(99));
    session.clear().serverSends(Opcode.Pong, new Uint8Array());
    expect(session.events()).toEqual([]);
  });

  it('fails the requests a fault finds unsent as not sent', () => {
    const session = connectedSession({ maxPendingRequests: 1 });
    session.connection.execute({ mql: 'A' });
    const unsent = session.connection.execute({ mql: 'B' });
    session.serverSends(Opcode.MqlOk, mqlOk(99));
    expect(session.events()).toContainEqual(expect.objectContaining({ type: 'requestFailed', requestId: unsent, outcome: 'not-sent' }));
  });

  it('reads an Error answering a statement over the budget out of order', () => {
    const session = connectedSession();
    const first = session.connection.execute({ mql: 'A' });
    const second = session.connection.execute({ mql: 'B' });
    session.serverSends(Opcode.Error, errorBody(second, 1, 'Queue full.', 'ResourcePressure', 'REQUEST_QUEUE_FULL'));
    session.serverSends(Opcode.MqlOk, mqlOk(first, { sessionState: 1 }));
    expect(types(session.events())).toEqual(['error', 'mqlOk']);
  });
});

describe('the session-state byte', () => {
  it('records the last answer and remembers state until a reset', () => {
    const session = connectedSession();
    const begin = session.connection.execute({ mql: 'BEGIN TRANSACTION' });
    session.serverSends(Opcode.MqlOk, mqlOk(begin, { sessionState: 0x01, txId: '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13' }));
    expect(session.connection.sessionState).toBe(1);
    const rollback = session.connection.execute({ mql: 'ROLLBACK' });
    session.serverSends(Opcode.MqlOk, mqlOk(rollback));
    expect(session.connection.sessionState).toBe(0);
    expect(session.connection.holdsSessionState).toBe(true);
    const reset = session.connection.reset();
    session.serverSends(Opcode.Ok, resetOk(reset, 4));
    expect(session.connection.holdsSessionState).toBe(false);
    expect(session.connection.schemaLevel).toBe(4);
  });

  it('makes a session whose reset failed unusable', () => {
    const session = connectedSession();
    const reset = session.connection.reset();
    session.serverSends(Opcode.Error, errorBody(reset, 0, 'gone', 'Cancellation', 'SESSION_TERMINATED'));
    expect(session.connection.reusable).toBe(false);
  });

  it.each([0x20, 0x03, 0x05, 0x06, 0x80])('faults on the undefined session state %i', (state) => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: 'A' });
    session.serverSends(Opcode.MqlOk, mqlOk(id, { sessionState: state }));
    expect(faultOf(session.events())).toBeDefined();
  });
});

describe('the heartbeat', () => {
  it('matches each Pong to its Ping in order and echoes at most 64 bytes', () => {
    const session = connectedSession();
    const long = Uint8Array.from({ length: 100 }, (_, i) => i);
    session.connection.ping(Uint8Array.of(1, 2));
    session.connection.ping(long);
    expect(session.writtenFrames().map((f) => f.opcode)).toEqual([Opcode.Ping, Opcode.Ping]);
    session.serverSends(Opcode.Pong, Uint8Array.of(1, 2)).serverSends(Opcode.Pong, long.subarray(0, 64));
    expect(session.events().filter((e) => e.type === 'pong')).toHaveLength(2);
    expect(session.connection.pingsOutstanding).toBe(0);
  });

  it('reads a Pong between the rows of an answer', () => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: 'FROM [Kit].[Ids]' });
    session.connection.ping(Uint8Array.of(9));
    session
      .serverSends(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA))
      .serverSends(Opcode.Pong, Uint8Array.of(9))
      .serverSends(Opcode.Row, row(id, idRow(1)));
    expect(types(session.events())).toEqual(['resultSchema', 'pong', 'row']);
  });

  it('faults on a Pong for no Ping', () => {
    const session = connectedSession();
    session.serverSends(Opcode.Pong, new Uint8Array());
    expect(faultOf(session.events())?.message).toMatch(/no Ping/u);
  });

  it('faults on a Pong that echoes other bytes', () => {
    const session = connectedSession();
    session.connection.ping(Uint8Array.of(1));
    session.serverSends(Opcode.Pong, Uint8Array.of(2));
    expect(faultOf(session.events())).toBeDefined();
  });

  it('writes a CancelRequest outside the window and with no identifier of its own', () => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: 'A' });
    session.clear();
    session.connection.cancel(id);
    expect(toHex(session.written())).toBe('0500000062' + toHex(Uint8Array.of(id, 0, 0, 0)));
    expect(session.connection.inFlight).toBe(1);
  });
});

describe('cancellation', () => {
  it('withdraws a statement not yet written, which then never is', () => {
    const session = connectedSession({ maxPendingRequests: 1 });
    const first = session.connection.execute({ mql: 'A' });
    const second = session.connection.execute({ mql: 'B' });
    session.clear();
    session.connection.cancel(second);
    expect(session.events()).toEqual([expect.objectContaining({ type: 'requestFailed', requestId: second, outcome: 'not-sent' })]);
    session.serverSends(Opcode.MqlOk, mqlOk(first));
    expect(session.writtenFrames()).toEqual([]);
  });

  it('sends one CancelRequest however often a statement is cancelled', () => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: 'A' });
    session.clear();
    session.connection.cancel(id);
    session.connection.cancel(id);
    expect(session.writtenFrames()).toHaveLength(1);
  });

  it('cannot cancel a Connect or a ResetSession', () => {
    const session = connectedSession();
    const reset = session.connection.reset();
    expect(() => {
      session.connection.cancel(reset);
    }).toThrow(TypeError);
  });

  it('ignores a cancel of a request already answered', () => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: 'A' });
    session.serverSends(Opcode.MqlOk, mqlOk(id)).clear();
    session.connection.cancel(id);
    expect(session.written()).toHaveLength(0);
  });
});

describe('push routing', () => {
  it('routes a change notification that arrives between the rows of another answer', () => {
    const session = connectedSession();
    subscribe(session, 'sub_1');
    const id = session.connection.execute({ mql: 'FROM [Kit].[Ids]' });
    session.serverSends(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA));
    session.serverSends(Opcode.ChangeNotification, changeNotification('sub_1', 42));
    session.serverSends(Opcode.Row, row(id, idRow(1))).serverSends(Opcode.ResultEnd, resultEnd(id, 0x10));
    expect(types(session.events())).toEqual(['resultSchema', 'changeNotification', 'row', 'resultEnd']);
  });

  it('routes a push that follows its SUBSCRIBE answer in the same read', () => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: 'SUBSCRIBE TO [Kit].[Things]' });
    session.feed(
      concat(
        frame(Opcode.MqlOk, mqlOk(id, { sessionState: 0x10, subscriptionId: 'sub_9' })),
        frame(Opcode.ChangeNotification, changeNotification('sub_9', 1)),
      ),
    );
    expect(types(session.events())).toEqual(['mqlOk', 'changeNotification']);
  });

  it('validates and then ignores a push for a subscription it does not route', () => {
    const session = connectedSession();
    session.serverSends(Opcode.ChangeNotification, changeNotification('sub_unknown', 1));
    session.serverSends(Opcode.PluginNotification, pluginNotification('sub_unknown'));
    session.serverSends(Opcode.SubscriptionEnded, subscriptionEnded('sub_unknown'));
    expect(session.events()).toEqual([]);
    expect(session.connection.phase).toBe('ready');
  });

  it.each([
    [
      'change',
      'a dependency push',
      Opcode.ChangeNotification,
      changeNotification('sub_1', 2, 'Update', { collection: '[Kit].[Other]', key: 3 }),
    ],
    ['change', 'a plugin push', Opcode.PluginNotification, pluginNotification('sub_1')],
    ['dependency', 'a change push', Opcode.ChangeNotification, changeNotification('sub_1', 1)],
    ['plugin', 'a change push', Opcode.ChangeNotification, changeNotification('sub_1', 1)],
  ] as const)('faults when a %s subscription receives %s, which its kind does not allow', (kind, _, opcode, push) => {
    const session = connectedSession();
    subscribe(session, 'sub_1', kind);
    session.serverSends(opcode, push);
    expect(faultOf(session.events())).toMatchObject({ category: 'body' });
  });

  it('routes each push of the kind its MqlOk named', () => {
    const session = connectedSession();
    subscribe(session, 'sub_c', 'change');
    subscribe(session, 'sub_d', 'dependency');
    subscribe(session, 'sub_p', 'plugin');
    session.serverSends(Opcode.ChangeNotification, changeNotification('sub_c', 1));
    session.serverSends(Opcode.ChangeNotification, changeNotification('sub_d', 2, 'Update', { collection: '[Kit].[Other]', key: 3 }));
    session.serverSends(Opcode.PluginNotification, pluginNotification('sub_p'));
    expect(types(session.events())).toEqual(['changeNotification', 'changeNotification', 'pluginNotification']);
  });

  it('faults when SubscriptionEnded ends a plugin subscription', () => {
    const session = connectedSession();
    subscribe(session, 'sub_p', 'plugin');
    session.serverSends(Opcode.SubscriptionEnded, subscriptionEnded('sub_p'));
    expect(faultOf(session.events())).toMatchObject({ category: 'body' });
  });

  it('stops routing a subscription the server ended, with its class and code', () => {
    const session = connectedSession();
    subscribe(session, 'sub_1');
    session.serverSends(Opcode.SubscriptionEnded, subscriptionEnded('sub_1'));
    const [ended] = session.events();
    expect(ended).toMatchObject({ type: 'subscriptionEnded', error: { code: 'COLLECTION_NOT_FOUND', errorClass: 'User' } });
    session.clear().serverSends(Opcode.ChangeNotification, changeNotification('sub_1', 1));
    expect(session.events()).toEqual([]);
  });

  it('faults when SUBSCRIBE names a subscription the session already holds', () => {
    const session = connectedSession();
    subscribe(session, 'sub_1');
    const id = session.connection.execute({ mql: 'SUBSCRIBE TO [Kit].[Things]' });
    session.serverSends(Opcode.MqlOk, mqlOk(id, { sessionState: 0x10, subscriptionId: 'sub_1' }));
    expect(faultOf(session.events())).toBeDefined();
  });

  it('drops every route at a Reset-Ok and at a rebinding Connect-Ok', () => {
    const session = connectedSession();
    subscribe(session, 'sub_1');
    const reset = session.connection.reset();
    session.serverSends(Opcode.Ok, resetOk(reset));
    expect(session.connection.subscriptions.size).toBe(0);
    subscribe(session, 'sub_2');
    const rebind = session.connection.connect({ dbName: 'other', user: 'sa', password: 'p' });
    session.serverSends(Opcode.Ok, connectOk(rebind));
    expect(session.connection.subscriptions.size).toBe(0);
    session.clear().serverSends(Opcode.ChangeNotification, changeNotification('sub_2', 1));
    expect(session.events()).toEqual([]);
  });

  it('stops routing a subscription the client released', () => {
    const session = connectedSession();
    subscribe(session, 'sub_1');
    session.connection.releaseSubscription('sub_1');
    session.serverSends(Opcode.ChangeNotification, changeNotification('sub_1', 1));
    expect(session.events()).toEqual([]);
  });
});

describe('SchemaChanged', () => {
  it('raises the schema level', () => {
    const session = connectedSession({ schemaLevel: 3 });
    session.serverSends(Opcode.SchemaChanged, schemaChanged(4)).serverSends(Opcode.SchemaChanged, schemaChanged(6));
    expect(session.connection.schemaLevel).toBe(6);
    expect(types(session.events())).toEqual(['schemaChanged', 'schemaChanged']);
  });

  it.each([
    ['the level it already holds', 3],
    ['the Connect-Ok level', 3],
  ])('faults on %s', (_, level) => {
    const session = connectedSession({ schemaLevel: 3 });
    session.serverSends(Opcode.SchemaChanged, schemaChanged(level));
    expect(faultOf(session.events())).toMatchObject({ category: 'body' });
  });

  it('faults on a lower level', () => {
    const session = connectedSession({ schemaLevel: 3 });
    session.serverSends(Opcode.SchemaChanged, schemaChanged(2));
    expect(faultOf(session.events())).toBeDefined();
  });

  it('faults on a server-level connection', () => {
    const session = new ScenarioHarness();
    const id = session.connection.connect({ dbName: ' ', user: 'sa', password: 'p' });
    session.serverSends(Opcode.Ok, connectOk(id)).clear();
    session.serverSends(Opcode.SchemaChanged, schemaChanged(1));
    expect(faultOf(session.events())).toBeDefined();
  });

  it('faults before a Connect succeeded', () => {
    const session = new ScenarioHarness();
    session.connection.connect({ dbName: 'shop', user: 'sa', password: 'p' });
    session.serverSends(Opcode.SchemaChanged, schemaChanged(1));
    expect(faultOf(session.events())).toBeDefined();
  });
});

describe('session termination', () => {
  it('fails every request awaiting its answer, and every later one, with the notice', () => {
    const session = connectedSession({ maxPendingRequests: 1 });
    const running = session.connection.execute({ mql: 'A' });
    const queued = session.connection.execute({ mql: 'B' });
    session.serverSends(Opcode.SessionTerminated, sessionTerminated());
    const failed = session.events().filter((e): e is Extract<ProtocolEvent, { type: 'requestFailed' }> => e.type === 'requestFailed');
    expect(failed.map((e) => e.requestId)).toEqual([running, queued]);
    for (const event of failed) {
      expect(event.error).toBeInstanceOf(MnemicError);
      expect(event.error).toMatchObject({ code: 'SESSION_TERMINATED', errorClass: 'Cancellation' });
    }
    expect(session.connection.phase).toBe('terminated');
    expect(() => session.connection.execute({ mql: 'C' })).toThrow(MnemicConnectionError);
    session.end();
    expect(session.connection.phase).toBe('ended');
  });

  it('faults on a frame after SessionTerminated', () => {
    const session = connectedSession();
    session.serverSends(Opcode.SessionTerminated, sessionTerminated()).serverSends(Opcode.SchemaChanged, schemaChanged(1));
    expect(faultOf(session.events())).toBeDefined();
  });
});

describe('the end of the stream', () => {
  it('faults when the stream ends inside a frame', () => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: 'A' });
    session.feed(frame(Opcode.MqlOk, mqlOk(id)).subarray(0, 7)).end();
    const events = session.events();
    expect(faultOf(events)?.message).toMatch(/inside a frame/u);
    expect(events).toContainEqual(expect.objectContaining({ type: 'requestFailed', requestId: id, outcome: 'unknown' }));
  });

  it('faults when the stream ends after part of a length', () => {
    const session = connectedSession();
    session.feed(Uint8Array.of(5, 0)).end();
    expect(faultOf(session.events())).toBeDefined();
  });

  it('fails the requests awaiting an answer with an unknown outcome when the stream ends between frames', () => {
    const session = connectedSession({ maxPendingRequests: 1 });
    const written = session.connection.execute({ mql: 'A' });
    const unsent = session.connection.execute({ mql: 'B' });
    session.end();
    const events = session.events();
    expect(events).toContainEqual(expect.objectContaining({ type: 'requestFailed', requestId: written, outcome: 'unknown' }));
    expect(events).toContainEqual(expect.objectContaining({ type: 'requestFailed', requestId: unsent, outcome: 'not-sent' }));
    expect(events.at(-1)).toEqual({ type: 'end' });
  });

  it('faults on a frame length of 0 or above 16 MiB as soon as its four bytes arrive', () => {
    for (const length of [0, -1, 16_777_217]) {
      const session = connectedSession();
      const header = new Uint8Array(4);
      new DataView(header.buffer).setInt32(0, length, true);
      session.feed(header);
      expect(faultOf(session.events()), String(length)).toBeDefined();
    }
  });
});

describe('a connection the client abandons', () => {
  it('fails every request and takes no more', () => {
    const connection = new ProtocolConnection();
    connection.connect({ dbName: 'x', user: 'u', password: 'p' });
    connection.abandon();
    expect(connection.pollEvents()).toEqual([expect.objectContaining({ type: 'requestFailed', requestId: 1, outcome: 'unknown' })]);
    expect(connection.phase).toBe('closed');
    expect(() => connection.reset()).toThrow(MnemicConnectionError);
  });

  it('encodes typed parameters into the frame it writes', () => {
    const session = connectedSession();
    session.connection.execute({ mql: 'FROM [Kit].[Ids] WHERE [Id] = @id', parameters: { id: int32(7) } });
    const payload = session.writtenFrames()[0]!.payload;
    expect(toHex(payload.subarray(-10))).toBe('0100' + '026964' + '02' + '07000000');
  });
});

function concat(...parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
}
