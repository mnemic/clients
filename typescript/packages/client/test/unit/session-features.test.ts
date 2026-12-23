// SPDX-License-Identifier: Apache-2.0
// What a connection asks its server for and gives it: session parameters from the URL and the options, the features whose answers
// it reads, and what it makes of those answers.
import { describe, expect, it } from 'vitest';
import {
  connect,
  createClient,
  MnemicSessionEndedError,
  type ConnectOptions,
  type SessionParameter,
  type StatementAnswer,
} from '../../src/index.ts';
import { FEATURES_READ } from '../../src/protocol/connect.ts';
import { buildConnect, framePayload } from '../../src/protocol/client-frames.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { FakeEngine, type Answer } from '../support/fake-engine.ts';
import { requestIdOf, type FakeServer } from '../support/fake-server.ts';
import { toHex } from '../support/kit.ts';
import { errorBody, ID_SCHEMA, resultEnd, resultSchema, statementAnnotations } from '../support/server-frames.ts';

const URL_TEXT = 'tcp://sa:secret@fake:5150/kit';

/** An engine behind an in-memory transport, and the options that connect to it. */
function serving(options: ConnectOptions = {}): { engine: FakeEngine; options: ConnectOptions; opened: () => number } {
  const engine = new FakeEngine();
  let opened = 0;
  const transport = (): Promise<FakeServer> => {
    opened++;
    return Promise.resolve(engine.server);
  };
  return { engine, options: { heartbeatInterval: 0, transport, ...options }, opened: () => opened };
}

describe('session parameters at connect', () => {
  it('come from the URL and the options together, in the order of their names', async () => {
    const own: SessionParameter[] = [
      { name: 'Slow_Query_Threshold', value: '250ms' },
      { name: 'kit.p', value: 'x', optional: true },
    ];
    const { engine, options } = serving({ sessionParameters: own });
    const opening = connect(`${URL_TEXT}?set.slow_query_threshold=250ms&set.a=1`, options);
    own.push({ name: 'late', value: 'y' });
    const db = await opening;
    const [sent] = engine.server.framesOf(Opcode.ConnectWithSessionParameters);
    const parameters = [
      { name: 'a', value: '1' },
      { name: 'kit.p', value: 'x', optional: true },
      { name: 'Slow_Query_Threshold', value: '250ms' },
    ];
    const asked = buildConnect({ requestId: 1, dbName: 'kit', user: 'sa', password: 'secret', features: FEATURES_READ, parameters });
    expect(toHex(sent!.payload)).toBe(toHex(framePayload(asked)));
    await db.close();
  });

  it.each<[string, SessionParameter[]]>([
    ['another value', [{ name: 'SLOW_QUERY_THRESHOLD', value: '1s' }]],
    ['the same value as optional', [{ name: 'slow_query_threshold', value: '250ms', optional: true }]],
    [
      'a name twice',
      [
        { name: 'a', value: '1' },
        { name: 'A', value: '1' },
      ],
    ],
    ['more than fits the Connect', ['b', 'c', 'd', 'e'].map((name) => ({ name, value: 'v'.repeat(4096) }))],
  ])('are refused before a socket opens for %s', async (_, sessionParameters) => {
    const { options, opened } = serving({ sessionParameters });
    const url = `${URL_TEXT}?set.slow_query_threshold=250ms`;
    await expect(connect(url, options)).rejects.toThrow(/session parameter|limit in force/u);
    expect(() => createClient(url, options)).toThrow(/session parameter|limit in force/u);
    expect(opened()).toBe(0);
  });
});

describe('the features a connection asks for', () => {
  it('are every one the client reads, and none where a 1.0 server refuses them', async () => {
    const { engine, options } = serving();
    const fallback = engine.server.onFrame;
    engine.server.onFrame = (f, s) => {
      if (f.opcode === Opcode.Connect && s.framesOf(Opcode.Connect).length === 1) {
        s.send(Opcode.Error, errorBody(requestIdOf(f.payload), 0, 'Malformed.', 'User', 'MALFORMED_REQUEST'));
      } else {
        fallback(f, s);
      }
    };
    const db = await connect(URL_TEXT, options);
    const connects = engine.server.framesOf(Opcode.Connect).map((f) => toHex(f.payload));
    const asked = { dbName: 'kit', user: 'sa', password: 'secret' };
    expect(connects).toEqual([
      toHex(framePayload(buildConnect({ requestId: 1, ...asked, features: FEATURES_READ }))),
      toHex(framePayload(buildConnect({ requestId: 2, ...asked }))),
    ]);
    expect((await db.execute('INSERT')).kind).toBe('affected');
    await db.close();
  });
});

describe('what stops a cancelled statement', () => {
  it.each<[string, Answer]>([
    ['a drain', { kind: 'error', errorClass: 'Transient', code: 'STATEMENT_DRAINED' }],
    ['a catalog publication', { kind: 'error', errorClass: 'Transient', code: 'CATALOG_PUBLICATION_RETRY' }],
    ['the end a plugin asked for', { kind: 'end' }],
    ['the end of the session', { kind: 'terminate' }],
  ])('is its cancellation: %s', async (_, answer) => {
    const { engine, options } = serving();
    engine.script = () => ({ kind: 'hold' });
    const db = await connect(URL_TEXT, options);
    const controller = new AbortController();
    const running = db.execute('INSERT', undefined, { signal: controller.signal });
    controller.abort(new Error('enough'));
    engine.release(2, answer);
    await expect(running).rejects.toThrow('enough');
    await db.close();
  });
});

