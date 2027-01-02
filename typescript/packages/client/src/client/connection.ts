// SPDX-License-Identifier: Apache-2.0
// The public connection: the protocol core driven over a transport, with the heartbeat, backpressure and cancellation.
import { leadingWord } from './brackets.ts';
import {
  COMMIT_OUTCOME_UNKNOWN,
  MnemicConnectionError,
  MnemicError,
  MnemicTransactionOutcomeUnknownError,
  unansweredCommit,
  type ErrorClass,
} from '../errors.ts';
import { PROTOCOL_VERSION, SessionState } from '../protocol/constants.ts';
import type { ServerReport } from '../protocol/server-group.ts';
import type { DeclaredRead } from '../protocol/client-frames.ts';
import { FEATURES_READ, orderSessionParameters, type SessionParameter } from '../protocol/connect.ts';
import { checkConnect, ProtocolConnection, type ConnectRequest, type ProtocolEvent } from '../protocol/connection.ts';
import { foldCase } from '../protocol/fold.ts';
import { moment, positionText } from '../groups/position.ts';
import { isRollback, maySave } from '../groups/sent-again.ts';
import type { GroupTimers } from '../groups/timers.ts';
import { trustedFingerprints } from '../transport/fingerprint.ts';
import type { TlsOptions, Transport, TransportFactory } from '../transport/transport.ts';
import type { Parameters, Row } from '../values/value.ts';
import { abortReason, isAbortOf } from './abort.ts';
import { resolveServers, type ServerOptions, type ServerSettings } from './server-options.ts';
import { ExecuteSink, ResultStream, type ExecuteResult, type QueryOptions, type QueryResult, type RequestSink } from './results.ts';
import { Statement, statementText } from './statement.ts';
import {
  changeNotification,
  checkSubscribe,
  pluginNotification,
  Subscription,
  type SubscribeOptions,
  type SubscriptionHost,
} from './subscription.ts';
import {
  runBatch,
  runTransaction,
  type BatchOptions,
  type BatchStatement,
  type Transaction,
  type TransactionOptions,
} from './transaction.ts';
import { resolveTelemetry, type Operation, type Telemetry, type TelemetryOptions } from './telemetry.ts';
import { MAX_ADDRESSES, parseConnectionUrl, type ConnectionUrl } from './url.ts';

/** How `connect` opens a connection. */
export interface ConnectOptions extends ServerOptions {
  /** The user, in place of the URL's user information. */
  readonly user?: string;
  /** The password, in place of the URL's user information. */
  readonly password?: string;
  /** How a `tcps://` connection trusts the server and presents itself. */
  readonly tls?: TlsOptions;
  /**
   * The most milliseconds opening the TCP connection may take, resolving the host's name and trying every address it resolves to
   * together; 5,000 by default. In a Worker, which opens the connection and runs TLS in one step, it and `tlsTimeout` bound that
   * step together.
   */
  readonly connectTimeout?: number;
  /** The most milliseconds the TLS handshake may take, once the TCP connection is open; 10,000 by default. */
  readonly tlsTimeout?: number;
  /**
   * The most milliseconds the server's answer to the `Connect` may take once the connection is open; 30,000 by default, the
   * server's own authentication deadline.
   */
  readonly authenticationTimeout?: number;
  /**
   * After this many milliseconds without sending anything the connection sends a `Ping`, which keeps an idle connection inside
   * the server's keep-alive window; 20,000 by default, and 0 turns it off.
   */
  readonly heartbeatInterval?: number;
  /**
   * How many milliseconds a cancelled statement's answer may take before the connection is closed, since without the answer
   * nothing tells what the statement did; 5,000 by default.
   */
  readonly cancellationGrace?: number;
  /**
   * The most bytes of rows a cancelled statement's answer may bring before it ends, which the client holds since they may still
   * be the statement's outcome; 1,048,576 by default. Past it the connection closes and the statement's outcome is unknown.
   */
  readonly cancelledRowsLimit?: number;
  /**
   * The session parameters the session starts with, beside those the URL gives as `set.` parameters: the values a `SET` would give
   * them, which `SET` overrides and `reset()`, a pool's included, returns to. A name both give must have the same value in both,
   * required in both.
   */
  readonly sessionParameters?: readonly SessionParameter[];
  /**
   * Receives each statement's answer as the client reads it, before its caller sees it, with the values the server's plugins set on
   * it. A transaction's, a batch's and a subscription's own statements are among them; a statement whose connection ended before its
   * answer is not. What it throws, or rejects with, is dropped.
   */
  readonly onStatementAnswered?: (answer: StatementAnswer) => void;
  /**
   * Reports a `COMMIT`, and a statement sent on its own, that was written and never answered as a
   * `MnemicTransactionOutcomeUnknownError` naming the transaction that may have committed, in place of the connection's failure, which
   * is its cause; false by default. Every request then asks for its commit's outcome, and a statement sent on its own names the
   * transaction it commits in, which servers of the 1.0 releases refuse with `MALFORMED_REQUEST`. A read is reported so too, since
   * the client never reads a statement's text.
   */
  readonly reportUnknownCommitOutcomes?: boolean;
  /** Spans and metrics, when `@opentelemetry/api` is installed or given; see `TelemetryOptions`. */
  readonly telemetry?: TelemetryOptions;
  /** Aborts opening the connection. */
  readonly signal?: AbortSignal;
  /** Opens the byte stream; the runtime's own transport by default. */
  readonly transport?: TransportFactory;
}

/**
 * What stopped a statement whose rows were left early, as the cancellation it is (conventions.md, "Cancellation"): the server's error
 * where that is of class `Cancellation`, and otherwise, for a drain or the session's end, one of that class with its code and message.
 */
function leftEarly(error: MnemicError): MnemicError {
  return error.errorClass === 'Cancellation' ? error : new MnemicError(error.message, 'Cancellation', error.code, error.sessionState);
}

/** Notes in a statement's delivery whether its success left the session without a transaction. */
function noteState(pending: Pending | undefined, state: number): void {
  if (pending?.delivery !== undefined) {
    pending.delivery.leftNoTransaction = (state & SessionState.Transaction) === 0;
  }
}

/** The answer to a statement, as `onStatementAnswered` receives it. */
export interface StatementAnswer {
  /** The statement's text. */
  readonly mql: string;
  /** Whether the server answered with rows or an acknowledgement, not with an error. */
  readonly succeeded: boolean;
  /**
   * The values the server's plugins set on the answer, by name, a plugin's namespace, a dot and a name; empty when it carried none.
   * An `INT64` is a `bigint`.
   */
  readonly annotations: ReadonlyMap<string, string | bigint | boolean>;
}

const DEFAULT_CONNECT_TIMEOUT = 5_000;
const DEFAULT_TLS_TIMEOUT = 10_000;
const DEFAULT_AUTHENTICATION_TIMEOUT = 30_000;
const DEFAULT_HEARTBEAT_INTERVAL = 20_000;
const DEFAULT_CANCELLATION_GRACE = 5_000;
const DEFAULT_CANCELLED_ROWS_LIMIT = 1_048_576;
const MAX_TIMER = 2_147_483_647;

/** Refuses a duration that is not a whole number of milliseconds a timer can wait. */
export function checkDuration(value: number, what: string, allowZero: boolean): void {
  if (!Number.isInteger(value) || value < (allowZero ? 0 : 1) || value > MAX_TIMER) {
    throw new RangeError(`${what} must be an integer number of milliseconds from ${allowZero ? 0 : 1} to ${MAX_TIMER}.`);
  }
}

type Timer = ReturnType<typeof setTimeout>;

/** In how many steps the silence of a server is counted. */
const SILENCE_STEPS = 10;

/** @internal The wait for a sign of life of a server that was asked for one. */
export interface Silence {
  stop(): void;
  /** Gives the server no more than so many milliseconds from now on, where it had longer. */
  within(milliseconds: number): void;
}

/**
 * The most bytes the system may hold that count as left, Linux's own bound for what a socket sends, and how many of them leave in a
 * millisecond at least, 256 KiB in a second. No runtime tells either.
 */
