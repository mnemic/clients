// SPDX-License-Identifier: Apache-2.0
// The client of one server, or of the servers of a group: a bounded pool of connections to each server its work goes to, leased one
// caller at a time (connecting.md, connection pooling). With one server that belongs to no group every call opens and leases there. With
// a group each call is given its server by the rules (`servers.ts`), and is sent again only where the protocol says that nothing of it
// happened (server-groups.md).
import { MnemicConnectionError, MnemicTransactionOutcomeUnknownError } from '../errors.ts';
import type { CallAsk, GroupServer } from '../groups/group-server.ts';
import { whatFollows, type Ending, type Work } from '../groups/sent-again.ts';
import type { GroupTimers } from '../groups/timers.ts';
import { moment, positionText } from '../groups/position.ts';
import type { ResultSchema } from '../protocol/schema.ts';
import type { Parameters, Row } from '../values/value.ts';
import { isAbortOf } from './abort.ts';
import {
  checkDuration,
  resolveSettings,
  resolveStatement,
  type Connection,
  type ConnectionSettings,
  type ConnectOptions,
  type Delivery,
  type RuntimeDefaults,
} from './connection.ts';
import { endingOf } from './ending.ts';
import {
  askOutcome,
  askUntilSettled,
  Attempts,
  closedInDoubt,
  DAY_MS,
  followTransaction,
  inDoubt,
  Since,
  waitsForServer,
  type Finds,
  type GroupHost,
  type GroupLease,
  type OutcomeAnswer,
} from './group-work.ts';
import { ResultStream, type ExecuteResult, type QueryOptions, type QueryResult, type ResultSummary } from './results.ts';
import { askOf, type RequestOptions } from './server-options.ts';
import type { Reads } from './url.ts';
import { resolvePool, ServerPool, type Opening, type PoolOptions, type PoolStats, type ResolvedPoolOptions } from './server-pool.ts';
import { Servers, type Given, type ServerView } from './servers.ts';
import { Statement, statementText } from './statement.ts';
import { checkSubscribe, type SubscribeOptions, type Subscription } from './subscription.ts';
import {
  batchTexts,
  beginText,
  leaseReleased,
  resolveRetry,
  retryTransaction,
  runBatch,
  runTransaction,
  type BatchOptions,
  type BatchStatement,
  type Transaction,
  type TransactionOptions,
} from './transaction.ts';
import type { Operation, Telemetry } from './telemetry.ts';

export { MnemicPoolExhaustedError, type PoolOptions, type PoolStats } from './server-pool.ts';

/** How `createClient` connects and pools. */
export interface ClientOptions extends ConnectOptions {
  readonly pool?: PoolOptions;
  /**
   * Whether a declared read's data holds what this client wrote before, also when it may be behind; `true` by default. Turn it off when
   * many unrelated users share one client and read more than they write.
   */
  readonly ownWrites?: boolean;
  /** The most milliseconds `transaction` spends finding out what became of a transaction whose `COMMIT` was lost; 30,000 by default. */
  readonly settleTimeoutMs?: number;
  /**
   * Told of the servers each time something `servers` shows of them changed, their round trips aside. It runs one call at a time,
   * waits for the promise a call returns, and passes over what a newer change replaced. What it throws is dropped.
   */
  readonly onServersChanged?: (servers: readonly ServerView[]) => unknown;
}

/** How `acquire` leases a connection: with `reads`, the lease is for declared reads, and every `query` on it is one. */
export type AcquireOptions = Pick<RequestOptions, 'signal' | 'reads' | 'stalenessMs' | 'after'>;

/** What became of a transaction, as the server that takes writes tells it. */
export interface TransactionOutcome {
  /** `running` when it may still commit, and `unknown` when no server can tell. */
  readonly state: 'committed' | 'not-committed' | 'running' | 'unknown';
  /** For a committed one, the position that covers it, when the server knows it. */
  readonly position: string | null;
  /** For an unknown one, why the server cannot tell, a stable code, when it says so. */
  readonly reason: string | null;
}

/** What a client does beside what its connections and its pools do. */
interface ClientSettings {
  readonly pool: ResolvedPoolOptions;
  readonly poolName: string | undefined;
  readonly ownWrites: boolean;
  readonly timers: GroupTimers;
  readonly onServersChanged: ClientOptions['onServersChanged'];
}

const GUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu;

/**
 * A client of one Mnemic server, or of several that hold the same data: a pool of connections to each server, for one URL and one set of
 * options, so every connection it leases has the same database, user and TLS setup. `query`, `execute`, `transaction` and `batch` lease
 * a connection for one call; `acquire` leases one for several.
 */
