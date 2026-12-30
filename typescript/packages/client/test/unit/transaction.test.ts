// SPDX-License-Identifier: Apache-2.0
// Transactions (requests.md, pipelining and transactions; transactions.md): statements only behind a successful BEGIN, COMMIT
// only once every statement succeeded, ROLLBACK on any failure, and a retry of the whole work after a conflict or a transient
// failure, never after a COMMIT whose outcome is unknown. Batches follow the batch recipe step by step.
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  connect,
  createClient,
  isRetryableError,
  MnemicBatchError,
  MnemicConnectionError,
  MnemicError,
  MnemicNoServerError,
  MnemicRollbackFailedError,
  mql,
  type Client,
  type Connection,
} from '../../src/index.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { ProtocolConnection } from '../../src/protocol/connection.ts';
import { FakeEngine, TX_ID, type Answer } from '../support/fake-engine.ts';
import { ID_SCHEMA, idRow, resultSchema, row, sessionTerminated } from '../support/server-frames.ts';

afterEach(() => {
  vi.restoreAllMocks();
});

async function open(engine = new FakeEngine()): Promise<{ db: Connection; engine: FakeEngine }> {
  const db = await connect('tcp://sa:secret@fake:5150/kit', { transport: () => Promise.resolve(engine.server), heartbeatInterval: 0 });
  return { db, engine };
}

const FAST = { initialDelay: 1, maxDelay: 2 } as const;

describe('transaction', () => {
  it('runs the work between BEGIN TRANSACTION and COMMIT and returns its value', async () => {
    const { db, engine } = await open();
    const value = await db.transaction(async (tx) => {
      expect(tx.txId).toBe(TX_ID);
      await tx.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
      await tx.execute(mql`UPDATE [Kit].[Ids] SET ([N]: ${2}) WHERE [Id] = ${1}`);
      return 'done';
    });
    expect(value).toBe('done');
    expect(engine.texts).toEqual([
      'BEGIN TRANSACTION',
      'INSERT INTO [Kit].[Ids] ([Id]: 1)',
      'UPDATE [Kit].[Ids] SET ([N]: @p1) WHERE [Id] = @p2',
      'COMMIT',
    ]);
    await db.close();
  });

  it('sends no statement of the work before BEGIN is answered', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text === 'BEGIN TRANSACTION' ? { kind: 'hold' } : undefined);
    const running = db.transaction(async (tx) => tx.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)'));
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(engine.texts).toEqual(['BEGIN TRANSACTION']);
    engine.release(engine.statements[0]!.requestId, { kind: 'ok' });
    await running;
    expect(engine.texts.at(-1)).toBe('COMMIT');
    await db.close();
  });

  it('opens the isolation it is asked for', async () => {
    const { db, engine } = await open();
    await db.transaction(() => Promise.resolve(), { isolation: 'serializable' });
    await db.transaction(() => Promise.resolve(), { isolation: 'snapshot' });
    expect(engine.texts.filter((t) => t.startsWith('BEGIN'))).toEqual([
      'BEGIN TRANSACTION ISOLATION SERIALIZABLE',
      'BEGIN TRANSACTION ISOLATION SNAPSHOT',
    ]);
    await expect(db.transaction(() => Promise.resolve(), { isolation: 'chaos' as never })).rejects.toThrow(RangeError);
    await db.close();
  });

  it('rolls back and rethrows when the work throws', async () => {
    const { db, engine } = await open();
    const failure = new Error('business rule');
    await expect(
      db.transaction(async (tx) => {
        await tx.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
        throw failure;
      }),
    ).rejects.toBe(failure);
    expect(engine.texts).toEqual(['BEGIN TRANSACTION', 'INSERT INTO [Kit].[Ids] ([Id]: 1)', 'ROLLBACK']);
    expect(engine.inTransaction).toBe(false);
    await db.close();
  });

  it('commits nothing when a statement the work did not await failed', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.includes('[Id]: 2') ? { kind: 'error', errorClass: 'User', code: 'UNIQUE_VIOLATION' } : undefined);
    await expect(
      db.transaction((tx) => {
        void tx.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
        void tx.execute('INSERT INTO [Kit].[Ids] ([Id]: 2)').catch(() => undefined);
        return Promise.resolve();
      }),
    ).rejects.toMatchObject({ code: 'UNIQUE_VIOLATION' });
    expect(engine.texts).not.toContain('COMMIT');
    expect(engine.texts.at(-1)).toBe('ROLLBACK');
    await db.close();
  });

  it('waits for every statement the work started before COMMIT, rows nobody read included', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('FROM') ? { kind: 'rows', ids: Array.from({ length: 5000 }, (_, i) => i) } : undefined);
    const rows = await db.transaction((tx) => Promise.resolve(tx.query('FROM [Kit].[Ids]')));
    expect(engine.texts.at(-1)).toBe('COMMIT');
    expect(await rows.all()).toHaveLength(5000);
    await db.close();
  });

  it('runs the work again after a conflict, and succeeds when the conflict passed', async () => {
    const { db, engine } = await open();
    let conflicts = 1;
    engine.script = (text) =>
      text.startsWith('UPDATE') && conflicts-- > 0 ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' } : undefined;
    let runs = 0;
    await db.transaction(
      async (tx) => {
        runs++;
        await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
      },
      { retry: FAST },
    );
    expect(runs).toBe(2);
    expect(engine.texts).toEqual([
      'BEGIN TRANSACTION',
      'UPDATE [Kit].[Ids] SET ([N]: 1)',
      'ROLLBACK',
      'BEGIN TRANSACTION',
      'UPDATE [Kit].[Ids] SET ([N]: 1)',
      'COMMIT',
    ]);
    await db.close();
  });

  it('runs the work again when COMMIT is refused by a conflict', async () => {
    const { db, engine } = await open();
    let conflicts = 1;
    engine.script = (text) =>
      text === 'COMMIT' && conflicts-- > 0 ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_SERIALIZABLE' } : undefined;
    let runs = 0;
    await db.transaction(
      () => {
        runs++;
        return Promise.resolve();
      },
      { isolation: 'serializable', retry: FAST },
    );
    expect(runs).toBe(2);
    await db.close();
  });

  it('stops after the most attempts it is allowed, with the last failure', async () => {
    const { db, engine } = await open();
    engine.script = (text) =>
      text.startsWith('UPDATE') ? { kind: 'error', errorClass: 'Transient', code: 'CATALOG_PUBLICATION_RETRY' } : undefined;
    let runs = 0;
    await expect(
      db.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
        },
        { retry: { ...FAST, maxAttempts: 3 } },
      ),
    ).rejects.toMatchObject({ errorClass: 'Transient' });
    expect(runs).toBe(3);
    await db.close();
  });

  it('does not run the work again when retries are off or the failure is not curable', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' } : undefined);
    let runs = 0;
    const work = async (tx: { execute: (text: string) => Promise<unknown> }): Promise<void> => {
      runs++;
      await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
    };
    await expect(db.transaction(work, { retry: false })).rejects.toMatchObject({ code: 'TX_CONFLICT_FWW' });
    engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'error', errorClass: 'User', code: 'UNIQUE_VIOLATION' } : undefined);
    await expect(db.transaction(work, { retry: FAST })).rejects.toMatchObject({ code: 'UNIQUE_VIOLATION' });
    expect(runs).toBe(2);
    await db.close();
  });

  it('never runs the work again after a COMMIT whose outcome is unknown', async () => {
    const { db, engine } = await open();
    engine.script = (text): Answer | undefined => (text === 'COMMIT' ? { kind: 'close' } : undefined);
    let runs = 0;
    await expect(
      db.transaction(
        () => {
          runs++;
          return Promise.resolve();
        },
        { retry: FAST },
      ),
    ).rejects.toMatchObject({ name: 'MnemicConnectionError', outcome: 'unknown' });
    expect(runs).toBe(1);
    await db.close();
  });

  it('refuses a transaction inside a transaction, and statements after the transaction ended', async () => {
    const { db } = await open();
    let handle: { execute: (text: string) => Promise<unknown> } | null = null;
    await db.transaction(async (tx) => {
      handle = tx;
      await expect(db.transaction(() => Promise.resolve())).rejects.toThrow(TypeError);
    });
    expect(() => handle!.execute('INSERT INTO [Kit].[Ids] ([Id]: 9)')).toThrow(TypeError);
    await db.execute('BEGIN TRANSACTION');
    await expect(db.transaction(() => Promise.resolve())).rejects.toThrow(TypeError);
    await db.close();
  });

  it('rolls back and throws the reason when its signal aborts, without running again', async () => {
    const { db, engine } = await open();
    const controller = new AbortController();
    engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'hold' } : undefined);
    const running = db.transaction(
      async (tx) => {
        await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
      },
      { signal: controller.signal, retry: FAST },
    );
    await new Promise((resolve) => setTimeout(resolve, 5));
    controller.abort(new Error('user left'));
    const update = engine.statements.find((s) => s.mql.startsWith('UPDATE'))!;
    expect(engine.cancelled).toEqual([update.requestId]);
    engine.release(update.requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' });
    await expect(running).rejects.toThrow('user left');
    expect(engine.texts.at(-1)).toBe('ROLLBACK');
    expect(engine.texts.filter((t) => t.startsWith('BEGIN'))).toHaveLength(1);
    await db.close();
  });

  it('classifies retryable failures by their class alone: Transient, Conflict and ResourcePressure', () => {
    expect(isRetryableError(new MnemicError('x', 'Conflict', 'TX_CONFLICT_FWW', 1))).toBe(true);
    expect(isRetryableError(new MnemicError('x', 'Transient', 'DATABASE_DROP_IN_PROGRESS', 0))).toBe(true);
    expect(isRetryableError(new MnemicError('x', 'ResourcePressure', 'REQUEST_QUEUE_FULL', 1))).toBe(true);
    expect(isRetryableError(new MnemicError('x', 'User', 'TX_ABORTED', 1))).toBe(false);
    expect(isRetryableError(new MnemicError('x', 'User', 'UNIQUE_VIOLATION', 1))).toBe(false);
    expect(isRetryableError(new MnemicError('x', 'Cancellation', 'SESSION_TERMINATED', null))).toBe(false);
    expect(isRetryableError(new MnemicConnectionError('x', 'io'))).toBe(false);
  });

  it('calls a call that found no server retryable, but for addresses of more than one group', () => {
    const error = new MnemicNoServerError('NO_WRITABLE_SERVER', 15_000, [], true);
    expect(isRetryableError(error)).toBe(true);
    expect(isRetryableError(new MnemicRollbackFailedError(error, new Error('y')))).toBe(true);
    expect(isRetryableError(new MnemicNoServerError('SERVERS_NOT_ONE_GROUP', 0, [], true))).toBe(false);
  });

  it('does not run again because the work found no server of another client, which waited for one already', async () => {
    const { db, engine } = await open();
    const error = new MnemicNoServerError('NO_WRITABLE_SERVER', 15_000, [], true);
    await expect(db.transaction(() => Promise.reject(error), { retry: FAST })).rejects.toBe(error);
    expect(engine.texts).toEqual(['BEGIN TRANSACTION', 'ROLLBACK']);
    await db.close();
  });

  it('runs again after a ResourcePressure failure, and not after TX_ABORTED alone', async () => {
    const { db, engine } = await open();
    let failures = 0;
    engine.script = (text) => {
      if (text.startsWith('UPDATE') && failures === 0) {
        failures++;
        return { kind: 'error', errorClass: 'ResourcePressure', code: 'REQUEST_QUEUE_FULL' };
      }
      return undefined;
    };
    let runs = 0;
    await db.transaction(
      async (tx) => {
        runs++;
        await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
      },
      { retry: FAST },
    );
    expect(runs).toBe(2);
    engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'error', errorClass: 'User', code: 'TX_ABORTED' } : undefined);
    runs = 0;
    await expect(
      db.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
        },
        { retry: FAST },
      ),
    ).rejects.toMatchObject({ code: 'TX_ABORTED' });
    expect(runs).toBe(1);
    await db.close();
  });
});