const MOST_HELD = 4 << 20;
const LEAST_PER_MS = (256 << 10) / 1_000;

/** Lets a timer not keep the process alive, where the runtime can. */
export function unref<T>(timer: T): T {
  (timer as { unref?: () => void }).unref?.();
  return timer;
}

interface PingWaiter {
  readonly started: number;
  readonly resolve: (milliseconds: number) => void;
  readonly reject: (error: Error) => void;
}

/**
 * @internal What became of a statement on its way to the server, which a transaction decides its attempt by (conventions.md,
 * "Retrying transactions"): `sent` once the client took it to write, and otherwise why the client never sent it, which is what it
 * tells a refusal by, never whether the connection had ended meanwhile. `refused` is a statement refused before it was taken, for
 * what it holds, for its arguments or for its signal, or withdrawn unwritten by the client's cancel, its signal's or the one of
 * leaving its result early; `ended` one refused because the connection had already ended, the SessionTerminated error included,
 * or failed unwritten by the connection's end.
 */
export interface Delivery {
  state: 'refused' | 'ended' | 'sent';
  /** Whether its caller cancelled the statement, by its signal or by leaving its rows early, before its answer ended. */
  cancelled?: boolean;
  /** Whether the statement succeeded and its answer reported a session that holds no transaction. */
  leftNoTransaction?: boolean;
  /** The error the server answered with: its class, and whether it said that nothing (0) or something (1) may have taken effect. */
  answered?: { readonly errorClass: ErrorClass; readonly outcome: 0 | 1 | null };
  /** What a declared read is sent with; without it the statement is none. */
  readonly read?: DeclaredRead | undefined;
  /** Whether it is a question of the client's own, which writes nothing. */
  readonly asks?: boolean;
  /** Whether its pool finds out itself what became of it when its answer is lost or in doubt. */
  readonly settles?: boolean;
}

/** @internal What the pool a connection belongs to hears of it, each as the connection reads it. */
export interface ConnectionListener {
  /** The server answered a statement. */
  answered(): void;
  /** An answer told how far its database had come, to a statement sent at `sentAt`. */
  positioned(value: bigint, current: boolean, sentAt: number): void;
  /** A statement may have written, and nobody told at which position. */
  positionLost(): void;
  /** The connection stopped, and not since its owner closed it. */
  ended(error: Error): void;
}

/** One request awaiting its answer. */
interface Pending {
  /** The statement's text, or `null` for a Connect or ResetSession. */
  readonly mql: string | null;
  /** The values of the answer's StatementAnnotations, which its terminal frame follows. */
  annotations: ReadonlyMap<string, string | bigint | boolean>;
  /**
   * The transaction whose commit is of unknown outcome when the request is written and never answered, on a connection that reports
   * it: the one the statement named, or a `COMMIT`'s; `null` for any other request.
   */
  readonly commits: string | null;
  readonly sink: RequestSink;
  readonly signal: AbortSignal | undefined;
  onAbort: (() => void) | null;
  /** Set once the request is cancelled with a reason the caller is told when the answer turns out to be the cancellation. */
  cancelReason: Error | null;
  cancelled: boolean;
  /** The bytes of rows that arrived after a cancel with a reason, which the client holds until the answer ends. */
  held: number;
  grace: Timer | null;
  /** The statement's span and duration, when telemetry is on. */
  readonly operation: Operation | null;
  /** For a Connect or ResetSession: the settlement of its Ok. */
  readonly control?: () => void;
  /** Where a transaction follows the statement's delivery. */
  readonly delivery?: Delivery;
  /** Whether it may commit by itself in a transaction, as a `COMMIT` does, or was sent behind one that may have ended the transaction. */
  readonly byItself?: boolean;
  readonly sentAt: number;
}

/** The settings a connection opened with, which a pool reuses for every connection it opens. */
export interface ConnectionSettings {
  readonly target: ConnectionUrl;
  readonly user: string;
  readonly password: string;
  readonly tls: TlsOptions | null;
  /** The options' session parameters and the URL's, in the order a Connect gives them. */
  readonly sessionParameters: readonly SessionParameter[];
  /** The features its `Connect` asks for (`Feature`). */
  readonly features: number;
  readonly connectTimeout: number;
  readonly tlsTimeout: number;
  readonly authenticationTimeout: number;
  readonly cancelledRowsLimit: number;
  readonly heartbeatInterval: number;
  readonly cancellationGrace: number;
  readonly onStatementAnswered: ((answer: StatementAnswer) => unknown) | null;
  readonly reportUnknownCommitOutcomes: boolean;
  readonly transport: TransportFactory;
  /** Which servers the client was given, and how it chooses among them. */
  readonly servers: ServerSettings;
  /** The instruments every connection of these settings reports to, once found. */
  readonly telemetry: Promise<Telemetry | null>;
}

/** What an entry supplies for its runtime: the transport, and how to find OpenTelemetry when the options do not pass it. */
export interface RuntimeDefaults {
  readonly transport: TransportFactory;
  readonly loadTelemetry: (() => Promise<unknown>) | null;
  /** Whether the client works while no call does, which a Worker does not; `true` by default. */
  readonly watches?: boolean;
  /** The times it works with several servers by, which the tests shorten. */
  readonly timers?: GroupTimers;
}

/** Checks a URL and options once, before any socket opens. */
export function resolveSettings(url: string | URL, options: ConnectOptions, defaults: RuntimeDefaults): ConnectionSettings {
  const target = parseConnectionUrl(url);
  const user = options.user ?? target.user ?? '';
  const password = options.password ?? target.password ?? '';
  if (user === '' || password === '') {
    throw new TypeError('A connection needs a user and a password, in the URL or the options.');
  }
  const connectTimeout = options.connectTimeout ?? DEFAULT_CONNECT_TIMEOUT;
  checkDuration(connectTimeout, 'connectTimeout', false);
  const tlsTimeout = options.tlsTimeout ?? DEFAULT_TLS_TIMEOUT;
  checkDuration(tlsTimeout, 'tlsTimeout', false);
  const authenticationTimeout = options.authenticationTimeout ?? DEFAULT_AUTHENTICATION_TIMEOUT;
  checkDuration(authenticationTimeout, 'authenticationTimeout', false);
  const cancelledRowsLimit = options.cancelledRowsLimit ?? DEFAULT_CANCELLED_ROWS_LIMIT;
  if (!Number.isSafeInteger(cancelledRowsLimit) || cancelledRowsLimit < 0) {
    throw new RangeError('cancelledRowsLimit must be a whole number of bytes, 0 or more.');
  }
  const heartbeatInterval = options.heartbeatInterval ?? DEFAULT_HEARTBEAT_INTERVAL;
  checkDuration(heartbeatInterval, 'heartbeatInterval', true);
  const cancellationGrace = options.cancellationGrace ?? DEFAULT_CANCELLATION_GRACE;
  checkDuration(cancellationGrace, 'cancellationGrace', false);
  if (options.selectTimeoutMs !== undefined) {
    checkDuration(options.selectTimeoutMs, 'selectTimeoutMs', false);
  }
  const servers = resolveServers(target, options, defaults.timers, defaults.watches);
  const tls = target.secure ? trustOf(target, options.tls ?? {}) : null;
  if (!target.secure && options.tls !== undefined) {
    throw new TypeError('TLS options were given for a tcp:// URL; use tcps:// to connect over TLS.');
  }
  const sessionParameters = joinParameters(target, options.sessionParameters ?? []);
  checkConnect({ dbName: target.database, user, password, features: FEATURES_READ, parameters: sessionParameters });
  return {
    target,
    user,
    password,
    tls,
    sessionParameters,
    features: FEATURES_READ,
    connectTimeout,
    tlsTimeout,
    authenticationTimeout,
    cancelledRowsLimit,
    heartbeatInterval,
    cancellationGrace,
    onStatementAnswered: options.onStatementAnswered ?? null,
    reportUnknownCommitOutcomes: options.reportUnknownCommitOutcomes ?? false,
    transport: options.transport ?? defaults.transport,
    servers,
    telemetry: resolveTelemetry(options.telemetry, defaults.loadTelemetry),
  };
}

