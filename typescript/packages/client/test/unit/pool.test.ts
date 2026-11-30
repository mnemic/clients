// SPDX-License-Identifier: Apache-2.0
// The pool (connecting.md, connection pooling): exclusive leases, ResetSession on return when the session holds state, a Ping
// before reuse outside the bypass window, idle eviction, a bounded size with fair waiting and an acquire timeout, connections
// that faulted or whose session ended never reused, and a close that drains the leases.
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  createClient,
  MnemicBatchError,
  MnemicConnectionError,
  MnemicPoolExhaustedError,
  SessionState,
  type Client,
  type ClientOptions,
  type Lease,
  type PoolOptions,
} from '../../src/index.ts';
import { leasedConnection } from '../../src/client/pool.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { FakeEngine } from '../support/fake-engine.ts';
import { sessionTerminated } from '../support/server-frames.ts';

interface Pool {
  readonly client: Client;
  readonly engines: FakeEngine[];
}

function pool(options: PoolOptions = {}, extra: Partial<ClientOptions> = {}, onEngine?: (engine: FakeEngine) => void): Pool {
  const engines: FakeEngine[] = [];
  const client = createClient('tcp://sa:secret@fake:5150/kit', {
    heartbeatInterval: 0,
    ...extra,
    pool: { healthCheckBypassWindow: 0, ...options },
    transport: () => {
      const engine = new FakeEngine();
      onEngine?.(engine);
      engines.push(engine);
      return Promise.resolve(engine.server);
    },
  });
  return { client, engines };
}

afterEach(() => {
  vi.useRealTimers();
});

describe('leases', () => {
  it('open a connection on first use and reuse it once released', async () => {
    const { client, engines } = pool();
    const first = await client.acquire();
    await first.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
    await first.release();
    expect(client.stats).toMatchObject({ size: 1, idle: 1, leased: 0 });
    const second = await client.acquire();
    expect(engines).toHaveLength(1);
    await second.release();
    await client.close();
  });

  it('are exclusive: two holders never share a connection', async () => {
    const { client, engines } = pool();
    const a = await client.acquire();
    const b = await client.acquire();
    expect(engines).toHaveLength(2);
    await a.release();
    await b.release();
    await client.close();
  });

  it('report their session, ping and reset their connection, and refuse each once released, which releases once', async () => {
    const { client, engines } = pool();
    const lease = await client.acquire();
    await lease.execute('BEGIN TRANSACTION');
    expect(lease.sessionState & SessionState.Transaction).toBe(SessionState.Transaction);
    expect(lease.holdsSessionState).toBe(true);
    expect([lease.database, lease.schemaLevel, lease.serverVersion]).toEqual(['kit', 1, '1.0.0-test']);
    expect(await lease.ping()).toBeGreaterThanOrEqual(0);
    await lease.reset();
    expect(lease.holdsSessionState).toBe(false);
    expect([lease.released, lease.closed]).toEqual([false, false]);
    await lease.release();
    await lease.release();
    expect([lease.released, lease.closed]).toEqual([true, true]);
    // The connection may already be the next holder's: a lease given back reports nothing of it and sends nothing on it.
    for (const call of [
      () => lease.database,
      () => lease.serverVersion,
      () => lease.schemaLevel,
      () => lease.sessionState,
      () => lease.holdsSessionState,
      () => lease.ping(),
      () => lease.reset(),
    ]) {
      expect(call).toThrow(/lease was released/);
    }
    expect('connection' in lease).toBe(false);
    expect(engines[0]?.resets).toBe(1);
    expect(client.stats.idle).toBe(1);
    await client.close();
  });

  it('end at the end of an await using block', async () => {
    const { client } = pool();
    {
      await using lease = await client.acquire();
      expect(client.stats.leased).toBe(1);
      await lease.execute('INSERT INTO [Kit].[Ids] ([Id]: 1)');
    }
    expect(client.stats).toMatchObject({ leased: 0, idle: 1 });
    await client.close();
  });
});

