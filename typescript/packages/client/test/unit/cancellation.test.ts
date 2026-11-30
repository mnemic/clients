// SPDX-License-Identifier: Apache-2.0
// Cancelling a statement with an AbortSignal (requests.md, cancellation): a statement not yet sent is never sent, a sent one
// gets a CancelRequest, and its own answer settles it, so a statement that completed is reported, never cancelled. A cancelled
// statement unanswered within the grace closes the connection.
import { describe, expect, it } from 'vitest';
import { connect, MnemicConnectionError, MnemicError, type Connection } from '../../src/index.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { FakeEngine } from '../support/fake-engine.ts';
import { ID_SCHEMA, idRow, resultSchema, row } from '../support/server-frames.ts';

async function open(engine = new FakeEngine(), cancellationGrace = 5_000): Promise<{ db: Connection; engine: FakeEngine }> {
  const db = await connect('tcp://sa:secret@fake:5150/kit', {
    transport: () => Promise.resolve(engine.server),
    heartbeatInterval: 0,
    cancellationGrace,
  });
  return { db, engine };
}

function isAbort(error: unknown): boolean {
  return error instanceof Error && error.name === 'AbortError';
}

describe('a statement cancelled before it is sent', () => {
  it('is refused with the signal’s reason, and nothing is written', async () => {
    const { db, engine } = await open();
    const controller = new AbortController();
    controller.abort();
    await expect(db.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)', undefined, { signal: controller.signal })).rejects.toSatisfy(isAbort);
    await expect(db.query('FROM [Kit].[Ids]', undefined, { signal: controller.signal }).all()).rejects.toSatisfy(isAbort);
    expect(engine.statements).toHaveLength(0);
    await db.close();
  });

  it('is withdrawn from the pending window, never written and never cancelled on the server', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'hold' });
    const held = Array.from({ length: 64 }, (_, i) => db.execute(`UPDATE [Kit].[Ids] SET ([N]: ${i})`));
    const controller = new AbortController();
    const waiting = db.execute('INSERT INTO [Kit].[Ids] ([Id]: 65)', undefined, { signal: controller.signal });
    controller.abort(new Error('changed my mind'));
    await expect(waiting).rejects.toThrow('changed my mind');
    expect(engine.statements).toHaveLength(64);
    expect(engine.server.framesOf(Opcode.CancelRequest)).toHaveLength(0);
    for (const { requestId } of [...engine.statements]) {
      engine.release(requestId, { kind: 'ok' });
    }
    await Promise.all(held);
    expect(engine.statements).toHaveLength(64);
    await db.close();
  });
});

