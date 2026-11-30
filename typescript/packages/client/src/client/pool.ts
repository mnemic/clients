// SPDX-License-Identifier: Apache-2.0
// A pool of connections to one server, database, user and TLS setup, leased one caller at a time (connecting.md, connection
// pooling): a returned connection is reset when its session holds state, probed with a Ping before reuse unless the server spoke
// recently, evicted when idle too long, and never reused once it faulted or its session ended.
import { MnemicConnectionError } from '../errors.ts';
import type { Parameters, Row } from '../values/value.ts';
import { abortReason, isAbortOf } from './abort.ts';
import {
  checkDuration,
  openConnection,
  resolveSettings,
  resolveStatement,
  unref,
  type ConnectionSettings,
  type ConnectOptions,
  type Connection,
  type RuntimeDefaults,
} from './connection.ts';
import type { ExecuteResult, QueryOptions, QueryResult, ResultSummary } from './results.ts';
import type { ResultSchema } from '../protocol/schema.ts';
import { Statement, statementText } from './statement.ts';
import { checkSubscribe, type SubscribeOptions, type Subscription } from './subscription.ts';
import {
  batchTexts,
  beginText,
  leaseReleased,
  retryTransaction,
  runBatch,
  runTransaction,
  type BatchOptions,
  type BatchStatement,
  type Transaction,
  type TransactionOptions,
} from './transaction.ts';
import type { Operation, PoolTelemetry, Telemetry } from './telemetry.ts';

/** How a client's pool sizes, checks and retires its connections. */
export interface PoolOptions {
  /** The most connections the pool holds, leased and idle together; 16 by default. */
  readonly maxConnections?: number;
  /** Milliseconds an idle connection is kept before it is closed; 300,000 by default, and 0 keeps it. */
  readonly idleTimeout?: number;
  /** Milliseconds an acquire waits for a connection when all are leased; 10,000 by default, and 0 fails at once. */
  readonly acquireTimeout?: number;
  /** Whether an idle connection is probed with a `Ping` before it is leased; `true` by default. */
  readonly healthCheckOnAcquire?: boolean;
  /** Milliseconds after the server last sent anything within which a connection is leased without a probe; 500 by default. */
  readonly healthCheckBypassWindow?: number;
  /** Milliseconds a probe's `Pong` may take before the connection is replaced; 2,000 by default. */
  readonly healthCheckTimeout?: number;
  /** Milliseconds between passes that close idle and ended connections; 60,000 by default. */
  readonly evictionInterval?: number;
  /** Milliseconds a returned connection's `ResetSession` may take before the connection is closed; 5,000 by default. */
  readonly resetTimeout?: number;
}

/** How `createClient` connects and pools. */
export interface ClientOptions extends ConnectOptions {
  readonly pool?: PoolOptions;
}

/** A snapshot of a pool's connections. */
export interface PoolStats {
  /** Connections the pool holds: idle, leased, opening and being returned. */
  readonly size: number;
  readonly idle: number;
  readonly leased: number;
  /** Acquires waiting for a connection. */
  readonly pending: number;
  readonly maxConnections: number;
}

/** No connection became free within the acquire timeout: the pool's connections are all leased. Nothing reached the server. */
export class MnemicPoolExhaustedError extends Error {
  override readonly name: string = 'MnemicPoolExhaustedError';
  readonly host: string;
  readonly port: number;
  readonly database: string;
  readonly maxConnections: number;
  /** Milliseconds the acquire waited. */
  readonly waited: number;

  constructor(host: string, port: number, database: string, maxConnections: number, waited: number) {
    super(`All ${maxConnections} connections to ${host}:${port}/${database} stayed leased for the ${waited} ms the acquire waited.`);
    this.host = host;
    this.port = port;
    this.database = database;
    this.maxConnections = maxConnections;
    this.waited = waited;
  }
}

interface ResolvedPoolOptions {
  readonly maxConnections: number;
  readonly idleTimeout: number;
  readonly acquireTimeout: number;
  readonly healthCheckOnAcquire: boolean;
  readonly healthCheckBypassWindow: number;
  readonly healthCheckTimeout: number;
  readonly evictionInterval: number;
  readonly resetTimeout: number;
}