describe('a transaction made through a lease', () => {
  /** A call's failure, thrown at once or rejected, as a rejected promise. */
  const later = <T>(call: () => Promise<T>): Promise<T> => Promise.resolve().then(call);
  const INSERT = (id: number): string => `INSERT INTO [Kit].[Ids] ([Id]: ${String(id)})`;

  it('sends nothing once the lease was given back, so the next holder’s session sees none of it', async () => {
    const { client, engines } = pool({ maxConnections: 1 });
    const lease = await client.acquire();
    let attempts = 0;
    let next = null as Lease | null;
    const running = lease.transaction(async (tx) => {
      attempts++;
      await tx.execute(INSERT(1));
      await lease.release();
      next = await client.acquire();
      // The next holder runs a transaction function of its own on the connection, and then holds a transaction of its own.
      await next.transaction(async (own) => {
        await own.execute(INSERT(2));
      });
      await next.execute('BEGIN TRANSACTION');
      await expect(later(() => tx.execute(INSERT(3)))).rejects.toThrow(/lease was released/);
      await expect(later(() => tx.query('FROM [Kit].[Ids]').all())).rejects.toThrow(/lease was released/);
    });
    await expect(running).rejects.toThrow(/lease was released/);
    expect(attempts).toBe(1);
    expect(engines).toHaveLength(1);
    expect(engines[0]!.resets).toBe(1);
    expect(engines[0]!.texts).toEqual(['BEGIN TRANSACTION', INSERT(1), 'BEGIN TRANSACTION', INSERT(2), 'COMMIT', 'BEGIN TRANSACTION']);
    expect(engines[0]!.inTransaction).toBe(true);
    await (next ?? expect.unreachable()).release();
    await client.close();
  });

  it('runs no further attempt once the lease was given back, and reports the failure that decided, sending no ROLLBACK', async () => {
    const { client, engines } = pool({ maxConnections: 1 });
    const lease = await client.acquire();
    engines[0]!.script = (mql) => (mql === INSERT(1) ? { kind: 'error', errorClass: 'Conflict', code: 'TX_CONFLICT_FWW' } : undefined);
    let attempts = 0;
    const running = lease.transaction(async (tx) => {
      attempts++;
      await tx.execute(INSERT(1)).catch(() => undefined);
      await lease.release();
    });
    await expect(running).rejects.toMatchObject({ code: 'TX_CONFLICT_FWW' });
    expect(attempts).toBe(1);
    const next = await client.acquire();
    await next.release();
    expect(engines).toHaveLength(1);
    expect(engines[0]!.texts).toEqual(['BEGIN TRANSACTION', INSERT(1)]);
    expect(engines[0]!.resets).toBe(1);
    await client.close();
  });

  it('never begins when the lease is given back before its BEGIN was sent', async () => {
    const { client, engines } = pool({ maxConnections: 1 });
    const lease = await client.acquire();
    let ran = false;
    const running = lease.transaction(() => {
      ran = true;
      return Promise.resolve();
    });
    await lease.release();
    await expect(running).rejects.toThrow(/lease was released/);
    expect(ran).toBe(false);
    const next = await client.acquire();
    await next.execute(INSERT(1));
    await next.release();
    expect(engines).toHaveLength(1);
    expect(engines[0]!.texts).toEqual([INSERT(1)]);
    await client.close();
  });

  it('sends no statement of a batch whose lease was given back once its BEGIN was answered, and no ROLLBACK', async () => {
    const { client, engines } = pool({ maxConnections: 1 });
    const lease = await client.acquire();
    const connection = leasedConnection(lease);
    const run = connection.run.bind(connection);
    // Another task gives the lease back as the batch's BEGIN is answered, before the batch sends its statements.
    const spy = vi.spyOn(connection, 'run').mockImplementation(async (...args: Parameters<typeof run>) => {
      const result = await run(...args);
      await lease.release();
      return result;
    });
    const failure: unknown = await lease.batch([INSERT(1), INSERT(2)]).catch((error: unknown) => error);
    spy.mockRestore();
    expect(failure).toBeInstanceOf(MnemicBatchError);
    expect((failure as MnemicBatchError).index).toBe(0);
    expect((failure as MnemicBatchError).cause).toBeInstanceOf(TypeError);
    const next = await client.acquire();
    await next.execute(INSERT(3));
    await next.release();
    expect(engines).toHaveLength(1);
    expect(engines[0]!.texts).toEqual(['BEGIN TRANSACTION', INSERT(3)]);
    expect(engines[0]!.resets).toBe(1);
    await client.close();
  });

  it('is no batch of a lease given back before its BEGIN was sent', async () => {
    const { client, engines } = pool({ maxConnections: 1 });
    const lease = await client.acquire();
    const running = lease.batch([INSERT(1), INSERT(2)]);
    await lease.release();
    const failure: unknown = await running.catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(MnemicBatchError);
    expect((failure as MnemicBatchError).index).toBe(-1);
    expect((failure as MnemicBatchError).cause).toBeInstanceOf(TypeError);
    const next = await client.acquire();
    await next.execute(INSERT(3));
    await next.release();
    expect(engines).toHaveLength(1);
    expect(engines[0]!.texts).toEqual([INSERT(3)]);
    await client.close();
  });
});