describe('a client’s transaction', () => {
  /** A client whose first connection's server ends the stream when it reads a statement `ends` names. */
  function failingClient(ends: (text: string) => boolean): { client: Client; engines: FakeEngine[] } {
    const engines: FakeEngine[] = [];
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      transport: () => {
        const engine = new FakeEngine();
        if (engines.length === 0) {
          engine.script = (text) => (ends(text) ? { kind: 'close' } : undefined);
        }
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    return { client, engines };
  }

  it('runs again on a new connection when the connection ended before COMMIT was written', async () => {
    const { client, engines } = failingClient((text) => text.startsWith('UPDATE'));
    let runs = 0;
    await client.transaction(
      async (tx) => {
        runs++;
        await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
      },
      { retry: FAST },
    );
    expect(runs).toBe(2);
    expect(engines).toHaveLength(2);
    expect(engines[0]!.texts).not.toContain('COMMIT');
    expect(engines[1]!.texts.at(-1)).toBe('COMMIT');
    expect(client.stats).toMatchObject({ leased: 0, idle: 1 });
    await client.close();
  });

  it('never runs again when the connection ended after COMMIT was written, whose outcome is unknown', async () => {
    const { client, engines } = failingClient((text) => text === 'COMMIT');
    let runs = 0;
    const failure = client.transaction(
      async (tx) => {
        runs++;
        await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
      },
      { retry: FAST },
    );
    await expect(failure).rejects.toBeInstanceOf(MnemicConnectionError);
    await expect(failure).rejects.toMatchObject({ outcome: 'unknown' });
    expect(runs).toBe(1);
    expect(engines).toHaveLength(1);
    expect(engines[0]!.texts.at(-1)).toBe('COMMIT');
    expect(client.stats).toMatchObject({ leased: 0 });
    await client.close();
  });
});

describe('the failure that decides', () => {
  it('is nothing for a statement the client refused before sending, which the function caught: the transaction commits', async () => {
    const { db, engine } = await open();
    await db.transaction(async (tx) => {
      await tx.execute('UPDATE [Kit].[Ids] SET ([N]: @n)', { n: undefined as never }).catch(() => undefined);
      await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
    });
    expect(engine.texts.at(-1)).toBe('COMMIT');
    await db.close();
  });

  it('is the function’s own when it throws a refusal, which no retry cures', async () => {
    const { db, engine } = await open();
    let runs = 0;
    await expect(
      db.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: @n)', { n: undefined as never });
        },
        { retry: FAST },
      ),
    ).rejects.toBeInstanceOf(TypeError);
    expect(runs).toBe(1);
    expect(engine.texts.at(-1)).toBe('ROLLBACK');
    await db.close();
  });

  it('is the first one the server answered, even when the function caught it and threw something else', async () => {
    const { db, engine } = await open();
    let failures = 0;
    engine.script = (text) =>
      text.startsWith('UPDATE') && failures++ === 0 ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' } : undefined;
    let runs = 0;
    await db.transaction(
      async (tx) => {
        runs++;
        const failed = await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)').then(
          () => false,
          () => true,
        );
        if (failed) {
          throw new Error('the application gives up');
        }
      },
      { retry: FAST },
    );
    expect(runs).toBe(2);
    await db.close();
  });

  it.each([
    ['a class no retry cures', { errorClass: 'User', code: 'TX_ABORTED' }, 1],
    ['a retryable class, once the attempts ran out', { errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' }, 3],
  ] as const)(
    'reports the error the function threw after it caught a statement’s failure of %s, which only decided the retry',
    async (_, error, attempts) => {
      const { db, engine } = await open();
      engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'error', ...error } : undefined);
      class OwnError extends Error {}
      let runs = 0;
      let caught: unknown;
      const failure = await db
        .transaction(
          async (tx) => {
            runs++;
            caught = await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)').catch((statement: unknown) => statement);
            throw new OwnError('the application gives up');
          },
          { retry: { ...FAST, maxAttempts: 3 } },
        )
        .catch((thrown: unknown) => thrown);
      expect(runs).toBe(attempts);
      expect(caught).toMatchObject({ code: error.code });
      expect(failure).toBeInstanceOf(OwnError);
      expect(engine.texts.at(-1)).toBe('ROLLBACK');
      await db.close();
    },
  );

  it('runs a client’s transaction again on a new connection when the function wrapped the failure of a connection that ended', async () => {
    const engines: FakeEngine[] = [];
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      transport: () => {
        const engine = new FakeEngine();
        if (engines.length === 0) {
          engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'close' } : undefined);
        }
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    let runs = 0;
    await client.transaction(
      async (tx) => {
        runs++;
        await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)').catch((statement: unknown) => {
          throw new Error('the update failed', { cause: statement });
        });
      },
      { retry: FAST },
    );
    expect(runs).toBe(2);
    expect(engines[1]!.texts.at(-1)).toBe('COMMIT');
    await client.close();
  });

  it.each([
    ['a connection failure', () => new MnemicConnectionError('Connecting to 127.0.0.1:1 failed.', 'connect-failed')],
    ['a SessionTerminated error', () => new MnemicError('The session was terminated.', 'Cancellation', 'SESSION_TERMINATED', null)],
  ] as const)(
    'is the function’s own when it throws %s of another connection, which a client’s transaction does not run again for',
    async (_, make) => {
      const engines: FakeEngine[] = [];
      const client = createClient('tcp://sa:secret@fake:5150/kit', {
        heartbeatInterval: 0,
        transport: () => {
          const engine = new FakeEngine();
          engines.push(engine);
          return Promise.resolve(engine.server);
        },
      });
      const elsewhere = make();
      let runs = 0;
      const failure = await client
        .transaction(
          async (tx) => {
            runs++;
            await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
            throw elsewhere;
          },
          { retry: FAST },
        )
        .catch((error: unknown) => error);
      expect(failure).toBe(elsewhere);
      expect(runs).toBe(1);
      expect(engines).toHaveLength(1);
      expect(engines[0]!.texts).toEqual(['BEGIN TRANSACTION', 'UPDATE [Kit].[Ids] SET ([N]: 1)', 'ROLLBACK']);
      await client.close();
    },
  );
});

