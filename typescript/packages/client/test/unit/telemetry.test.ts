// SPDX-License-Identifier: Apache-2.0
// OpenTelemetry after the database-client semantic conventions: a client span and a db.client.operation.duration measurement
// per statement, the pool's db.client.connection metrics, and nothing at all without the API.
import * as api from '@opentelemetry/api';
import { MeterProvider, MetricReader, type DataPoint, type Histogram } from '@opentelemetry/sdk-metrics';
import { BasicTracerProvider, InMemorySpanExporter, SimpleSpanProcessor } from '@opentelemetry/sdk-trace-base';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  connect,
  createClient,
  mql,
  MnemicNoServerError,
  MnemicTransactionOutcomeUnknownError,
  MnemicPoolExhaustedError,
  type Client,
  type Connection,
  type Lease,
  type TelemetryOptions,
} from '../../src/index.ts';
import { readFileSync } from 'node:fs';
import { errorType, operationName, resolveTelemetry } from '../../src/client/telemetry.ts';
import { MnemicConnectionError, MnemicError, MnemicProtocolError } from '../../src/errors.ts';
import { MAX_FRAME_LENGTH, Opcode } from '../../src/protocol/constants.ts';
import { ProtocolConnection } from '../../src/protocol/connection.ts';
import { FakeEngine } from '../support/fake-engine.ts';
import { requestIdOf } from '../support/fake-server.ts';
import { GroupNetwork } from '../support/group-network.ts';
import { errorBody, frame, sessionTerminated } from '../support/server-frames.ts';

class PullReader extends MetricReader {
  protected override onForceFlush(): Promise<void> {
    return Promise.resolve();
  }
  protected override onShutdown(): Promise<void> {
    return Promise.resolve();
  }
}

const spans = new InMemorySpanExporter();
const reader = new PullReader();

beforeAll(() => {
  api.trace.setGlobalTracerProvider(new BasicTracerProvider({ spanProcessors: [new SimpleSpanProcessor(spans)] }));
  api.metrics.setGlobalMeterProvider(new MeterProvider({ readers: [reader] }));
});

afterAll(() => {
  api.trace.disable();
  api.metrics.disable();
});

beforeEach(() => {
  spans.reset();
});

afterEach(() => {
  vi.restoreAllMocks();
});

async function open(telemetry: TelemetryOptions = { api }, engine = new FakeEngine()): Promise<{ db: Connection; engine: FakeEngine }> {
  const db = await connect('tcp://sa:secret@fake:5150/kit', {
    transport: () => Promise.resolve(engine.server),
    heartbeatInterval: 0,
    telemetry,
  });
  return { db, engine };
}

async function metric(name: string): Promise<DataPoint<unknown>[]> {
  const { resourceMetrics } = await reader.collect();
  return resourceMetrics.scopeMetrics.flatMap((scope) =>
    scope.metrics.filter((m) => m.descriptor.name === name).flatMap((m) => m.dataPoints as DataPoint<unknown>[]),
  );
}

describe('statement spans', () => {
  it('are client spans named by the operation and the database, with the conventions’ attributes', async () => {
    const { db } = await open();
    await db.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
    const [span] = spans.getFinishedSpans();
    expect(span?.name).toBe('INSERT kit');
    expect(span?.kind).toBe(api.SpanKind.CLIENT);
    expect(span?.instrumentationScope.name).toBe('@mnemic/client');
    expect(span?.attributes).toEqual({
      'db.system.name': 'mnemic',
      'db.namespace': 'kit',
      'db.operation.name': 'INSERT',
      'server.address': 'fake',
      'server.port': 5150,
    });
    expect(span?.status.code).toBe(api.SpanStatusCode.UNSET);
    await db.close();
  });

  it('record the statement’s text only when asked to', async () => {
    const { db } = await open({ api, captureQueryText: true });
    await db.query('/* lookup */ FROM [Kit].[Ids] WHERE [Id] = @id', { id: 1 }).all();
    const [span] = spans.getFinishedSpans();
    expect(span?.attributes['db.query.text']).toBe('/* lookup */ FROM [Kit].[Ids] WHERE [Id] = @id');
    expect(span?.attributes['db.operation.name']).toBe('FROM');
    await db.close();
  });

  it('end with the error’s class and code when the statement fails', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'error', errorClass: 'User', code: 'UNIQUE_VIOLATION' });
    await expect(db.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)')).rejects.toBeInstanceOf(MnemicError);
    const [span] = spans.getFinishedSpans();
    expect(span?.status.code).toBe(api.SpanStatusCode.ERROR);
    expect(span?.attributes).toMatchObject({ 'error.type': 'User/UNIQUE_VIOLATION', 'db.response.status_code': 'UNIQUE_VIOLATION' });
    await db.close();
  });

  it('end when a streamed answer ends, not when the call returns', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'hold' });
    const result = db.query('FROM [Kit].[Ids]');
    expect(spans.getFinishedSpans()).toHaveLength(0);
    engine.release(engine.statements[0]!.requestId, { kind: 'rows', ids: [1, 2] });
    await result.all();
    expect(spans.getFinishedSpans()).toHaveLength(1);
    await db.close();
  });

  it('are not made when telemetry is turned off', async () => {
    const { db } = await open({ api: false });
    await db.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
    expect(spans.getFinishedSpans()).toHaveLength(0);
    await db.close();
  });

  it('come from the installed API when none is given', async () => {
    const { db } = await open({});
    await db.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
    expect(spans.getFinishedSpans().map((s) => s.name)).toEqual(['UPDATE kit']);
    await db.close();
  });
});

