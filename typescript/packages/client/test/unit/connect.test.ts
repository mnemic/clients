// SPDX-License-Identifier: Apache-2.0
// The Connect a client sends: the features it asks for, the session parameters it gives and what goes in its place where a server
// predates them; the answers it gets only when it asked for them; and what the client reads in an answer to a cancelled request.
import { describe, expect, it } from 'vitest';
import { connect, createClient } from '../../src/index.ts';
import { FEATURES_READ, Feature, orderSessionParameters, type SessionParameter } from '../../src/protocol/connect.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import type { ConnectRequest, ProtocolEvent } from '../../src/protocol/connection.ts';
import { connectedSession, ScenarioHarness } from '../support/harness.ts';
import { connectOk, errorBody, sessionEnded, statementAnnotations } from '../support/server-frames.ts';
import { toHex } from '../support/kit.ts';

const SHOP: ConnectRequest = { dbName: 'shop', user: 'app', password: 's3cret', features: FEATURES_READ };
const OPTIONAL: SessionParameter = { name: 'kit.p', value: 'x', optional: true };

function last(events: readonly ProtocolEvent[]): ProtocolEvent | undefined {
  return events.at(-1);
}

/** Sends a Connect, answers it with a refusal and returns the harness, whose next Connect, if any, is the second request. */
function refused(connect: ConnectRequest, code: string): ScenarioHarness {
  const session = new ScenarioHarness();
  expect(session.connection.connect(connect)).toBe(1);
  session.clear();
  return session.serverSends(Opcode.Error, errorBody(1, 0, 'Refused.', 'User', code));
}

describe('a Connect a server refuses for what it does not know', () => {
  it('goes again without the features a 1.0 server refuses as malformed', () => {
    const session = refused(SHOP, 'MALFORMED_REQUEST');
    expect(session.events()).toEqual([{ type: 'connectRepeated', requestId: 1, repeatedAs: 2 }]);
    const [again, ...rest] = session.writtenFrames();
    expect(rest).toHaveLength(0);
    expect(again?.opcode).toBe(Opcode.Connect);
    expect(toHex(again!.payload)).toBe('020000000100040073686f700300617070060073336372657' + '4');
    session.serverSends(Opcode.Ok, connectOk(2));
    expect(session.connection.phase).toBe('ready');
    expect(session.connection.features).toBe(0);
  });

  it('goes again without optional parameters where their opcode is unknown, asking for the same features', () => {
    const session = refused({ ...SHOP, parameters: [OPTIONAL] }, 'UNKNOWN_OPCODE');
    const [again] = session.writtenFrames();
    expect(again?.opcode).toBe(Opcode.Connect);
    expect(toHex(again!.payload.subarray(-4))).toBe('1f000000');
    session.serverSends(Opcode.Ok, connectOk(2));
    expect(session.connection.features).toBe(FEATURES_READ);
  });

  it('stands refused for a required parameter, for any other code and once it went without what was refused', () => {
    const required = { ...SHOP, parameters: [OPTIONAL, { name: 'kit.q', value: 'y' }] };
    for (const session of [
      refused(required, 'UNKNOWN_OPCODE'),
      refused({ ...SHOP, parameters: [OPTIONAL] }, 'MALFORMED_REQUEST'),
      refused(SHOP, 'AUTHENTICATION_FAILED'),
      refused({ ...SHOP, features: 0 }, 'MALFORMED_REQUEST'),
    ]) {
      expect(session.written()).toHaveLength(0);
      expect(session.events()).toMatchObject([{ type: 'error', requestId: 1 }]);
    }
    const twice = refused(SHOP, 'MALFORMED_REQUEST').serverSends(Opcode.Error, errorBody(2, 0, 'Refused.', 'User', 'MALFORMED_REQUEST'));
    expect(last(twice.events())).toMatchObject({ type: 'error', requestId: 2 });
  });
});