function resolvePool(options: PoolOptions | undefined): ResolvedPoolOptions {
  const resolved = {
    maxConnections: options?.maxConnections ?? 16,
    idleTimeout: options?.idleTimeout ?? 300_000,
    acquireTimeout: options?.acquireTimeout ?? 10_000,
    healthCheckOnAcquire: options?.healthCheckOnAcquire ?? true,
    healthCheckBypassWindow: options?.healthCheckBypassWindow ?? 500,
    healthCheckTimeout: options?.healthCheckTimeout ?? 2_000,
    evictionInterval: options?.evictionInterval ?? 60_000,
    resetTimeout: options?.resetTimeout ?? 5_000,
  };
  if (!Number.isInteger(resolved.maxConnections) || resolved.maxConnections < 1) {
    throw new RangeError('pool.maxConnections must be an integer of 1 or more.');
  }
  checkDuration(resolved.idleTimeout, 'pool.idleTimeout', true);
  checkDuration(resolved.acquireTimeout, 'pool.acquireTimeout', true);
  checkDuration(resolved.healthCheckBypassWindow, 'pool.healthCheckBypassWindow', true);
  checkDuration(resolved.healthCheckTimeout, 'pool.healthCheckTimeout', false);
  checkDuration(resolved.evictionInterval, 'pool.evictionInterval', false);
  checkDuration(resolved.resetTimeout, 'pool.resetTimeout', false);
  return resolved;
}

/** A connection handed to an acquire, reserved as leased already, and whether it was opened for it. */
interface Handed {
  readonly connection: Connection;
  readonly fresh: boolean;
}

interface Waiter {
  readonly started: number;
  readonly resolve: (handed: Handed) => void;
  readonly reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout> | null;
  readonly signal: AbortSignal | undefined;
  onAbort: (() => void) | null;
}

function within<T>(promise: Promise<T>, milliseconds: number): Promise<T | 'timeout'> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeout = new Promise<'timeout'>((resolve) => {
    timer = unref(
      setTimeout(() => {
        resolve('timeout');
      }, milliseconds),
    );
  });
  return Promise.race([promise, timeout]).finally(() => {
    clearTimeout(timer);
  });
}

/**
 * A client of one Mnemic server: a pool of connections for one URL and one set of options, so every connection it leases has
 * the same server, database, user and TLS setup. `query`, `execute`, `transaction` and `batch` lease a connection for one call;
 * `acquire` leases one for several.
 */
export class Client implements AsyncDisposable {
  readonly #settings: ConnectionSettings;
  readonly #pool: ResolvedPoolOptions;
  readonly #idle: { readonly connection: Connection; readonly since: number }[] = [];
  readonly #leased = new Set<Connection>();
  readonly #waiters: Waiter[] = [];
  readonly #closings = new Set<Promise<void>>();
  #opening = 0;
  #returning = 0;
  /** The leases the client's own subscriptions hold, which closing the client gives back, ending the subscriptions. */
  readonly #subscriptionLeases = new Set<Lease>();
  #evictor: ReturnType<typeof setInterval> | null = null;
  #closing: Promise<void> | null = null;
  #drained: (() => void) | null = null;
  #telemetry: PoolTelemetry | null = null;
  readonly #leasedAt = new Map<Connection, number>();