describe('a query the application left early', () => {
  it('ends as Cancelled, without a status code, when it was withdrawn before it was written', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'hold' } : undefined);
    // The pending window holds 64 requests, so the query waits behind them, unwritten, when it is left.
    const held = Array.from({ length: 64 }, (_, i) => db.execute(`UPDATE [Kit].[Ids] SET ([N]: ${i})`));
    const query = db.query('FROM [Kit].[Ids]');
    await query[Symbol.asyncIterator]().return?.();
    await expect(query.summary()).rejects.toMatchObject({ name: 'AbortError' });
    for (const { requestId } of [...engine.statements]) {
      engine.release(requestId, { kind: 'ok' });
    }
    await Promise.all(held);
    expect(engine.texts.filter((text) => text.startsWith('FROM'))).toHaveLength(0);
    const span = spans.getFinishedSpans().find((s) => s.name === 'FROM kit');
    expect(span?.attributes['error.type']).toBe('Cancelled');
    expect(span?.attributes['db.response.status_code']).toBeUndefined();
    expect(span?.status.code).toBe(api.SpanStatusCode.ERROR);
    await db.close();
  });

  it('ends as Cancelled when it was written and its answer marked its rows a prefix', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'hold' });
    const query = db.query('FROM [Kit].[Ids]');
    await query[Symbol.asyncIterator]().return?.();
    expect(engine.cancelled).toEqual([engine.statements[0]!.requestId]);
    engine.release(engine.statements[0]!.requestId, { kind: 'rows', ids: [1, 2], statementOutcome: false });
    await expect(query.summary()).resolves.toMatchObject({ kind: 'rows', statementOutcome: false });
    const [span] = spans.getFinishedSpans();
    expect(span?.attributes['error.type']).toBe('Cancelled');
    expect(span?.attributes['db.response.status_code']).toBeUndefined();
    await db.close();
  });

  it('ends with the class and code of the cancellation the server answered it with', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'hold' });
    const query = db.query('FROM [Kit].[Ids]');
    await query[Symbol.asyncIterator]().return?.();
    engine.release(engine.statements[0]!.requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' });
    await expect(query.summary()).rejects.toMatchObject({ errorClass: 'Cancellation', code: 'CANCELLED' });
    const [span] = spans.getFinishedSpans();
    expect(span?.attributes).toMatchObject({ 'error.type': 'Cancellation/CANCELLED', 'db.response.status_code': 'CANCELLED' });
    await db.close();
  });

  it('ends without an error when its whole answer arrived before it was left', async () => {
    const { db } = await open();
    const query = db.query('FROM [Kit].[Ids]');
    await query.summary();
    await query[Symbol.asyncIterator]().return?.();
    const [span] = spans.getFinishedSpans();
    expect(span?.attributes['error.type']).toBeUndefined();
    await db.close();
  });
});

describe('batch spans', () => {
  it('are one BATCH operation with the batch size, and no span of their own for the statements inside', async () => {
    const { db } = await open({ api, captureQueryText: true });
    await db.batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)', 'UPDATE [Kit].[Ids] SET ([N]: 1)']);
    const finished = spans.getFinishedSpans();
    expect(finished.map((s) => s.name)).toEqual(['BATCH kit']);
    expect(finished[0]?.kind).toBe(api.SpanKind.CLIENT);
    expect(finished[0]?.attributes).toEqual({
      'db.system.name': 'mnemic',
      'db.namespace': 'kit',
      'db.operation.name': 'BATCH',
      'db.operation.batch.size': 2,
      'db.query.text': 'INSERT INTO [Kit].[Ids] ([Id]: 1); UPDATE [Kit].[Ids] SET ([N]: 1)',
      'server.address': 'fake',
      'server.port': 5150,
    });
    // The duration carries the span's attributes but the query text and the batch size.
    const points = (await metric('db.client.operation.duration')).filter((p) => p.attributes['db.operation.name'] === 'BATCH');
    expect(points).toHaveLength(1);
    expect(points[0]?.attributes['db.operation.batch.size']).toBeUndefined();
    expect(points[0]?.attributes['db.query.text']).toBeUndefined();
    await db.close();
  });

  it('name the keyword every statement begins with, as written, and the text they all have', async () => {
    const { db } = await open({ api, captureQueryText: true });
    await db.batch(
      ['insert INTO [Kit].[Ids] ([Id]: @id)', 'insert INTO [Kit].[Ids] ([Id]: @id)'].map((text, i) => [text, { id: i }] as const),
    );
    await db.batch(['INSERT INTO [Kit].[Ids] ([Id]: 3)', 'insert INTO [Kit].[Ids] ([Id]: 4)']);
    const [same, differing] = spans.getFinishedSpans();
    expect(same?.name).toBe('BATCH insert kit');
    expect(same?.attributes).toMatchObject({ 'db.operation.name': 'BATCH insert', 'db.query.text': 'insert INTO [Kit].[Ids] ([Id]: @id)' });
    expect(differing?.attributes['db.operation.name']).toBe('BATCH');
    await db.close();
  });

  it('report a batch of one statement as that statement, and an empty batch as a BATCH of size 0 that sends nothing', async () => {
    const { db, engine } = await open({ api, captureQueryText: true });
    await db.batch(['UPDATE [Kit].[Ids] SET ([N]: 1)']);
    await db.batch([]);
    const [one, empty] = spans.getFinishedSpans();
    expect(one?.name).toBe('UPDATE kit');
    expect(one?.attributes['db.operation.batch.size']).toBeUndefined();
    expect(one?.attributes['db.query.text']).toBe('UPDATE [Kit].[Ids] SET ([N]: 1)');
    expect(empty?.name).toBe('BATCH kit');
    expect(empty?.attributes['db.operation.batch.size']).toBe(0);
    expect(empty?.attributes['db.query.text']).toBeUndefined();
    expect(engine.texts.filter((t) => t.startsWith('BEGIN'))).toHaveLength(1);
    await db.close();
  });

  it('end with the failing statement’s class and code', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('UPDATE') ? { kind: 'error', errorClass: 'User', code: 'UNIQUE_VIOLATION' } : undefined);
    await expect(db.batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)', 'UPDATE [Kit].[Ids] SET ([N]: 1)'])).rejects.toThrow();
    const finished = spans.getFinishedSpans();
    expect(finished.map((s) => s.name)).toEqual(['BATCH kit']);
    expect(finished[0]?.status.code).toBe(api.SpanStatusCode.ERROR);
    expect(finished[0]?.attributes).toMatchObject({ 'error.type': 'User/UNIQUE_VIOLATION', 'db.response.status_code': 'UNIQUE_VIOLATION' });
    await db.close();
  });
});