describe('the end of a retry', () => {
  it('runs a client’s transaction again on a new connection when SessionTerminated failed its COMMIT, which never started', async () => {
    const engines: FakeEngine[] = [];
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      transport: () => {
        const engine = new FakeEngine();
        if (engines.length === 0) {
          engine.script = (text) => (text === 'COMMIT' ? { kind: 'terminate' } : undefined);
        }
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    let runs = 0;
    await client.transaction(
      async (tx) => {
        runs++;
        await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
      },
      { retry: FAST },
    );
    expect(runs).toBe(2);
    expect(engines[1]!.texts.at(-1)).toBe('COMMIT');
    await client.close();
  });

  // A connection that used every request identifier has not ended (conventions.md#telemetry): a BEGIN or a COMMIT it refuses
  // for that limit is neither the connection's end nor an error of a retryable class, so nothing runs again.
  it.each([
    ['BEGIN TRANSACTION', 0],
    ['COMMIT', 1],
  ] as const)('stops when the connection refuses its %s for having used every request identifier', async (refused, expectedRuns) => {
    // The core's own execute, called below with each connection's core as `this`.
    // eslint-disable-next-line @typescript-eslint/unbound-method
    const execute = ProtocolConnection.prototype.execute;
    let refusals = 0;
    vi.spyOn(ProtocolConnection.prototype, 'execute').mockImplementation(function (this: ProtocolConnection, fields) {
      if (fields.mql === refused && refusals++ === 0) {
        throw new MnemicConnectionError('The connection has used every request identifier; open a new one.', 'request-ids-exhausted', {
          outcome: 'not-sent',
        });
      }
      return execute.call(this, fields);
    });
    const engines: FakeEngine[] = [];
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      transport: () => {
        const engine = new FakeEngine();
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    let runs = 0;
    await expect(
      client.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
        },
        { retry: FAST },
      ),
    ).rejects.toMatchObject({ reason: 'request-ids-exhausted' });
    expect(runs).toBe(expectedRuns);
    expect(engines.flatMap((engine) => engine.texts).filter((text) => text.startsWith('BEGIN'))).toHaveLength(expectedRuns);
    await client.close();
  });

  const own = new Error('business rule');
  it.each([
    [
      'a statement’s error of a retryable class',
      'UPDATE [Kit].[Ids] SET ([N]: 1)',
      { code: 'TX_CONFLICT_FWW' },
      'Conflict',
      'TX_CONFLICT_FWW',
      true,
    ],
    ['a statement’s error of another class', 'UPDATE [Kit].[Ids] SET ([N]: 2)', { code: 'UNKNOWN_FIELD' }, 'User', 'UNKNOWN_FIELD', false],
    ['the work’s own failure, which holds no class', null, own, null, null, false],
  ] as const)(
    'stops when the ROLLBACK after %s fails, with an error that answers with the attempt’s class, code and retryability',
    async (_, statement, attemptFailure, errorClass, code, retryable) => {
      const { db, engine } = await open();
      engine.script = (text) =>
        text === 'UPDATE [Kit].[Ids] SET ([N]: 1)'
          ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' }
          : text === 'UPDATE [Kit].[Ids] SET ([N]: 2)'
            ? { kind: 'error', errorClass: 'User', code: 'UNKNOWN_FIELD' }
            : text === 'ROLLBACK'
              ? { kind: 'error', errorClass: 'Internal', code: 'INTERNAL_ERROR' }
              : undefined;
      let runs = 0;
      const failure = await db
        .transaction(
          async (tx) => {
            runs++;
            await tx.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
            if (statement === null) {
              throw own;
            }
            await tx.execute(statement);
          },
          { retry: FAST },
        )
        .catch((error: unknown) => error);
      expect(runs).toBe(1);
      expect(failure).toBeInstanceOf(MnemicRollbackFailedError);
      expect(failure).toBeInstanceOf(AggregateError);
      const failed = failure as MnemicRollbackFailedError;
      expect(failed.errorClass).toBe(errorClass);
      expect(failed.code).toBe(code);
      expect(isRetryableError(failed)).toBe(retryable);
      expect(failed.failure).toMatchObject(attemptFailure);
      expect(failed.rollback).toMatchObject({ errorClass: 'Internal', code: 'INTERNAL_ERROR' });
      expect(failed.errors).toEqual([failed.failure, failed.rollback]);
      expect(failed.cause).toBe(failed.failure);
      expect(engine.server.closed).toBe(true);
      await db.close();
    },
  );

  it('stops when the BEGIN of an attempt fails with ROLLBACK_CLEANUP_FAILED, whatever its class', async () => {
    const { db, engine } = await open();
    engine.script = (text) =>
      text.startsWith('BEGIN') ? { kind: 'error', errorClass: 'Transient', code: 'ROLLBACK_CLEANUP_FAILED' } : undefined;
    let runs = 0;
    await expect(
      db.transaction(
        async () => {
          runs++;
          await Promise.resolve();
        },
        { retry: FAST },
      ),
    ).rejects.toMatchObject({ code: 'ROLLBACK_CLEANUP_FAILED' });
    expect(runs).toBe(0);
    expect(engine.texts.filter((text) => text.startsWith('BEGIN'))).toHaveLength(1);
    await db.close();
  });

  it('stops when any statement of the attempt fails with ROLLBACK_CLEANUP_FAILED, whatever its class', async () => {
    const { db, engine } = await open();
    engine.script = (text) =>
      text.startsWith('UPDATE') ? { kind: 'error', errorClass: 'Transient', code: 'ROLLBACK_CLEANUP_FAILED' } : undefined;
    let runs = 0;
    await expect(
      db.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
        },
        { retry: FAST },
      ),
    ).rejects.toMatchObject({ code: 'ROLLBACK_CLEANUP_FAILED' });
    expect(runs).toBe(1);
    await db.close();
  });
});