describe('a statement cancelled after it is sent', () => {
  it('sends one CancelRequest and reports a write that completed as its result', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'hold' });
    const controller = new AbortController();
    const write = db.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)', undefined, { signal: controller.signal });
    controller.abort();
    controller.abort();
    expect(engine.cancelled).toEqual([engine.statements[0]!.requestId]);
    engine.release(engine.statements[0]!.requestId, { kind: 'ok', affected: 1n });
    await expect(write).resolves.toMatchObject({ kind: 'affected', affectedCount: 1n });
    await db.close();
  });

  it('rejects with the signal’s reason when the server answers with a Cancellation error', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'hold' });
    const controller = new AbortController();
    const write = db.execute('UPDATE [Kit].[Ids] SET ([N]: 1)', undefined, { signal: controller.signal });
    controller.abort();
    engine.release(engine.statements[0]!.requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' });
    await expect(write).rejects.toSatisfy(isAbort);
    expect(db.closed).toBe(false);
    await db.close();
  });

  it('reports an error of any other class as that error', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'hold' });
    const controller = new AbortController();
    const write = db.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)', undefined, { signal: controller.signal });
    controller.abort();
    engine.release(engine.statements[0]!.requestId, { kind: 'error', errorClass: 'User', code: 'UNIQUE_VIOLATION' });
    await expect(write).rejects.toMatchObject({ name: 'MnemicError', code: 'UNIQUE_VIOLATION' });
    await db.close();
  });

  it('streams the rows of a statement that completed, such as a RETURNING', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'hold' });
    const controller = new AbortController();
    const result = db.query('INSERT INTO [Kit].[Ids] ([Id]: 1) RETURNING [Id]', undefined, { signal: controller.signal });
    controller.abort();
    engine.release(engine.statements[0]!.requestId, {
      kind: 'rows',
      ids: Array.from({ length: 3000 }, (_, i) => i),
      statementOutcome: true,
    });
    const rows = await result.all();
    expect(rows).toHaveLength(3000);
    expect(await result.summary()).toMatchObject({ statementOutcome: true });
    await db.close();
  });

  it('discards a query’s rows and rejects with the reason when they are no statement’s outcome', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'hold' });
    const controller = new AbortController();
    const result = db.query('FROM [Kit].[Ids]', undefined, { signal: controller.signal });
    const reading = result.all();
    controller.abort();
    engine.release(engine.statements[0]!.requestId, { kind: 'rows', ids: [1, 2, 3], statementOutcome: false });
    await expect(reading).rejects.toSatisfy(isAbort);
    await db.close();
  });

  it('holds back the rows that arrive after the cancel until the answer says what they are', async () => {
    const { db, engine } = await open();
    engine.script = () => ({ kind: 'hold' });
    const controller = new AbortController();
    const result = db.query('FROM [Kit].[Ids]', undefined, { signal: controller.signal });
    const iterator = result[Symbol.asyncIterator]();
    const first = iterator.next();
    controller.abort();
    engine.release(engine.statements[0]!.requestId, { kind: 'rows', ids: [7], statementOutcome: false });
    await expect(first).rejects.toSatisfy(isAbort);
    await db.close();
  });

  it('closes the connection when the cancelled statement is not answered within the grace', async () => {
    const { db, engine } = await open(new FakeEngine(), 30);
    engine.script = () => ({ kind: 'hold' });
    const controller = new AbortController();
    const cancelled = db.execute('UPDATE [Kit].[Ids] SET ([N]: 1)', undefined, { signal: controller.signal });
    const other = db.execute('UPDATE [Kit].[Ids] SET ([N]: 2)');
    controller.abort();
    await expect(cancelled).rejects.toMatchObject({ name: 'MnemicConnectionError', reason: 'cancellation-timeout', outcome: 'unknown' });
    await expect(other).rejects.toBeInstanceOf(MnemicConnectionError);
    expect(db.closed).toBe(true);
    await db.close();
  });

  it('changes nothing once the answer arrived', async () => {
    const { db, engine } = await open();
    const controller = new AbortController();
    await db.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)', undefined, { signal: controller.signal });
    controller.abort();
    expect(engine.cancelled).toEqual([]);
    expect(await db.execute('INSERT INTO [Kit].[Ids] ([Id]: 2)')).toMatchObject({ affectedCount: 1n });
    await db.close();
  });

  it('leaves the connection usable after a cancellation the server answered', async () => {
    const { db, engine } = await open();
    engine.script = (_, index) => (index === 0 ? { kind: 'hold' } : undefined);
    const controller = new AbortController();
    const cancelled = db.query('FROM [Kit].[Ids]', undefined, { signal: controller.signal }).all();
    controller.abort();
    engine.release(engine.statements[0]!.requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED' });
    await expect(cancelled).rejects.toSatisfy(isAbort);
    expect(await db.query('FROM [Kit].[Ids]').all()).toEqual([{ Id: 1 }]);
    expect(db.reusable).toBe(true);
    await db.close();
  });
});