describe('the operation duration', () => {
  it('is recorded in seconds with the operation’s attributes and its error type', async () => {
    const { db, engine } = await open();
    await db.execute('DELETE FROM [Kit].[Ids] WHERE [Id] = 1');
    engine.script = () => ({ kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' });
    await expect(db.execute('DELETE FROM [Kit].[Ids] WHERE [Id] = 2')).rejects.toBeInstanceOf(MnemicError);
    const points = (await metric('db.client.operation.duration')).filter((p) => p.attributes['db.operation.name'] === 'DELETE');
    const ok = points.find((p) => p.attributes['error.type'] === undefined);
    const failed = points.find((p) => p.attributes['error.type'] === 'Conflict/TX_CONFLICT_FWW');
    expect((ok?.value as Histogram | undefined)?.count).toBe(1);
    expect(failed?.attributes).toMatchObject({
      'db.response.status_code': 'TX_CONFLICT_FWW',
      'db.system.name': 'mnemic',
      'server.port': 5150,
    });
    await db.close();
  });
});

describe('a statement refused before it is sent', () => {
  it('is an operation like any other, with a span and a duration whose error type is Refused', async () => {
    const { db, engine } = await open();
    await expect(db.execute('UPDATE [Kit].[Ids] SET ([N]: @n)', { n: undefined as never })).rejects.toBeInstanceOf(TypeError);
    expect(engine.statements).toHaveLength(0);
    const [span] = spans.getFinishedSpans();
    expect(span?.name).toBe('UPDATE kit');
    expect(span?.attributes['error.type']).toBe('Refused');
    const points = (await metric('db.client.operation.duration')).filter(
      (p) => p.attributes['db.operation.name'] === 'UPDATE' && p.attributes['error.type'] === 'Refused',
    );
    expect((points[0]?.value as Histogram | undefined)?.count).toBe(1);
    await db.close();
  });

  it.each([
    [
      'a first word that only starts with SUBSCRIBE',
      (db: Connection) => db.subscribe('SUBSCRIBED TO [Kit].[Things]'),
      'SUBSCRIBED kit',
      'Refused',
    ],
    ['UNSUBSCRIBE given to subscribe', (db: Connection) => db.subscribe("UNSUBSCRIBE 'sub_1'"), 'UNSUBSCRIBE kit', 'Refused'],
    [
      'a subscription buffer below 1',
      (db: Connection) => db.subscribe('SUBSCRIBE TO [Kit].[Things]', undefined, { bufferSize: 0 }),
      'SUBSCRIBE kit',
      'Refused',
    ],
    [
      'an mql statement given parameters besides its own',
      (db: Connection) => untyped(db.execute.bind(db))(mql`DELETE FROM [Kit].[Ids]`, undefined, {}),
      'DELETE kit',
      'Refused',
    ],
    [
      'a statement whose signal aborted before it was sent',
      (db: Connection) => db.execute('DELETE FROM [Kit].[Ids]', undefined, { signal: AbortSignal.abort(new Error('stop')) }),
      'DELETE kit',
      'Cancelled',
    ],
    [
      'a query whose signal timed out before it was sent',
      (db: Connection) =>
        db.query('FROM [Kit].[Ids]', undefined, { signal: AbortSignal.abort(new DOMException('late', 'TimeoutError')) }).all(),
      'FROM kit',
      'Timeout',
    ],
    [
      'a batch inside a transaction',
      (db: Connection) => db.transaction(() => db.batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)', 'INSERT INTO [Kit].[Ids] ([Id]: 2)'])),
      'BATCH INSERT kit',
      'Refused',
    ],
    [
      'a value outside its type’s range',
      (db: Connection) => db.execute('UPDATE [Kit].[Ids] SET ([N]: @n)', { n: 2n ** 63n }),
      'UPDATE kit',
      'Refused',
    ],
    [
      'text that is not strict UTF-8',
      (db: Connection) => db.execute('UPDATE [Kit].[Ids] SET ([S]: @s)', { s: 'lone \ud800' }),
      'UPDATE kit',
      'Refused',
    ],
    [
      'a frame longer than the limit in force',
      (db: Connection) => db.execute('INSERT INTO [Kit].[Ids] ([S]: @s)', { s: 'x'.repeat(MAX_FRAME_LENGTH) }),
      'INSERT kit',
      'Refused',
    ],
    [
      'a statement on a connection that used every request identifier, which has not ended',
      (db: Connection) => {
        vi.spyOn(ProtocolConnection.prototype, 'execute').mockImplementationOnce(() => {
          throw new MnemicConnectionError('The connection has used every request identifier; open a new one.', 'request-ids-exhausted', {
            outcome: 'not-sent',
          });
        });
        return db.execute('DELETE FROM [Kit].[Ids]');
      },
      'DELETE kit',
      'Refused',
    ],
    [
      'a batch of an isolation MQL has not',
      (db: Connection) => db.batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)'], { isolation: 'chaos' as never }),
      'INSERT kit',
      'Refused',
    ],
  ] as const)('is %s, an operation that failed', async (_, call, name, type) => {
    const { db, engine } = await open();
    await expect(call(db)).rejects.toThrow();
    expect(engine.texts.filter((text) => !text.startsWith('BEGIN') && text !== 'ROLLBACK')).toHaveLength(0);
    const span = spans.getFinishedSpans().find((s) => s.name === name);
    expect(span?.attributes['error.type']).toBe(type);
    expect(span?.status.code).toBe(api.SpanStatusCode.ERROR);
    const points = (await metric('db.client.operation.duration')).filter(
      (p) => p.attributes['db.operation.name'] === name.replace(/ kit$/u, '') && p.attributes['error.type'] === type,
    );
    expect(points).toHaveLength(1);
    await db.close();
  });

  /** The server's SessionTerminated notice, which fails every request sent after it (connection.md#session-termination). */
  function terminate(engine: FakeEngine): void {
    engine.server.send(Opcode.SessionTerminated, sessionTerminated('The session was terminated: the server is stopping.'));
  }

  /** Runs `FROM [Kit].[Slow]`, which the engine holds unanswered, and cancels it once the engine has read it. */
  async function cancelHeld(db: Connection, engine: FakeEngine): Promise<number> {
    engine.script = (text) => (text === 'FROM [Kit].[Slow]' ? { kind: 'hold' } : undefined);
    const controller = new AbortController();
    const running = db.execute('FROM [Kit].[Slow]', undefined, { signal: controller.signal });
    running.catch(() => undefined);
    await vi.waitFor(() => {
      expect(engine.held.size).toBe(1);
    });
    controller.abort();
    await vi.waitFor(() => {
      expect(engine.cancelled).toHaveLength(1);
    });
    return engine.statements[0]?.requestId ?? 0;
  }

  // Every end of a connection, and what a statement run on it after that end reports (conventions.md#telemetry).
  it.each([
    [
      'the application closed it',
      async (db: Connection) => {
        await db.close();
      },
      'ConnectionFailed',
      undefined,
    ],
    [
      'the server’s stream ended',
      (_: Connection, engine: FakeEngine) => {
        engine.server.end();
      },
      'ConnectionFailed',
      undefined,
    ],
    [
      'its transport failed',
      (_: Connection, engine: FakeEngine) => {
        engine.server.fail(new Error('read ECONNRESET'));
      },
      'ConnectionFailed',
      undefined,
    ],
    [
      'the server refused its reset',
      async (db: Connection, engine: FakeEngine) => {
        const answer = engine.server.onFrame;
        engine.server.onFrame = (frame, server) => {
          if (frame.opcode === Opcode.ResetSession) {
            server.send(
              Opcode.Error,
              errorBody(requestIdOf(frame.payload), 0, 'The session could not be reset.', 'Internal', 'INTERNAL_ERROR'),
            );
            return;
          }
          answer(frame, server);
        };
        await db.reset().catch(() => undefined);
      },
      'ConnectionFailed',
      undefined,
    ],
    [
      'the rows held after a cancel passed their bound',
      async (db: Connection, engine: FakeEngine) => {
        engine.release(await cancelHeld(db, engine), { kind: 'rows', ids: [1, 2] });
      },
      'ConnectionFailed',
      undefined,
    ],
    [
      'the client faulted it on a frame the protocol forbids',
      (_: Connection, engine: FakeEngine) => {
        engine.server.send(0x7f, new Uint8Array());
      },
      'ProtocolFault',
      undefined,
    ],
    [
      'a SessionTerminated notice',
      (_: Connection, engine: FakeEngine) => {
        terminate(engine);
      },
      'Cancellation/SESSION_TERMINATED',
      'SESSION_TERMINATED',
    ],
    [
      'a SessionTerminated notice, and the stream’s end behind it',
      (_: Connection, engine: FakeEngine) => {
        terminate(engine);
        engine.server.end();
      },
      'Cancellation/SESSION_TERMINATED',
      'SESSION_TERMINATED',
    ],
    [
      'a SessionTerminated notice, and the application closing the connection after it',
      async (db: Connection, engine: FakeEngine) => {
        terminate(engine);
        await vi.waitFor(() => {
          expect(db.closed).toBe(true);
        });
        await db.close();
      },
      'Cancellation/SESSION_TERMINATED',
      'SESSION_TERMINATED',
    ],
    [
      'a SessionTerminated notice, and the transport failing behind it',
      (_: Connection, engine: FakeEngine) => {
        terminate(engine);
        engine.server.fail(new Error('read ECONNRESET'));
      },
      'Cancellation/SESSION_TERMINATED',
      'SESSION_TERMINATED',
    ],
    [
      'a SessionTerminated notice, and a frame the protocol forbids read with it',
      (_: Connection, engine: FakeEngine) => {
        const notice = frame(Opcode.SessionTerminated, sessionTerminated('The session was terminated: the server is stopping.'));
        const forbidden = frame(0x7f, new Uint8Array());
        const chunk = new Uint8Array(notice.length + forbidden.length);
        chunk.set(notice);
        chunk.set(forbidden, notice.length);
        engine.server.sendBytes(chunk);
      },
      'Cancellation/SESSION_TERMINATED',
      'SESSION_TERMINATED',
    ],
    [
      'the client closed it when a cancelled statement’s grace passed',
      async (db: Connection, engine: FakeEngine) => {
        await cancelHeld(db, engine);
      },
      'Timeout',
      undefined,
    ],
  ] as const)('is an operation on a connection after %s, which reports that end and sends nothing', async (_, end, type, code) => {
    const engine = new FakeEngine();
    const db = await connect('tcp://sa:secret@fake:5150/kit', {
      transport: () => Promise.resolve(engine.server),
      heartbeatInterval: 0,
      telemetry: { api },
      cancellationGrace: type === 'Timeout' ? 5 : 60_000,
      cancelledRowsLimit: 0,
    });
    await end(db, engine);
    await vi.waitFor(() => {
      expect(db.closed).toBe(true);
    });
    const sent = engine.statements.length;
    spans.reset();
    await expect(db.execute('MERGE INTO [Kit].[Ids] ([Id]: 1)')).rejects.toThrow();
    await expect(db.query('MERGE INTO [Kit].[Ids] ([Id]: 2)').all()).rejects.toThrow();
    await expect(db.batch(['MERGE INTO [Kit].[Ids] ([Id]: 1)', 'MERGE INTO [Kit].[Ids] ([Id]: 2)'])).rejects.toThrow();
    expect(engine.statements).toHaveLength(sent);
    expect(spans.getFinishedSpans().map((s) => [s.name, s.attributes['error.type'], s.attributes['db.response.status_code']])).toEqual([
      ['MERGE kit', type, code],
      ['MERGE kit', type, code],
      ['BATCH MERGE kit', type, code],
    ]);
    const points = (await metric('db.client.operation.duration')).filter(
      (p) => p.attributes['db.operation.name'] === 'MERGE' && p.attributes['error.type'] === type,
    );
    expect(points.length).toBeGreaterThan(0);
    await db.close();
  });
});

describe('a statement on a handle the application finished', () => {
  /** What a transaction's handle runs. */
  interface Handle {
    execute(text: string): Promise<unknown>;
    query(text: string): { all(): Promise<unknown> };
  }

  function client(): Client {
    return createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      telemetry: { api },
      transport: () => Promise.resolve(new FakeEngine().server),
    });
  }

  async function closed(c: Client): Promise<Client> {
    await c.close();
    return c;
  }

  /** A lease of the client, given back. */
  async function released(c: Client): Promise<Lease> {
    const lease = await c.acquire();
    await lease.release();
    return lease;
  }

  /** The handle of a transaction of the client, which committed. */
  async function ended(c: Client): Promise<Handle> {
    const handles: Handle[] = [];
    await c.transaction((tx) => {
      handles.push(tx);
      return Promise.resolve();
    });
    return handles[0] ?? expect.unreachable();
  }

  it.each([
    ['a statement of a client it closed', async (c: Client) => (await closed(c)).execute('DELETE FROM [Kit].[Ids]'), 'DELETE kit'],
    ['a query of a client it closed', async (c: Client) => (await closed(c)).query('FROM [Kit].[Ids]').all(), 'FROM kit'],
    [
      'a batch of a client it closed',
      async (c: Client) => (await closed(c)).batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)', 'INSERT INTO [Kit].[Ids] ([Id]: 2)']),
      'BATCH INSERT kit',
    ],
    [
      'a subscription of a client it closed',
      async (c: Client) => (await closed(c)).subscribe('SUBSCRIBE TO [Kit].[Things]'),
      'SUBSCRIBE kit',
    ],
    ['a transaction of a client it closed', async (c: Client) => (await closed(c)).transaction(() => Promise.resolve()), 'BEGIN kit'],
    ['a statement of a lease it gave back', async (c: Client) => (await released(c)).execute('DELETE FROM [Kit].[Ids]'), 'DELETE kit'],
    ['a query of a lease it gave back', async (c: Client) => (await released(c)).query('FROM [Kit].[Ids]').all(), 'FROM kit'],
    [
      'a batch of a lease it gave back',
      async (c: Client) => (await released(c)).batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)', 'INSERT INTO [Kit].[Ids] ([Id]: 2)']),
      'BATCH INSERT kit',
    ],
    [
      'a subscription of a lease it gave back',
      async (c: Client) => (await released(c)).subscribe('SUBSCRIBE TO [Kit].[Things]'),
      'SUBSCRIBE kit',
    ],
    ['a transaction of a lease it gave back', async (c: Client) => (await released(c)).transaction(() => Promise.resolve()), 'BEGIN kit'],
    ['a statement of a transaction that ended', async (c: Client) => (await ended(c)).execute('DELETE FROM [Kit].[Ids]'), 'DELETE kit'],
    ['a query of a transaction that ended', async (c: Client) => (await ended(c)).query('FROM [Kit].[Ids]').all(), 'FROM kit'],
  ] as const)('is %s, an operation refused before it was sent', async (_, call, name) => {
    const c = client();
    await expect(call(c)).rejects.toThrow();
    const failed = spans.getFinishedSpans().filter((s) => s.attributes['error.type'] !== undefined);
    expect(failed.map((s) => [s.name, s.attributes['error.type'], s.attributes['db.response.status_code']])).toEqual([
      [name, 'Refused', undefined],
    ]);
    await c.close();
  });

  it('is each statement and the COMMIT of a transaction whose lease it gave back, and no ROLLBACK', async () => {
    const c = client();
    const lease = await c.acquire();
    const running = lease.transaction(async (tx) => {
      await tx.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
      await lease.release();
      await expect(Promise.resolve().then(() => tx.execute('DELETE FROM [Kit].[Ids]'))).rejects.toThrow(TypeError);
    });
    await expect(running).rejects.toThrow(TypeError);
    expect(spans.getFinishedSpans().map((s) => [s.name, s.attributes['error.type']])).toEqual([
      ['BEGIN kit', undefined],
      ['INSERT kit', undefined],
      ['DELETE kit', 'Refused'],
      ['COMMIT kit', 'Refused'],
    ]);
    await c.close();
  });
});

