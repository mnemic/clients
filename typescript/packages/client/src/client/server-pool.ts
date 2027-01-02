// SPDX-License-Identifier: Apache-2.0
// The connections a client holds to one server, leased one caller at a time (connecting.md, connection pooling): a returned
// connection is reset when its session holds state, probed with a Ping before reuse unless the server spoke recently, evicted when
// idle too long, and never reused once it faulted or its session ended.
import { MnemicConnectionError } from '../errors.ts';
import { abortReason } from './abort.ts';
import { checkDuration, unref, type Connection } from './connection.ts';
import type { PoolTelemetry, Telemetry } from './telemetry.ts';

/** How a client's pool sizes, checks and retires its connections. */
export interface PoolOptions {
  /** The most connections the pool holds to a server, leased and idle together; 16 by default. */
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

/** A snapshot of a pool's connections, to all of its servers together. */
export interface PoolStats {
  /** Connections the pool holds: idle, leased, opening and being returned. */
  readonly size: number;
  readonly idle: number;
  readonly leased: number;
  /** Acquires waiting for a connection. */
  readonly pending: number;
  /** The most connections the pool holds to one server. */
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

/** What the signal of a call is aborted with whose time to choose a server is over, so that a full pool can say that it was the reason. */
export const TIME_IS_OVER: unique symbol = Symbol('time is over');

export type ResolvedPoolOptions = Required<PoolOptions>;

export function resolvePool(options: PoolOptions | undefined): ResolvedPoolOptions {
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

/** How a lease that finds no idle connection opens one, and which of the idle ones it may take. */
export interface Opening {
  readonly open: (signal: AbortSignal | undefined) => Promise<Connection>;
  /** Whether the server is to carry the session on to another, which only a connection opened for that does. */
  readonly through: boolean;
}

/** What a server's pool is told, and asks, of the client it belongs to. */
export interface ServerPoolHost {
  readonly telemetry: Promise<Telemetry | null>;
  readonly poolName: string | undefined;
  /** Where the server is, for errors and telemetry. */
  readonly endpoint: { readonly host: string; readonly port: number; readonly database: string };
  /** The most connections being opened at once. */
  mostOpenings(): number;
  /** Whether a connection given back may serve again. */
  keeps(): boolean;
  /** How many connections are in use now. */
  inUse(connections: number): void;
  /** How long the server may leave a connection without an answer until it counts as silent, without end where nobody is to be told. */
  silentAfter(): number;
  /** The server answered nothing for that long. */
  silent(): void;
}

interface Idle {
  readonly connection: Connection;
  readonly since: number;
  readonly through: boolean;
}

/** A connection in use, from its lease until it is idle again or closed. */
interface InUse {
  readonly at: number;
  readonly through: boolean;
  /** Whether it is closed once given back. */
  retired: boolean;
}

/** A connection handed to an acquire, reserved as leased already, and whether it was opened for it. */
interface Handed {
  readonly connection: Connection;
  readonly fresh: boolean;
}

interface Waiter {
  readonly opening: Opening;
  readonly resolve: (handed: Handed) => void;
  readonly reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout> | null;
  readonly signal: AbortSignal | undefined;
  onAbort: (() => void) | null;
}

/** What the promise settles with, or `'timeout'` once the time is over. */
export function within<T>(promise: Promise<T>, milliseconds: number): Promise<T | 'timeout'> {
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

export class ServerPool {
  readonly #options: ResolvedPoolOptions;
  readonly #host: ServerPoolHost;
  readonly #idle: Idle[] = [];
  readonly #leased = new Map<Connection, InUse>();
  readonly #returning = new Map<Connection, InUse>();
  readonly #waiters: Waiter[] = [];
  readonly #closings = new Set<Promise<void>>();
  #opening = 0;
  #evictor: ReturnType<typeof setInterval> | null = null;
  #closing: Promise<void> | null = null;
  #drained: (() => void) | null = null;
  #telemetry: PoolTelemetry | null = null;

  constructor(options: ResolvedPoolOptions, host: ServerPoolHost) {
    this.#options = options;
    this.#host = host;
    const { host: address, port, database } = host.endpoint;
    void host.telemetry.then((telemetry) => {
      if (telemetry !== null && this.#closing === null) {
        const name = host.poolName ?? telemetry.poolName ?? `${address}:${port}/${database}`;
        this.#telemetry = telemetry.pool(name, host.endpoint, () => ({
          idle: this.#idle.length,
          // A connection leased, probed for a lease, or being reset on its return is in use.
          used: this.#leased.size + this.#returning.size,
          pending: this.#waiters.length,
          limit: options.maxConnections,
        }));
      }
    });
  }