/**
 * The session parameters of the options and of the URL, in the order a Connect gives them (conventions.md#session-parameters-at-connect):
 * a name both give must have the same value in both, required in both; anything else is refused before a socket opens.
 */
function joinParameters(target: ConnectionUrl, own: readonly SessionParameter[]): readonly SessionParameter[] {
  const joined = [...orderSessionParameters(own)];
  for (const parameter of target.sessionParameters) {
    const other = joined.find((given) => foldCase(given.name) === foldCase(parameter.name));
    if (other === undefined) {
      joined.push(parameter);
    } else if (other.optional === true || other.value !== parameter.value) {
      throw new TypeError(
        `The connection URL and the options both give the session parameter '${parameter.name}'; give it the same value in both, required in both, or give it once.`,
      );
    }
  }
  return orderSessionParameters(joined);
}

/**
 * The TLS options a `tcps://` connection opens with: the application's, with the fingerprints the URL and the options give as their 64
 * digits in upper case (conventions.md#certificate-fingerprints): one, or several beside several addresses. Fingerprints in both must
 * name the same keys, and a fingerprint stands beside no `ca`, since each would decide alone which certificate to trust; either is
 * refused before a socket opens.
 */
function trustOf(target: ConnectionUrl, tls: TlsOptions): TlsOptions {
  const own = trustedFingerprints(tls);
  const { fingerprints: named } = target;
  if (own.length > 0 && named.length > 0 && !sameMembers(own, named)) {
    throw new TypeError(
      "The connection URL's fingerprint and tls.fingerprint name different keys; give the fingerprint once, or the same one in both.",
    );
  }
  const trusted = named.length > 0 ? named : own;
  const [fingerprint] = trusted;
  if (fingerprint === undefined) {
    return tls;
  }
  if (trusted.length > (target.addresses.length > 1 ? MAX_ADDRESSES : 1)) {
    throw new TypeError(`More than one fingerprint stands beside a single address, or more than ${MAX_ADDRESSES} beside several.`);
  }
  if (tls.ca !== undefined) {
    throw new TypeError(
      'A certificate fingerprint, from the connection URL or tls.fingerprint, cannot stand beside tls.ca: each decides alone which certificate to trust, so give one of them.',
    );
  }
  return { ...tls, fingerprint, ...(trusted.length > 1 ? { fingerprints: trusted } : {}) };
}

/** Whether two lists, each without a member twice, name the same, in whatever order. */
function sameMembers(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((member) => b.includes(member));
}

/** Opens one connection with resolved settings, settling once the server accepted the `Connect`. */
export async function openConnection(settings: ConnectionSettings, signal?: AbortSignal): Promise<Connection> {
  signal?.throwIfAborted();
  const { target } = settings;
  const telemetry = await settings.telemetry;
  // The transport bounds opening the TCP connection and the TLS handshake; the Connect's answer has a bound of its own.
  const transport = await settings.transport({
    host: target.host,
    port: target.port,
    tls: settings.tls,
    connectTimeout: settings.connectTimeout,
    tlsTimeout: settings.tlsTimeout,
    signal: signal ?? new AbortController().signal,
  });
  const deadline = new AbortController();
  const timer = unref(
    setTimeout(() => {
      deadline.abort(
        new MnemicConnectionError(`The server did not answer the Connect within ${settings.authenticationTimeout} ms.`, 'timeout'),
      );
    }, settings.authenticationTimeout),
  );
  const combined = signal === undefined ? deadline.signal : AbortSignal.any([signal, deadline.signal]);
  const connection = new Connection(transport, settings, telemetry);
  try {
    await connection.handshake(
      {
        dbName: target.database,
        user: settings.user,
        password: settings.password,
        features: settings.features,
        parameters: settings.sessionParameters,
      },
      combined,
    );
    return connection;
  } catch (error) {
    await connection.close();
    throw error;
  } finally {
    clearTimeout(timer);
  }
}

/**
 * One connection to a Mnemic server: one session, which runs its statements one at a time in the order they were sent. Several
 * statements may be in flight at once; each answer streams back in turn.
 */