describe('an operation the pool leased no connection for', () => {
  /** A client whose one connection is leased, and whose acquires wait 10 ms. */
  async function exhausted(): Promise<{ client: Client; lease: Lease; opened: () => number }> {
    let opened = 0;
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      telemetry: { api },
      pool: { maxConnections: 1, acquireTimeout: 10 },
      transport: () => {
        opened++;
        return Promise.resolve(new FakeEngine().server);
      },
    });
    const lease = await client.acquire();
    return { client, lease, opened: () => opened };
  }

  it.each([
    ['a query', (client: Client) => client.query('FROM [Kit].[Ids]').all(), 'FROM kit', undefined],
    ['a statement', (client: Client) => client.execute('DELETE FROM [Kit].[Ids]'), 'DELETE kit', undefined],
    ['a subscription', (client: Client) => client.subscribe('SUBSCRIBE TO [Kit].[Things]'), 'SUBSCRIBE kit', undefined],
    [
      'a batch',
      (client: Client) => client.batch(['INSERT INTO [Kit].[Ids] ([Id]: 1)', 'INSERT INTO [Kit].[Ids] ([Id]: 2)']),
      'BATCH INSERT kit',
      2,
    ],
  ] as const)('is %s that failed as PoolExhausted', async (_, call, name, size) => {
    const { client, lease } = await exhausted();
    await expect(call(client)).rejects.toBeInstanceOf(MnemicPoolExhaustedError);
    const [span] = spans.getFinishedSpans();
    expect(span?.name).toBe(name);
    expect(span?.kind).toBe(api.SpanKind.CLIENT);
    expect(span?.attributes).toMatchObject({ 'error.type': 'PoolExhausted', 'db.namespace': 'kit', 'server.port': 5150 });
    expect(span?.attributes['db.operation.batch.size']).toBe(size);
    const points = (await metric('db.client.operation.duration')).filter((p) => p.attributes['error.type'] === 'PoolExhausted');
    expect(points.find((p) => p.attributes['db.operation.name'] === name.replace(/ kit$/u, ''))).toBeDefined();
    await lease.release();
    await client.close();
  });

  it('is cancelled when its signal aborts the wait', async () => {
    const { client, lease } = await exhausted();
    const controller = new AbortController();
    const waiting = client.execute('UPDATE [Kit].[Ids] SET ([N]: 1)', undefined, { signal: controller.signal });
    controller.abort();
    await expect(waiting).rejects.toMatchObject({ name: 'AbortError' });
    expect(spans.getFinishedSpans().map((s) => [s.name, s.attributes['error.type']])).toEqual([['UPDATE kit', 'Cancelled']]);
    await lease.release();
    await client.close();
  });

  it('is refused before a connection is leased for it: a SUBSCRIBE it cannot run, and an mql statement given parameters again', async () => {
    let opened = 0;
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      telemetry: { api },
      transport: () => {
        opened++;
        return Promise.resolve(new FakeEngine().server);
      },
    });
    await expect(client.subscribe('SUBSCRIBE1 TO [Kit].[Things]')).rejects.toBeInstanceOf(TypeError);
    await expect(untyped(client.execute.bind(client))(mql`DELETE FROM [Kit].[Ids]`, undefined, {})).rejects.toBeInstanceOf(TypeError);
    const query = untyped(client.query.bind(client))(mql`FROM [Kit].[Ids]`, undefined, {}) as unknown as { all(): Promise<unknown> };
    await expect(query.all()).rejects.toBeInstanceOf(TypeError);
    expect(opened).toBe(0);
    expect(spans.getFinishedSpans().map((s) => [s.name, s.attributes['error.type']])).toEqual([
      ['SUBSCRIBE kit', 'Refused'],
      ['DELETE kit', 'Refused'],
      ['FROM kit', 'Refused'],
    ]);
    await client.close();
  });

  it('is an empty batch, which leases nothing and is reported as a batch of size 0', async () => {
    const { client, lease, opened } = await exhausted();
    expect(await client.batch([])).toEqual([]);
    expect(opened()).toBe(1);
    expect(spans.getFinishedSpans().map((s) => [s.name, s.attributes['db.operation.batch.size'], s.attributes['error.type']])).toEqual([
      ['BATCH kit', 0, undefined],
    ]);
    await lease.release();
    await client.close();
  });
});