  /** @internal Use `createClient`. */
  constructor(settings: ConnectionSettings, pool: ResolvedPoolOptions, poolName: string | undefined) {
    this.#settings = settings;
    this.#pool = pool;
    const { host, port, database } = settings.target;
    void settings.telemetry.then((telemetry) => {
      if (telemetry !== null && this.#closing === null) {
        this.#telemetry = telemetry.pool(poolName ?? telemetry.poolName ?? `${host}:${port}/${database}`, { host, port, database }, () => ({
          idle: this.#idle.length,
          // A connection leased, probed for a lease, or being reset on its return is in use.
          used: this.#leased.size + this.#returning,
          pending: this.#waiters.length,
          limit: this.#pool.maxConnections,
        }));
      }
    });
  }

  /** The pool's connections at this moment. */
  get stats(): PoolStats {
    return {
      size: this.#size,
      idle: this.#idle.length,
      leased: this.#leased.size,
      pending: this.#waiters.length,
      maxConnections: this.#pool.maxConnections,
    };
  }

  get #size(): number {
    return this.#idle.length + this.#leased.size + this.#opening + this.#returning;
  }

  /** Leases a connection for the caller alone until it releases the lease, at the end of an `await using` block or with `release()`. */
  async acquire(options?: { readonly signal?: AbortSignal }): Promise<Lease> {
    return (await this.#lease(options?.signal)).lease;
  }

  /** A lease, with the connection it holds, which the client's own calls run on and the lease gives to no one. */
  async #lease(signal: AbortSignal | undefined): Promise<Leased> {
    const started = performance.now();
    let connection: Connection;
    try {
      connection = await this.#take(signal);
    } catch (error) {
      if (error instanceof MnemicPoolExhaustedError) {
        this.#telemetry?.timedOut();
      }
      throw error;
    }
    const now = performance.now();
    this.#telemetry?.waited(now - started);
    this.#leasedAt.set(connection, now);
    return { lease: new Lease(this, connection), connection };
  }

  /** Runs a statement on a leased connection and streams its rows; the connection returns to the pool when the answer ends. */
  query<R extends object = Row>(statement: Statement, options?: QueryOptions): QueryResult<R>;
  query<R extends object = Row>(text: string, parameters?: Parameters, options?: QueryOptions): QueryResult<R>;
  query<R extends object = Row>(statement: Statement | string, second?: Parameters | QueryOptions, third?: QueryOptions): QueryResult<R> {
    const started = (async () => {
      const { mql, parameters, options } = await this.#resolve(statement, second, third);
      const { lease, connection } = await this.#leaseFor(mql, options?.signal);
      const result = connection.query<R>(mql, parameters, options);
      const release = (): Promise<void> => lease.release();
      result.summary().then(release, release);
      return result;
    })();
    return new LeasedResult(started);
  }

  /**
   * Runs a `SUBSCRIBE` statement on a connection leased for the subscription's life: the connection stays out of the pool, and
   * goes back to it, reset, once the subscription ended, whichever way. Closing the client ends its subscriptions quietly.
   */
  subscribe(statement: Statement, options?: SubscribeOptions): Promise<Subscription>;
  subscribe(text: string, parameters?: Parameters, options?: SubscribeOptions): Promise<Subscription>;
  async subscribe(statement: Statement | string, second?: Parameters | SubscribeOptions, third?: SubscribeOptions): Promise<Subscription> {
    const { mql, parameters, options } = await this.#resolve(statement, second, third);
    const subscribeOptions = options as SubscribeOptions | undefined;
    // A statement subscribe cannot run is refused before a connection is leased for it.
    try {
      checkSubscribe(mql, subscribeOptions);
    } catch (error) {
      await this.#failed(mql, error);
      throw error;
    }
    const { lease } = await this.#leaseFor(mql, subscribeOptions?.signal);
    try {
      const subscription = await lease.subscribe(mql, parameters, subscribeOptions);
      this.#subscriptionLeases.add(lease);
      subscription.onEnded(() => {
        this.#subscriptionLeases.delete(lease);
        void lease.release();
      });
      return subscription;
    } catch (error) {
      await lease.release();
      throw error;
    }
  }

  /** Runs a statement on a leased connection and returns its whole answer. */
  execute(statement: Statement, options?: QueryOptions): Promise<ExecuteResult>;
  execute(text: string, parameters?: Parameters, options?: QueryOptions): Promise<ExecuteResult>;
  async execute(statement: Statement | string, second?: Parameters | QueryOptions, third?: QueryOptions): Promise<ExecuteResult> {
    const { mql, parameters, options } = await this.#resolve(statement, second, third);
    const { lease, connection } = await this.#leaseFor(mql, options?.signal);
    try {
      return await connection.execute(mql, parameters, options);
    } finally {
      await lease.release();
    }
  }

  /**
   * Runs `work` inside one transaction on a leased connection, within the retry options, as the first failure of a statement it
   * sent decides, or without one the failure that ended the attempt. An error of a retryable class, `Transient`, `Conflict` or
   * `ResourcePressure`, runs `work` again on the same leased connection, which stays leased between attempts, or on a new lease
   * when that connection ended after the error; the end of the connection before `COMMIT` was written, a SessionTerminated notice
   * that failed a statement or the `COMMIT` included, runs it again on a new lease. A `COMMIT` written and not answered has an
   * unknown outcome and is never retried, and nothing else runs `work` again. `work` may therefore run more than once.
   */
  transaction<T>(work: (transaction: Transaction) => Promise<T>, options?: TransactionOptions): Promise<T> {
    const signal = options?.signal;
    return retryTransaction(
      async () => {
        // An attempt the pool gives no connection never sends its BEGIN TRANSACTION, a statement that failed all the same.
        const { lease, connection } = await this.#leaseFor(beginText(options?.isolation), signal);
        return { connection, release: () => lease.release() };
      },
      work,
      options ?? {},
      true,
    );
  }

  /** Runs statements as one atomic batch on a leased connection; an empty batch sends nothing and leases none. */
  async batch(statements: readonly BatchStatement[], options?: BatchOptions): Promise<ExecuteResult[]> {
    const telemetry = await this.#settings.telemetry;
    const signal = options?.signal;
    return runBatch(
      {
        startOperation: (texts): Operation | null => telemetry?.startBatch(texts, this.#endpoint) ?? null,
        lease: async () => {
          const { lease, connection } = await this.#lease(signal);
          return { connection, release: () => lease.release() };
        },
      },
      statements,
      options ?? {},
    );
  }

  /** Where the pool's connections run statements, as their operations name it. */
  get #endpoint(): { host: string; port: number; database: string } {
    const { host, port, database } = this.#settings.target;
    return { host, port, database };
  }

  /** Records a statement that failed before a connection of the pool was leased for it, when telemetry is on. */
  async #failed(mql: string | null, error: unknown, cancelled = false): Promise<void> {
    const telemetry: Telemetry | null = await this.#settings.telemetry;
    telemetry?.failed(mql, this.#endpoint, error, cancelled);
  }

  /** Resolves a call's statement before a connection is leased for it; a call refused there is an operation that failed. */
  async #resolve(
    statement: Statement | string,
    second: Parameters | QueryOptions | undefined,
    third: QueryOptions | undefined,
  ): Promise<ReturnType<typeof resolveStatement>> {
    try {
      return resolveStatement(statement, second, third);
    } catch (error) {
      await this.#failed(statementText(statement), error);
      throw error;
    }
  }

  /**
   * Leases a connection for a statement. A statement the pool gives no connection, its wait run out, its signal aborted or the
   * connection opened for it failed, is an operation that failed, with the pool's failure.
   */
  async #leaseFor(mql: string, signal: AbortSignal | undefined): Promise<Leased> {
    try {
      return await this.#lease(signal);
    } catch (error) {
      await this.#failed(mql, error, isAbortOf(error, signal));
      throw error;
    }
  }

  /**
   * Closes the pool: acquires waiting are refused, idle connections close, and leased ones close as they are released; the
   * promise settles once every connection closed.
   */
  close(): Promise<void> {
    this.#closing ??= this.#shutdown();
    return this.#closing;
  }

  [Symbol.asyncDispose](): Promise<void> {
    return this.close();
  }

  async #shutdown(): Promise<void> {
    if (this.#evictor !== null) {
      clearInterval(this.#evictor);
      this.#evictor = null;
    }
    this.#telemetry?.dispose();
    const closed = new MnemicConnectionError('The client was closed.', 'pool-closed', { outcome: 'not-sent' });
    for (const waiter of this.#waiters.splice(0)) {
      this.#forget(waiter);
      waiter.reject(closed);
    }
    for (const { connection } of this.#idle.splice(0)) {
      this.#discard(connection);
    }
    // A subscription the client made holds its lease until it ends; closing the client is its owner's end of it.
    for (const lease of [...this.#subscriptionLeases]) {
      void lease.release();
    }
    if (this.#leased.size + this.#opening + this.#returning > 0) {
      await new Promise<void>((resolve) => {
        this.#drained = resolve;
      });
    }
    await Promise.all(this.#closings);
  }

  #checkDrained(): void {
    if (this.#drained !== null && this.#leased.size + this.#opening + this.#returning === 0) {
      const drained = this.#drained;
      this.#drained = null;
      drained();
    }
  }

  #discard(connection: Connection): void {
    const closing = connection.close().finally(() => {
      this.#closings.delete(closing);
    });
    this.#closings.add(closing);
  }

  #ensureEvictor(): void {
    if (this.#evictor !== null || this.#closing !== null) {
      return;
    }
    this.#evictor = unref(
      setInterval(() => {
        this.#evict();
      }, this.#pool.evictionInterval),
    );
  }

  #evict(): void {
    const now = performance.now();
    for (let i = this.#idle.length - 1; i >= 0; i--) {
      const entry = this.#idle[i];
      if (entry === undefined) {
        continue;
      }
      const expired = this.#pool.idleTimeout > 0 && now - entry.since >= this.#pool.idleTimeout;
      // A connection whose session the server ended while it sat idle is discarded whatever its age.
      if (expired || !entry.connection.reusable) {
        this.#idle.splice(i, 1);
        this.#discard(entry.connection);
      }
    }
  }

  #checkOpen(): void {
    if (this.#closing !== null) {
      throw new MnemicConnectionError('The client is closed.', 'pool-closed', { outcome: 'not-sent' });
    }
  }

  async #take(signal: AbortSignal | undefined): Promise<Connection> {
    let first = true;
    for (;;) {
      this.#checkOpen();
      if (signal?.aborted === true) {
        throw abortReason(signal);
      }
      let handed: Handed | null = null;
      // Acquires queued earlier come first: a new one takes no idle connection, and opens none, ahead of them.
      if (this.#waiters.length === 0 || !first) {
        const idle = this.#idle.pop();
        if (idle !== undefined) {
          this.#leased.add(idle.connection);
          handed = { connection: idle.connection, fresh: false };
        } else if (this.#size < this.#pool.maxConnections) {
          handed = { connection: await this.#open(signal), fresh: true };
        }
      }
      first = false;
      handed ??= await this.#wait(signal);
      const { connection } = handed;
      if (handed.fresh || (await this.#healthy(connection))) {
        return connection;
      }
      this.#leased.delete(connection);
      this.#discard(connection);
      this.#serveWaiters();
    }
  }

  async #open(signal: AbortSignal | undefined): Promise<Connection> {
    this.#opening++;
    try {
      const started = performance.now();
      const connection = await openConnection(this.#settings, signal);
      this.#telemetry?.created(performance.now() - started);
      if (this.#closing !== null) {
        this.#discard(connection);
        throw new MnemicConnectionError('The client was closed while the connection opened.', 'pool-closed', { outcome: 'not-sent' });
      }
      // Leased before it stops counting as opening, so the pool never counts below what it holds.
      this.#leased.add(connection);
      this.#ensureEvictor();
      return connection;
    } finally {
      this.#opening--;
      this.#serveWaiters();
      this.#checkDrained();
    }
  }

  async #healthy(connection: Connection): Promise<boolean> {
    if (!connection.reusable) {
      return false;
    }
    // A frame from the server within the bypass window already proves the connection alive, so a busy pool pays no round trip.
    if (!this.#pool.healthCheckOnAcquire || connection.quietFor < this.#pool.healthCheckBypassWindow) {
      return true;
    }
    try {
      return (await within(connection.ping(), this.#pool.healthCheckTimeout)) !== 'timeout';
    } catch {
      return false;
    }
  }

  #wait(signal: AbortSignal | undefined): Promise<Handed> {
    const timeout = this.#pool.acquireTimeout;
    const started = performance.now();
    const exhausted = (): Error => {
      const { host, port, database } = this.#settings.target;
      return new MnemicPoolExhaustedError(host, port, database, this.#pool.maxConnections, Math.round(performance.now() - started));
    };
    if (timeout === 0) {
      return Promise.reject(exhausted());
    }
    return new Promise<Handed>((resolve, reject) => {
      const waiter: Waiter = { started, resolve, reject, timer: null, signal, onAbort: null };
      waiter.timer = unref(
        setTimeout(() => {
          this.#remove(waiter);
          reject(exhausted());
        }, timeout),
      );
      if (signal !== undefined) {
        waiter.onAbort = () => {
          this.#remove(waiter);
          reject(abortReason(signal));
        };
        signal.addEventListener('abort', waiter.onAbort, { once: true });
      }
      this.#waiters.push(waiter);
    });
  }

  #forget(waiter: Waiter): void {
    if (waiter.timer !== null) {
      clearTimeout(waiter.timer);
    }
    if (waiter.onAbort !== null && waiter.signal !== undefined) {
      waiter.signal.removeEventListener('abort', waiter.onAbort);
    }
  }

  #remove(waiter: Waiter): void {
    const at = this.#waiters.indexOf(waiter);
    if (at >= 0) {
      this.#waiters.splice(at, 1);
    }
    this.#forget(waiter);
  }

  /** Hands idle connections, or room for a new one, to the acquires waiting, in the order they came. */
  #serveWaiters(): void {
    while (this.#waiters.length > 0 && this.#closing === null) {
      const idle = this.#idle.pop();
      if (idle === undefined && this.#size >= this.#pool.maxConnections) {
        return;
      }
      const waiter = this.#waiters.shift();
      if (waiter === undefined) {
        if (idle !== undefined) {
          this.#idle.push(idle);
        }
        return;
      }
      this.#forget(waiter);
      if (idle !== undefined) {
        // Reserved now, before the waiter resumes, so the next waiter cannot be counted into the same room.
        this.#leased.add(idle.connection);
        waiter.resolve({ connection: idle.connection, fresh: false });
      } else {
        // Room for one more: it is opened for the waiter, ahead of anyone who came later; opening counts it at once.
        this.#open(waiter.signal).then((connection) => {
          waiter.resolve({ connection, fresh: true });
        }, waiter.reject);
      }
    }
  }

  /** @internal Takes a leased connection back: reset when its session holds state, closed when it cannot serve again. */
  async release(connection: Connection): Promise<void> {
    if (!this.#leased.delete(connection)) {
      return;
    }
    const leasedAt = this.#leasedAt.get(connection);
    this.#leasedAt.delete(connection);
    if (leasedAt !== undefined) {
      this.#telemetry?.used(performance.now() - leasedAt);
    }
    this.#returning++;
    // The lease's transaction or batch sends nothing more, so the next holder may start one of its own.
    connection.leaveScope();
    try {
      let keep = this.#closing === null && connection.reusable;
      if (keep && connection.holdsSessionState) {
        try {
          keep = (await within(connection.reset(), this.#pool.resetTimeout)) !== 'timeout' && connection.reusable;
        } catch {
          keep = false;
        }
      }
      // The client may have begun closing while the reset ran; a closing client keeps no connection idle.
      if (keep && this.#closing === null) {
        this.#idle.push({ connection, since: performance.now() });
      } else {
        this.#discard(connection);
      }
    } finally {
      this.#returning--;
      this.#serveWaiters();
      this.#checkDrained();
    }
  }
}

/** A lease the client made for a call of its own, and the connection it holds, which the client's call runs on. */
interface Leased {
  readonly lease: Lease;
  readonly connection: Connection;
}

/** Reads the connection a lease holds; set by `Lease`'s static block, the one place its private connection is read from outside. */
let heldConnection: (lease: Lease) => Connection;

/**
 * @internal The connection a lease holds, for the tests, which tell two leases' connections apart and spy on one; the package
 * exports nothing that reaches it, since a lease gives out no handle to its connection.
 */
export function leasedConnection(lease: Lease): Connection {
  return heldConnection(lease);
}

/**
 * A connection leased from a client for the holder alone; releasing it gives the connection back. It gives out no handle to its
 * connection: everything the holder does with the connection it does through the lease, which runs its statements, pings and
 * resets it, and reports its session, the database, the schema level and the server's release. Once given back it refuses each of
 * these, telling only that it was released, and so do the transactions, batches and subscriptions it made, which send nothing more
 * on the connection, since it may already be the next holder's: the pool's reset rolled their transaction back.
 */
export class Lease implements AsyncDisposable {
  readonly #client: Client;
  readonly #connection: Connection;
  #released: Promise<void> | null = null;
  /** Whether the lease was given back, as its transactions and batches read it before each statement they send. */
  readonly #guard = { released: false };

  static {
    heldConnection = (lease) => lease.#connection;
  }

  /** @internal */
  constructor(client: Client, connection: Connection) {
    this.#client = client;
    this.#connection = connection;
  }

  /** Whether the lease was given back. */
  get released(): boolean {
    return this.#released !== null;
  }

  /** Whether the lease can no longer run anything: it was given back, or its connection stopped, closed, ended or faulted. */
  get closed(): boolean {
    return this.#released !== null || this.#connection.closed;
  }

  /** The leased connection, or the refusal of a call once the lease was given back. */
  #held(): Connection {
    if (this.#released !== null) {
      throw leaseReleased();
    }
    return this.#connection;
  }

  /** The database the leased connection is bound to; empty for a server-level connection. */
  get database(): string {
    return this.#held().database;
  }

  /** The server's release, from its answer to `Connect`; for diagnostics, never for choosing behaviour. */
  get serverVersion(): string {
    return this.#held().serverVersion;
  }

  /** The bound database's schema level, as the server last reported it. */
  get schemaLevel(): number {
    return this.#held().schemaLevel;
  }

  /** The session-state byte of the last answer: what the session holds (`SessionState` names the bits). */
  get sessionState(): number {
    return this.#held().sessionState;
  }

  /**
   * Whether any answer since the session began, or since its last `reset()`, reported that it holds state, which the client resets
   * when the lease is released.
   */
  get holdsSessionState(): boolean {
    return this.#held().holdsSessionState;
  }

  /** Sends a `Ping` on the leased connection and resolves with the round trip in milliseconds once its `Pong` arrives. */
  ping(): Promise<number> {
    return this.#held().ping();
  }

  /** Resets the leased connection's session; see `Connection.reset`. */
  reset(): Promise<void> {
    return this.#held().reset();
  }

  /**
   * The leased connection for a call, or, once the lease was given back, the call's refusal, which `record` reports as the operation
   * of what it would have sent.
   */
  #for(record: (connection: Connection, error: TypeError) => void): Connection {
    if (this.#released === null) {
      return this.#connection;
    }
    const error = leaseReleased();
    record(this.#connection, error);
    throw error;
  }

  /** The leased connection for a statement, or the statement's refusal once the lease was given back. */
  #forStatement(statement: unknown): Connection {
    return this.#for((connection, error) => {
      connection.refused(statementText(statement), error);
    });
  }

  query<R extends object = Row>(statement: Statement, options?: QueryOptions): QueryResult<R>;
  query<R extends object = Row>(text: string, parameters?: Parameters, options?: QueryOptions): QueryResult<R>;
  query<R extends object = Row>(statement: Statement | string, second?: Parameters | QueryOptions, third?: QueryOptions): QueryResult<R> {
    const connection = this.#forStatement(statement);
    return statement instanceof Statement
      ? connection.query<R>(statement, second as QueryOptions | undefined)
      : connection.query<R>(statement, second as Parameters | undefined, third);
  }

  execute(statement: Statement, options?: QueryOptions): Promise<ExecuteResult>;
  execute(text: string, parameters?: Parameters, options?: QueryOptions): Promise<ExecuteResult>;
  execute(statement: Statement | string, second?: Parameters | QueryOptions, third?: QueryOptions): Promise<ExecuteResult> {
    const connection = this.#forStatement(statement);
    return statement instanceof Statement
      ? connection.execute(statement, second as QueryOptions | undefined)
      : connection.execute(statement, second as Parameters | undefined, third);
  }

  /**
   * Runs `work` inside one transaction on the leased connection, every attempt on it; see `Connection.transaction`. Giving the lease
   * back while it runs ends the transaction, which the pool's reset rolls back: its statements and its `COMMIT` are refused, no
   * `ROLLBACK` is sent and no attempt runs again.
   */
  transaction<T>(work: (transaction: Transaction) => Promise<T>, options?: TransactionOptions): Promise<T> {
    const connection = this.#for((leased, error) => {
      leased.refused(beginText(options?.isolation), error);
    });
    return runTransaction(connection, work, options ?? {}, this.#guard);
  }

  /**
   * Runs statements as one atomic batch on the leased connection; see `Connection.batch`. Giving the lease back while it runs
   * refuses the statement or the `COMMIT` it would send next.
   */
  batch(statements: readonly BatchStatement[], options?: BatchOptions): Promise<ExecuteResult[]> {
    const connection = this.#for((leased, error) => {
      leased.startBatchOperation(batchTexts(statements))?.end(error);
    });
    return runBatch(
      {
        startOperation: (texts) => connection.startBatchOperation(texts),
        lease: () => Promise.resolve({ connection, release: () => Promise.resolve() }),
        guard: this.#guard,
      },
      statements,
      options ?? {},
    );
  }

  /** Runs a `SUBSCRIBE` statement on the leased connection; giving the lease back ends the subscription. */
  subscribe(statement: Statement, options?: SubscribeOptions): Promise<Subscription>;
  subscribe(text: string, parameters?: Parameters, options?: SubscribeOptions): Promise<Subscription>;
  subscribe(statement: Statement | string, second?: Parameters | SubscribeOptions, third?: SubscribeOptions): Promise<Subscription> {
    const connection = this.#forStatement(statement);
    return statement instanceof Statement
      ? connection.subscribe(statement, second as SubscribeOptions | undefined)
      : connection.subscribe(statement, second as Parameters | undefined, third);
  }

  /** Gives the connection back to the pool; releasing twice does nothing more. */
  release(): Promise<void> {
    this.#guard.released = true;
    this.#released ??= this.#client.release(this.#connection);
    return this.#released;
  }

  [Symbol.asyncDispose](): Promise<void> {
    return this.release();
  }
}