export class Connection implements AsyncDisposable {
  readonly #core = new ProtocolConnection();
  readonly #transport: Transport;
  readonly #settings: ConnectionSettings;
  readonly #telemetry: Telemetry | null;
  readonly #requests = new Map<number, Pending>();
  readonly #streams = new Set<ResultStream>();
  readonly #subscriptions = new Map<string, Subscription>();
  readonly #subscriptionHost: SubscriptionHost = {
    unsubscribe: (subscriptionId) => this.#unsubscribe(subscriptionId),
    backlogChanged: () => {
      this.#backlogChanged();
    },
  };
  readonly #pings: (PingWaiter | null)[] = [];
  #heartbeat: Timer | null = null;
  #pingCounter = 0n;
  #lastReceived = performance.now();
  /** How many bytes the transport was given to send, and how many of them the server has read for sure. */
  #given = 0;
  #readByServer = 0;
  /** Up to where the server has read once it answers each `Ping`. */
  readonly #pingEnds: number[] = [];
  #resume: (() => void) | null = null;
  #failure: Error | null = null;
  #closing: Promise<void> | null = null;
  /** The transaction or batch the connection runs, which another may not start beside. */
  #scope: object | null = null;
  readonly #readLoop: Promise<void>;
  /** @internal Told of each report of the server's group that comes after the one its Connect-Ok brought. */
  onServerReport: ((report: ServerReport) => void) | null = null;
  /** @internal Who hears of what the connection reads. */
  listener: ConnectionListener | null = null;
  /** @internal Whether its pool follows a server group, whose every request asks for its commit's outcome; the pool sets it for each lease. */
  followsGroup = false;
  /** @internal What a query is sent with where its lease, or the connection, is for declared reads; `null` where it is none. */
  declares: (() => DeclaredRead | null) | null = null;
  /** Whether the session held a transaction or a migration after the last answer read. */
  #holding = false;
  /** Whether a statement that awaits its answer may have ended the transaction the session held, as a `ROLLBACK` does. */
  #mayHaveEnded = false;
  /** The statement that began the transaction or the migration the session holds, by the answers read: its delivery, or an object for one without. */
  #begunBy: object | null = null;
  /** How often a connection that awaits an answer asks whether its server lives, and how long it waits for that; `null` for never. */
  #liveness: { readonly everyMs: number; readonly withinMs: number } | null = null;
  #livenessTimer: Timer | null = null;
  /** The wait for an answer to the `Ping` that asks whether its server lives, while one is on its way. */
  #awaitsSign: Silence | null = null;

  /** @internal Use `connect`. */
  constructor(transport: Transport, settings: ConnectionSettings, telemetry: Telemetry | null = null) {
    this.#transport = transport;
    this.#settings = settings;
    this.#telemetry = telemetry;
    this.#readLoop = this.#read();
  }

  /** The database the connection is bound to; empty for a server-level connection. */
  get database(): string {
    return this.#settings.target.database;
  }

  /** The server's host, as the URL names it. */
  get host(): string {
    return this.#settings.target.host;
  }

  /** The server's port. */
  get port(): number {
    return this.#settings.target.port;
  }

  /** The server's release, from its answer to `Connect`; for diagnostics, never for choosing behaviour. */
  get serverVersion(): string {
    return this.#core.serverVersion ?? '';
  }

  /** The protocol version the connection speaks. */
  readonly protocolVersion: number = PROTOCOL_VERSION;

  /** The bound database's schema level, as the server last reported it. */
  get schemaLevel(): number {
    return this.#core.schemaLevel;
  }

  /** The session-state byte of the last answer: what the session holds (`SessionState` names the bits). */
  get sessionState(): number {
    return this.#core.sessionState;
  }

  /**
   * Whether any answer since the session began, or since its last `reset()`, reported that it holds state: a transaction, a
   * migration, settings or subscriptions.
   */
  get holdsSessionState(): boolean {
    return this.#core.holdsSessionState;
  }

  /** Whether the connection stopped: closed, ended by the server, or faulted. */
  get closed(): boolean {
    return this.#closing !== null || this.#failure !== null;
  }

  /** Why the connection stopped, when the server or the stream stopped it. */
  get failure(): Error | null {
    return this.#failure;
  }

  /** @internal The newest report the server gave of its group on this connection, `null` when it told of none. */
  get serverReport(): ServerReport | null {
    return this.#core.serverReport;
  }

  /** @internal Settles once the connection has ended, whoever ended it; it never rejects. */
  get ended(): Promise<void> {
    return this.#readLoop;
  }

  /**
   * Whether the connection can serve another user: open, nothing awaiting an answer, its request identifiers not exhausted and
   * no failed reset behind it. A pool returns only such a connection, after a `reset()` when it holds session state.
   */
  get reusable(): boolean {
    return !this.closed && this.#core.reusable && this.#requests.size === 0 && this.#core.queued === 0;
  }

  /** @internal Milliseconds since the server last sent anything. */
  get quietFor(): number {
    return performance.now() - this.#lastReceived;
  }

  /** @internal Sends the `Connect` and waits for its answer. */
  async handshake(request: ConnectRequest, signal: AbortSignal): Promise<void> {
    const { promise, resolve, reject } = Promise.withResolvers<undefined>();
    const onAbort = (): void => {
      reject(abortReason(signal));
    };
    if (signal.aborted) {
      onAbort();
    }
    signal.addEventListener('abort', onAbort, { once: true });
    try {
      const id = this.#core.connect(request);
      this.#requests.set(id, controlRequest(resolve, reject));
      this.#flush();
      await promise;
    } finally {
      signal.removeEventListener('abort', onAbort);
    }
  }

  /**
   * Returns the session to the state a fresh connection has, without signing in again: it rolls back a transaction or migration,
   * ends subscriptions and clears what `SET` changed. A reset that fails leaves the connection unusable for anyone else.
   */
  reset(): Promise<void> {
    const { promise, resolve, reject } = Promise.withResolvers<undefined>();
    try {
      this.#checkOpen();
      const id = this.#core.reset();
      this.#requests.set(id, controlRequest(resolve, reject));
      this.#flush();
    } catch (error) {
      reject(asError(error));
    }
    return promise;
  }

  /**
   * Runs a statement and streams its rows. Values travel only as parameters: write the statement with the `mql` template, or
   * as text with `@name` parameters and their values.
   */
  query<R extends object = Row>(statement: Statement, options?: QueryOptions): QueryResult<R>;
  query<R extends object = Row>(text: string, parameters?: Parameters, options?: QueryOptions): QueryResult<R>;
  query<R extends object = Row>(statement: Statement | string, second?: Parameters | QueryOptions, third?: QueryOptions): QueryResult<R> {
    return this.queryWith<R>(undefined, statement, second, third);
  }

  /** @internal `query`, its statement's delivery followed in `delivery`, as a transaction's statements are. */
  queryWith<R extends object = Row>(
    delivery: Delivery | undefined,
    statement: Statement | string,
    second: Parameters | QueryOptions | undefined,
    third: QueryOptions | undefined,
  ): QueryResult<R> {
    const stream = new ResultStream<R>({
      cancel: (id) => {
        this.#cancelRequests([id], null);
      },
      backlogChanged: () => {
        this.#backlogChanged();
      },
    });
    try {
      const { mql, parameters, options } = this.#resolve(statement, second, third);
      const read = delivery === undefined && !this.#holding ? this.declares?.() : null;
      const sent = delivery ?? (read === null || read === undefined ? undefined : ({ state: 'refused', read } satisfies Delivery));
      const id = this.submit(mql, parameters, options, stream, true, sent);
      stream.attach(id);
      if (this.#requests.has(id)) {
        this.#streams.add(stream as unknown as ResultStream);
      }
    } catch (error) {
      stream.onFail(asError(error));
    }
    return stream;
  }

  /**
   * Runs a statement and returns its whole answer: the kind of outcome, the affected count, the transaction or subscription it
   * names, and the rows of an answer with rows, such as a `RETURNING`.
   */
  execute(statement: Statement, options?: QueryOptions): Promise<ExecuteResult>;
  execute(text: string, parameters?: Parameters, options?: QueryOptions): Promise<ExecuteResult>;
  execute(statement: Statement | string, second?: Parameters | QueryOptions, third?: QueryOptions): Promise<ExecuteResult> {
    return this.executeWith(undefined, statement, second, third);
  }

  /** @internal `execute`, its statement's delivery followed in `delivery`, as a transaction's statements are. */
  async executeWith(
    delivery: Delivery | undefined,
    statement: Statement | string,
    second: Parameters | QueryOptions | undefined,
    third: QueryOptions | undefined,
  ): Promise<ExecuteResult> {
    const { mql, parameters, options } = this.#resolve(statement, second, third);
    return this.run(mql, parameters, options, true, delivery);
  }

  /**
   * @internal Runs a statement and returns its whole answer; `traced` false leaves it out of telemetry, as a batch's are,
   * `delivery` follows whether it was sent, and `commits` is as `submit` takes it. A statement the client refuses throws here, before
   * it returns.
   */
  run(
    mql: string,
    parameters: Parameters | undefined,
    options: QueryOptions | undefined,
    traced: boolean,
    delivery?: Delivery,
    commits?: string | null,
  ): Promise<ExecuteResult> {
    const sink = new ExecuteSink();
    this.submit(mql, parameters, options, sink, traced, delivery, commits);
    return sink.result;
  }

  /** @internal Starts the span and the clock of a batch of these statements' texts, when telemetry is on. */
  startBatchOperation(texts: readonly string[]): Operation | null {
    const { host, port, database } = this.#settings.target;
    return this.#telemetry === null ? null : this.#telemetry.startBatch(texts, { host, port, database });
  }

  /**
   * Runs `work` inside one transaction on this connection: `BEGIN TRANSACTION`, then `COMMIT` once `work` resolved and every
   * statement it started succeeded, or `ROLLBACK` when anything failed. An error of a retryable class, `Transient`, `Conflict` or
   * `ResourcePressure`, runs `work` again on this connection, within the retry options, as the first failure of a statement it sent
   * decides, or without one the failure that ended the attempt; a `COMMIT` whose outcome is unknown is never retried. The connection
   * is the only one `work` can run on, so a failure that would run it again on another, the connection's end, is thrown.
   */
  transaction<T>(work: (transaction: Transaction) => Promise<T>, options?: TransactionOptions): Promise<T> {
    return runTransaction(this, work, options ?? {});
  }

  /**
   * Runs statements as one atomic batch in about three round trips: `BEGIN TRANSACTION` and its answer, the statements
   * pipelined, and `COMMIT` once every one of them succeeded. The first failure cancels the statements still unanswered, rolls
   * the transaction back and throws a `MnemicBatchError` naming its position.
   *
   * The statements may end the transaction with a `COMMIT` or a `ROLLBACK` of their own and begin another. Each of these waits for every
   * answer before it and is waited for, and a statement outside a transaction commits by itself and goes alone, so nothing runs behind
   * a failure. When they leave no transaction open, the client sends no `COMMIT`.
   */
  batch(statements: readonly BatchStatement[], options?: BatchOptions): Promise<ExecuteResult[]> {
    return runBatch(
      {
        startOperation: (texts) => this.startBatchOperation(texts),
        lease: () => Promise.resolve({ connection: this, release: () => Promise.resolve() }),
      },
      statements,
      options ?? {},
    );
  }

  /**
   * Runs a `SUBSCRIBE` statement and returns the subscription it made, whose notifications `for await` reads. The subscription
   * belongs to this connection's session: a `reset()`, closing the connection or a failure of it ends the subscription too.
   *
   * ```ts
   * await using orders = await db.subscribe('SUBSCRIBE TO [Shop].[Orders]');
   * for await (const change of orders) { … }
   * ```
   */
  subscribe(statement: Statement, options?: SubscribeOptions): Promise<Subscription>;
  subscribe(text: string, parameters?: Parameters, options?: SubscribeOptions): Promise<Subscription>;
  subscribe(statement: Statement | string, second?: Parameters | SubscribeOptions, third?: SubscribeOptions): Promise<Subscription> {
    const { promise, resolve, reject } = Promise.withResolvers<Subscription>();
    try {
      const resolved = this.#resolve(statement, second, third);
      const options = resolved.options as SubscribeOptions | undefined;
      try {
        checkSubscribe(resolved.mql, options);
      } catch (error) {
        this.#failed(resolved.mql, error);
        throw error;
      }
      const bufferSize = options?.bufferSize;
      const signal = options?.signal;
      const sink: RequestSink = {
        onSchema: () => undefined,
        onRow: () => undefined,
        onEnd: () => {
          reject(new TypeError(`'${resolved.mql}' answered with rows, not with a subscription.`));
        },
        // Runs as the MqlOk is read, before the next frame: the first push can follow the answer at once.
        onOk: (frame) => {
          if (frame.subscriptionId === null || frame.subscriptionKind === null) {
            reject(new TypeError(`'${resolved.mql}' made no subscription.`));
            return;
          }
          const subscription = new Subscription(frame.subscriptionId, frame.subscriptionKind, this.#subscriptionHost, bufferSize);
          this.#subscriptions.set(subscription.id, subscription);
          if (signal?.aborted === true) {
            // Cancelled, yet made: it is released before the call reports the cancellation.
            subscription.unsubscribe().then(() => {
              reject(abortReason(signal));
            }, reject);
            return;
          }
          resolve(subscription);
        },
        onFail: reject,
      };
      this.submit(resolved.mql, resolved.parameters, signal === undefined ? undefined : { signal }, sink);
    } catch (error) {
      reject(asError(error));
    }
    return promise;
  }

  /** Sends `UNSUBSCRIBE`, and once it is answered stops routing the subscription's pushes. */
  async #unsubscribe(subscriptionId: string): Promise<void> {
    await this.run('UNSUBSCRIBE @subscriptionId', { subscriptionId }, undefined, true);
    this.#core.releaseSubscription(subscriptionId);
    this.#subscriptions.delete(subscriptionId);
  }

  /** Ends every subscription of the connection: quietly when its owner ended them, with the failure that ended the session. */
  #endSubscriptions(failure: Error | null): void {
    const ended = [...this.#subscriptions.values()];
    this.#subscriptions.clear();
    for (const subscription of ended) {
      subscription.end(failure);
    }
  }

  /** Sends a `Ping` and resolves with the round trip in milliseconds once its `Pong` arrives. */
  ping(): Promise<number> {
    const { promise, resolve, reject } = Promise.withResolvers<number>();
    try {
      this.#checkOpen();
      this.#sendPing({ started: performance.now(), resolve, reject });
    } catch (error) {
      reject(asError(error));
    }
    return promise;
  }

  /**
   * @internal Has the connection ask whether its server lives every `everyMs` while it awaits an answer, and closes it when nothing came
   * for `withinMs`.
   */
  watchAnswers(everyMs: number, withinMs: number): void {
    this.#liveness = { everyMs, withinMs };
  }

  /**
   * @internal Sends a `Ping` at once if the connection awaits an answer, and closes it when nothing comes in time, which is `withinMs`
   * where that is given. A `Ping` that waits already is enough, and has no more than that from now on.
   */
  probe(withinMs: number | undefined = this.#liveness?.withinMs): void {
    if (withinMs === undefined || this.#liveness === null || this.closed || this.#core.phase !== 'ready' || this.#requests.size === 0) {
      return;
    }
    if (this.#awaitsSign !== null) {
      this.#awaitsSign.within(withinMs);
      return;
    }
    const answered = (): void => {
      this.#awaitsSign?.stop();
      this.#awaitsSign = null;
    };
    this.#sendPing({ started: performance.now(), resolve: answered, reject: answered });
    this.#awaitsSign = this.onSilence(withinMs, () => {
      this.#abandon(new MnemicConnectionError('The server answered no Ping in time.', 'timeout'));
    });
  }

  /**
   * @internal Calls `silent` once nothing has arrived for `withinMs` after a `Ping` just sent, unless what it returns is stopped first,
   * which can also shorten the time, from then on.
   *
   * Whatever arrives counts, since a `Pong` waits behind the rows on their way, and so does what leaves in front of the `Ping`,
   * since that waits behind the statement being sent; what leaves behind it says nothing of the server. What has left may lie in the
   * system for longer, megabytes of it, so the time is longer by what those need that the server is not known to have read. Time in
   * which a slow reader keeps the connection from reading does not count. It counts in steps, each one step however long it took: a
   * process that stood still finds its timers due before it has read what arrived meanwhile.
   */
  onSilence(withinMs: number, silent: (withinMs: number) => void): Silence {
    let quiet = 0;
    let heard = this.#lastReceived;
    const pinged = this.#given;
    // The time what the server had not read as the Ping left may need, whatever it reads afterwards.
    const heldMs = Math.min(pinged - this.#readByServer, MOST_HELD) / LEAST_PER_MS;
    let patience = withinMs;
    let left = this.#transport.sent ?? pinged;
    const step = (): void => {
      const stepMs = patience / SILENCE_STEPS;
      const steps = SILENCE_STEPS + Math.floor(heldMs / stepMs);
      const sent = this.#transport.sent ?? pinged;
      const moves = left < pinged && sent > left;
      quiet = this.#resume === null && this.#lastReceived === heard && !moves ? quiet + 1 : 0;
      heard = this.#lastReceived;
      left = sent;
      if (quiet < steps) {
        timer = unref(setTimeout(step, stepMs));
      } else {
        silent(patience);
      }
    };
    let timer = unref(setTimeout(step, patience / SILENCE_STEPS));
    return {
      stop: () => {
        clearTimeout(timer);
      },
      within: (shorterMs) => {
        if (shorterMs < patience) {
          clearTimeout(timer);
          patience = shorterMs;
          quiet = 0;
          timer = unref(setTimeout(step, patience / SILENCE_STEPS));
        }
      },
    };
  }

  #armLiveness(): void {
    const { everyMs } = this.#liveness ?? {};
    if (everyMs === undefined || this.#livenessTimer !== null || this.closed) {
      return;
    }
    this.#livenessTimer = unref(
      setTimeout(() => {
        this.#livenessTimer = null;
        if (this.#requests.size > 0) {
          this.probe();
          this.#armLiveness();
        }
      }, everyMs),
    );
  }

  /**
   * Closes the connection: every request still awaiting its answer fails, and the server rolls back what the session left open.
   * Read every answer you need before closing.
   */
  close(): Promise<void> {
    this.#closing ??= this.#shutdown();
    return this.#closing;
  }

  [Symbol.asyncDispose](): Promise<void> {
    return this.close();
  }

  /**
   * @internal Marks the connection as running a transaction or batch, which another may not start beside; the function it returns
   * ends that scope, unless the connection left it since.
   */
  enterScope(what: string): () => void {
    if (
      this.#scope !== null ||
      (this.sessionState & (SessionState.Transaction | SessionState.JoinedTransaction | SessionState.Migration)) !== 0
    ) {
      throw new TypeError(`The session already holds a transaction or migration, so it cannot start a ${what}.`);
    }
    const scope = {};
    this.#scope = scope;
    return () => {
      if (this.#scope === scope) {
        this.#scope = null;
      }
    };
  }

  /**
   * @internal Leaves the transaction or batch the connection runs, as a pool does when the lease it ran on is given back: it sends
   * nothing more, so the next holder may start one of its own while it still settles.
   */
  leaveScope(): void {
    this.#scope = null;
  }

  /**
   * @internal Sends one statement for a sink; the batch and the transaction build on it. An untraced one has no span, and
   * `delivery`, when given, follows whether the statement was sent and, when it was not, why. `commits` marks a statement a
   * transaction or a batch sends of its own, as `delivery` does: the transaction a `COMMIT` commits, and `null` for any other.
   */
  submit(
    mql: string,
    parameters: Parameters | undefined,
    options: QueryOptions | undefined,
    sink: RequestSink,
    traced = true,
    delivery?: Delivery,
    commits?: string | null,
  ): number {
    const signal = options?.signal;
    const { host, port, database } = this.#settings.target;
    // The span starts before anything is checked, so a statement on a connection that stopped, one whose signal aborted before it
    // was sent and one the client refuses are each an operation that failed.
    const operation = this.#telemetry === null || !traced ? null : this.#telemetry.start(mql, { host, port, database });
    const asks = this.followsGroup || this.#settings.reportUnknownCommitOutcomes;
    const read = delivery?.read;
    let txId = options?.txId;
    let id: number;
    try {
      try {
        this.#checkOpen();
      } catch (error) {
        // Refused because the connection had already ended: the statement reports that end.
        if (delivery !== undefined) {
          delivery.state = 'ended';
        }
        throw error;
      }
      if (signal?.aborted === true) {
        throw abortReason(signal);
      }
      if (asks && txId === undefined && delivery === undefined && commits === undefined && this.#commitsAlone()) {
        txId = crypto.randomUUID();
      }
      id = this.#core.execute({
        mql,
        ...(parameters === undefined ? {} : { parameters }),
        ...(options?.includeTotalCount === undefined ? {} : { includeTotalCount: options.includeTotalCount }),
        ...(options?.readSources === undefined ? {} : { readSources: options.readSources }),
        ...(options?.page === undefined ? {} : { page: options.page }),
        ...(asks || options?.reportCommitOutcome === true ? { reportCommitOutcome: true } : {}),
        ...(txId === undefined ? {} : { txId }),
        ...(read === undefined ? {} : { read }),
      });
    } catch (error) {
      operation?.end(error, isAbortOf(error, signal));
      throw error;
    }
    if (delivery !== undefined) {
      delivery.state = 'sent';
    }
    this.#mayHaveEnded &&= this.#requests.size > 0;
    const byItself = this.#holding && this.listener !== null && maySave([mql]);
    const pending: Pending = {
      mql,
      annotations: NO_ANNOTATIONS,
      commits: asks ? (commits ?? txId ?? null) : null,
      sink,
      signal,
      onAbort: null,
      cancelReason: null,
      cancelled: false,
      held: 0,
      grace: null,
      operation,
      ...(delivery === undefined ? {} : { delivery }),
      byItself: this.#mayHaveEnded || (byItself && !isRollback(mql)),
      sentAt: moment(),
    };
    this.#mayHaveEnded ||= byItself;
    if (signal !== undefined) {
      pending.onAbort = () => {
        this.#cancelRequests([id], abortReason(signal));
      };
      signal.addEventListener('abort', pending.onAbort, { once: true });
    }
    this.#requests.set(id, pending);
    this.#flush();
    this.#armLiveness();
    return id;
  }

  /**
   * Whether a statement sent now commits in a transaction of its own: the session holds no transaction, joined transaction or
   * migration, as the answer read last reports it, and no request awaits its answer, which could change what the session holds before
   * the statement runs. A named statement the session runs inside a transaction is refused and ends it, and a statement's text never
   * decides.
   */
  #commitsAlone(): boolean {
    return (this.sessionState & HELD) === 0 && this.#requests.size === 0;
  }

  /**
   * @internal Cancels requests with one flush. One not yet written is withdrawn; one written gets a `CancelRequest` and must
   * answer within the cancellation grace, or the connection closes.
   */
  cancelRequests(ids: readonly number[], reason: Error | null): void {
    this.#cancelRequests(ids, reason);
  }

  #cancelRequests(ids: readonly number[], reason: Error | null): void {
    if (this.closed) {
      return;
    }
    const cancelled: number[] = [];
    for (const id of ids) {
      const pending = this.#requests.get(id);
      if (pending === undefined || pending.cancelled || pending.control !== undefined) {
        continue;
      }
      pending.cancelled = true;
      pending.cancelReason = reason;
      if (pending.delivery !== undefined) {
        pending.delivery.cancelled = true;
      }
      if (reason !== null) {
        pending.sink.onCancelling?.();
      }
      this.#core.cancel(id);
      cancelled.push(id);
    }
    this.#dispatch(this.#core.pollEvents());
    this.#flush();
    for (const id of cancelled) {
      const pending = this.#requests.get(id);
      if (pending !== undefined) {
        // Its caller may wait for the answer no longer, and a read that follows is not to miss what it wrote.
        if (this.#mayHaveWritten(pending) && pending.delivery?.settles !== true) {
          this.listener?.positionLost();
        }
        const grace = this.#settings.cancellationGrace;
        pending.grace = unref(
          setTimeout(() => {
            this.#abandon(
              new MnemicConnectionError(
                `A cancelled statement was not answered within ${grace} ms, so the connection was closed; what it did is unknown.`,
                'cancellation-timeout',
              ),
            );
          }, grace),
        );
      }
    }
  }

  /** Notes why the connection stopped, the first reason alone, and tells its pool before any caller learns of it. */
  #stopped(error: Error): void {
    if (this.#failure === null) {
      this.#failure = error;
      if (this.#closing === null) {
        this.listener?.ended(error);
      }
    }
  }

  #abandon(reason: Error): void {
    this.#stopped(reason);
    this.#core.abandon(reason);
    this.#dispatch(this.#core.pollEvents());
    this.#endSubscriptions(this.#failure);
    void this.close();
  }

  async #shutdown(): Promise<void> {
    this.#stopHeartbeat();
    this.#core.abandon(new MnemicConnectionError('The connection was closed.', 'closed'));
    this.#dispatch(this.#core.pollEvents());
    // Closing is the owner's end of the session's subscriptions, unless a failure ended them before.
    this.#endSubscriptions(this.#failure);
    this.#failPings(this.#failure ?? new MnemicConnectionError('The connection was closed.', 'closed'));
    await this.#transport.close();
    this.#resume?.();
    await this.#readLoop;
  }

  /** Resolves a call's statement; a call refused before it is sent is an operation that failed, recorded as such. */
  #resolve(
    statement: Statement | string,
    second: Parameters | QueryOptions | undefined,
    third: QueryOptions | undefined,
  ): ReturnType<typeof resolveStatement> {
    try {
      return resolveStatement(statement, second, third);
    } catch (error) {
      this.#failed(statementText(statement), error);
      throw error;
    }
  }

  /**
   * @internal Records a statement refused before it was sent on a handle the application finished with this connection, a lease
   * it gave back or a transaction that ended, as an operation that failed.
   */
  refused(mql: string | null, error: unknown): void {
    this.#failed(mql, error);
  }

  /** Records a statement that failed before it was sent, when telemetry is on. */
  #failed(mql: string | null, error: unknown): void {
    const { host, port, database } = this.#settings.target;
    this.#telemetry?.failed(mql, { host, port, database }, error);
  }

  #checkOpen(): void {
    if (this.#failure !== null) {
      throw this.#failure;
    }
    if (this.#closing !== null) {
      throw new MnemicConnectionError('The connection is closed.', 'closed', { outcome: 'not-sent' });
    }
  }

  #sendPing(waiter: PingWaiter | null): void {
    const payload = new Uint8Array(8);
    new DataView(payload.buffer).setBigUint64(0, this.#pingCounter++, true);
    this.#core.ping(payload);
    this.#pings.push(waiter);
    this.#flush();
    this.#pingEnds.push(this.#given);
  }

  #flush(): void {
    const chunks = this.#core.takeOutgoing();
    if (chunks.length > 0) {
      for (const { byteLength } of chunks) {
        this.#given += byteLength;
      }
      this.#transport.write(chunks);
      this.#armHeartbeat();
    }
  }

  #armHeartbeat(): void {
    if (this.#settings.heartbeatInterval === 0 || this.closed) {
      return;
    }
    if (this.#heartbeat !== null) {
      clearTimeout(this.#heartbeat);
    }
    this.#heartbeat = unref(
      setTimeout(() => {
        this.#heartbeat = null;
        if (!this.closed && this.#core.phase === 'ready') {
          this.#sendPing(null);
        }
      }, this.#settings.heartbeatInterval),
    );
  }

  #stopHeartbeat(): void {
    for (const timer of [this.#heartbeat, this.#livenessTimer]) {
      if (timer !== null) {
        clearTimeout(timer);
      }
    }
    this.#heartbeat = this.#livenessTimer = null;
    this.#awaitsSign?.stop();
    this.#awaitsSign = null;
  }

  #failPings(error: Error): void {
    for (const waiter of this.#pings.splice(0)) {
      waiter?.reject(error);
    }
  }

  #backlogged(): boolean {
    for (const stream of this.#streams) {
      if (stream.backlogged) {
        return true;
      }
    }
    // While a request awaits its answer the connection reads on past a subscription's bound, so unread notifications never
    // hold the answer back; the server's own bound on unread pushes protects it meanwhile.
    if (this.#requests.size > 0) {
      return false;
    }
    for (const subscription of this.#subscriptions.values()) {
      if (subscription.backlogged) {
        return true;
      }
    }
    return false;
  }

  #backlogChanged(): void {
    if (this.#resume !== null && !this.#backlogged()) {
      const resume = this.#resume;
      this.#resume = null;
      resume();
    }
  }

  async #read(): Promise<void> {
    try {
      for (;;) {
        if (this.#backlogged() && this.#closing === null) {
          // A consumer that has not caught up stops the reading, so the socket's flow control slows the server.
          await new Promise<void>((resolve) => {
            this.#resume = resolve;
          });
          continue;
        }
        const chunk = await this.#transport.read();
        this.#lastReceived = performance.now();
        if (chunk === null) {
          this.#core.receiveEnd();
        } else {
          this.#core.receive(chunk);
        }
        this.#dispatch(this.#core.pollEvents());
        this.#flush();
        if (chunk === null || this.#failure !== null) {
          break;
        }
      }
    } catch (error) {
      // A failure the transport reports ends the connection: one a transport of the application's rejects with as any other error is
      // wrapped, so every later statement fails with a connection error, which reports that end and decides as it.
      const failure =
        error instanceof MnemicConnectionError
          ? error
          : new MnemicConnectionError(`The connection failed: ${error instanceof Error ? error.message : String(error)}`, 'io', {
              cause: error,
            });
      this.#stopped(failure);
      this.#core.abandon(failure);
      this.#dispatch(this.#core.pollEvents());
      this.#endSubscriptions(this.#failure);
    }
    this.#stopHeartbeat();
    this.#failPings(this.#failure ?? new MnemicConnectionError('The connection was closed.', 'closed'));
    if (this.#closing === null) {
      // The server ended the connection, or it faulted: close this side promptly so the server can release it.
      await this.#transport.close();
    }
  }

  /**
   * Notes which statement began what the session holds, by an answer that reported `state`: the first to succeed since it held nothing.
   */
  #noteBegun(pending: Pending | undefined, state: number, succeeded: boolean): void {
    if ((state & (SessionState.Transaction | SessionState.Migration)) === 0) {
      this.#begunBy = null;
    } else if (succeeded) {
      this.#begunBy ??= pending?.delivery ?? {};
    }
  }

  /**
   * @internal Whether the session holds the transaction or the migration that the statement of `begun` began, as the answers read tell,
   * and not one that another call on the connection began since.
   */
  holdsWorkOf(begun: Delivery): boolean {
    return this.#begunBy === begun;
  }

  /**
   * @internal Whether the session may hold another call's transaction once it ran what was sent: a `BEGIN` or `JOIN` stands behind an
   * unanswered statement that may end the one it holds. One that no such statement stands before is surely refused.
   */
  mayBeginAnother(): boolean {
    let ends = false;
    for (const { mql } of this.#requests.values()) {
      const word = mql === null ? null : leadingWord(mql)?.toUpperCase();
      if (ends && (word === 'BEGIN' || word === 'JOIN')) {
        return true;
      }
      ends ||= word === 'COMMIT' || word === 'ROLLBACK' || word === 'ABORT';
    }
    return false;
  }

  #dispatch(events: readonly ProtocolEvent[]): void {
    for (const event of events) {
      switch (event.type) {
        case 'connected':
        case 'reset':
          this.#holding = false;
          this.#begunBy = null;
          // A reset, or a rebinding Connect, ends the session's subscriptions without a SubscriptionEnded frame.
          this.#endSubscriptions(null);
          this.#settle(event.requestId)?.control?.();
          break;
        case 'resultSchema':
          this.#requests.get(event.requestId)?.sink.onSchema(event.schema);
          break;
        case 'row': {
          const pending = this.#requests.get(event.requestId);
          if (pending === undefined) {
            break;
          }
          pending.sink.onRow(event.row, event.size);
          if (pending.cancelReason !== null) {
            // Rows after a cancel may still be the statement's outcome, so they are held, and only up to a bound, counted over
            // the bodies of the rows received and not yet delivered.
            pending.held = pending.sink.undeliveredBytes?.() ?? pending.held + event.size;
            if (pending.held > this.#settings.cancelledRowsLimit) {
              this.#abandon(
                new MnemicConnectionError(
                  `A cancelled statement's rows passed ${this.#settings.cancelledRowsLimit} bytes before its answer ended, so the connection was closed; what it did is unknown.`,
                  'cancelled-rows-limit',
                ),
              );
              break;
            }
          }
          break;
        }
        case 'resultEnd': {
          const pending = this.#settle(event.requestId);
          if (pending === undefined) {
            break;
          }
          noteState(pending, event.frame.sessionState);
          this.#noteBegun(pending, event.frame.sessionState, false);
          this.#hear(pending, event.frame.sessionState, true);
          this.#report(pending, true);
          // The core decides by the cancellation table whether the answer is the cancellation; rows a statement that completed
          // returned are its result.
          if (event.cancelled && pending.cancelReason !== null) {
            pending.operation?.end(pending.cancelReason, true);
            pending.sink.onFail(pending.cancelReason);
          } else if (event.cancelled) {
            // A query left early, whose answer marked its rows a prefix: the application cancelled it and the client settled it
            // without a server error, and the rows it read stay read.
            pending.operation?.end(new DOMException('The query was left before its answer ended.', 'AbortError'), true);
            pending.sink.onEnd(event.frame, this.#positionOf(pending));
          } else {
            pending.operation?.end(null);
            pending.sink.onEnd(event.frame, this.#positionOf(pending));
          }
          break;
        }
        case 'mqlOk': {
          // An MqlOk is the statement's result, a cancel or not: a write that completed is never reported cancelled.
          const pending = this.#settle(event.requestId);
          noteState(pending, event.frame.sessionState);
          this.#noteBegun(pending, event.frame.sessionState, true);
          this.#hear(pending, event.frame.sessionState, true);
          this.#report(pending, true);
          pending?.operation?.end(null);
          pending?.sink.onOk(event.frame, this.#positionOf(pending));
          break;
        }
        case 'error': {
          const { frame } = event;
          const pending = this.#settle(event.requestId);
          const { outcomeUnknown } = frame;
          if (pending?.delivery !== undefined) {
            pending.delivery.answered = { errorClass: frame.errorClass, outcome: outcomeUnknown === null ? null : outcomeUnknown ? 1 : 0 };
          }
          this.#noteBegun(pending, frame.sessionState, false);
          this.#hear(pending, frame.sessionState, false, outcomeUnknown === true || frame.code === COMMIT_OUTCOME_UNKNOWN);
          this.#report(pending, false);
          const error =
            frame.txId === null
              ? new MnemicError(frame.message, frame.errorClass, frame.code, frame.sessionState)
              : new MnemicTransactionOutcomeUnknownError(frame.message, frame.errorClass, frame.code, frame.sessionState, frame.txId);
          pending?.operation?.end(error);
          pending?.sink.onFail(event.cancelled ? (pending.cancelReason ?? leftEarly(error)) : error);
          break;
        }
        case 'requestFailed': {
          const pending = this.#settle(event.requestId);
          // The client's own cancel withdrew it unwritten, by its signal or by leaving its result early: the core fails it with an
          // AbortError, which no server answered, and the caller is told the signal's reason where it has one.
          const withdrawn = pending?.cancelled === true && event.outcome === 'not-sent';
          // Written and never answered, a commit the connection reports on is of unknown outcome, cancelled or not, and whatever rows
          // of it are on their way to the caller already. The notice that ends a session fails only requests that never ran.
          const commits = pending?.commits ?? null;
          if (
            event.outcome === 'unknown' &&
            !(event.error instanceof MnemicError) &&
            pending?.delivery?.settles !== true &&
            this.#mayHaveWritten(pending)
          ) {
            this.listener?.positionLost();
          }
          if (pending !== undefined && commits !== null && event.outcome === 'unknown' && !(event.error instanceof MnemicError)) {
            const unknown = unansweredCommit(commits, event.error);
            pending.operation?.end(unknown);
            pending.sink.onFail(unknown);
            break;
          }
          const failure = withdrawn ? (pending.cancelReason ?? event.error) : event.error;
          if (pending?.delivery !== undefined && event.outcome === 'not-sent') {
            // Never written: withdrawn by the client's cancel, or failed by the connection's end before its turn came.
            pending.delivery.state = withdrawn ? 'refused' : 'ended';
          }
          pending?.operation?.end(failure, withdrawn);
          // The notice that ends a session fails a cancelled request as its cancellation: the session never ran it to an outcome.
          const stopped = pending?.cancelled === true && event.error instanceof MnemicError;
          pending?.sink.onFail(stopped ? (pending.cancelReason ?? leftEarly(event.error)) : failure);
          break;
        }
        case 'pong': {
          const waiter = this.#pings.shift();
          this.#readByServer = Math.max(this.#readByServer, this.#pingEnds.shift() ?? 0);
          waiter?.resolve(performance.now() - waiter.started);
          break;
        }
        case 'connectRepeated': {
          // The Connect went again without what its server does not know: its answer is the second one's.
          const pending = this.#requests.get(event.requestId);
          if (pending !== undefined) {
            this.#requests.delete(event.requestId);
            this.#requests.set(event.repeatedAs, pending);
          }
          break;
        }
        case 'statementAnnotations': {
          const pending = this.#requests.get(event.requestId);
          if (pending !== undefined) {
            pending.annotations = new Map(event.frame.annotations.map(({ name, value }) => [name, value]));
          }
          break;
        }
        case 'sessionTerminated':
        case 'sessionEnded':
        case 'fault':
          this.#stopped(event.error);
          this.#endSubscriptions(this.#failure);
          break;
        case 'end':
          this.#stopped(new MnemicConnectionError('The server closed the connection.', 'closed'));
          this.#endSubscriptions(this.#failure);
          break;
        case 'closes':
          // The core closed the connection on its own, after a refused ResetSession: release the socket at once.
          this.#stopped(event.error);
          this.#endSubscriptions(this.#failure);
          void this.close();
          break;
        case 'changeNotification': {
          const subscription = this.#subscriptions.get(event.frame.subscriptionId);
          subscription?.deliver(changeNotification(event.frame, subscription.kind === 'dependency' ? 'dependency' : 'change'));
          break;
        }
        case 'pluginNotification':
          this.#subscriptions.get(event.frame.subscriptionId)?.deliver(pluginNotification(event.frame));
          break;
        case 'subscriptionEnded': {
          const subscription = this.#subscriptions.get(event.frame.subscriptionId);
          this.#subscriptions.delete(event.frame.subscriptionId);
          subscription?.end(event.error);
          break;
        }
        case 'serverGroup':
          this.onServerReport?.(event.report);
          break;
        case 'schemaChanged':
          break;
      }
    }
  }

  /** Tells the pool what a statement's answer says of the database's position, and notes what the session holds after it. */
  #hear(pending: Pending | undefined, state: number, succeeded: boolean, inDoubt = false): void {
    const { listener } = this;
    const mayHaveWritten = this.#mayHaveWritten(pending);
    this.#holding = (state & HELD) !== 0;
    if (listener === null || pending === undefined || pending.mql === null) {
      return;
    }
    listener.answered();
    const value = pending.annotations.get(POSITION);
    if (typeof value === 'bigint') {
      listener.positioned(value, pending.annotations.get(CURRENT) === true, pending.sentAt);
    }
    // An error that is not in doubt wrote nothing; a success without a position may have.
    const lost = inDoubt ? pending.delivery?.settles !== true : succeeded && typeof value !== 'bigint' && !this.#holding;
    if (mayHaveWritten && lost) {
      listener.positionLost();
    }
  }

  /**
   * Whether a statement may have written as far as the client can know, which never reads one: it declares no read, is no question of
   * the client's own and, inside a transaction, may commit by itself, as its `COMMIT` does.
   */
  #mayHaveWritten(pending: Pending | undefined): boolean {
    if (pending === undefined || pending.mql === null) {
      return false;
    }
    const { read, asks } = pending.delivery ?? {};
    return read === undefined && asks !== true && (!this.#holding || pending.byItself === true);
  }

  /** The position an answer told, as text, `null` when it told none. */
  #positionOf(pending: Pending | undefined): string | null {
    const value = pending?.annotations.get(POSITION);
    const group = this.serverReport?.groupId;
    return typeof value === 'bigint' && group !== undefined ? positionText({ group, value, database: this.database }) : null;
  }

  /** Hands the application a statement's answer before its caller sees it end, and nothing for a Connect or ResetSession. */
  #report(pending: Pending | undefined, succeeded: boolean): void {
    const handler = this.#settings.onStatementAnswered;
    if (handler === null || pending === undefined || pending.mql === null) {
      return;
    }
    try {
      const returned = handler({ mql: pending.mql, succeeded, annotations: pending.annotations });
      if (returned instanceof Promise) {
        // An async handler's rejection is dropped as what a handler throws is, rather than left unhandled.
        returned.catch(() => undefined);
      }
    } catch {
      // Nothing a handler throws fails the answer it was told of.
    }
  }

  #settle(requestId: number): Pending | undefined {
    const pending = this.#requests.get(requestId);
    if (pending === undefined) {
      return undefined;
    }
    this.#requests.delete(requestId);
    if (this.#requests.size === 0) {
      // Every request was answered, so nothing of any lies on the way.
      this.#readByServer = this.#given;
    }
    if (pending.onAbort !== null && pending.signal !== undefined) {
      pending.signal.removeEventListener('abort', pending.onAbort);
    }
    if (pending.grace !== null) {
      clearTimeout(pending.grace);
    }
    if (pending.sink instanceof ResultStream) {
      this.#streams.delete(pending.sink as ResultStream);
      this.#backlogChanged();
    }
    return pending;
  }
}