/** Calls an overload with arguments no overload takes, as JavaScript may. */
function untyped(call: unknown): (...args: unknown[]) => Promise<unknown> {
  return call as (...args: unknown[]) => Promise<unknown>;
}

describe('a client of several servers', () => {
  it('names the server each statement ran on, each attempt by itself, and one that found none NoServer', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = createClient('tcp://sa:secret@a.test,b.test/kit', {
      heartbeatInterval: 0,
      selectTimeoutMs: 500,
      telemetry: { api },
      transport: network.transport,
    });
    let first = true;
    network.script = (text) => {
      const refuses = first && text === 'INSERT';
      first = false;
      return refuses ? { kind: 'error', errorClass: 'Transient', code: 'SHUTTING_DOWN', outcome: 0 } : undefined;
    };
    await client.execute('INSERT');
    await client.query('FROM [Kit].[Ids]', undefined, { reads: 'read-only' }).all();
    network.machine('a').die();
    network.machine('b').die();
    await vi.waitFor(() => {
      expect(client.servers.some(({ state }) => state === 'Up')).toBe(false);
    });
    await expect(client.execute('UPDATE')).rejects.toBeInstanceOf(MnemicNoServerError);
    const seen = spans.getFinishedSpans().map((span) => {
      const { 'db.operation.name': name, 'server.address': address, 'error.type': type } = span.attributes;
      return [name, address, type];
    });
    expect(seen).toEqual([
      ['INSERT', 'a.test', 'Transient/SHUTTING_DOWN'],
      ['INSERT', 'a.test', undefined],
      ['FROM', 'b.test', undefined],
      ['UPDATE', 'a.test', 'NoServer'],
    ]);
    const pools = (await metric('db.client.connection.limit')).map((point) => point.attributes['db.client.connection.pool.name']);
    expect(pools).toEqual(expect.arrayContaining(['a.test:5150/kit', 'b.test:5150/kit']));
    await client.close();
  });

  it('tells the failure of the last attempt with that attempt alone, when the time for a change is over', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = createClient('tcp://sa:secret@a.test,b.test/kit', {
      heartbeatInterval: 0,
      selectTimeoutMs: 300,
      telemetry: { api },
      transport: network.transport,
    });
    let refused = 0;
    network.script = (text) => {
      refused += text === 'INSERT' ? 1 : 0;
      return text === 'INSERT' ? { kind: 'error', errorClass: 'Transient', code: 'SHUTTING_DOWN', outcome: 0 } : undefined;
    };
    await expect(client.execute('INSERT')).rejects.toMatchObject({ code: 'SHUTTING_DOWN' });
    expect(refused).toBeGreaterThan(1);
    expect(spans.getFinishedSpans()).toHaveLength(refused);
    await client.close();
  });
});