/** The result of a query on a connection the client leases for it, which starts once the lease is granted. */
class LeasedResult<R extends object> implements QueryResult<R> {
  readonly #started: Promise<QueryResult<R>>;

  constructor(started: Promise<QueryResult<R>>) {
    this.#started = started;
    started.catch(() => undefined);
  }

  schema(): Promise<ResultSchema | null> {
    return this.#started.then((result) => result.schema());
  }

  summary(): Promise<ResultSummary> {
    return this.#started.then((result) => result.summary());
  }

  all(): Promise<R[]> {
    return this.#started.then((result) => result.all());
  }

  [Symbol.asyncIterator](): AsyncIterator<R> {
    let inner: AsyncIterator<R> | null = null;
    const started = this.#started;
    return {
      next: async (): Promise<IteratorResult<R>> => {
        inner ??= (await started)[Symbol.asyncIterator]();
        return inner.next();
      },
      return: async (): Promise<IteratorResult<R>> => {
        inner ??= (await started)[Symbol.asyncIterator]();
        return (await inner.return?.()) ?? { value: undefined, done: true };
      },
    };
  }
}

/** Creates a client for one server URL and set of options, with an entry's defaults. */
export function createClientWith(url: string | URL, options: ClientOptions, defaults: RuntimeDefaults): Client {
  return new Client(resolveSettings(url, options, defaults), resolvePool(options.pool), options.telemetry?.poolName);
}