describe('where an attempt runs again', () => {
  /** A client whose every connection is a FakeEngine the test can reach, the first one scripted, or `every` one. */
  function scriptedClient(script: FakeEngine['script'], every = false): { client: Client; engines: FakeEngine[] } {
    const engines: FakeEngine[] = [];
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      transport: () => {
        const engine = new FakeEngine();
        if (every || engines.length === 0) {
          engine.script = script;
        }
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    return { client, engines };
  }

  const pause = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

  it('is the same connection of a client’s pool after an error of a retryable class, which it keeps leased between attempts', async () => {
    let conflicts = 1;
    const { client, engines } = scriptedClient((text) =>
      text.startsWith('UPDATE') && conflicts-- > 0 ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' } : undefined,
    );
    let runs = 0;
    await client.transaction(
      async (tx) => {
        runs++;
        await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
      },
      { retry: FAST },
    );
    expect(runs).toBe(2);
    expect(engines).toHaveLength(1);
    expect(engines[0]!.texts).toEqual([
      'BEGIN TRANSACTION',
      'UPDATE [Kit].[Ids] SET ([N]: 1)',
      'ROLLBACK',
      'BEGIN TRANSACTION',
      'UPDATE [Kit].[Ids] SET ([N]: 1)',
      'COMMIT',
    ]);
    // The one reset is the lease's return after the transaction; none came between the attempts.
    expect(engines[0]!.resets).toBe(1);
    await client.close();
  });

  it('is another connection of a client’s pool after an error of a retryable class when the connection ended after it', async () => {
    const { client, engines } = scriptedClient((text) =>
      text.startsWith('UPDATE') ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' } : undefined,
    );
    let runs = 0;
    await client.transaction(
      async (tx) => {
        runs++;
        await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)').catch(() => undefined);
        if (runs === 1) {
          // The session ends before the attempt's ROLLBACK is written, so none is: the end rolled the transaction back.
          engines[0]!.server.end();
          await pause(10);
        }
      },
      { retry: FAST },
    );
    expect(runs).toBe(2);
    expect(engines).toHaveLength(2);
    expect(engines[0]!.texts).toEqual(['BEGIN TRANSACTION', 'UPDATE [Kit].[Ids] SET ([N]: 1)']);
    expect(engines[1]!.texts.at(-1)).toBe('COMMIT');
    await client.close();
  });

  it('is none for a connection’s own transaction when the connection ended after an error of a retryable class: it reports that error', async () => {
    const engine = new FakeEngine();
    engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' } : undefined);
    const { db } = await open(engine);
    let runs = 0;
    await expect(
      db.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)').catch(() => undefined);
          engine.server.end();
          await pause(10);
        },
        { retry: FAST },
      ),
    ).rejects.toMatchObject({ code: 'TX_CONFLICT_FWW' });
    expect(runs).toBe(1);
    expect(engine.texts).toEqual(['BEGIN TRANSACTION', 'UPDATE [Kit].[Ids] SET ([N]: 1)']);
    await db.close();
  });

  it.each([
    ['cut short by the end of its connection', { kind: 'close' }],
    ['failed by a SessionTerminated notice', { kind: 'terminate' }],
    ['failed by a SessionEnded notice', { kind: 'end' }],
  ] as const)('is another connection after a ROLLBACK %s, which is no failed one', async (_, answer) => {
    for (const conflicts of [1, 5]) {
      const { client, engines } = scriptedClient(
        (text) =>
          text.startsWith('UPDATE') && runs <= conflicts
            ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' }
            : text === 'ROLLBACK'
              ? answer
              : undefined,
        true,
      );
      let runs = 0;
      const outcome = await client
        .transaction(
          async (tx) => {
            runs++;
            await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
            return 'done';
          },
          { retry: FAST },
        )
        .catch((error: unknown) => error);
      if (conflicts === 1) {
        expect(outcome).toBe('done');
      } else {
        // The last attempt's own failure, and nothing of its ROLLBACK.
        expect(outcome).toBeInstanceOf(MnemicError);
        expect(outcome).toMatchObject({ code: 'TX_CONFLICT_FWW' });
      }
      expect(runs).toBe(Math.min(conflicts + 1, 5));
      expect(engines).toHaveLength(runs);
      await client.close();
    }
  });

  it('is none on one connection alone after its ROLLBACK was lost with it, whose failure is the attempt’s', async () => {
    const { db, engine } = await open();
    engine.script = (text) =>
      text.startsWith('UPDATE')
        ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' }
        : text === 'ROLLBACK'
          ? { kind: 'close' }
          : undefined;
    const failure = await db
      .transaction((tx) => tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)'), { retry: FAST })
      .catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(MnemicError);
    expect(failure).toMatchObject({ code: 'TX_CONFLICT_FWW' });
    expect(engine.texts.filter((text) => text.startsWith('UPDATE'))).toHaveLength(1);
    await db.close();
  });

  it('is none once a written ROLLBACK was answered with an error, whatever failure decided', async () => {
    const { client, engines } = scriptedClient((text) =>
      text.startsWith('UPDATE')
        ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' }
        : text === 'ROLLBACK'
          ? { kind: 'error', errorClass: 'Internal', code: 'INTERNAL_ERROR' }
          : undefined,
    );
    let runs = 0;
    const failure = await client
      .transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
        },
        { retry: FAST },
      )
      .catch((error: unknown) => error);
    expect(runs).toBe(1);
    expect(engines).toHaveLength(1);
    expect(failure).toBeInstanceOf(MnemicRollbackFailedError);
    expect(failure).toMatchObject({ errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' });
    expect(isRetryableError(failure)).toBe(true);
    expect((failure as MnemicRollbackFailedError).errors[0]).toMatchObject({ code: 'TX_CONFLICT_FWW' });
    expect((failure as MnemicRollbackFailedError).cause).toBe((failure as MnemicRollbackFailedError).errors[0]);
    expect(engines[0]!.server.closed).toBe(true);
    await client.close();
  });
});

describe('a statement of the function', () => {
  it('cancelled by its own signal after it was written fails the attempt even when the function caught it: it rolls back', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'hold' } : undefined);
    let runs = 0;
    const stop = new Error('the statement took too long');
    const failure = await db
      .transaction(
        async (tx) => {
          runs++;
          const controller = new AbortController();
          const update = tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)', undefined, { signal: controller.signal }).catch(() => 'caught');
          await new Promise((resolve) => setTimeout(resolve, 5));
          controller.abort(stop);
          const written = engine.statements.find((s) => s.mql.startsWith('UPDATE'))!;
          engine.release(written.requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' });
          expect(await update).toBe('caught');
          return 'done';
        },
        { retry: FAST },
      )
      .catch((error: unknown) => error);
    expect(failure).toBe(stop);
    expect(runs).toBe(1);
    expect(engine.texts).not.toContain('COMMIT');
    expect(engine.texts.at(-1)).toBe('ROLLBACK');
    await db.close();
  });

  it('withdrawn by its own signal before it was sent aborts nothing when the function caught it: the transaction commits', async () => {
    const { db, engine } = await open();
    const value = await db.transaction(async (tx) => {
      const controller = new AbortController();
      controller.abort(new Error('never mind'));
      await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)', undefined, { signal: controller.signal }).catch(() => undefined);
      await tx
        .query('FROM [Kit].[Ids] WHERE [Id] = @id', { id: 2n ** 70n })
        .all()
        .catch(() => undefined);
      return 'done';
    });
    expect(value).toBe('done');
    expect(engine.texts).toEqual(['BEGIN TRANSACTION', 'COMMIT']);
    await db.close();
  });

  it('withdrawn unwritten by leaving its result early is the function’s own failure when it throws it: a client’s transaction runs once', async () => {
    const engines: FakeEngine[] = [];
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      transport: () => {
        const engine = new FakeEngine();
        engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'hold' } : undefined);
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    let runs = 0;
    const failure = await client
      .transaction(
        async (tx) => {
          runs++;
          // The pending window holds 64 requests, so the query waits behind them, unwritten, when it is left.
          const held = Array.from({ length: 64 }, (_, i) => tx.execute(`UPDATE [Kit].[Ids] SET ([N]: ${i})`));
          const query = tx.query('FROM [Kit].[Ids]');
          await query[Symbol.asyncIterator]().return?.();
          const engine = engines.at(-1)!;
          for (const requestId of [...engine.held.keys()]) {
            engine.release(requestId, { kind: 'ok' });
          }
          await Promise.all(held);
          await query.summary();
        },
        { retry: FAST },
      )
      .catch((error: unknown) => error);
    expect(runs).toBe(1);
    expect(failure).toMatchObject({ name: 'AbortError' });
    expect(failure).not.toBeInstanceOf(MnemicError);
    expect(engines).toHaveLength(1);
    expect(engines[0]!.texts).not.toContain('FROM [Kit].[Ids]');
    expect(engines[0]!.texts.at(-1)).toBe('ROLLBACK');
    await client.close();
  });
});