export class Client implements AsyncDisposable {
  readonly #settings: ConnectionSettings;
  readonly #options: ClientSettings;
  readonly #servers: Servers;
  readonly #pools = new Map<GroupServer, ServerPool>();
  /** The pools of servers the client knows no more, until the last connection leased from each is closed. */
  readonly #leaving = new Map<Promise<void>, { readonly of: GroupServer; readonly pool: ServerPool }>();
  /** The leases the client's own subscriptions hold, which closing the client gives back, ending the subscriptions. */
  readonly #subscriptionLeases = new Set<Lease>();
  readonly #closed = new AbortController();
  readonly #host: GroupHost;
  /** What a call asks for when its options say nothing: a query, and anything else. */
  readonly #queries: CallAsk;
  readonly #writes: CallAsk;
  #closing: Promise<void> | null = null;
  /** Whether the application is to be told of the servers, and whether it is being told. */
  #changed = false;
  #telling = false;

  /** @internal Use `createClient`. */
  constructor(settings: ConnectionSettings, options: ClientSettings) {
    this.#settings = settings;
    this.#options = options;
    const { database } = settings.target;
    this.#queries = askOf(settings.servers, database, undefined);
    this.#writes = askOf({ reads: 'writable', stalenessMs: null }, database, undefined);
    this.#servers = new Servers(
      settings,
      {
        probe: (server, withinMs) => {
          this.#pools.get(server)?.probe(withinMs);
          // One the next list names no more is forgotten already, and its leased connections still finish their work.
          for (const { of, pool } of this.#leaving.values()) {
            if (of === server) {
              pool.probe(withinMs);
            }
          }
        },
        closeIdle: (server) => this.#pools.get(server)?.closeIdle(),
        closeCarrying: (server) => this.#pools.get(server)?.closeCarrying(),
        retire: (server, connection) => this.#pools.get(server)?.retire(connection),
        keep: (server, connection) => {
          this.#listen(server, connection);
          this.#poolOf(server).adopt(connection);
        },
        hears: (server) => this.#pools.get(server)?.hears === true,
        forget: (server) => {
          this.#forget(server);
        },
        changed: () => {
          this.#tell();
        },
      },
      { ownWrites: options.ownWrites, timers: options.timers },
    );
    this.#host = {
      rules: this.#servers.rules,
      timers: options.timers,
      database,
      closed: this.#closed.signal,
      lease: (ask, signal, finds) => this.#lease(ask, signal, finds),
      leaseFor: (mql, signal, lease) => this.#leaseFor(mql, signal, lease),
    };
    const [only, another] = this.#servers.rules.servers;
    if (only !== undefined && another === undefined) {
      this.#poolOf(only);
    }
  }

  /** The connections of all the client's pools at this moment. */
  get stats(): PoolStats {
    const sum = { size: 0, idle: 0, leased: 0, pending: 0 };
    for (const { stats } of this.#pools.values()) {
      sum.size += stats.size;
      sum.idle += stats.idle;
      sum.leased += stats.leased;
      sum.pending += stats.pending;
    }
    return { ...sum, maxConnections: this.#options.pool.maxConnections };
  }

  /**
   * The servers as the client knows them now: those it was given and those they told of. One server alone, which belongs to no group,
   * is watched by nobody, so only a call that failed there says so.
   */
  get servers(): readonly ServerView[] {
    return this.#servers.view();
  }

  /**
   * The highest position of the database any answer reported, as text another process passes to its reads as `after`; `null` while none
   * did, as on a server that belongs to no group.
   */
  get position(): string | null {
    return this.#servers.rules.position(this.#settings.target.database);
  }

  /**
   * Leases a connection for the caller alone until it releases the lease, at the end of an `await using` block or with `release()`. It
   * stays on the server it is opened to, the one that takes writes unless `reads` says otherwise, and nothing that runs on it is sent
   * again.
   */
  async acquire(options?: AcquireOptions): Promise<Lease> {
    const ask = options === undefined ? this.#writes : this.#askOf(options, 'writable');
    const lease = await this.#lease(ask, options?.signal);
    if (ask.reads !== null) {
      lease.connection.declares = () => this.#servers.rules.bounds({ ask });
    }
    return lease.lease;
  }

  /** What a call asks for, where `reads` says it when its options do not. */
  #askOf(options: RequestOptions, reads: Reads): CallAsk {
    const { stalenessMs } = this.#settings.servers;
    return askOf({ reads, stalenessMs }, this.#settings.target.database, options);
  }

  /** Leases a connection to a server that fits what the call asks. */
  async #lease(ask: CallAsk, signal: AbortSignal | undefined, finds?: Finds): Promise<ClientLease> {
    const { rules } = this.#servers;
    if (rules.alone && ask.after === null && this.#settings.servers.group === null) {
      const [server] = rules.servers;
      if (server !== undefined) {
        const pool = this.#poolOf(server);
        const connection = await pool.take(this.#opening({ server, address: server.address, through: false }), signal);
        if (this.#servers.rules.alone) {
          return this.#leased(connection, pool, server, null);
        }
        // Its server told of a group, whose servers the call now chooses among.
        void pool.release(connection);
      }
    }
    const { value, server, call } = await this.#servers.find<Taken>(
      ask,
      async (given, moved) => {
        const pool = this.#poolOf(given.server);
        return { pool, connection: await pool.take(this.#opening(given), moved) };
      },
      ({ pool, connection }) => void pool.release(connection),
      {
        ...finds,
        signal,
        ready: (given) => {
          const pool = this.#poolOf(given.server);
          const connection = pool.takeIdle(given.through);
          return connection === null ? null : { pool, connection };
        },
      },
    );
    return this.#leased(value.connection, value.pool, server, call);
  }

  #leased(connection: Connection, pool: ServerPool, server: GroupServer, call: GroupLease['call']): ClientLease {
    connection.followsGroup = this.#servers.rules.state === 'Following';
    connection.declares = null;
    const lease = new Lease(connection, () => pool.release(connection));
    return { lease, connection, server, call, release: () => lease.release() };
  }

  #poolOf(server: GroupServer): ServerPool {
    let pool = this.#pools.get(server);
    if (pool === undefined) {
      const { rules } = this.#servers;
      const { host, port } = server.address;
      pool = new ServerPool(this.#options.pool, {
        telemetry: this.#settings.telemetry,
        poolName: this.#options.poolName,
        endpoint: { host, port, database: this.#settings.target.database },
        // So a takeover does not bring every client to one server's sign-in in the same moment.
        mostOpenings: () => (rules.alone ? Number.POSITIVE_INFINITY : 2),
        keeps: () => !server.gone && (rules.alone || (server.state !== 'Down' && server.state !== 'Refused')),
        inUse: (connections) => {
          rules.inUse(server, connections);
        },
        silentAfter: () => this.#servers.silentAfter,
        silent: () => {
          this.#servers.silent(server);
        },
      });
      this.#pools.set(server, pool);
      if (server.gone || this.#closing !== null) {
        this.#forget(server);
      }
    }
    return pool;
  }

  #forget(server: GroupServer): void {
    const pool = this.#pools.get(server);
    if (pool === undefined || this.#closing !== null) {
      return;
    }
    this.#pools.delete(server);
    const left = pool.close(Servers.elsewhere(server)).finally(() => {
      this.#leaving.delete(left);
    });
    this.#leaving.set(left, { of: server, pool });
  }

  #opening(given: Given): Opening {
    return { through: given.through, open: (signal) => this.#open(given, signal) };
  }

  /** Opens a connection at a server, and hands one that turned out to be to another server to that one's pool. */
  async #open(given: Given, signal: AbortSignal | undefined): Promise<Connection> {
    const { connection, server } = await this.#servers.open(given, signal);
    this.#listen(server, connection);
    if (server !== given.server) {
      this.#poolOf(server).adopt(connection);
      throw Servers.elsewhere(server);
    }
    return connection;
  }

  /** Has the client learn what the answers on a connection to the server tell, and how it ends. */
  #listen(server: GroupServer, connection: Connection): void {
    const { rules } = this.#servers;
    const { database } = this.#settings.target;
    const { timers } = this.#options;
    const { watches } = this.#settings.servers;
    if (!rules.alone) {
      connection.watchAnswers(timers.heartbeatMs, timers.pongMs);
    }
    connection.listener = {
      answered: () => {
        if (!watches) {
          rules.answer(performance.now(), server);
        }
      },
      positioned: (value, current, sentAt) => {
        rules.positioned(performance.now(), database, value, current, sentAt);
      },
      positionLost: () => {
        // A server of no group never tells a position, so none is missing there.
        if (rules.group !== null) {
          rules.positionLost(performance.now(), database, moment());
        }
      },
      ended: (error) => {
        // An idle limit may have ended an idle one, which says nothing; the notice that ends a session does.
        const tells = !(error instanceof MnemicConnectionError) || error.reason !== 'cancelled-rows-limit';
        if (tells && (!(error instanceof MnemicConnectionError) || this.#pools.get(server)?.uses(connection) === true)) {
          rules.ended(performance.now(), server, error);
        }
        this.#servers.carryOut();
      },
    };
  }

  /** Tells the application of the servers, one call at a time and with what they are by then. */
  #tell(): void {
    const { onServersChanged } = this.#options;
    this.#changed = true;
    if (onServersChanged === undefined || this.#telling) {
      return;
    }
    this.#telling = true;
    const tell = async (): Promise<void> => {
      // Not within what changed them, which the application must not run in the middle of.
      await Promise.resolve();
      while (this.#changed && this.#closing === null) {
        this.#changed = false;
        try {
          await onServersChanged(this.servers);
        } catch {
          // Nothing it throws is the client's.
        }
      }
      this.#telling = false;
    };
    void tell();
  }

  /**
   * Runs a statement on a leased connection and streams its rows; the connection returns to the pool when the answer ends. With `reads`,
   * the client's or the call's, it is a declared read, which a server that only reads may answer.
   */
  query<R extends object = Row>(statement: Statement, options?: QueryOptions): QueryResult<R>;
  query<R extends object = Row>(text: string, parameters?: Parameters, options?: QueryOptions): QueryResult<R>;
  // The signatures a transaction, a lease and a connection have too stay alone, so that a union of them and a client can be called.
  query<R extends object = Row>(statement: Statement, options: RequestOptions): QueryResult<R>;
  query<R extends object = Row>(text: string, parameters: Parameters | undefined, options: RequestOptions): QueryResult<R>;
  query<R extends object = Row>(
    statement: Statement | string,
    second?: Parameters | RequestOptions,
    third?: RequestOptions,
  ): QueryResult<R> {
    const started = (async () => {
      const { mql, parameters, options, ask } = await this.#resolve(statement, second, third, this.#queries);
      const attempts = new Attempts(this.#host, ask, options?.signal);
      const lease = await this.#leaseFor(mql, options?.signal, () => attempts.lease());
      return this.#stream<R>(mql, parameters, options, ask, attempts, lease);
    })();
    return new LeasedResult(started);
  }

  /** Runs one attempt at a query, and the next one when it ends in a way that lets it run again. */
  #stream<R extends object>(
    mql: string,
    parameters: Parameters | undefined,
    options: RequestOptions | undefined,
    ask: CallAsk,
    attempts: Attempts,
    lease: ClientLease,
  ): Streamed<R> {
    const { connection } = lease;
    if (this.#servers.rules.state !== 'Following') {
      const read = attempts.read();
      const result = connection.queryWith<R>(read === undefined ? undefined : { state: 'refused', read }, mql, parameters, options);
      const release = (): Promise<void> => lease.release();
      result.summary().then(release, release);
      return { result, next: Promise.resolve(null) };
    }
    const { sent, named } = this.#delivery(ask, attempts, options);
    const result = connection.queryWith<R>(sent, mql, parameters, named);
    const next: Promise<Streamed<R> | null> = result.summary().then(
      async () => {
        await lease.release();
        return null;
      },
      async (error: unknown) => {
        await lease.release();
        const rows = result instanceof ResultStream && result.handedOut;
        if (!(await this.#again(attempts, error, { sent, ask, lease, rows, txId: named.txId }))) {
          return null;
        }
        const another = await this.#leaseFor(mql, options?.signal, () => attempts.lease(), attempts);
        return this.#stream<R>(mql, parameters, options, ask, attempts, another);
      },
    );
    // Whoever reads the result learns of it.
    next.catch(() => undefined);
    return { result, next };
  }

  /** How a statement of a pool that follows a group is sent: a declared read with its bounds, and any other with its transaction's id. */
  #delivery(
    ask: CallAsk,
    attempts: Attempts,
    options: QueryOptions | undefined,
  ): { readonly sent: Delivery; readonly named: QueryOptions } {
    if (ask.reads !== null) {
      return { sent: { state: 'refused', read: attempts.read() }, named: options ?? {} };
    }
    return { sent: { state: 'refused' }, named: { ...options, txId: options?.txId ?? crypto.randomUUID() } };
  }

  /** Whether another attempt follows one that failed, or throws the unknown outcome it left. */
  async #again(
    attempts: Attempts,
    error: unknown,
    { sent, ask, lease, rows, txId }: { sent: Delivery; ask: CallAsk; lease: GroupLease; rows: boolean; txId: string | undefined },
  ): Promise<boolean> {
    const ending = endingOf(error, sent);
    if (ending === null) {
      this.#measure(error);
      return false;
    }
    const refusedUser = ask.reads !== null && attempts.refusedUser(error, lease.server);
    return this.#goOn(attempts, ask.reads === null ? 'statement' : 'declaredRead', { error, ending, lease, rows, refusedUser, txId });
  }

  async #goOn(
    attempts: Attempts,
    work: Work,
    {
      error,
      ending,
      lease,
      rows = false,
      refusedUser = false,
      txId,
    }: { error: unknown; ending: Ending; lease: GroupLease; rows?: boolean; refusedUser?: boolean; txId?: string | undefined },
  ): Promise<boolean> {
    const next = whatFollows({ work, ending, rows, refusedUser, commitWritten: false });
    if (next === 'unknown' && txId !== undefined && !(error instanceof MnemicTransactionOutcomeUnknownError)) {
      const unknown = inDoubt(error, txId);
      this.#measure(unknown);
      throw unknown;
    }
    const goesOn = await attempts.goOn(next, ending, lease, error);
    if (!goesOn) {
      this.#measure(error);
    }
    return goesOn;
  }

  /** Measures a call that failed with an outcome nobody knows. */
  #measure(error: unknown): void {
    if (error instanceof MnemicTransactionOutcomeUnknownError) {
      this.#servers.measure((measures) => {
        measures.outcomeUnknown();
      });
    }
  }

  /**
   * Runs a `SUBSCRIBE` statement on a connection leased for the subscription's life: the connection stays out of the pool, and
   * goes back to it, reset, once the subscription ended, whichever way. It stays on its server and is never made again by itself, since
   * what happened in between would be lost without a word. Closing the client ends its subscriptions quietly.
   */
  subscribe(statement: Statement, options?: SubscribeOptions): Promise<Subscription>;
  subscribe(text: string, parameters?: Parameters, options?: SubscribeOptions): Promise<Subscription>;
  async subscribe(statement: Statement | string, second?: Parameters | SubscribeOptions, third?: SubscribeOptions): Promise<Subscription> {
    const { mql, parameters, options } = await this.#resolve(statement, second, third, this.#writes);
    const subscribeOptions = options as SubscribeOptions | undefined;
    // A statement subscribe cannot run is refused before a connection is leased for it.
    try {
      checkSubscribe(mql, subscribeOptions);
    } catch (error) {
      await this.#failed(mql, error);
      throw error;
    }
    const signal = subscribeOptions?.signal;
    const { lease } = await this.#leaseFor(mql, signal, () => this.#lease(this.#writes, signal));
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

  /**
   * Runs a statement on a leased connection and returns its whole answer. It goes to the server that takes writes, and is a declared read
   * only when `reads` of this call says so.
   */
  execute(statement: Statement, options?: QueryOptions): Promise<ExecuteResult>;
  execute(text: string, parameters?: Parameters, options?: QueryOptions): Promise<ExecuteResult>;
  execute(statement: Statement, options: RequestOptions): Promise<ExecuteResult>;
  execute(text: string, parameters: Parameters | undefined, options: RequestOptions): Promise<ExecuteResult>;
  async execute(statement: Statement | string, second?: Parameters | RequestOptions, third?: RequestOptions): Promise<ExecuteResult> {
    const { mql, parameters, options, ask } = await this.#resolve(statement, second, third, this.#writes);
    const attempts = new Attempts(this.#host, ask, options?.signal);
    let lease = await this.#leaseFor(mql, options?.signal, () => attempts.lease());
    if (this.#servers.rules.state !== 'Following') {
      const read = attempts.read();
      try {
        return await lease.connection.executeWith(read === undefined ? undefined : { state: 'refused', read }, mql, parameters, options);
      } finally {
        await lease.release();
      }
    }
    for (;;) {
      const { sent, named } = this.#delivery(ask, attempts, options);
      let failure: unknown;
      try {
        return await lease.connection.run(mql, parameters, named, true, sent);
      } catch (error) {
        failure = error;
      } finally {
        await lease.release();
      }
      if (!(await this.#again(attempts, failure, { sent, ask, lease, rows: false, txId: named.txId }))) {
        throw failure;
      }
      lease = await this.#leaseFor(mql, options?.signal, () => attempts.lease(), attempts);
    }
  }

  /**
   * Runs `work` inside one transaction on a leased connection, within the retry options, as the first failure of a statement it
   * sent decides, or without one the failure that ended the attempt. An error of a retryable class, `Transient`, `Conflict` or
   * `ResourcePressure`, runs `work` again on the same leased connection, which stays leased between attempts, or on a new lease
   * when that connection ended after the error; the end of the connection before `COMMIT` was written, a SessionTerminated notice
   * that failed a statement or the `COMMIT` included, runs it again on a new lease. A `COMMIT` written and not answered has an
   * unknown outcome and is never retried, and nothing else runs `work` again. `work` may therefore run more than once.
   *
   * On the servers of a group each attempt goes to the one that takes writes then. The retry options hold for conflicts and a lack of
   * resources alone: while the server changes or goes away, `work` runs again for up to `selectTimeoutMs`, however often that is, unless
   * the options allow one attempt only. After a `COMMIT` whose answer was lost the client asks what became of the transaction: it returns the value of `work` for one that committed, runs `work` again for one that did not,
   * and throws a `MnemicTransactionOutcomeUnknownError` when nobody can tell.
   */
  async transaction<T>(work: (transaction: Transaction) => Promise<T>, options: TransactionOptions = {}): Promise<T> {
    const { signal } = options;
    resolveRetry(options.retry);
    const begin = beginText(options.isolation);
    signal?.throwIfAborted();
    // An attempt the pool gives no connection never sends its BEGIN TRANSACTION, a statement that failed all the same.
    const open = (): Promise<ClientLease> => this.#leaseFor(begin, signal, () => this.#lease(this.#writes, signal));
    let first: ClientLease | null = await open();
    if (this.#servers.rules.state === 'Following') {
      try {
        return await followTransaction(this.#host, first, work, options);
      } catch (error) {
        this.#measure(error);
        throw error;
      }
    }
    return retryTransaction(
      () => {
        const lease = first;
        first = null;
        return lease === null ? open() : Promise.resolve(lease);
      },
      work,
      options,
      true,
      null,
      this.#closed.signal,
    );
  }

  /** Runs statements as one atomic batch on a leased connection; an empty batch sends nothing and leases none. */
  async batch(statements: readonly BatchStatement[], options?: BatchOptions): Promise<ExecuteResult[]> {
    // Each attempt sends what the caller gave, also when the caller empties the list meanwhile to fill it anew.
    const given = [...statements];
    const telemetry = await this.#settings.telemetry;
    const signal = options?.signal;
    const attempts = new Attempts(this.#host, this.#writes, signal);
    for (;;) {
      let lease: GroupLease | null = null;
      let ending: Ending | null = null;
      try {
        return await runBatch(
          {
            startOperation: (texts): Operation | null => telemetry?.startBatch(texts, this.#endpointOf(lease)) ?? null,
            lease: async () => (lease = await attempts.lease()),
            ended: (how) => {
              ending = how;
            },
          },
          given,
          options ?? {},
        );
      } catch (error) {
        const used = lease as GroupLease | null;
        const how = ending as Ending | null;
        const follows = this.#servers.rules.state === 'Following' && used !== null && how !== null;
        if (!follows) {
          this.#measure(error);
          throw error;
        }
        if (!(await this.#goOn(attempts, 'statement', { error, ending: how, lease: used }))) {
          throw error;
        }
      }
    }
  }

  /**
   * Asks the server that takes writes what became of a transaction, such as the one a `MnemicTransactionOutcomeUnknownError` names.
   * `ageMs` is how long ago it began at the time of the call, at most a day and never less than the truth: without it the server cannot
   * tell a transaction it never saw from one it forgot, and answers `unknown`, and by an age that is too short it may answer
   * `not-committed` for one that committed. The client adds the time the question waits for a server. On the servers of a group it asks
   * again when the answer is lost, and when none has come within `settleTimeoutMs` it throws a `MnemicTransactionOutcomeUnknownError` of
   * this transaction, as it does when the client closes meanwhile. A server that belongs to no group refuses with
   * `FEATURE_NOT_SUPPORTED`.
   */
  async transactionOutcome(txId: string, ageMs?: number, options?: { readonly signal?: AbortSignal }): Promise<TransactionOutcome> {
    if (typeof (txId as unknown) !== 'string' || !GUID.test(txId)) {
      throw new TypeError('A transaction is named by its GUID, such as the txId of the error that left it in doubt.');
    }
    if (ageMs !== undefined && !(ageMs > 0 && ageMs <= DAY_MS)) {
      throw new RangeError('The age of a transaction is more than 0 and at most 86,400,000 milliseconds.');
    }
    const signal = options?.signal;
    this.#closed.signal.throwIfAborted();
    const since = new Since();
    let sentBefore = false;
    let failure: unknown = null;
    const outcome = await askUntilSettled(this.#host, signal, async (until) => {
      let lease: GroupLease;
      try {
        lease = await this.#leaseFor('SHOW TRANSACTION OUTCOME', until, () => this.#host.lease(this.#writes, until, { sentBefore }));
      } catch (error) {
        failure = until.aborted ? failure : error;
        if (this.#servers.rules.state === 'Following' && waitsForServer(error)) {
          return null;
        }
        throw error;
      }
      const sent: Delivery = { state: 'refused', asks: true };
      sentBefore = true;
      try {
        const age = ageMs === undefined ? null : Math.ceil(ageMs) + since.ms;
        return this.#outcomeOf(await askOutcome(lease.connection, txId, age === null || age > DAY_MS ? null : age, null, until, sent));
      } catch (error) {
        // The end of the time is no failure of its own: what a server said last tells more.
        failure = until.aborted ? failure : error;
        const ending = endingOf(error, sent);
        const unanswered = ending !== null && (ending.end !== 'answered' || ending.errorClass === 'Transient');
        if (unanswered && this.#servers.rules.state === 'Following') {
          return null;
        }
        // What was unknown stays so, whatever the answer says of the question's own transaction.
        throw ending?.end === 'lost' || error instanceof MnemicTransactionOutcomeUnknownError ? inDoubt(error, txId) : error;
      } finally {
        await lease.release();
      }
    });
    if (outcome === null) {
      signal?.throwIfAborted();
      if (this.#closed.signal.aborted) {
        throw closedInDoubt(txId, this.#closed.signal);
      }
      throw inDoubt(failure ?? new MnemicConnectionError('No answer came within the settling time.', 'timeout'), txId);
    }
    return outcome;
  }

  #outcomeOf({ state, position, reason }: OutcomeAnswer): TransactionOutcome {
    const { group } = this.#servers.rules;
    return {
      state: state === 'committed' || state === 'not-committed' || state === 'running' ? state : 'unknown',
      position:
        position === null || group === null ? null : positionText({ group, value: position, database: this.#settings.target.database }),
      reason,
    };
  }

  /** Where a statement ran, as its operation names it: the server leased for it, or the first one given. */
  #endpointOf(lease: GroupLease | null = null): { host: string; port: number; database: string } {
    const { host, port, database } = this.#settings.target;
    return lease === null ? { host, port, database } : { host: lease.connection.host, port: lease.connection.port, database };
  }

  /** Records a statement that failed before a connection of the pool was leased for it, when telemetry is on. */
  async #failed(mql: string | null, error: unknown, cancelled = false): Promise<void> {
    const telemetry: Telemetry | null = await this.#settings.telemetry;
    telemetry?.failed(mql, this.#endpointOf(), error, cancelled);
  }

  /**
   * Resolves a call's statement and what it asks for before a connection is leased for it, `usual` where its options say nothing; a call
   * refused there is an operation that failed.
   */
  async #resolve(
    statement: Statement | string,
    second: Parameters | RequestOptions | undefined,
    third: RequestOptions | undefined,
    usual: CallAsk,
  ): Promise<{ mql: string; parameters: Parameters | undefined; options: RequestOptions | undefined; ask: CallAsk }> {
    try {
      const resolved = resolveStatement(statement, second, third);
      const options: RequestOptions | undefined = resolved.options;
      const own =
        options !== undefined && (options.reads !== undefined || options.stalenessMs !== undefined || options.after !== undefined);
      return { ...resolved, options, ask: own ? this.#askOf(options, usual.reads ?? 'writable') : usual };
    } catch (error) {
      await this.#failed(statementText(statement), error);
      throw error;
    }
  }

  /**
   * Leases a connection for a statement. A statement the pool gives no connection, its wait run out, its signal aborted or the
   * connection opened for it failed, is an operation that failed, with the pool's failure.
   */
  async #leaseFor(
    mql: string,
    signal: AbortSignal | undefined,
    lease: () => Promise<GroupLease>,
    attempts?: Attempts,
  ): Promise<ClientLease> {
    try {
      return asClientLease(await lease());
    } catch (error) {
      if (attempts === undefined || error !== attempts.failure) {
        await this.#failed(mql, error, isAbortOf(error, signal));
      }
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
    // Whoever is told that the servers are gone finds the client closing already.
    await Promise.resolve();
    const closed = new MnemicConnectionError('The client was closed.', 'pool-closed', { outcome: 'not-sent' });
    this.#closed.abort(closed);
    const closing = [this.#servers.close(), ...[...this.#pools.values()].map((pool) => pool.close(closed))];
    // A subscription the client made holds its lease until it ends; closing the client is its owner's end of it.
    for (const lease of [...this.#subscriptionLeases]) {
      void lease.release();
    }
    await Promise.all([...closing, ...this.#leaving.keys()]);
  }
}

/** A connection taken from a server's pool. */
interface Taken {
  readonly pool: ServerPool;
  readonly connection: Connection;
}

/** A lease the client made for a call of its own, and the connection it holds, which the client's call runs on. */
interface ClientLease extends GroupLease {
  readonly lease: Lease;
}

/** The client's own leases, which its attempts hand back as what they know of them. */
function asClientLease(lease: GroupLease): ClientLease {
  return lease as ClientLease;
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
  readonly #connection: Connection;
  readonly #giveBack: () => Promise<void>;
  #released: Promise<void> | null = null;
  /** Whether the lease was given back, as its transactions and batches read it before each statement they send. */
  readonly #guard = { released: false };

  static {
    heldConnection = (lease) => lease.#connection;
  }

  /** @internal */
  constructor(connection: Connection, giveBack: () => Promise<void>) {
    this.#connection = connection;
    this.#giveBack = giveBack;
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
    this.#released ??= this.#giveBack();
    return this.#released;
  }

  [Symbol.asyncDispose](): Promise<void> {
    return this.release();
  }
}

/** One attempt at a query, and the one that took its place when it failed in a way that lets it run again, `null` when none did. */
interface Streamed<R extends object> {
  readonly result: QueryResult<R>;
  readonly next: Promise<Streamed<R> | null>;
}

/** Ends an attempt nobody reads any more, and the one that takes its place while nobody looked. */
async function leave<R extends object>(rows: AsyncIterator<R>, { next }: Streamed<R>): Promise<void> {
  await rows.return?.();
  next.then(
    (again) => (again === null ? undefined : leave(again.result[Symbol.asyncIterator](), again)),
    () => undefined,
  );
}

/** The result of a query on a connection the client leases for it, which starts once the lease is granted. */
class LeasedResult<R extends object> implements QueryResult<R> {
  readonly #started: Promise<Streamed<R>>;

  constructor(started: Promise<Streamed<R>>) {
    this.#started = started;
    started.catch(() => undefined);
  }

  /** Reads from the attempt that did not fail, or fails as the last one did. */
  async #read<T>(read: (result: QueryResult<R>) => Promise<T>): Promise<T> {
    let attempt = await this.#started;
    for (;;) {
      try {
        return await read(attempt.result);
      } catch (error) {
        const next = await attempt.next;
        if (next === null) {
          throw error;
        }
        attempt = next;
      }
    }
  }

  schema(): Promise<ResultSchema | null> {
    return this.#read((result) => result.schema());
  }

  summary(): Promise<ResultSummary> {
    return this.#read((result) => result.summary());
  }

  all(): Promise<R[]> {
    return this.#read((result) => result.all());
  }

  [Symbol.asyncIterator](): AsyncIterator<R> {
    const started = this.#started;
    let current: { readonly attempt: Streamed<R>; readonly rows: AsyncIterator<R> } | null = null;
    const read = (attempt: Streamed<R>): { readonly attempt: Streamed<R>; readonly rows: AsyncIterator<R> } => ({
      attempt,
      rows: attempt.result[Symbol.asyncIterator](),
    });
    return {
      next: async (): Promise<IteratorResult<R>> => {
        const first = await started;
        for (;;) {
          const reading = (current ??= read(first));
          try {
            return await reading.rows.next();
          } catch (error) {
            const next = await reading.attempt.next;
            if (next === null) {
              throw error;
            }
            // Two calls may have waited for the same row.
            if (current === reading) {
              current = read(next);
            }
          }
        }
      },
      return: async (): Promise<IteratorResult<R>> => {
        const first = await started;
        const { attempt, rows } = (current ??= read(first));
        await leave(rows, attempt);
        return { value: undefined, done: true };
      },
    };
  }
}

/** Creates a client for one server URL and set of options, with an entry's defaults. */
export function createClientWith(url: string | URL, options: ClientOptions, defaults: RuntimeDefaults): Client {
  const { ownWrites = true, settleTimeoutMs, onServersChanged } = options;
  if (settleTimeoutMs !== undefined) {
    checkDuration(settleTimeoutMs, 'settleTimeoutMs', false);
  }
  const settings = resolveSettings(url, options, defaults);
  const { timers } = settings.servers;
  return new Client(settings, {
    pool: resolvePool(options.pool),
    poolName: options.telemetry?.poolName,
    ownWrites,
    timers: settleTimeoutMs === undefined ? timers : { ...timers, settleMs: settleTimeoutMs },
    onServersChanged,
  });
}
