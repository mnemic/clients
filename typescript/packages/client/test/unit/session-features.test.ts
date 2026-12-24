// SPDX-License-Identifier: Apache-2.0
// What a connection asks its server for and gives it: session parameters from the URL and the options, the features whose answers
// it reads, and what it makes of those answers.
import { describe, expect, it } from 'vitest';
import {
  connect,
  createClient,
  isRetryableError,
  MnemicConnectionError,
  MnemicSessionEndedError,
  MnemicTransactionOutcomeUnknownError,
  type Connection,
  type ConnectOptions,
  type SessionParameter,
  type StatementAnswer,
} from '../../src/index.ts';
import { errorType } from '../../src/client/telemetry.ts';
import { FEATURES_READ } from '../../src/protocol/connect.ts';
import { buildConnect, framePayload } from '../../src/protocol/client-frames.ts';
import { Opcode, SessionState } from '../../src/protocol/constants.ts';
import { FakeEngine, flagsOf, TX_ID, type Answer } from '../support/fake-engine.ts';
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

  it('go on to their callers whatever the handler throws, and one that uses its connection gets its own answer', async () => {
    const noted: Promise<unknown>[] = [];
    const thrown: unknown[] = [new Error('no'), 'no error at all', undefined];
    const { options } = serving({
      onStatementAnswered: ({ mql }) => {
        if (mql === 'INSERT') {
          noted.push(db.execute('NOTE'));
          throw thrown.pop();
        }
      },
    });
    const db = await connect(URL_TEXT, options);
    await Promise.all([db.execute('INSERT'), db.execute('INSERT'), db.execute('INSERT')]);
    expect(noted).toHaveLength(3);
    await Promise.all(noted);
    await db.close();
  });
});