describe('rows held after a cancel', () => {
  it('close the connection once they pass the bound, since what the statement did is then unknown', async () => {
    const engine = new FakeEngine();
    const db = await connect('tcp://sa:secret@fake:5150/kit', {
      transport: () => Promise.resolve(engine.server),
      heartbeatInterval: 0,
      cancelledRowsLimit: 12,
    });
    engine.script = (text) => (text.startsWith('FROM') ? { kind: 'hold' } : undefined);
    const controller = new AbortController();
    const rows = db.query('FROM [Kit].[Ids]', undefined, { signal: controller.signal }).all();
    await new Promise((resolve) => setTimeout(resolve, 5));
    controller.abort(new Error('left'));
    await new Promise((resolve) => setTimeout(resolve, 5));
    // Each row is a 5-byte document: three of them pass a bound of 12 bytes before the answer ends.
    engine.release(engine.statements[0]!.requestId, { kind: 'rows', ids: [1, 2, 3] });
    await expect(rows).rejects.toMatchObject({ name: 'MnemicConnectionError', reason: 'cancelled-rows-limit', outcome: 'unknown' });
    expect(db.closed).toBe(true);
  });

  it('count the rows received before the cancel and still unread toward the bound, since none of them was delivered', async () => {
    const engine = new FakeEngine();
    const db = await connect('tcp://sa:secret@fake:5150/kit', {
      transport: () => Promise.resolve(engine.server),
      heartbeatInterval: 0,
      cancelledRowsLimit: 12,
    });
    engine.script = (text) => (text.startsWith('FROM') ? { kind: 'hold' } : undefined);
    const controller = new AbortController();
    const stream = db.query('FROM [Kit].[Ids]', undefined, { signal: controller.signal });
    await new Promise((resolve) => setTimeout(resolve, 5));
    const { requestId } = engine.statements[0]!;
    engine.server.send(Opcode.ResultSchema, resultSchema(requestId, ID_SCHEMA));
    engine.server.send(Opcode.Row, row(requestId, idRow(1)));
    engine.server.send(Opcode.Row, row(requestId, idRow(2)));
    await new Promise((resolve) => setTimeout(resolve, 5));
    controller.abort(new Error('left'));
    await new Promise((resolve) => setTimeout(resolve, 5));
    // Two 5-byte rows nobody read before the cancel and one after it pass a bound of 12 bytes, though one alone does not.
    engine.server.send(Opcode.Row, row(requestId, idRow(3)));
    await expect(stream.all()).rejects.toMatchObject({ name: 'MnemicConnectionError', reason: 'cancelled-rows-limit' });
    expect(db.closed).toBe(true);
  });

  it('are held up to 1 MiB by default, within which the answer settles the cancellation', async () => {
    const { db, engine } = await open();
    engine.script = (text) => (text.startsWith('FROM') ? { kind: 'hold' } : undefined);
    const controller = new AbortController();
    const rows = db.query('FROM [Kit].[Ids]', undefined, { signal: controller.signal }).all();
    await new Promise((resolve) => setTimeout(resolve, 5));
    controller.abort(new Error('left'));
    await new Promise((resolve) => setTimeout(resolve, 5));
    engine.release(engine.statements[0]!.requestId, { kind: 'rows', ids: [1, 2, 3] });
    await expect(rows).rejects.toThrow('left');
    expect(db.closed).toBe(false);
    await db.close();
  });
});

describe('reset', () => {
  it('sends ResetSession and clears what the session held', async () => {
    const { db, engine } = await open();
    await db.execute('BEGIN TRANSACTION');
    expect(db.holdsSessionState).toBe(true);
    await db.reset();
    expect(engine.resets).toBe(1);
    expect(db.holdsSessionState).toBe(false);
    expect(db.reusable).toBe(true);
    await db.close();
  });

  it('leaves a connection whose reset failed unusable', async () => {
    const engine = new FakeEngine();
    const { db } = await open(engine);
    const fallback = engine.server.onFrame;
    engine.server.onFrame = (frame, server) => {
      if (frame.opcode === Opcode.ResetSession) {
        server.send(Opcode.Error, errorFrame(frame.payload));
        return;
      }
      fallback(frame, server);
    };
    await expect(db.reset()).rejects.toBeInstanceOf(MnemicError);
    expect(db.reusable).toBe(false);
    await db.close();
  });
});

function errorFrame(payload: Uint8Array): Uint8Array {
  const id = new DataView(payload.buffer, payload.byteOffset).getUint32(0, true);
  const message = new TextEncoder().encode('gone');
  const code = new TextEncoder().encode('SESSION_TERMINATED');
  const out = new Uint8Array(4 + 1 + 2 + message.length + 1 + 1 + code.length);
  const view = new DataView(out.buffer);
  view.setUint32(0, id, true);
  view.setUint16(5, message.length, true);
  out.set(message, 7);
  out[7 + message.length] = 3;
  out[8 + message.length] = code.length;
  out.set(code, 9 + message.length);
  return out;
}