describe('the metrics of the servers', () => {
  it('count the choices, the moves, the takeovers and the outcomes nobody knows, and name no server', async () => {
    const network = new GroupNetwork('a', 'b');
    const client = createClient('tcp://sa:secret@a.test,b.test/kit', {
      heartbeatInterval: 0,
      selectTimeoutMs: 500,
      telemetry: { api },
      transport: network.transport,
    });
    const system = { 'db.system.name': 'mnemic' };
    // The values of the tests before this one stay in the reader.
    const now = async (): Promise<Record<string, number>> => {
      const values: Record<string, number> = {};
      for (const name of ['server.wait_time', 'server.moves', 'server.writable_changes', 'unknown_outcomes']) {
        for (const { attributes, value } of await metric(`mnemic.client.${name}`)) {
          const { 'mnemic.client.access': access, 'error.type': type, ...rest } = attributes;
          expect(rest).toEqual(system);
          values[[name, access, type].filter((part) => part !== undefined).join(' ')] =
            typeof value === 'number' ? value : (value as Histogram).count;
        }
      }
      return values;
    };
    const before = await now();
    let first = true;
    network.script = (text) => {
      if (text === 'INSERT' && first) {
        first = false;
        network.takeOver('b');
        return { kind: 'error', errorClass: 'Transient', code: 'SHUTTING_DOWN', outcome: 0 };
      }
      return text === 'UPDATE' ? { kind: 'close' } : undefined;
    };
    await client.execute('INSERT');
    await client.query('FROM [Kit].[Ids]', undefined, { reads: 'nearest' }).all();
    await expect(client.execute('UPDATE')).rejects.toBeInstanceOf(MnemicTransactionOutcomeUnknownError);
    network.machine('a').die();
    network.machine('b').die();
    await expect(client.execute('DELETE')).rejects.toBeInstanceOf(MnemicNoServerError);
    await client.close();
    const grew = Object.entries(await now()).map(([name, value]) => [name, value - (before[name] ?? 0)]);
    expect(Object.fromEntries(grew)).toMatchObject({
      'server.wait_time write': 3,
      'server.wait_time read': 1,
      'server.wait_time write NoServer': 1,
      'server.moves': 1,
      'server.writable_changes': 1,
      unknown_outcomes: 1,
    });
  });
});