describe('a connection’s transaction', () => {
  it('reports a connection that ended before COMMIT, since it has no other connection to run again on', async () => {
    const engine = new FakeEngine();
    engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'close' } : undefined);
    const { db } = await open(engine);
    let runs = 0;
    await expect(
      db.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
        },
        { retry: FAST },
      ),
    ).rejects.toBeInstanceOf(MnemicConnectionError);
    expect(runs).toBe(1);
    await db.close();
  });
});

describe('the end of the session', () => {
  /** A client whose every connection is a FakeEngine the test can reach, the first one scripted. */
  function scriptedClient(script: FakeEngine['script']): { client: Client; engines: FakeEngine[] } {
    const engines: FakeEngine[] = [];
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      transport: () => {
        const engine = new FakeEngine();
        if (engines.length === 0) {
          engine.script = script;
        }
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    return { client, engines };
  }

  /** Ends the engine's session as `how` says: the end of the stream, or a SessionTerminated notice before it. */
  function endSession(engine: FakeEngine, how: 'close' | 'terminate'): void {
    if (how === 'terminate') {
      engine.server.send(Opcode.SessionTerminated, sessionTerminated('The session was terminated: the server is stopping.'));
    }
    engine.server.end();
  }

  const pause = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

  const ENDS = [
    ['the end of the connection', 'close'],
    ['a SessionTerminated notice', 'terminate'],
  ] as const;

  it.each(ENDS)(
    'runs a client’s transaction again on a new connection when %s failed a statement it sent, which the function caught',
    async (_, how) => {
      const { client, engines } = scriptedClient((text) => (text.startsWith('UPDATE') ? { kind: how } : undefined));
      let runs = 0;
      await client.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)').catch(() => undefined);
        },
        { retry: FAST },
      );
      expect(runs).toBe(2);
      expect(engines).toHaveLength(2);
      expect(engines[0]!.texts).toEqual(['BEGIN TRANSACTION', 'UPDATE [Kit].[Ids] SET ([N]: 1)']);
      expect(engines[1]!.texts.at(-1)).toBe('COMMIT');
      await client.close();
    },
  );

  it.each(ENDS)('runs a client’s transaction again on a new connection when %s cut a statement’s rows short', async (_, how) => {
    const { client, engines } = scriptedClient((text) => (text.startsWith('FROM') ? { kind: 'hold' } : undefined));
    let runs = 0;
    await client.transaction(
      async (tx) => {
        runs++;
        const rows = tx.query('FROM [Kit].[Ids]');
        if (runs === 1) {
          await pause(5);
          const engine = engines[0]!;
          const [requestId = 0] = [...engine.held.keys()];
          engine.server.send(Opcode.ResultSchema, resultSchema(requestId, ID_SCHEMA));
          engine.server.send(Opcode.Row, row(requestId, idRow(1)));
          endSession(engine, how);
        }
        await rows.all();
      },
      { retry: FAST },
    );
    expect(runs).toBe(2);
    expect(engines).toHaveLength(2);
    expect(engines[0]!.texts).toEqual(['BEGIN TRANSACTION', 'FROM [Kit].[Ids]']);
    expect(engines[1]!.texts.at(-1)).toBe('COMMIT');
    await client.close();
  });

  it.each(ENDS)(
    'runs a client’s transaction again on a new connection when the function throws the refusal of a statement it sent after %s',
    async (_, how) => {
      const { client, engines } = scriptedClient(() => undefined);
      let runs = 0;
      await client.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
          if (runs === 1) {
            endSession(engines[0]!, how);
            await pause(5);
          }
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 2)');
        },
        { retry: FAST },
      );
      expect(runs).toBe(2);
      expect(engines).toHaveLength(2);
      expect(engines[0]!.texts).toEqual(['BEGIN TRANSACTION', 'UPDATE [Kit].[Ids] SET ([N]: 1)']);
      expect(engines[1]!.texts.at(-1)).toBe('COMMIT');
      await client.close();
    },
  );

  it.each(ENDS)(
    'counts as nothing the refusal of a statement sent after %s that the function caught: its COMMIT, never written, runs it again',
    async (_, how) => {
      const { client, engines } = scriptedClient(() => undefined);
      let runs = 0;
      let caught: unknown = null;
      await client.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
          if (runs === 1) {
            endSession(engines[0]!, how);
            await pause(5);
            caught = await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 2)').catch((error: unknown) => error);
          }
        },
        { retry: FAST },
      );
      expect(caught).toBeInstanceOf(Error);
      expect(runs).toBe(2);
      expect(engines[0]!.texts).toEqual(['BEGIN TRANSACTION', 'UPDATE [Kit].[Ids] SET ([N]: 1)']);
      expect(engines[1]!.texts.at(-1)).toBe('COMMIT');
      await client.close();
    },
  );

  it.each(ENDS)(
    'stops a client’s transaction when the function throws a statement it refused for what it holds, %s following it',
    async (_, how) => {
      const { client, engines } = scriptedClient(() => undefined);
      let runs = 0;
      const failure = await client
        .transaction(
          async (tx) => {
            runs++;
            await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
            const refused: unknown = await tx
              .execute('UPDATE [Kit].[Ids] SET ([N]: @n)', { n: undefined as never })
              .catch((e: unknown) => e);
            endSession(engines[0]!, how);
            await pause(5);
            throw refused;
          },
          { retry: FAST },
        )
        .catch((error: unknown) => error);
      expect(failure).toBeInstanceOf(TypeError);
      expect(runs).toBe(1);
      expect(engines).toHaveLength(1);
      await client.close();
    },
  );

  it('reports a SessionTerminated notice that failed a statement of a connection’s own transaction, which has no other connection', async () => {
    const engine = new FakeEngine();
    engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'terminate' } : undefined);
    const { db } = await open(engine);
    let runs = 0;
    await expect(
      db.transaction(
        async (tx) => {
          runs++;
          await tx.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
        },
        { retry: FAST },
      ),
    ).rejects.toMatchObject({ errorClass: 'Cancellation', code: 'SESSION_TERMINATED', sessionState: null });
    expect(runs).toBe(1);
    expect(engine.texts).toEqual(['BEGIN TRANSACTION', 'UPDATE [Kit].[Ids] SET ([N]: 1)']);
    await db.close();
  });
});

