// SPDX-License-Identifier: Apache-2.0
// The public connection over an in-memory transport: the handshake, streaming with backpressure, leaving a result early,
// execute, failures, termination, closing, the heartbeat and the open deadline.
import { afterEach, describe, expect, it, vi } from 'vitest';
import { connect, mql, MnemicConnectionError, MnemicError, MnemicProtocolError, type Connection } from '../../src/index.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import type { Frame } from '../../src/protocol/framer.ts';
import { FakeServer, requestIdOf } from '../support/fake-server.ts';
import { errorBody, ID_SCHEMA, idRow, mqlOk, resultEnd, resultSchema, row, sessionTerminated } from '../support/server-frames.ts';

const URL_TEXT = 'tcp://sa:secret@fake:5150/kit';

async function open(server = new FakeServer(), heartbeatInterval = 0): Promise<{ db: Connection; server: FakeServer }> {
  const db = await connect(URL_TEXT, { transport: () => Promise.resolve(server), heartbeatInterval });
  return { db, server };
}

/** Answers each ExecuteMql with the given rows of ID_SCHEMA and a ResultEnd. */
function answerWithRows(server: FakeServer, ids: (mql: string) => number[]): void {
  const fallback = server.onFrame;
  server.onFrame = (f: Frame, s: FakeServer) => {
    if (f.opcode !== Opcode.ExecuteMql) {
      fallback(f, s);
      return;
    }
    const id = requestIdOf(f.payload);
    const text = new TextDecoder().decode(
      f.payload.subarray(9, 9 + new DataView(f.payload.buffer, f.payload.byteOffset).getInt32(5, true)),
    );
    s.send(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA));
    for (const value of ids(text)) {
      s.send(Opcode.Row, row(id, idRow(value)));
    }
    s.send(Opcode.ResultEnd, resultEnd(id));
  };
}

afterEach(() => {
  vi.useRealTimers();
});

describe('connect', () => {
  it('sends the URL’s database and credentials and resolves once the server accepted them', async () => {
    const { db, server } = await open();
    const [connectFrame] = server.framesOf(Opcode.Connect);
    expect(new TextDecoder().decode(connectFrame!.payload)).toContain('kit');
    expect(db.serverVersion).toBe('1.0.0-test');
    expect(db.schemaLevel).toBe(1);
    expect(db.database).toBe('kit');
    await db.close();
  });

  it('throws the server’s refusal and closes the transport', async () => {
    const server = new FakeServer();
    server.onFrame = (f, s) => {
      s.send(Opcode.Error, errorBody(requestIdOf(f.payload), 0, 'Authentication failed.', 'User', 'AUTHENTICATION_FAILED'));
    };
    const opening = connect(URL_TEXT, { transport: () => Promise.resolve(server) });
    await expect(opening).rejects.toMatchObject({ name: 'MnemicError', errorClass: 'User', code: 'AUTHENTICATION_FAILED' });
    expect(server.closed).toBe(true);
  });

  it('gives up after its timeout when the Connect is never answered', async () => {
    const server = new FakeServer();
    server.onFrame = () => undefined;
    await expect(connect(URL_TEXT, { transport: () => Promise.resolve(server), connectTimeout: 30 })).rejects.toMatchObject({
      reason: 'timeout',
    });
    expect(server.closed).toBe(true);
  });

  it('stops when its signal aborts', async () => {
    const server = new FakeServer();
    server.onFrame = () => undefined;
    const controller = new AbortController();
    const opening = connect(URL_TEXT, { transport: () => Promise.resolve(server), signal: controller.signal });
    controller.abort(new Error('stop'));
    await expect(opening).rejects.toThrow('stop');
  });

  it('refuses bad options before it opens anything', async () => {
    const transport = vi.fn<() => Promise<FakeServer>>();
    await expect(connect('tcp://fake:5150/kit', { transport })).rejects.toThrow(TypeError);
    await expect(connect('tcps://sa:x@fake:5150/kit', { transport, tls: { fingerprint: 'abc' } })).rejects.toThrow(TypeError);
    await expect(connect(URL_TEXT, { transport, tls: {} })).rejects.toThrow(TypeError);
    await expect(connect(URL_TEXT, { transport, heartbeatInterval: -1 })).rejects.toThrow(RangeError);
    expect(transport).not.toHaveBeenCalled();
  });
});