const NO_ANNOTATIONS: ReadonlyMap<string, string | bigint | boolean> = new Map();

/** What a session holds while a statement of it commits nothing by itself. */
const HELD = SessionState.Transaction | SessionState.JoinedTransaction | SessionState.Migration;

/** The annotations by which a server of a group tells how far an answer's database had come (Protocol/server-groups.md#positions). */
const POSITION = 'mnemic.position';
const CURRENT = 'mnemic.current';

function asError(error: unknown): Error {
  return error instanceof Error ? error : new Error(String(error));
}

/** The record of a Connect or ResetSession, which settles on its Ok or fails on its Error. */
function controlRequest(resolve: (value: undefined) => void, reject: (error: Error) => void): Pending {
  return {
    mql: null,
    annotations: NO_ANNOTATIONS,
    commits: null,
    sink: { onSchema: () => undefined, onRow: () => undefined, onEnd: () => undefined, onOk: () => undefined, onFail: reject },
    signal: undefined,
    onAbort: null,
    cancelReason: null,
    cancelled: false,
    held: 0,
    grace: null,
    operation: null,
    sentAt: 0,
    control: () => {
      resolve(undefined);
    },
  };
}

/** Separates a statement, its parameters and its options, for either form of `query` and `execute`. */
export function resolveStatement(
  statement: Statement | string,
  second: Parameters | QueryOptions | undefined,
  third: QueryOptions | undefined,
): { mql: string; parameters: Parameters | undefined; options: QueryOptions | undefined } {
  if (statement instanceof Statement) {
    if (third !== undefined) {
      throw new TypeError('An mql statement carries its own parameters; pass only options after it.');
    }
    return { mql: statement.text, parameters: statement.parameters, options: second as QueryOptions | undefined };
  }
  if (typeof statement !== 'string') {
    throw new TypeError('A statement is MQL text or an mql template.');
  }
  return { mql: statement, parameters: second as Parameters | undefined, options: third };
}