describe('pool metrics', () => {
  it('count idle and used connections and record create, wait and use times and timeouts', async () => {
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      telemetry: { api, poolName: 'kit-pool' },
      pool: { maxConnections: 1, acquireTimeout: 10 },
      transport: () => Promise.resolve(new FakeEngine().server),
    });
    // Other tests' pools observed before this one keep their last values, so each point is this pool's.
    const ofPool = async (name: string): Promise<DataPoint<unknown>[]> =>
      (await metric(name)).filter((p) => p.attributes['db.client.connection.pool.name'] === 'kit-pool');
    const lease = await client.acquire();
    await expect(client.acquire()).rejects.toBeInstanceOf(MnemicPoolExhaustedError);
    const counts = await ofPool('db.client.connection.count');
    expect(counts.find((p) => p.attributes['db.client.connection.state'] === 'used')).toMatchObject({
      value: 1,
      attributes: { 'db.client.connection.pool.name': 'kit-pool' },
    });
    expect((await ofPool('db.client.connection.limit'))[0]?.value).toBe(1);
    for (const name of ['db.client.connection.count', 'db.client.connection.limit', 'db.client.connection.timeouts']) {
      expect((await ofPool(name))[0]?.attributes, name).toMatchObject({
        'db.client.connection.pool.name': 'kit-pool',
        'db.system.name': 'mnemic',
        'db.namespace': 'kit',
        'server.address': 'fake',
        'server.port': 5150,
      });
    }
    expect((await ofPool('db.client.connection.timeouts'))[0]?.value).toBe(1);
    await lease.release();
    const idle = (await ofPool('db.client.connection.count')).find((p) => p.attributes['db.client.connection.state'] === 'idle');
    expect(idle?.value).toBe(1);
    for (const name of ['db.client.connection.create_time', 'db.client.connection.wait_time', 'db.client.connection.use_time']) {
      expect(((await ofPool(name))[0]?.value as Histogram | undefined)?.count, name).toBeGreaterThanOrEqual(1);
    }
    await client.close();
  });
});

describe('without the API', () => {
  it('resolves to nothing when the package cannot be imported or is no API', async () => {
    expect(await resolveTelemetry(undefined, () => Promise.reject(new Error('Cannot find package')))).toBeNull();
    expect(await resolveTelemetry(undefined, () => Promise.resolve({}))).toBeNull();
    expect(await resolveTelemetry({ api: false }, () => Promise.resolve(api))).toBeNull();
    // The Workers entry has no loader: without an API in the options, there is no telemetry.
    expect(await resolveTelemetry({}, null)).toBeNull();
    expect(await resolveTelemetry({ api }, null)).not.toBeNull();
  });
});