describe('query', () => {
  it('streams the rows and reports the schema and the end', async () => {
    const { db, server } = await open();
    answerWithRows(server, () => [1, 2, 3]);
    const result = db.query(mql`FROM [Kit].[Ids] WHERE [Id] > ${0}`);
    const ids: unknown[] = [];
    for await (const r of result) {
      ids.push(r['Id']);
    }
    expect(ids).toEqual([1, 2, 3]);
    expect((await result.schema())?.fields.map((f) => f.name)).toEqual(['Id']);
    expect(await result.summary()).toMatchObject({ kind: 'rows', statementOutcome: false, totalCount: null });
    await db.close();
  });

  it('reports a statement answered without rows', async () => {
    const { db, server } = await open();
    server.onFrame = (f, s) => {
      s.send(Opcode.MqlOk, mqlOk(requestIdOf(f.payload), { affectedCount: 2n, message: '2 document(s) affected.' }));
    };
    const result = db.query('DELETE FROM [Kit].[Ids]');
    expect(await result.all()).toEqual([]);
    expect(await result.schema()).toBeNull();
    expect(await result.summary()).toMatchObject({ kind: 'affected', affectedCount: 2n });
    await db.close();
  });

  it('throws an Error that ends the answer and discards the rows not yet read', async () => {
    const { db, server } = await open();
    server.onFrame = (f, s) => {
      const id = requestIdOf(f.payload);
      s.send(Opcode.ResultSchema, resultSchema(id, ID_SCHEMA));
      s.send(Opcode.Row, row(id, idRow(1)));
      s.send(Opcode.Error, errorBody(id, 0, 'Out of memory.', 'ResourcePressure', 'MEMORY_BUDGET_EXCEEDED'));
    };
    const result = db.query('FROM [Kit].[Ids]');
    await expect(result.all()).rejects.toMatchObject({ errorClass: 'ResourcePressure', code: 'MEMORY_BUDGET_EXCEEDED' });
    await expect(result.summary()).rejects.toBeInstanceOf(MnemicError);
    await db.close();
  });

  it('cancels the rest of the answer when the reader leaves early, and the connection carries on', async () => {
    const { db, server } = await open();
    answerWithRows(server, (text) => (text.includes('Many') ? Array.from({ length: 100 }, (_, i) => i) : [42]));
    for await (const r of db.query('FROM [Kit].[Many]')) {
      expect(r['Id']).toBe(0);
      break;
    }
    expect(server.framesOf(Opcode.CancelRequest)).toHaveLength(1);
    expect(await db.query('FROM [Kit].[One]').all()).toEqual([{ Id: 42 }]);
    await db.close();
  });

  it('stops reading while a result’s buffer is full, and reads on as it drains', async () => {
    const { db, server } = await open();
    answerWithRows(server, () => Array.from({ length: 5000 }, (_, i) => i));
    const result = db.query('FROM [Kit].[Many]');
    await vi.waitFor(() => {
      expect(server.reads).toBeGreaterThan(1000);
    });
    await new Promise((resolve) => setTimeout(resolve, 20));
    const readsWhileFull = server.reads;
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(server.reads).toBe(readsWhileFull);
    expect(server.unread).toBeGreaterThan(3000);
    let count = 0;
    for await (const r of result) {
      expect(r['Id']).toBe(count);
      count++;
    }
    expect(count).toBe(5000);
    await db.close();
  });

  it('delivers an encoding refusal through the result, writing nothing', async () => {
    const { db, server } = await open();
    const before = server.received.length;
    const result = db.query('FROM [Kit].[Ids] WHERE [Name] = @name', { name: '\uD800' });
    await expect(result.all()).rejects.toThrow(TypeError);
    expect(server.received.length).toBe(before);
    await db.close();
  });

  it('gives each of two calls that wait for a row its own', async () => {
    const { db, server } = await open();
    let requestId = 0;
    const fallback = server.onFrame;
    server.onFrame = (f: Frame, s: FakeServer) => {
      if (f.opcode === Opcode.ExecuteMql) {
        requestId = requestIdOf(f.payload);
      } else {
        fallback(f, s);
      }
    };
    const rows = db.query('FROM [Kit].[Ids]')[Symbol.asyncIterator]();
    const waiting = Promise.all([rows.next(), rows.next(), rows.next()]);
    await vi.waitUntil(() => requestId !== 0);
    server.send(Opcode.ResultSchema, resultSchema(requestId, ID_SCHEMA));
    server.send(Opcode.Row, row(requestId, idRow(1)));
    server.send(Opcode.Row, row(requestId, idRow(2)));
    server.send(Opcode.ResultEnd, resultEnd(requestId));
    expect(await waiting).toMatchObject([{ value: { Id: 1 } }, { value: { Id: 2 } }, { done: true }]);
    await db.close();
  });

  it('refuses a second iteration of one result', async () => {
    const { db, server } = await open();
    answerWithRows(server, () => [1]);
    const result = db.query('FROM [Kit].[Ids]');
    await result.all();
    expect(() => result[Symbol.asyncIterator]()).toThrow(TypeError);
    await db.close();
  });

  it('refuses parameters beside an mql statement', async () => {
    const { db } = await open();
    const untyped = db.execute.bind(db) as (...args: unknown[]) => Promise<unknown>;
    await expect(untyped(mql`FROM [Kit].[Ids]`, {}, {})).rejects.toThrow(TypeError);
    await db.close();
  });
});