describe('session parameters', () => {
  it('go in the order of their names without regard to case, an underscore behind the letters', () => {
    const names = ['b_a', 'Bz', 'b.a', 'b1', 'a'];
    expect(orderSessionParameters(names.map((name) => ({ name, value: '' }))).map((p) => p.name)).toEqual(['a', 'b.a', 'b1', 'Bz', 'b_a']);
  });

  it.each<[string, SessionParameter[]]>([
    ['an empty name', [{ name: '', value: 'hidden' }]],
    ['a name of 128 bytes', [{ name: 'n'.repeat(128), value: 'hidden' }]],
    ['a hyphen in a name', [{ name: 'a-b', value: 'hidden' }]],
    ['a value over 4,096 bytes', [{ name: 'a', value: 'hidden'.repeat(700) }]],
    ['a lone surrogate in a value', [{ name: 'a', value: 'hidden\ud800' }]],
    ['a name twice', [OPTIONAL, { name: 'KIT.P', value: 'hidden' }]],
    ['65 parameters', Array.from({ length: 65 }, (_, i) => ({ name: `p${i}`, value: 'hidden' }))],
  ])('refuses %s before a frame exists, and quotes no value', (_, parameters) => {
    const session = new ScenarioHarness();
    let refusal: unknown;
    try {
      session.connection.connect({ ...SHOP, parameters });
    } catch (error) {
      refusal = error;
    }
    expect(refusal).toBeInstanceOf(Error);
    expect((refusal as Error).message).not.toContain('hidden');
    expect(session.written()).toHaveLength(0);
  });
});

describe('an answer the session did not ask for', () => {
  it.each([
    ['SessionEnded', Opcode.SessionEnded, sessionEnded(), Feature.SessionEnded],
    ['StatementAnnotations', Opcode.StatementAnnotations, statementAnnotations(99), Feature.StatementAnnotations],
  ])('faults the connection on a %s', (_, opcode, payload, feature) => {
    const session = connectedSession({ features: FEATURES_READ & ~feature }).serverSends(opcode, payload);
    expect(last(session.events())).toMatchObject({ type: 'fault', error: { category: 'body' } });
  });
});

describe('an answer to a cancelled statement', () => {
  it.each([
    ['Transient', 'STATEMENT_DRAINED', true],
    ['Transient', 'CATALOG_PUBLICATION_RETRY', true],
    ['Cancellation', 'CANCELLED', true],
    ['Cancellation', 'COMMIT_OUTCOME_UNKNOWN', false],
    ['Transient', 'WAL_FLUSH_FAILED', false],
  ] as const)('%s / %s is the cancellation: %s', (errorClass, code, cancelled) => {
    const session = connectedSession();
    const id = session.connection.execute({ mql: 'INSERT' });
    session.connection.cancel(id);
    session.serverSends(Opcode.Error, errorBody(id, 0, 'Stopped.', errorClass, code));
    expect(last(session.events())).toMatchObject({ type: 'error', cancelled });
  });
});

describe('the transaction a statement names', () => {
  it.each(['00000000-0000-0000-0000-000000000000', '', '0193f2a17b5c7d118e2a91b7c4d05f13'])('is not %j', (txId) => {
    const session = connectedSession();
    expect(() => session.connection.execute({ mql: 'INSERT', txId })).toThrow(/transaction/u);
    expect(session.written()).toHaveLength(0);
  });
});

describe('a URL of several servers', () => {
  it.each([
    'a,b/kit',
    'a/kit?reads=read-only',
    'a/kit?staleness=5s',
    'a/kit?direct=true',
    'a/kit?group=0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13',
  ])('is refused while the client cannot follow it: %s', async (rest) => {
    const transport = (): Promise<never> => Promise.reject(new Error('opened'));
    expect(() => createClient(`tcp://sa:secret@${rest}`, { transport })).toThrow(/follow/u);
    await expect(connect(`tcp://sa:secret@${rest}`, { transport })).rejects.toThrow(/follow/u);
  });
});