  get stats(): Omit<PoolStats, 'maxConnections'> {
    return { size: this.#size, idle: this.#idle.length, leased: this.#leased.size, pending: this.#waiters.length };
  }

  get #size(): number {
    return this.#idle.length + this.#leased.size + this.#opening + this.#returning.size;
  }

  /** Whether the connection is in use: leased, or on its way back. */
  uses(connection: Connection): boolean {
    return this.#leased.has(connection) || this.#returning.has(connection);
  }

  /** Leases an idle connection that needs no probe, or `null` when `take` has more to do than that. */
  takeIdle(through: boolean): Connection | null {
    const idle = this.#idle.at(-1);
    if (
      idle?.through !== through ||
      this.#waiters.length > 0 ||
      this.#closing !== null ||
      !idle.connection.reusable ||
      (this.#options.healthCheckOnAcquire && idle.connection.quietFor >= this.#options.healthCheckBypassWindow)
    ) {
      return null;
    }
    this.#idle.pop();
    this.#lease(idle.connection, through);
    this.#telemetry?.waited(0);
    return idle.connection;
  }

  /** Leases a connection: an idle one, one opened for the caller, or the next one given back. */
  async take(opening: Opening, signal: AbortSignal | undefined): Promise<Connection> {
    const started = performance.now();
    try {
      const connection = await this.#take(opening, signal);
      this.#telemetry?.waited(performance.now() - started);
      return connection;
    } catch (error) {
      if (error instanceof MnemicPoolExhaustedError) {
        this.#telemetry?.timedOut();
      }
      throw error;
    }
  }

  async #take(opening: Opening, signal: AbortSignal | undefined): Promise<Connection> {
    let first = true;
    for (;;) {
      if (this.#closing !== null) {
        throw new MnemicConnectionError('The client is closed.', 'pool-closed', { outcome: 'not-sent' });
      }
      if (signal?.aborted === true) {
        throw abortReason(signal);
      }
      let handed: Handed | null = null;
      // Acquires queued earlier come first: a new one takes no idle connection, and opens none, ahead of them.
      if (this.#waiters.length === 0 || !first) {
        const idle = this.#popIdle(opening.through);
        if (idle !== null) {
          this.#lease(idle, opening.through);
          handed = { connection: idle, fresh: false };
        } else if (this.#makeRoom()) {
          handed = { connection: await this.#open(opening, signal), fresh: true };
        }
      }
      first = false;
      handed ??= await this.#wait(opening, signal);
      const { connection } = handed;
      if (handed.fresh || (await this.#healthy(connection, opening.through))) {
        return connection;
      }
      this.#unlease(connection);
      this.#discard(connection);
      this.#serveWaiters();
    }
  }

  #lease(connection: Connection, through: boolean): void {
    this.#leased.set(connection, { at: performance.now(), through, retired: false });
    this.#host.inUse(this.#leased.size);
  }

  #unlease(connection: Connection): InUse | undefined {
    const use = this.#leased.get(connection);
    this.#leased.delete(connection);
    this.#host.inUse(this.#leased.size);
    return use;
  }

  /** The idle connection given back last, of those that are carried on or of the others. */
  #popIdle(through: boolean): Connection | null {
    const at = this.#idle.findLastIndex((idle) => idle.through === through);
    return at < 0 ? null : (this.#idle.splice(at, 1)[0]?.connection ?? null);
  }

  /** Whether one more connection may be opened, for which an idle one of the kind nobody asks for now gives way. */
  #makeRoom(): boolean {
    if (this.#opening >= this.#host.mostOpenings()) {
      return false;
    }
    if (this.#full) {
      const other = this.#idle.shift();
      if (other === undefined) {
        return false;
      }
      this.#discard(other.connection);
    }
    return true;
  }