describe('batch', () => {
  it('sends BEGIN, waits for it, pipelines every statement and commits once all succeeded', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text === 'BEGIN TRANSACTION' ? { kind: 'hold' } : text.startsWith('INSERT') ? { kind: 'hold' } : undefined);
    const running = db.batch([
      'INSERT INTO [Kit].[Ids] ([Id]: 1)',
      mql`INSERT INTO [Kit].[Ids] ([Id]: ${2})`,
      ['INSERT INTO [Kit].[Ids] ([Id]: @id)', { id: 3 }],
    ]);
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(engine.texts).toEqual(['BEGIN TRANSACTION']);
    engine.release(engine.statements[0]!.requestId, { kind: 'ok' });
    await new Promise((resolve) => setTimeout(resolve, 5));
    // Every statement is written before the first is answered.
    expect(engine.statements).toHaveLength(4);
    for (const statement of engine.statements.slice(1)) {
      engine.release(statement.requestId, { kind: 'ok', affected: 1n });
    }
    const results = await running;
    expect(results.map((r) => r.affectedCount)).toEqual([1n, 1n, 1n]);
    expect(engine.texts.at(-1)).toBe('COMMIT');
    await db.close();
  });

  it('cancels the statements still unanswered at the first failure, rolls back and names the failing position', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('INSERT') ? { kind: 'hold' } : undefined);
    const running = db.batch([
      'INSERT INTO [Kit].[Ids] ([Id]: 1)',
      'INSERT INTO [Kit].[Ids] ([Id]: 2)',
      'INSERT INTO [Kit].[Ids] ([Id]: 3)',
      'INSERT INTO [Kit].[Ids] ([Id]: 4)',
    ]);
    await new Promise((resolve) => setTimeout(resolve, 5));
    const [, first, second, third, fourth] = engine.statements;
    engine.release(first!.requestId, { kind: 'ok', affected: 1n });
    engine.release(second!.requestId, { kind: 'error', errorClass: 'User', code: 'UNIQUE_VIOLATION' });
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(engine.cancelled).toEqual([third!.requestId, fourth!.requestId]);
    expect(engine.server.framesOf(Opcode.CancelRequest)).toHaveLength(2);
    engine.release(third!.requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' });
    engine.release(fourth!.requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' });
    const failure = await running.then(
      () => null,
      (error: unknown) => error,
    );
    expect(failure).toBeInstanceOf(MnemicBatchError);
    expect(failure).toMatchObject({ index: 1, results: [{ affectedCount: 1n }], cause: { code: 'UNIQUE_VIOLATION' } });
    expect(engine.texts).not.toContain('COMMIT');
    expect(engine.texts.at(-1)).toBe('ROLLBACK');
    await db.close();
  });

  it('names a refused BEGIN as position -1 and a refused COMMIT as the statement count', async () => {
    const { db, engine } = await open();
    engine.script = (text) =>
      text === 'BEGIN TRANSACTION' ? { kind: 'error', errorClass: 'User', code: 'INSUFFICIENT_PRIVILEGE' } : undefined;
    await expect(db.batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)'])).rejects.toMatchObject({ index: -1 });
    expect(engine.texts).toEqual(['BEGIN TRANSACTION']);
    engine.script = (text) => (text === 'COMMIT' ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_SERIALIZABLE' } : undefined);
    await expect(db.batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)', 'INSERT INTO [Kit].[Ids] ([Id]: 2)'])).rejects.toMatchObject({ index: 2 });
    await db.close();
  });

  it('runs more statements than the pending window holds', async () => {
    const { db, engine } = await open();
    const statements = Array.from({ length: 150 }, (_, i) => `INSERT INTO [Kit].[Ids] ([Id]: ${i})`);
    const results = await db.batch(statements);
    expect(results).toHaveLength(150);
    expect(engine.texts.at(-1)).toBe('COMMIT');
    await db.close();
  });

  it('commits nothing and throws the reason when its signal aborts', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('INSERT') ? { kind: 'hold' } : undefined);
    const controller = new AbortController();
    const running = db.batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)', 'INSERT INTO [Kit].[Ids] ([Id]: 2)'], { signal: controller.signal });
    await new Promise((resolve) => setTimeout(resolve, 5));
    controller.abort(new Error('stop the batch'));
    for (const statement of engine.statements.slice(1)) {
      engine.release(statement.requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' });
    }
    await expect(running).rejects.toThrow('stop the batch');
    expect(engine.texts).not.toContain('COMMIT');
    expect(engine.texts.at(-1)).toBe('ROLLBACK');
    await db.close();
  });

  it('sends nothing behind a BEGIN that succeeds although its signal aborted meanwhile', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text === 'BEGIN TRANSACTION' ? { kind: 'hold' } : undefined);
    const controller = new AbortController();
    const running = db.batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)'], { signal: controller.signal });
    await new Promise((resolve) => setTimeout(resolve, 5));
    controller.abort(new Error('stop the batch'));
    engine.release(engine.statements[0]!.requestId, { kind: 'ok' });
    await expect(running).rejects.toThrow('stop the batch');
    expect(engine.texts).toEqual(['BEGIN TRANSACTION', 'ROLLBACK']);
    await db.close();
  });

  it('cancels the statement that runs when its signal aborts, however many answers it waited for before', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text === 'DELETE 3' || text === 'INSERT 4' ? { kind: 'hold' } : undefined);
    engine.onCancel = (requestId) => {
      engine.release(requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' });
    };
    const controller = new AbortController();
    const reason = new Error('stop the batch');
    const running = db.batch(['INSERT 1', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT 2', 'DELETE 3', 'INSERT 4'], {
      signal: controller.signal,
    });
    await new Promise((resolve) => setTimeout(resolve, 5));
    controller.abort(reason);
    const failure = await running.catch((error: unknown) => error);
    // Its COMMIT saved row 1, so the abort does not stand alone.
    expect(failure).toBeInstanceOf(MnemicBatchError);
    expect(failure).toMatchObject({ index: 4 });
    expect((failure as MnemicBatchError).cause).toBe(reason);
    expect((failure as MnemicBatchError).results).toHaveLength(4);
    expect(isRetryableError(failure)).toBe(false);
    expect(engine.texts.at(-1)).toBe('ROLLBACK');
    await db.close();
  });

  /** Runs a batch with a short grace and aborts it at its last statement, which then gets `answer` or none: what it rejects with. */
  async function givenUpAtLast(statements: string[], reason: Error, joined = false, answer?: Answer): Promise<unknown> {
    const engine = new FakeEngine();
    engine.script = (text, at) => {
      engine.extraState = joined && !text.startsWith('BEGIN') && text !== 'ROLLBACK' ? 0x02 : 0;
      return at === statements.length ? { kind: 'hold' } : undefined;
    };
    engine.onCancel = (requestId) => {
      if (answer !== undefined) {
        engine.release(requestId, answer);
      }
    };
    const transport = () => Promise.resolve(engine.server);
    const db = await connect('tcp://sa:secret@fake:5150/kit', { transport, heartbeatInterval: 0, cancellationGrace: 5 });
    const controller = new AbortController();
    const running = db.batch(statements, { signal: controller.signal }).catch((error: unknown) => error);
    await vi.waitFor(() => {
      expect(engine.texts).toHaveLength(statements.length + 1);
    });
    controller.abort(reason);
    const failure = await running;
    expect(engine.cancelled).toHaveLength(1);
    await db.close();
    return failure;
  }

  it.each([
    { what: 'behind a ROLLBACK, with nothing saved before', statements: ['INSERT 1', 'ROLLBACK', 'LAST 2'], joined: false },
    { what: 'behind a COMMIT', statements: ['INSERT 1', 'COMMIT', 'LAST 2'], joined: false },
    { what: 'in a transaction of another session', statements: ['ROLLBACK', "JOIN TRANSACTION 'x'", 'LAST 2'], joined: true },
  ])('says that a cancelled statement without an answer may be saved $what', async ({ statements, joined }) => {
    const failure = await givenUpAtLast(statements, new Error('stop the batch'), joined);
    // The end of the connection takes back nothing of a statement outside the session's own transaction.
    expect(failure).toBeInstanceOf(MnemicBatchError);
    expect(failure).toMatchObject({
      index: 2,
      cause: { name: 'MnemicConnectionError', reason: 'cancellation-timeout', outcome: 'unknown' },
    });
    expect((failure as MnemicBatchError).results).toHaveLength(2);
    expect(isRetryableError(failure)).toBe(false);
  });

  it('throws the reason alone when a cancelled statement of its own transaction got no answer, since the end of the session takes it back', async () => {
    const reason = new Error('stop the batch');
    expect(await givenUpAtLast(['INSERT 1', 'LAST 2'], reason)).toBe(reason);
    expect(await givenUpAtLast(['INSERT 1', 'ROLLBACK', 'BEGIN TRANSACTION', 'LAST 2'], reason)).toBe(reason);
    const saved = await givenUpAtLast(['INSERT 1', 'COMMIT', 'BEGIN TRANSACTION', 'LAST 2'], reason);
    expect(saved).toBeInstanceOf(MnemicBatchError);
    expect(saved).toMatchObject({ index: 3 });
    expect((saved as MnemicBatchError).cause).toBe(reason);
  });

  it.each([
    { what: 'ROLLBACK', statements: ['INSERT 1', 'ROLLBACK'] },
    { what: 'BEGIN', statements: ['INSERT 1', 'ROLLBACK', 'BEGIN TRANSACTION'] },
    { what: 'JOIN', statements: ['INSERT 1', 'ROLLBACK', "JOIN TRANSACTION 'x'"] },
  ])('throws the reason alone when a cancelled $what got no answer, since it saves nothing', async ({ statements }) => {
    const reason = new Error('stop the batch');
    expect(await givenUpAtLast(statements, reason)).toBe(reason);
  });

  it.each<{ what: string; statements: string[]; answer: Answer }>([
    { what: 'the cancelled one', statements: ['INSERT 1'], answer: { kind: 'ok' } },
    {
      what: 'one before the cancelled one',
      statements: ['INSERT 1', 'INSERT 2'],
      answer: { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' },
    },
  ])('tells the answers when a statement succeeded in a transaction of another session, $what', async ({ statements, answer }) => {
    const reason = new Error('stop the batch');
    const failure = await givenUpAtLast(['ROLLBACK', "JOIN TRANSACTION 'x'", ...statements], reason, true, answer);
    // The other session may commit it.
    expect(failure).toBeInstanceOf(MnemicBatchError);
    expect(failure).toMatchObject({ index: 3 });
    expect((failure as MnemicBatchError).cause).toBe(reason);
    expect((failure as MnemicBatchError).results).toHaveLength(3);
    // In its own transaction the ROLLBACK takes it back.
    expect(await givenUpAtLast(statements, reason, false, answer)).toBe(reason);
  });

  it.each([
    { what: 'outside a transaction', statements: ['INSERT 1', 'ROLLBACK', 'INSERT 2'], index: 2 },
    { what: 'that is a COMMIT', statements: ['INSERT 1', 'COMMIT'], index: 1 },
  ])('says so of a cancelled statement $what whose outcome the server answered as unknown', async ({ statements, index }) => {
    const { db, engine } = await open();
    engine.script = (_, at) => (at === index + 1 ? { kind: 'hold' } : undefined);
    engine.onCancel = (requestId) => {
      engine.release(requestId, { kind: 'error', errorClass: 'Cancellation', code: 'COMMIT_OUTCOME_UNKNOWN' });
    };
    const controller = new AbortController();
    const running = db.batch(statements, { signal: controller.signal }).catch((error: unknown) => error);
    await vi.waitFor(() => {
      expect(engine.statements).toHaveLength(index + 2);
    });
    controller.abort(new Error('stop the batch'));
    expect(await running).toMatchObject({ name: 'MnemicBatchError', index, cause: { code: 'COMMIT_OUTCOME_UNKNOWN' } });
    await db.close();
  });

  it.each<{ what: string; last: string; run: (db: Connection) => Promise<unknown> }>([
    { what: 'a batch at its COMMIT', last: 'COMMIT', run: (db) => db.batch(['INSERT 1']) },
    { what: 'a batch at a statement outside a transaction', last: 'LAST', run: (db) => db.batch(['INSERT 1', 'ROLLBACK', 'LAST']) },
    { what: 'a transaction function at its COMMIT', last: 'COMMIT', run: (db) => db.transaction((tx) => tx.execute('INSERT 1')) },
  ])('leaves a transaction alone that another call began behind $what, which the server refused', async ({ last, run }) => {
    const { db, engine } = await open();
    let refused = 0;
    engine.script = (text) => {
      if (text === last && refused === 0) {
        refused = engine.statements.at(-1)!.requestId;
        return { kind: 'hold' };
      }
      return refused !== 0 && text === 'BEGIN TRANSACTION' ? { kind: 'hold' } : undefined;
    };
    const failure = run(db).catch((error: unknown) => error);
    await vi.waitFor(() => {
      expect(refused).not.toBe(0);
    });
    const begun = db.execute('BEGIN TRANSACTION');
    await vi.waitFor(() => {
      expect(engine.texts.at(-1)).toBe('BEGIN TRANSACTION');
    });
    // The client reads both answers at once.
    const frames: Uint8Array[] = [];
    const queue = engine.server.sendBytes.bind(engine.server);
    engine.server.sendBytes = (bytes) => void frames.push(bytes);
    engine.release(refused, { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' });
    engine.release(engine.statements.at(-1)!.requestId, { kind: 'ok' });
    engine.server.sendBytes = queue;
    queue(Uint8Array.from(frames.flatMap((bytes) => [...bytes])));
    await begun;
    expect(await failure).toBeInstanceOf(Error);
    await db.execute('INSERT 2');
    await db.execute('COMMIT');
    expect(engine.texts.slice(-3)).toEqual(['BEGIN TRANSACTION', 'INSERT 2', 'COMMIT']);
    await db.close();
  });

  /**
   * Runs `run` on a connection whose statement at `at` waits until another call's BEGIN stands behind it, then answers both at once,
   * as `answer` says or as the cancel of `signal` is, and returns what `run` came to and what it sent before the other went on.
   */
  async function shared(
    { at, answer = { kind: 'ok' }, loses = false, cancels = false, script = () => undefined }: Shared,
    run: (db: Connection, signal: AbortSignal) => Promise<unknown>,
  ): Promise<{ failure: unknown; sent: string[]; rest: string[] }> {
    const { db, engine } = await open();
    const controller = new AbortController();
    engine.script = (text, index) => (index === at || index === at + 1 ? { kind: 'hold' } : index > at ? script(text) : undefined);
    const failure = run(db, controller.signal).then(
      () => null,
      (error: unknown) => error,
    );
    await vi.waitFor(() => {
      expect(engine.statements).toHaveLength(at + 1);
    });
    const begun = db.execute('BEGIN TRANSACTION');
    await vi.waitFor(() => {
      expect(engine.statements).toHaveLength(at + 2);
    });
    if (cancels) {
      controller.abort(new Error('given up'));
      await vi.waitFor(() => {
        expect(engine.cancelled).toHaveLength(1);
      });
    }
    // The client reads both answers at once.
    const frames: Uint8Array[] = [];
    const queue = engine.server.sendBytes.bind(engine.server);
    engine.server.sendBytes = (bytes) => void frames.push(bytes);
    if (loses) {
      engine.inTransaction = false;
    }
    engine.release(engine.statements[at]!.requestId, cancels ? { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' } : answer);
    engine.release(engine.statements[at + 1]!.requestId, { kind: 'ok' });
    engine.server.sendBytes = queue;
    queue(Uint8Array.from(frames.flatMap((bytes) => [...bytes])));
    await begun;
    const ended = await failure;
    const sent = engine.texts.slice(at + 2);
    await db.execute('INSERT other');
    await db.execute('COMMIT');
    await db.close();
    return { failure: ended, sent, rest: engine.texts.slice(at + 2 + sent.length) };
  }

  interface Shared {
    readonly at: number;
    readonly answer?: Answer;
    /** Whether the failure of the statement at `at` ends the transaction. */
    readonly loses?: boolean;
    readonly cancels?: boolean;
    /** The answers of what the call sends later. */
    readonly script?: (text: string) => Answer | undefined;
  }

  const refused: Answer = { kind: 'error', errorClass: 'User', code: 'INVALID_TRANSACTION_STATE' };

  it.each<Shared & { what: string; run: (db: Connection, signal: AbortSignal) => Promise<unknown>; sends?: string[]; saves?: boolean }>([
    {
      what: 'whose list begins the next transaction, which is refused',
      at: 2,
      run: (db) => db.batch(['INSERT 1', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT 2']),
      script: (text) => (text === 'BEGIN TRANSACTION' ? refused : undefined),
      sends: ['BEGIN TRANSACTION'],
    },
    {
      what: 'whose list begins the next transaction behind a ROLLBACK, which is refused',
      at: 2,
      run: (db) => db.batch(['INSERT 1', 'ROLLBACK', 'BEGIN TRANSACTION', 'INSERT 2']),
      script: (text) => (text === 'BEGIN TRANSACTION' ? refused : undefined),
      sends: ['BEGIN TRANSACTION'],
    },
    {
      what: 'whose list joins a transaction, which is refused',
      at: 2,
      run: (db) => db.batch(['INSERT 1', 'COMMIT', "JOIN TRANSACTION 'x'"]),
      script: (text) => (text.startsWith('JOIN') ? refused : undefined),
      sends: ["JOIN TRANSACTION 'x'"],
    },
    {
      what: 'whose list goes on behind its COMMIT and fails',
      at: 2,
      run: (db) => db.batch(['INSERT 1', 'COMMIT', 'INSERT 2', 'FAIL', 'INSERT 3']),
      script: (text) => (text === 'FAIL' ? { kind: 'error', errorClass: 'User', code: 'UNKNOWN_FIELD' } : undefined),
      // One at a time, the transaction being another's.
      sends: ['INSERT 2', 'FAIL'],
    },
    {
      what: 'whose list goes on behind its COMMIT and succeeds',
      at: 2,
      run: (db) => db.batch(['INSERT 1', 'COMMIT', 'INSERT 2', 'INSERT 3']),
      sends: ['INSERT 2', 'INSERT 3'],
      saves: true,
    },
    { what: 'whose list ends with its COMMIT', at: 2, run: (db) => db.batch(['INSERT 1', 'COMMIT']), saves: true },
    { what: 'cancelled at its COMMIT', at: 2, cancels: true, run: (db, signal) => db.batch(['INSERT 1'], { signal }) },
    {
      what: "cancelled at its list's COMMIT",
      at: 2,
      cancels: true,
      run: (db, signal) => db.batch(['INSERT 1', 'COMMIT', 'INSERT 2'], { signal }),
    },
    { what: 'whose statement lost its transaction', at: 1, answer: refused, loses: true, run: (db) => db.batch(['INSERT 1']) },
    { what: 'cancelled at its BEGIN', at: 0, cancels: true, run: (db, signal) => db.batch(['INSERT 1'], { signal }) },
  ])(
    'leaves alone the transaction another call began behind a statement of a batch $what',
    async ({ run, sends = [], saves = false, ...how }) => {
      const { failure, sent, rest } = await shared(how, run);
      expect(sent).toEqual(sends);
      expect(rest).toEqual(['INSERT other', 'COMMIT']);
      expect(failure === null).toBe(saves);
    },
  );

  it.each<Shared & { what: string }>([
    { what: 'cancelled at its COMMIT', at: 2, cancels: true },
    { what: 'whose statement lost its transaction', at: 1, answer: refused, loses: true },
    { what: 'cancelled at its BEGIN', at: 0, cancels: true },
  ])('leaves alone the transaction another call began behind a statement of a function $what', async (how) => {
    const { failure, sent, rest } = await shared(how, (db, signal) =>
      db.transaction((tx) => tx.execute('INSERT 1'), { signal, retry: false }),
    );
    expect(sent).toEqual([]);
    expect(rest).toEqual(['INSERT other', 'COMMIT']);
    expect(failure).toBeInstanceOf(Error);
  });

  it('closes the connection rather than roll back what another call may begin behind an unanswered COMMIT', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text === 'COMMIT' ? { kind: 'hold' } : engine.held.size > 0 ? { kind: 'hold' } : undefined);
    const told: Promise<unknown>[] = [];
    const failure = await db
      .transaction(
        async (tx) => {
          await tx.execute('INSERT 1');
          told.push(...['COMMIT', 'BEGIN TRANSACTION'].map((text) => db.execute(text).catch((error: unknown) => error)));
          throw new Error('the work');
        },
        { retry: false },
      )
      .catch((error: unknown) => error);
    expect(failure).toMatchObject({ message: 'the work' });
    expect(engine.texts).toEqual(['BEGIN TRANSACTION', 'INSERT 1', 'COMMIT', 'BEGIN TRANSACTION']);
    for (const error of await Promise.all(told)) {
      expect(error).toBeInstanceOf(MnemicConnectionError);
      expect((error as MnemicConnectionError).outcome).toBe('unknown');
    }
    expect(db.closed).toBe(true);
  });

  it('rolls back a transaction while the BEGIN of another call, which the server surely refuses, is unanswered', async () => {
    const { db, engine } = await open();
    engine.script = (text) => {
      if (text === 'ROLLBACK') {
        engine.release([...engine.held.keys()][0]!, refused);
      }
      return text === 'BEGIN TRANSACTION' && engine.inTransaction ? { kind: 'hold' } : undefined;
    };
    const other: Promise<unknown>[] = [];
    const failure = db.transaction(
      async (tx) => {
        await tx.execute('INSERT 1');
        other.push(db.execute('BEGIN TRANSACTION').catch((error: unknown) => error));
        throw new Error('the work');
      },
      { retry: false },
    );
    await expect(failure.finally(() => undefined)).rejects.toThrow('the work');
    expect(engine.texts).toEqual(['BEGIN TRANSACTION', 'INSERT 1', 'BEGIN TRANSACTION', 'ROLLBACK']);
    expect(db.closed).toBe(false);
    await db.close();
    await Promise.all(other);
  });

  it.each<{ what: string; run: (db: Connection) => Promise<unknown>; sends: string[] }>([
    {
      what: "a batch's list",
      run: (db) => db.batch(['COMMIT', 'BEGIN TRANSACTION', 'FAIL']),
      sends: ['BEGIN TRANSACTION', 'COMMIT', 'BEGIN TRANSACTION', 'FAIL', 'ROLLBACK'],
    },
    {
      what: "a function's work",
      run: (db) =>
        db.transaction(
          async (tx) => {
            await tx.execute('FAIL').catch(() => undefined);
            await tx.execute('ROLLBACK');
            await tx.execute('BEGIN TRANSACTION');
            throw new Error('the work');
          },
          { retry: false },
        ),
      sends: ['BEGIN TRANSACTION', 'FAIL', 'ROLLBACK', 'BEGIN TRANSACTION', 'ROLLBACK'],
    },
  ])('rolls back the transaction that $what began itself', async ({ run, sends }) => {
    const { db, engine } = await open();
    engine.script = (text) => (text === 'FAIL' ? { kind: 'error', errorClass: 'User', code: 'UNKNOWN_FIELD' } : undefined);
    await expect(run(db)).rejects.toBeInstanceOf(Error);
    expect(engine.texts).toEqual(sends);
    await db.close();
  });

  it('is never run again by a function whose work ran it on another connection, once a COMMIT of its own succeeded', async () => {
    const { db, engine } = await open();
    const other = await open();
    other.engine.script = (text) => (text === 'INSERT 2' ? { kind: 'error', errorClass: 'Transient', code: 'BUSY' } : undefined);
    let runs = 0;
    const failure = await db
      .transaction(
        async () => {
          runs++;
          await other.db.batch(['INSERT 1', 'COMMIT', 'INSERT 2']);
        },
        { retry: FAST },
      )
      .catch((error: unknown) => error);
    expect(failure).toMatchObject({ name: 'MnemicBatchError', index: 2, cause: { code: 'BUSY' } });
    expect(isRetryableError(failure)).toBe(false);
    expect(runs).toBe(1);
    expect(other.engine.texts).toEqual(['BEGIN TRANSACTION', 'INSERT 1', 'COMMIT', 'INSERT 2']);
    expect(engine.texts).toEqual(['BEGIN TRANSACTION', 'ROLLBACK']);
    await other.db.close();
    await db.close();
  });

  it('knows a COMMIT, a ROLLBACK or a BEGIN of its own in any case and behind comments, and no other word for one', async () => {
    const { db, engine } = await open();
    engine.script = (mql) => (mql === 'BEGIN TRANSACTION' || mql === 'ROLLBACK' ? undefined : { kind: 'hold' });
    engine.onCancel = (requestId) => {
      engine.release(requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' });
    };
    for (const [text, waits] of [
      ['commit', true],
      ['/* a /* b */ */ -- c\n Rollback', true],
      ['begin transaction', true],
      ['JOIN TRANSACTION @id', true],
      ['abort migration', true],
      ['COMMITTED', false],
      ['MERGE MIGRATION 0 TO 1', false],
      ["INSERT INTO [Kit].[Ids] ([Name]: 'COMMIT')", false],
    ] as const) {
      const before = engine.statements.length;
      const running = db.batch(['INSERT 1', text]);
      await new Promise((resolve) => setTimeout(resolve, 5));
      expect(engine.texts.slice(before), text).toEqual(['BEGIN TRANSACTION', 'INSERT 1', ...(waits ? [] : [text])]);
      engine.release(engine.statements[before + 1]!.requestId, { kind: 'error', errorClass: 'User', code: 'UNKNOWN_FIELD' });
      await expect(running).rejects.toMatchObject({ index: 0 });
      expect(engine.texts.slice(before).filter((mql) => mql === text)).toHaveLength(waits ? 0 : 1);
    }
    await db.close();
  });

  it('sends nothing for an empty batch', async () => {
    const { db, engine } = await open();
    expect(await db.batch([])).toEqual([]);
    expect(engine.statements).toHaveLength(0);
    await db.close();
  });
});