describe('the end a server plugin asked for', () => {
  it('names its reason, for the statement it met and every later one', async () => {
    const { engine, options } = serving();
    engine.script = () => ({ kind: 'end' });
    const db = await connect(URL_TEXT, options);
    for (let i = 0; i < 2; i++) {
      const failure = await db.execute('INSERT').catch((error: unknown) => error);
      expect(failure).toBeInstanceOf(MnemicSessionEndedError);
      expect(failure).toMatchObject({ reason: 'MAINTENANCE', errorClass: 'Transient', code: 'SESSION_ENDED', sessionState: null });
    }
    expect(db.closed).toBe(true);
    await db.close();
  });

  it.each(['INSERT', 'COMMIT', 'BEGIN TRANSACTION'])('runs a transaction again on a new connection, met by its %s', async (met) => {
    const engines: FakeEngine[] = [];
    const client = createClient(URL_TEXT, {
      heartbeatInterval: 0,
      transport: () => {
        const engine = new FakeEngine();
        if (engines.length === 0) {
          engine.script = (mql) => (mql === met ? { kind: 'end' } : undefined);
        }
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    let runs = 0;
    await client.transaction(
      async (transaction) => {
        runs++;
        await transaction.execute('INSERT');
      },
      { retry: { initialDelay: 0 } },
    );
    expect(runs).toBe(met === 'BEGIN TRANSACTION' ? 1 : 2);
    expect(engines.map((engine) => engine.texts.at(-1))).toEqual([met, 'COMMIT']);
    await client.close();
  });
});

describe('statement answers', () => {
  /** Each answer a handler is told of, as text, a handler that fails each time in one way or the other. */
  function recording(): { readonly seen: string[]; readonly onStatementAnswered: (answer: StatementAnswer) => void } {
    const seen: string[] = [];
    return {
      seen,
      onStatementAnswered: ({ mql, succeeded, annotations }) => {
        seen.push([mql, succeeded, ...[...annotations].map(([name, value]) => `${name}=${String(value)}`)].join(' '));
        if (seen.length % 2 === 0) {
          throw new Error('the handler failed');
        }
        return Promise.reject(new Error('the handler failed later')) as unknown as undefined;
      },
    };
  }

  it('reach the application with their values before the caller sees them end', async () => {
    const { seen, onStatementAnswered } = recording();
    const { engine, options } = serving({ onStatementAnswered });
    engine.script = (mql) => {
      const { requestId } = engine.statements.at(-1)!;
      const annotate = (): void => {
        engine.server.send(Opcode.StatementAnnotations, statementAnnotations(requestId, mql));
      };
      if (mql.startsWith('FROM')) {
        engine.server.send(Opcode.ResultSchema, resultSchema(requestId, ID_SCHEMA));
        annotate();
        engine.server.send(Opcode.ResultEnd, resultEnd(requestId));
        return { kind: 'hold' };
      }
      if (mql === 'INSERT 2') {
        annotate();
        return { kind: 'error', errorClass: 'User', code: 'UNIQUE_VIOLATION' };
      }
      return undefined;
    };
    const db = await connect(URL_TEXT, options);
    await db.query('FROM [A].[B]').all();
    expect(seen).toEqual(['FROM [A].[B] true kit.note=FROM [A].[B]']);
    await db.execute('INSERT 1');
    expect(seen.at(-1)).toBe('INSERT 1 true');
    await expect(db.execute('INSERT 2')).rejects.toMatchObject({ code: 'UNIQUE_VIOLATION' });
    expect(seen.at(-1)).toBe('INSERT 2 false kit.note=INSERT 2');
    await db.close();
  });

  it('are told once for every statement the client sends, and never for a reset, one never sent or one never answered', async () => {
    const { seen, onStatementAnswered } = recording();
    const { engine, options } = serving({ onStatementAnswered });
    engine.script = (mql) =>
      mql === 'FAIL' ? { kind: 'error', errorClass: 'User', code: 'X' } : mql === 'DROP' ? { kind: 'close' } : undefined;
    const db = await connect(URL_TEXT, options);
    await db.transaction((transaction) => transaction.execute('INSERT'));
    await expect(db.batch(['UPDATE', 'FAIL'])).rejects.toThrow();
    const subscription = await db.subscribe('SUBSCRIBE TO [A].[B]');
    await subscription.unsubscribe();
    await db.reset();
    await expect(db.execute('NEVER', undefined, { signal: AbortSignal.abort() })).rejects.toThrow();
    await expect(db.execute('DROP')).rejects.toThrow();
    await expect(db.execute('AFTER')).rejects.toThrow();
    expect(seen).toEqual([
      'BEGIN TRANSACTION true',
      'INSERT true',
      'COMMIT true',
      'BEGIN TRANSACTION true',
      'UPDATE true',
      'FAIL false',
      'ROLLBACK true',
      'SUBSCRIBE TO [A].[B] true',
      'UNSUBSCRIBE @subscriptionId true',
    ]);
    await db.close();
  });
});