describe('execute', () => {
  it('returns the kind, the exact affected count and the transaction identifier', async () => {
    const { db, server } = await open();
    server.onFrame = (f, s) => {
      s.send(
        Opcode.MqlOk,
        mqlOk(requestIdOf(f.payload), { sessionState: 1, txId: '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13', message: 'Transaction started.' }),
      );
    };
    const result = await db.execute('BEGIN TRANSACTION');
    expect(result).toMatchObject({
      kind: 'done',
      affectedCount: null,
      txId: '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13',
      sessionState: 1,
      rows: [],
    });
    expect(db.sessionState).toBe(1);
    expect(db.holdsSessionState).toBe(true);
    await db.close();
  });

  it('collects the rows of an answer with rows', async () => {
    const { db, server } = await open();
    answerWithRows(server, () => [5, 6]);
    const result = await db.execute('INSERT INTO [Kit].[Ids] ([Id]: 5) RETURNING [Id]');
    expect(result.kind).toBe('rows');
    expect(result.rows).toEqual([{ Id: 5 }, { Id: 6 }]);
    await db.close();
  });

  it('pipelines statements and settles each with its own answer', async () => {
    const { db, server } = await open();
    server.onFrame = (f, s) => {
      if (f.opcode === Opcode.ExecuteMql) {
        s.send(Opcode.MqlOk, mqlOk(requestIdOf(f.payload), { affectedCount: BigInt(requestIdOf(f.payload)) }));
      }
    };
    const results = await Promise.all([db.execute('A'), db.execute('B'), db.execute('C')]);
    expect(results.map((r) => r.affectedCount)).toEqual([2n, 3n, 4n]);
    await db.close();
  });
});

describe('failures', () => {
  it('fail every pending request with the protocol fault, and every later one', async () => {
    const { db, server } = await open();
    server.onFrame = () => undefined;
    const pending = db.execute('A');
    server.send(Opcode.MqlOk, mqlOk(99));
    await expect(pending).rejects.toBeInstanceOf(MnemicProtocolError);
    await expect(pending).rejects.toMatchObject({ outcome: 'unknown' });
    expect(db.closed).toBe(true);
    await expect(db.execute('B')).rejects.toBeInstanceOf(MnemicProtocolError);
    await vi.waitFor(() => {
      expect(server.closed).toBe(true);
    });
    await db.close();
  });

  it('fail every request with the SessionTerminated notice', async () => {
    const { db, server } = await open();
    server.onFrame = () => undefined;
    const pending = db.execute('A');
    server.send(Opcode.SessionTerminated, sessionTerminated('The session was terminated: database was dropped.'));
    await expect(pending).rejects.toMatchObject({ errorClass: 'Cancellation', code: 'SESSION_TERMINATED' });
    await expect(db.query('B').all()).rejects.toMatchObject({ code: 'SESSION_TERMINATED' });
    await db.close();
  });

  it('fail pending requests when the server closes the stream', async () => {
    const { db, server } = await open();
    server.onFrame = () => undefined;
    const pending = db.execute('A');
    server.end();
    await expect(pending).rejects.toMatchObject({ name: 'MnemicConnectionError', outcome: 'unknown' });
    await db.close();
  });

  it('fail pending requests when the socket fails', async () => {
    const { db, server } = await open();
    server.onFrame = () => undefined;
    const pending = db.execute('A');
    server.fail(new MnemicConnectionError('reset by peer', 'io'));
    await expect(pending).rejects.toMatchObject({ reason: 'io' });
    await db.close();
  });
});

describe('close', () => {
  it('fails what is pending, closes the transport and refuses later requests', async () => {
    const { db, server } = await open();
    server.onFrame = () => undefined;
    const pending = db.execute('A');
    const streaming = db.query('B');
    await db.close();
    await expect(pending).rejects.toMatchObject({ name: 'MnemicConnectionError', reason: 'closed', outcome: 'unknown' });
    await expect(streaming.all()).rejects.toBeInstanceOf(MnemicConnectionError);
    expect(server.closed).toBe(true);
    await expect(db.execute('C')).rejects.toMatchObject({ outcome: 'not-sent' });
    await db.close();
  });

  it('runs at the end of an await using block', async () => {
    const server = new FakeServer();
    {
      await using db = await connect(URL_TEXT, { transport: () => Promise.resolve(server), heartbeatInterval: 0 });
      expect(db.closed).toBe(false);
    }
    expect(server.closed).toBe(true);
  });
});

describe('the heartbeat', () => {
  it('sends a Ping after the interval without writing anything', async () => {
    vi.useFakeTimers();
    const { db, server } = await open(new FakeServer(), 1000);
    expect(server.framesOf(Opcode.Ping)).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(999);
    expect(server.framesOf(Opcode.Ping)).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(2);
    expect(server.framesOf(Opcode.Ping)).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1001);
    expect(server.framesOf(Opcode.Ping)).toHaveLength(2);
    vi.useRealTimers();
    await db.close();
  });

  it('measures a round trip with ping()', async () => {
    const { db } = await open();
    const milliseconds = await db.ping();
    expect(milliseconds).toBeGreaterThanOrEqual(0);
    await db.close();
  });
});