describe('a commit whose outcome the client cannot know', () => {
  /** The flags and the named transaction of each statement the engine received. */
  function named(engine: FakeEngine): { flags: number; txId: string | null }[] {
    return engine.server.framesOf(Opcode.ExecuteMql).map((f) => {
      const { flags, txId } = flagsOf(f.payload);
      return { flags, txId };
    });
  }

  /** Requires a failure to be the unknown outcome of `txId`'s commit, and never one to retry. */
  function expectUnknown(failure: unknown, txId: string | null, errorClass: string, code: string): MnemicTransactionOutcomeUnknownError {
    expect(failure).toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
    expect(failure).toMatchObject({ txId, errorClass, code });
    expect(isRetryableError(failure)).toBe(false);
    return failure as MnemicTransactionOutcomeUnknownError;
  }

  const asked: ConnectOptions = { reportUnknownCommitOutcomes: true };

  it('is asked of every request, and named by a statement sent on its own', async () => {
    const { engine, options } = serving(asked);
    const db = await connect(URL_TEXT, options);
    // The second is behind an unanswered request, which could change what the session holds.
    await Promise.all([db.execute('INSERT 1'), db.execute('INSERT 2')]);
    await db.execute('INSERT 3', undefined, { includeTotalCount: true });
    await db.execute('INSERT 4', undefined, { txId: TX_ID });
    await db.transaction((transaction) => transaction.execute('INSERT 5'));
    await db.batch(['INSERT 6']);
    for (const state of [SessionState.JoinedTransaction, SessionState.Migration, SessionState.Settings]) {
      engine.extraState = state;
      await db.execute('SET');
      await db.execute('INSERT 7');
      engine.extraState = 0;
      await db.execute('CLEAR');
    }
    const requests = named(engine);
    const own = Array.from({ length: 6 }, () => 0x08);
    expect(requests.map((r) => r.flags)).toEqual([0x18, 0x08, 0x19, 0x18, ...own, 0x18, 0x08, 0x08, 0x18, 0x08, 0x08, 0x18, 0x18, 0x18]);
    expect(requests[3]?.txId).toBe(TX_ID);
    const fresh = requests.flatMap((r) => (r.txId === null || r.txId === TX_ID ? [] : [r.txId]));
    expect(new Set(fresh).size).toBe(fresh.length);
    await db.close();
  });

  it('sets no flag and reports the connection’s failure unless asked', async () => {
    const { engine, options } = serving();
    engine.script = () => ({ kind: 'close' });
    const db = await connect(URL_TEXT, options);
    await expect(db.execute('INSERT')).rejects.toMatchObject({ name: 'MnemicConnectionError', outcome: 'unknown' });
    expect(named(engine)).toEqual([{ flags: 0, txId: null }]);
    await db.close();
  });

  it.each<[string, (db: Connection) => Promise<unknown>]>([
    ['execute', (db) => db.execute('INSERT')],
    ['query', (db) => db.query('INSERT').all()],
  ])('is a statement’s written and never answered, by %s', async (_, send) => {
    const { engine, options } = serving(asked);
    engine.script = () => ({ kind: 'close' });
    const db = await connect(URL_TEXT, options);
    const failure = await send(db).catch((error: unknown) => error);
    const unknown = expectUnknown(failure, named(engine)[0]!.txId, 'Cancellation', 'COMMIT_OUTCOME_UNKNOWN');
    expect(unknown.cause).toBeInstanceOf(MnemicConnectionError);
    // Telemetry names the connection's failure, since the server answered nothing.
    expect(errorType(unknown)).toBe('ConnectionFailed');
    await db.close();
  });

  it('is a cancelled statement’s never answered, since a cancellation says that nothing took effect', async () => {
    const { engine, options } = serving({ ...asked, cancellationGrace: 20 });
    engine.script = () => ({ kind: 'hold' });
    const db = await connect(URL_TEXT, options);
    const controller = new AbortController();
    const running = db.execute('INSERT', undefined, { signal: controller.signal }).catch((error: unknown) => error);
    controller.abort();
    expectUnknown(await running, named(engine)[0]!.txId, 'Cancellation', 'COMMIT_OUTCOME_UNKNOWN');
    await db.close();
  });

  it('is never one the session’s end failed, nor rows already on their way', async () => {
    for (const answer of [{ kind: 'end' }, { kind: 'terminate' }] as const) {
      const { engine, options } = serving(asked);
      engine.script = () => answer;
      const db = await connect(URL_TEXT, options);
      expect(await db.execute('INSERT').catch((error: unknown) => error)).not.toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
      await db.close();
    }
    for (const [how, streamed] of [
      ['query', true],
      ['execute', false],
    ] as const) {
      const { engine, options } = serving(asked);
      engine.script = () => {
        engine.server.send(Opcode.ResultSchema, resultSchema(2, ID_SCHEMA));
        return { kind: 'close' };
      };
      const db = await connect(URL_TEXT, options);
      const failure = await (how === 'query' ? db.query('INSERT').all() : db.execute('INSERT')).catch((error: unknown) => error);
      expect(failure instanceof MnemicTransactionOutcomeUnknownError).toBe(!streamed);
      await db.close();
    }
  });

  it.each([false, true])('is an error the server marked, cancelled: %s', async (cancelled) => {
    const { engine, options } = serving();
    engine.script = () => ({ kind: 'hold' });
    const db = await connect(URL_TEXT, options);
    const controller = new AbortController();
    const running = db
      .execute('INSERT', undefined, { reportCommitOutcome: true, signal: controller.signal })
      .catch((error: unknown) => error);
    if (cancelled) {
      controller.abort();
    }
    const [errorClass, code] = cancelled
      ? (['Cancellation', 'COMMIT_OUTCOME_UNKNOWN'] as const)
      : (['Transient', 'WAL_FLUSH_FAILED'] as const);
    engine.server.send(Opcode.Error, errorBody(2, 0, 'In doubt.', errorClass, code, TX_ID));
    const unknown = expectUnknown(await running, TX_ID, errorClass, code);
    expect(unknown.cause).toBeUndefined();
    expect(errorType(unknown)).toBe(`${errorClass}/${code}`);
    await db.close();
  });

  it.each<[string, (db: Connection) => Promise<unknown>]>([
    ['a transaction', (db) => db.transaction((transaction) => transaction.execute('INSERT'))],
    ['a batch', (db) => db.batch(['INSERT'])],
  ])('is the COMMIT of %s, answered so always and never answered when asked', async (_, send) => {
    const doubt: Answer = { kind: 'error', errorClass: 'Cancellation', code: 'COMMIT_OUTCOME_UNKNOWN' };
    for (const [ask, answer] of [
      [{}, doubt],
      [asked, doubt],
      [asked, { kind: 'close' }],
      [{}, { kind: 'close' }],
    ] as const) {
      const { engine, options } = serving(ask);
      engine.script = (mql) => (mql === 'COMMIT' ? answer : undefined);
      const db = await connect(URL_TEXT, options);
      const failure = await send(db).catch((error: unknown) => error);
      if (ask === asked || answer === doubt) {
        const unknown = expectUnknown(failure, TX_ID, 'Cancellation', 'COMMIT_OUTCOME_UNKNOWN');
        expect(unknown.cause === undefined).toBe(answer === doubt);
      } else {
        expect(failure).not.toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
      }
      expect(engine.texts.filter((mql) => mql === 'COMMIT')).toHaveLength(1);
      await db.close();
    }
  });

  it('is none of a BEGIN TRANSACTION never answered, whose transaction runs again on a new connection', async () => {
    const engines: FakeEngine[] = [];
    const client = createClient(URL_TEXT, {
      ...asked,
      heartbeatInterval: 0,
      transport: () => {
        const engine = new FakeEngine();
        if (engines.length === 0) {
          engine.script = () => ({ kind: 'close' });
        }
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    await client.transaction((transaction) => transaction.execute('INSERT'), { retry: { initialDelay: 0 } });
    expect(engines.map((engine) => engine.texts)).toEqual([['BEGIN TRANSACTION'], ['BEGIN TRANSACTION', 'INSERT', 'COMMIT']]);
    await client.close();
  });
});