describe('names', () => {
  it('take the leading keyword as written, past white space and comments', () => {
    expect(operationName('  -- note\n /* a /* nested */ b */ insert INTO [A].[B]')).toBe('insert');
    expect(operationName('-- a line comment ends at CR\rsubscribe TO [A].[B]')).toBe('subscribe');
    expect(operationName('BEGIN TRANSACTION')).toBe('BEGIN');
    expect(operationName('_private_word rest')).toBe('_private_word');
    expect(operationName('/* only a comment */')).toBeNull();
    expect(operationName('[A].[B]')).toBeNull();
    // The run of letters and `_` the first word begins with, as the conventions name it, of the word the one scanner reads.
    expect(operationName('SUBSCRIBE1 TO [A].[B]')).toBe('SUBSCRIBE');
    expect(operationName('/* a */ /* b /* c */ -- d */ FROM [A]')).toBe('FROM');
    expect(operationName("'FROM' [A]")).toBeNull();
    expect(operationName('/* never closed FROM [A]')).toBeNull();
  });

  it('pass over the six characters MQL skips and no other white space', () => {
    expect(operationName(' \u0009\u000a\u000b\u000c\u000dFROM [A]')).toBe('FROM');
    // Any other white space is a character of its own, before which the statement begins with no word.
    for (const space of ['\u0085', '\u00a0', '\u1680', '\u2000', '\u200a', '\u2028', '\u2029', '\u202f', '\u205f', '\u3000']) {
      expect(operationName(`${space}FROM [A]`), `U+${space.charCodeAt(0).toString(16)}`).toBeNull();
      expect(operationName(` /* c */ ${space}FROM [A]`), `U+${space.charCodeAt(0).toString(16)} after a comment`).toBeNull();
    }
    // Nor is anything a language's own space test may add.
    for (const other of ['\u001c', '\u001f', '\u180e', '\u200b', '\ufeff']) {
      expect(operationName(`${other}FROM [A]`), `U+${other.charCodeAt(0).toString(16)}`).toBeNull();
    }
    // A line comment ends at a line feed or a carriage return alone, never at U+0085, U+2028 or U+2029.
    expect(operationName('-- note\u2028FROM [A]')).toBeNull();
    expect(operationName('-- note\u2029FROM [A]')).toBeNull();
    expect(operationName('-- note\u0085FROM [A]')).toBeNull();
    expect(operationName('-- note\u0085\nfrom [A]')).toBe('from');
  });

  it('give the error type of a server error, or of the client’s own failures, in the shared vocabulary', () => {
    expect(errorType(new MnemicError('x', 'Cancellation', 'CANCELLED', 0))).toBe('Cancellation/CANCELLED');
    expect(errorType(new MnemicError('x', 'Conflict', 'TX_CONFLICT_FWW', 1))).toBe('Conflict/TX_CONFLICT_FWW');
    expect(errorType(new DOMException('stop', 'AbortError'))).toBe('Cancelled');
    expect(errorType(new DOMException('late', 'TimeoutError'))).toBe('Timeout');
    expect(errorType(new MnemicConnectionError('x', 'timeout'))).toBe('Timeout');
    expect(errorType(new MnemicConnectionError('x', 'cancellation-timeout'))).toBe('Timeout');
    expect(errorType(new MnemicConnectionError('x', 'closed', { outcome: 'unknown' }))).toBe('ConnectionFailed');
    expect(errorType(new MnemicConnectionError('x', 'tls-failed'))).toBe('ConnectionFailed');
    expect(errorType(new MnemicConnectionError('x', 'io'))).toBe('ConnectionFailed');
    expect(errorType(new MnemicConnectionError('x', 'session-unusable'))).toBe('ConnectionFailed');
    expect(errorType(new MnemicConnectionError('x', 'cancelled-rows-limit'))).toBe('ConnectionFailed');
    expect(errorType(new MnemicConnectionError('x', 'request-ids-exhausted', { outcome: 'not-sent' }))).toBe('Refused');
    expect(errorType(new MnemicConnectionError('x', 'pool-closed', { outcome: 'not-sent' }))).toBe('Refused');
    expect(errorType(new MnemicError('x', 'Cancellation', 'SESSION_TERMINATED', null))).toBe('Cancellation/SESSION_TERMINATED');
    expect(errorType(new MnemicProtocolError('x'))).toBe('ProtocolFault');
    expect(errorType(new MnemicPoolExhaustedError('h', 1, 'd', 1, 10))).toBe('PoolExhausted');
    expect(errorType(new MnemicNoServerError('NO_WRITABLE_SERVER', 15_000, [], true))).toBe('NoServer');
    expect(errorType(new TypeError('not strict UTF-8'))).toBe('Refused');
    expect(errorType(new RangeError('outside INT32'))).toBe('Refused');
    expect(errorType(new Error('something else'))).toBe('_OTHER');
  });

  it('name the instrumentation scope by the package and its release', async () => {
    const { db } = await open();
    await db.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
    const pkg = JSON.parse(readFileSync(new URL('../../package.json', import.meta.url), 'utf8')) as { name: string; version: string };
    expect(spans.getFinishedSpans()[0]?.instrumentationScope).toMatchObject({ name: pkg.name, version: pkg.version });
    await db.close();
  });

  it('report a statement the application timed out, settled without a server error, as Timeout', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('FROM') ? { kind: 'hold' } : undefined);
    const query = db.query('FROM [Kit].[Ids]', undefined, { signal: AbortSignal.timeout(20) }).all();
    await new Promise((resolve) => setTimeout(resolve, 40));
    engine.release(engine.statements[0]!.requestId, { kind: 'rows', ids: [1] });
    await expect(query).rejects.toMatchObject({ name: 'TimeoutError' });
    expect(spans.getFinishedSpans()[0]?.attributes['error.type']).toBe('Timeout');
    await db.close();
  });

  it('write an IPv6 server in brackets in a server-level span’s name, and keep server.address bare', async () => {
    const db = await connect('tcp://sa:secret@[::1]:5150/', {
      transport: () => Promise.resolve(new FakeEngine().server),
      heartbeatInterval: 0,
      telemetry: { api },
    });
    await db.execute('LIST DATABASE');
    expect(spans.getFinishedSpans()[0]?.name).toBe('LIST [::1]:5150');
    expect(spans.getFinishedSpans()[0]?.attributes['server.address']).toBe('::1');
    await db.close();
  });

  it('name a server-level connection’s spans by the server’s address and port', async () => {
    const db = await connect('tcp://sa:secret@fake:5150/', {
      transport: () => Promise.resolve(new FakeEngine().server),
      heartbeatInterval: 0,
      telemetry: { api },
    });
    await db.execute('LIST DATABASE');
    expect(spans.getFinishedSpans()[0]?.name).toBe('LIST fake:5150');
    expect(spans.getFinishedSpans()[0]?.attributes['db.namespace']).toBeUndefined();
    await db.close();
  });
});