  get #full(): boolean {
    return this.#size >= this.#options.maxConnections;
  }

  async #open(opening: Opening, signal: AbortSignal | undefined): Promise<Connection> {
    this.#opening++;
    try {
      const started = performance.now();
      const connection = await opening.open(signal);
      this.#telemetry?.created(performance.now() - started);
      if (this.#closing !== null) {
        this.#discard(connection);
        throw new MnemicConnectionError('The client was closed while the connection opened.', 'pool-closed', { outcome: 'not-sent' });
      }
      // Leased before it stops counting as opening, so the pool never counts below what it holds.
      this.#lease(connection, opening.through);
      this.#ensureEvictor();
      return connection;
    } finally {
      this.#opening--;
      this.#serveWaiters();
      this.#checkDrained();
    }
  }

  async #healthy(connection: Connection, through: boolean): Promise<boolean> {
    if (!connection.reusable) {
      return false;
    }
    // A frame from the server within the bypass window already proves the connection alive, so a busy pool pays no round trip.
    if (!this.#options.healthCheckOnAcquire || connection.quietFor < this.#options.healthCheckBypassWindow) {
      return true;
    }
    try {
      return await this.#answered(connection.ping(), this.#options.healthCheckTimeout, through);
    } catch {
      return false;
    }
  }

  /** Whether an answer comes in time. One that a silent server owes is waited for no longer than it takes to call the server so. */
  async #answered(answer: Promise<unknown>, most: number, through: boolean): Promise<boolean> {
    // Over a connection that is carried on two servers have to answer, so it tells of neither.
    const silentAfter = through ? Number.POSITIVE_INFINITY : this.#host.silentAfter();
    if ((await within(answer, Math.min(most, silentAfter))) !== 'timeout') {
      return true;
    }
    if (silentAfter <= most) {
      this.#host.silent();
    }
    return false;
  }

  #wait(opening: Opening, signal: AbortSignal | undefined): Promise<Handed> {
    const { acquireTimeout, maxConnections } = this.#options;
    const started = performance.now();
    const exhausted = (): Error => {
      const { host, port, database } = this.#host.endpoint;
      return new MnemicPoolExhaustedError(host, port, database, maxConnections, Math.round(performance.now() - started));
    };
    if (acquireTimeout === 0 && this.#full) {
      return Promise.reject(exhausted());
    }
    return new Promise<Handed>((resolve, reject) => {
      const waiter: Waiter = { opening, resolve, reject, timer: null, signal, onAbort: null };
      waiter.timer = unref(
        setTimeout(() => {
          // One that waits only for its turn to open a connection has the time to choose a server, which its signal ends.
          if (this.#full) {
            this.#remove(waiter);
            reject(exhausted());
          }
        }, acquireTimeout),
      );
      if (signal !== undefined) {
        waiter.onAbort = () => {
          this.#remove(waiter);
          reject(signal.reason === TIME_IS_OVER && this.#full ? exhausted() : abortReason(signal));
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
    for (let waiter = this.#waiters[0]; waiter !== undefined && this.#closing === null; waiter = this.#waiters[0]) {
      const { opening, resolve, reject, signal } = waiter;
      const idle = this.#popIdle(opening.through);
      if (idle === null && !this.#makeRoom()) {
        return;
      }
      this.#remove(waiter);
      if (idle !== null) {
        // Reserved now, before the waiter resumes, so the next waiter cannot be counted into the same room.
        this.#lease(idle, opening.through);
        resolve({ connection: idle, fresh: false });
      } else {
        // Room for one more: it is opened for the waiter, ahead of anyone who came later; opening counts it at once.
        this.#open(opening, signal).then((connection) => {
          resolve({ connection, fresh: true });
        }, reject);
      }
    }
  }

  /** Takes a leased connection back: reset when its session holds state, closed when it cannot serve again. */
  async release(connection: Connection): Promise<void> {
    const use = this.#unlease(connection);
    if (use === undefined) {
      return;
    }
    this.#telemetry?.used(performance.now() - use.at);
    this.#returning.set(connection, use);
    // The lease's transaction or batch sends nothing more, so the next holder may start one of its own.
    connection.leaveScope();
    try {
      const keeps = (): boolean => this.#closing === null && !use.retired && this.#host.keeps() && connection.reusable;
      let keep = keeps();
      if (keep && connection.holdsSessionState) {
        try {
          keep = await this.#answered(connection.reset(), this.#options.resetTimeout, use.through);
        } catch {
          keep = false;
        }
      }
      // The client may have begun closing while the reset ran; a closing client keeps no connection idle.
      if (keep && keeps()) {
        this.#idle.push({ connection, since: performance.now(), through: use.through });
      } else {
        this.#discard(connection);
      }
    } finally {
      this.#returning.delete(connection);
      this.#serveWaiters();
      this.#checkDrained();
    }
  }

  /** Whether it has a connection, or opens one, on which its server's reports are heard. */
  get hears(): boolean {
    const listens = ([connection, { through }]: [Connection, { readonly through: boolean }]): boolean => !through && !connection.closed;
    return (
      this.#opening > 0 ||
      this.#idle.some((idle) => listens([idle.connection, idle])) ||
      [...this.#leased, ...this.#returning].some(listens)
    );
  }

  /** Takes in a connection that no acquire here asked for, such as one that turned out to be to this server, when there is room for it. */
  adopt(connection: Connection): void {
    if (this.#closing !== null || this.#full) {
      this.#discard(connection);
      return;
    }
    this.#idle.push({ connection, since: performance.now(), through: false });
    this.#ensureEvictor();
    this.#serveWaiters();
  }

  /** Gives up a connection that is of no use any more: an idle one now, one in use once it is given back. */
  retire(connection: Connection): void {
    const use = this.#leased.get(connection) ?? this.#returning.get(connection);
    if (use !== undefined) {
      use.retired = true;
      return;
    }
    const at = this.#idle.findIndex((idle) => idle.connection === connection);
    if (at >= 0) {
      this.#idle.splice(at, 1);
      this.#discard(connection);
    }
  }

  /** Has every connection that awaits an answer ask whether its server still lives, for which that has `withinMs` where it is given. */
  probe(withinMs?: number): void {
    for (const connection of [...this.#leased.keys(), ...this.#returning.keys()]) {
      connection.probe(withinMs);
    }
  }

  closeIdle(): void {
    for (const { connection } of this.#idle.splice(0)) {
      this.#discard(connection);
    }
    this.#serveWaiters();
  }

  /** Closes the connections the server carries on to another, those in use once they are given back. */
  closeCarrying(): void {
    for (const use of [...this.#leased.values(), ...this.#returning.values()]) {
      use.retired ||= use.through;
    }
    for (const { connection, through } of [...this.#idle]) {
      if (through) {
        this.retire(connection);
      }
    }
  }

  /**
   * Closes the pool: acquires waiting fail with `reason`, idle connections close, and leased ones close as they are released; the
   * promise settles once every connection closed.
   */
  close(reason: Error): Promise<void> {
    this.#closing ??= this.#shutdown(reason);
    return this.#closing;
  }

  async #shutdown(reason: Error): Promise<void> {
    if (this.#evictor !== null) {
      clearInterval(this.#evictor);
      this.#evictor = null;
    }
    this.#telemetry?.dispose();
    for (const waiter of this.#waiters.splice(0)) {
      this.#forget(waiter);
      waiter.reject(reason);
    }
    for (const { connection } of this.#idle.splice(0)) {
      this.#discard(connection);
    }
    if (this.#busy) {
      await new Promise<void>((resolve) => {
        this.#drained = resolve;
      });
    }
    await Promise.all(this.#closings);
  }

  get #busy(): boolean {
    return this.#leased.size + this.#opening + this.#returning.size > 0;
  }

  #checkDrained(): void {
    if (this.#drained !== null && !this.#busy) {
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
      }, this.#options.evictionInterval),
    );
  }

  #evict(): void {
    const { idleTimeout } = this.#options;
    const now = performance.now();
    for (const { connection, since } of [...this.#idle]) {
      // A connection whose session the server ended while it sat idle is discarded whatever its age.
      if ((idleTimeout > 0 && now - since >= idleTimeout) || !connection.reusable) {
        this.retire(connection);
      }
    }
  }
}