describe('returning a connection', () => {
  it('resets a session that holds state before another holder gets it', async () => {
    const { client, engines } = pool();
    const lease = await client.acquire();
    await lease.execute('BEGIN TRANSACTION');
    await lease.release();
    expect(engines[0]!.resets).toBe(1);
    const next = await client.acquire();
    expect(next.holdsSessionState).toBe(false);
    await next.release();
    expect(engines[0]!.resets).toBe(1);
    await client.close();
  });

  it('does not reset a session that held nothing', async () => {
    const { client, engines } = pool();
    const lease = await client.acquire();
    await lease.query('FROM [Kit].[Ids]').all();
    await lease.release();
    expect(engines[0]!.resets).toBe(0);
    await client.close();
  });

  it('closes a connection whose reset failed', async () => {
    const { client, engines } = pool({}, {}, (engine) => {
      const fallback = engine.server.onFrame;
      engine.server.onFrame = (frame, server) => {
        if (frame.opcode === Opcode.ResetSession) {
          server.end();
          return;
        }
        fallback(frame, server);
      };
    });
    const lease = await client.acquire();
    await lease.execute('BEGIN TRANSACTION');
    await lease.release();
    expect(client.stats.size).toBe(0);
    await (await client.acquire()).release();
    expect(engines).toHaveLength(2);
    await client.close();
  });

  it('closes a connection still running a statement instead of returning it', async () => {
    const { client, engines } = pool();
    const lease = await client.acquire();
    engines[0]!.script = () => ({ kind: 'hold' });
    const running = lease.execute('UPDATE [Kit].[Ids] SET ([N]: 1)');
    await lease.release();
    await expect(running).rejects.toBeInstanceOf(MnemicConnectionError);
    expect(client.stats.size).toBe(0);
    expect(engines[0]!.server.closed).toBe(true);
    await client.close();
  });

  it('never returns a connection that faulted', async () => {
    const { client, engines } = pool();
    const lease = await client.acquire();
    engines[0]!.server.send(Opcode.MqlOk, Uint8Array.of(99, 0, 0, 0));
    await vi.waitFor(() => {
      expect(lease.closed).toBe(true);
    });
    await lease.release();
    expect(client.stats.size).toBe(0);
    await client.close();
  });
});

describe('acquiring a connection', () => {
  it('discards an idle connection whose session the server ended, and opens another', async () => {
    const { client, engines } = pool();
    await (await client.acquire()).release();
    engines[0]!.server.send(Opcode.SessionTerminated, sessionTerminated());
    await vi.waitFor(() => {
      expect(engines[0]!.server.closed).toBe(true);
    });
    const lease = await client.acquire();
    expect(engines).toHaveLength(2);
    expect(lease.closed).toBe(false);
    await lease.release();
    await client.close();
  });

  it('probes an idle connection with a Ping, unless the server spoke within the bypass window', async () => {
    const probed = pool({ healthCheckBypassWindow: 0 });
    await (await probed.client.acquire()).release();
    await (await probed.client.acquire()).release();
    expect(probed.engines[0]!.server.framesOf(Opcode.Ping)).toHaveLength(1);
    await probed.client.close();

    const busy = pool({ healthCheckBypassWindow: 60_000 });
    await (await busy.client.acquire()).release();
    await (await busy.client.acquire()).release();
    expect(busy.engines[0]!.server.framesOf(Opcode.Ping)).toHaveLength(0);
    await busy.client.close();
  });

  it('replaces a connection that does not answer its probe in time', async () => {
    const { client, engines } = pool({ healthCheckTimeout: 20 });
    await (await client.acquire()).release();
    const silent = engines[0]!;
    const fallback = silent.server.onFrame;
    silent.server.onFrame = (frame, server) => {
      if (frame.opcode !== Opcode.Ping) {
        fallback(frame, server);
      }
    };
    const lease = await client.acquire();
    expect(engines).toHaveLength(2);
    expect(leasedConnection(lease)).not.toBe(undefined);
    await lease.release();
    await client.close();
  });

  it('waits for a released connection when the pool is full, first come first served', async () => {
    const { client, engines } = pool({ maxConnections: 1 });
    const held = await client.acquire();
    const order: string[] = [];
    const a = client.acquire().then((lease) => {
      order.push('a');
      return lease;
    });
    const b = client.acquire().then((lease) => {
      order.push('b');
      return lease;
    });
    expect(client.stats.pending).toBe(2);
    await held.release();
    const leaseA = await a;
    await leaseA.release();
    const leaseB = await b;
    await leaseB.release();
    expect(order).toEqual(['a', 'b']);
    expect(engines).toHaveLength(1);
    await client.close();
  });

  it('gives up after the acquire timeout, naming the pool, and at once when the timeout is 0', async () => {
    const waiting = pool({ maxConnections: 1, acquireTimeout: 30 });
    const held = await waiting.client.acquire();
    const refused = waiting.client.acquire();
    await expect(refused).rejects.toBeInstanceOf(MnemicPoolExhaustedError);
    await expect(refused).rejects.toMatchObject({ host: 'fake', port: 5150, database: 'kit', maxConnections: 1 });
    expect(waiting.client.stats.pending).toBe(0);
    await held.release();
    await waiting.client.close();

    const failFast = pool({ maxConnections: 1, acquireTimeout: 0 });
    const only = await failFast.client.acquire();
    await expect(failFast.client.acquire()).rejects.toBeInstanceOf(MnemicPoolExhaustedError);
    await only.release();
    await failFast.client.close();
  });

  it('stops waiting when its signal aborts', async () => {
    const { client } = pool({ maxConnections: 1 });
    const held = await client.acquire();
    const controller = new AbortController();
    const waiting = client.acquire({ signal: controller.signal });
    controller.abort(new Error('no longer needed'));
    await expect(waiting).rejects.toThrow('no longer needed');
    expect(client.stats.pending).toBe(0);
    await held.release();
    await client.close();
  });

  it('frees the room of a connection that failed to open', async () => {
    let attempts = 0;
    const engines: FakeEngine[] = [];
    const client = createClient('tcp://sa:secret@fake:5150/kit', {
      heartbeatInterval: 0,
      pool: { maxConnections: 1 },
      transport: () => {
        attempts++;
        if (attempts === 1) {
          return Promise.reject(new MnemicConnectionError('refused', 'connect-failed'));
        }
        const engine = new FakeEngine();
        engines.push(engine);
        return Promise.resolve(engine.server);
      },
    });
    await expect(client.acquire()).rejects.toMatchObject({ reason: 'connect-failed' });
    expect(client.stats.size).toBe(0);
    await (await client.acquire()).release();
    expect(engines).toHaveLength(1);
    await client.close();
  });
});

describe('eviction', () => {
  it('closes connections idle longer than the idle timeout', async () => {
    const { client, engines } = pool({ idleTimeout: 20, evictionInterval: 10 });
    await (await client.acquire()).release();
    await vi.waitFor(() => {
      expect(client.stats.size).toBe(0);
    });
    expect(engines[0]!.server.closed).toBe(true);
    await client.close();
  });
});

describe('closing the client', () => {
  it('refuses waiters, closes idle connections and waits for leased ones to be released', async () => {
    const { client, engines } = pool({ maxConnections: 1 });
    await (await client.acquire()).release();
    const held = await client.acquire();
    const waiting = client.acquire();
    let closed = false;
    const closing = client.close().then(() => {
      closed = true;
    });
    await expect(waiting).rejects.toMatchObject({ reason: 'pool-closed' });
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(closed).toBe(false);
    await held.release();
    await closing;
    expect(engines[0]!.server.closed).toBe(true);
    await expect(client.acquire()).rejects.toMatchObject({ reason: 'pool-closed' });
  });
});

describe('closing while a connection comes back', () => {
  it('closes a connection whose reset was still running when the client closed, rather than keeping it idle', async () => {
    const { client, engines } = pool();
    const lease = await client.acquire();
    await lease.execute('BEGIN TRANSACTION');
    const releasing = lease.release();
    const closing = client.close();
    await Promise.all([releasing, closing]);
    expect(engines[0]!.resets).toBe(1);
    expect(engines[0]!.server.closed).toBe(true);
    expect(client.stats).toMatchObject({ size: 0, idle: 0, leased: 0 });
  });
});

describe('the client’s own calls', () => {
  it('lease a connection per call and give it back when the answer ends', async () => {
    const { client, engines } = pool();
    const result = client.query('FROM [Kit].[Ids]');
    expect(await result.all()).toEqual([{ Id: 1 }]);
    await vi.waitFor(() => {
      expect(client.stats).toMatchObject({ leased: 0, idle: 1 });
    });
    expect(await client.execute('INSERT INTO [Kit].[Ids] ([Id]: 2)')).toMatchObject({ affectedCount: 1n });
    expect(client.stats).toMatchObject({ leased: 0, idle: 1 });
    expect(engines).toHaveLength(1);
    await client.close();
  });

  it('give back the connection of a query left early', async () => {
    const { client, engines } = pool();
    engines.length = 0;
    const result = client.query('FROM [Kit].[Ids]');
    for await (const row of result) {
      expect(row).toEqual({ Id: 1 });
      break;
    }
    await vi.waitFor(() => {
      expect(client.stats.leased).toBe(0);
    });
    await client.close();
  });

  it('refuse bad pool options when the client is made', () => {
    expect(() => createClient('tcp://sa:x@fake:5150/kit', { pool: { maxConnections: 0 } })).toThrow(RangeError);
    expect(() => createClient('tcp://sa:x@fake:5150/kit', { pool: { acquireTimeout: -1 } })).toThrow(RangeError);
    expect(() => createClient('tcp://fake:5150/kit')).toThrow(TypeError);
  });
});
