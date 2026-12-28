// SPDX-License-Identifier: Apache-2.0
// OpenTelemetry, after the database-client semantic conventions: a client span and a `db.client.operation.duration` measurement
// per statement, and the pool's `db.client.connection.*` metrics. The `@opentelemetry/api` package is an optional peer: the
// client finds it when it is installed, or takes it from the options, and without it records nothing and pays nothing.
import {
  MnemicConnectionError,
  MnemicError,
  MnemicProtocolError,
  MnemicTransactionOutcomeUnknownError,
  refusedWithoutEnding,
} from '../errors.ts';
import { isBlank } from '../protocol/fold.ts';
import { CLIENT_VERSION } from '../version.ts';
import { leadingWord } from './brackets.ts';

/** An attribute value OpenTelemetry takes. */
type AttributeValue = string | number | boolean;
type Attributes = Record<string, AttributeValue>;

interface OtelSpan {
  setAttribute(key: string, value: AttributeValue): unknown;
  setStatus(status: { code: number; message?: string }): unknown;
  end(): void;
}

interface OtelObservableResult {
  observe(value: number, attributes?: Attributes): void;
}

interface OtelObservable {
  addCallback(callback: (result: OtelObservableResult) => void): void;
  removeCallback(callback: (result: OtelObservableResult) => void): void;
}

interface InstrumentOptions {
  description?: string;
  unit?: string;
  advice?: { explicitBucketBoundaries?: number[] };
}

interface OtelMeter {
  createHistogram(name: string, options?: InstrumentOptions): { record(value: number, attributes?: Attributes): void };
  createCounter(name: string, options?: InstrumentOptions): { add(value: number, attributes?: Attributes): void };
  createObservableUpDownCounter(name: string, options?: InstrumentOptions): OtelObservable;
}

/** The members of the `@opentelemetry/api` module the client calls. */
export interface OpenTelemetryApi {
  readonly trace: {
    getTracer(
      name: string,
      version?: string,
    ): {
      startSpan(name: string, options?: { kind?: number; attributes?: Attributes }, context?: unknown): OtelSpan;
    };
  };
  readonly metrics: { getMeter(name: string, version?: string): OtelMeter };
  readonly context: { active(): unknown };
}

/** How a client reports to OpenTelemetry. */
export interface TelemetryOptions {
  /**
   * The `@opentelemetry/api` module. Left out, the client imports it where the package is installed and records nothing where it
   * is not; `false` records nothing. A Workers bundle passes it, since a bundle has no package to import at run time.
   */
  readonly api?: OpenTelemetryApi | false;
  /** Records each statement's text as `db.query.text`; off by default. Values never appear in it: they are parameters. */
  readonly captureQueryText?: boolean;
  /** The pool's `db.client.connection.pool.name`; `host:port/database` by default. */
  readonly poolName?: string;
}

/** The instrumentation scope: the package's name as npm lists it, with the client's release as its version. */
const SCOPE = '@mnemic/client';
const SPAN_KIND_CLIENT = 2;
const STATUS_ERROR = 2;
/** The bucket boundaries the conventions advise for database durations, in seconds. */
const DURATION_BUCKETS = [0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1, 5, 10];

/** Where a statement runs: the attributes every one of its measurements carries. */
export interface Endpoint {
  readonly host: string;
  readonly port: number;
  readonly database: string;
}

/**
 * The statement's leading keyword as the statement writes it, in its own case: past what comes before its first word, the white
 * space MQL skips, U+0020 and U+0009 to U+000D, and comments (`leadingWord`), the run of ASCII letters and `_` that word begins
 * with, such as `FROM`, `insert` or `BEGIN`, and `SUBSCRIBE` for `SUBSCRIBE1`; `null` when it begins with no word, as one does
 * that begins with a digit or with any other white space, such as U+00A0.
 */
export function operationName(mql: string): string | null {
  const word = leadingWord(mql);
  return word === null ? null : (/^[A-Za-z_]+/u.exec(word)?.[0] ?? null);
}

/**
 * The conventions' `error.type`: `<Class>/<CODE>` for an error the server answered, a cancellation it answered and a
 * SessionTerminated notice included; otherwise the shared value of the client's own failure: `Cancelled`, `Timeout`,
 * `ConnectionFailed`, `ProtocolFault`, `PoolExhausted`, `NoServer`, `Refused` or `_OTHER`. A statement refused because its connection had
 * already ended fails with that end's own failure, and so reports it; one refused for what it holds, for a limit or on a handle the
 * application finished, a connection that used every request identifier and a client it closed among them, is `Refused`.
 */
export function errorType(error: unknown): string {
  if (error instanceof MnemicTransactionOutcomeUnknownError && error.cause !== undefined) {
    // The server answered nothing: the failure is the connection's.
    return errorType(error.cause);
  }
  if (error instanceof MnemicError) {
    return `${error.errorClass}/${error.code}`;
  }
  if (error instanceof MnemicProtocolError) {
    return 'ProtocolFault';
  }
  if (error instanceof MnemicConnectionError) {
    if (refusedWithoutEnding(error)) {
      return 'Refused';
    }
    return error.reason === 'timeout' || error.reason === 'cancellation-timeout' ? 'Timeout' : 'ConnectionFailed';
  }
  if (error instanceof Error) {
    if (error.name === 'MnemicPoolExhaustedError') {
      return 'PoolExhausted';
    }
    if (error.name === 'MnemicNoServerError') {
      return 'NoServer';
    }
    // The application's own timeout, such as AbortSignal.timeout(), is a Timeout; any other cancellation of its own Cancelled.
    if (error.name === 'TimeoutError') {
      return 'Timeout';
    }
    if (error.name === 'AbortError') {
      return 'Cancelled';
    }
    // A value or a statement the client refused before sending it.
    if (error instanceof TypeError || error instanceof RangeError) {
      return 'Refused';
    }
  }
  return '_OTHER';
}

/** One operation being measured. `cancelled` marks a failure the application's cancellation settled without a server error. */
export interface Operation {
  end(error: unknown, cancelled?: boolean): void;
}

/** The instruments of one client, made once from the API. */
export class Telemetry {
  readonly #api: OpenTelemetryApi;
  readonly #captureQueryText: boolean;
  readonly #tracer: ReturnType<OpenTelemetryApi['trace']['getTracer']>;
  readonly #meter: OtelMeter;
  readonly #duration: { record(value: number, attributes?: Attributes): void };
  readonly poolName: string | undefined;
  #servers: ServersTelemetry | null = null;

  constructor(api: OpenTelemetryApi, options: TelemetryOptions) {
    this.#api = api;
    this.#captureQueryText = options.captureQueryText === true;
    this.poolName = options.poolName;
    this.#tracer = api.trace.getTracer(SCOPE, CLIENT_VERSION);
    this.#meter = api.metrics.getMeter(SCOPE, CLIENT_VERSION);
    this.#duration = this.#meter.createHistogram('db.client.operation.duration', {
      description: 'Duration of database client operations.',
      unit: 's',
      advice: { explicitBucketBoundaries: DURATION_BUCKETS },
    });
  }

  /** What a client measures of its servers. It names none of them, since they come and go and each address would be a series of its own. */
  get servers(): ServersTelemetry {
    if (this.#servers === null) {
      const system = { 'db.system.name': 'mnemic' };
      const waitTime = this.#meter.createHistogram('mnemic.client.server.wait_time', {
        description: 'The time a call waited until a server fitted it.',
        unit: 's',
        advice: { explicitBucketBoundaries: DURATION_BUCKETS },
      });
      const moves = this.#meter.createCounter('mnemic.client.server.moves', {
        description: 'The number of times a call went on at another server than its attempt before.',
        unit: '{move}',
      });
      const changes = this.#meter.createCounter('mnemic.client.server.writable_changes', {
        description: 'The number of times a pool saw another server take over the writes.',
        unit: '{change}',
      });
      const unknown = this.#meter.createCounter('mnemic.client.unknown_outcomes', {
        description: 'The number of calls that failed without anybody knowing whether their work took effect.',
        unit: '{call}',
      });
      this.#servers = {
        chose: (milliseconds, reads, found) => {
          const access = { ...system, 'mnemic.client.access': reads ? 'read' : 'write' };
          waitTime.record(milliseconds / 1000, found ? access : { ...access, 'error.type': 'NoServer' });
        },
        moved: () => {
          moves.add(1, system);
        },
        changedWritable: () => {
          changes.add(1, system);
        },
        outcomeUnknown: () => {
          unknown.add(1, system);
        },
      };
    }
    return this.#servers;
  }

  /** Starts the span and the clock of one statement, as a child of the active context. */
  start(mql: string, endpoint: Endpoint): Operation {
    return this.#start(operationName(mql), mql, endpoint, undefined);
  }

  /**
   * Records a statement that failed before it was sent, which is an operation like any other: refused, withdrawn by its signal
   * (`cancelled`), or given no connection by a pool. `mql` is `null` for a call refused before it named a statement.
   */
  failed(mql: string | null, endpoint: Endpoint, error: unknown, cancelled = false): void {
    this.#start(mql === null ? null : operationName(mql), mql, endpoint, undefined).end(error, cancelled);
  }

  /**
   * Starts the span and the clock of a batch: `BATCH` and the keyword every statement begins with, or `BATCH` alone, for two or
   * more statements; a batch of one is that statement; an empty batch is a `BATCH` of size 0 without a text.
   */
  startBatch(texts: readonly string[], endpoint: Endpoint): Operation {
    const [first] = texts;
    if (texts.length === 1 && first !== undefined) {
      return this.start(first, endpoint);
    }
    if (first === undefined) {
      return this.#start('BATCH', null, endpoint, 0);
    }
    const keywords = texts.map(operationName);
    const keyword = keywords[0] ?? null;
    const shared = keyword !== null && keywords.every((k) => k === keyword) ? ` ${keyword}` : '';
    const text = texts.every((t) => t === first) ? first : texts.join('; ');
    return this.#start(`BATCH${shared}`, text, endpoint, texts.length);
  }

  #start(operation: string | null, text: string | null, endpoint: Endpoint, batchSize: number | undefined): Operation {
    const attributes: Attributes = { 'db.system.name': 'mnemic', 'server.address': endpoint.host, 'server.port': endpoint.port };
    if (!isBlank(endpoint.database)) {
      attributes['db.namespace'] = endpoint.database;
    }
    if (operation !== null) {
      attributes['db.operation.name'] = operation;
    }
    // The target is the database, or the server on a server-level connection.
    // On a server-level connection, the server as a URL's authority writes it: an IPv6 address in brackets.
    const authority = `${endpoint.host.includes(':') ? `[${endpoint.host}]` : endpoint.host}:${String(endpoint.port)}`;
    const target = isBlank(endpoint.database) ? authority : endpoint.database;
    const name = operation === null ? target : `${operation} ${target}`;
    const spanAttributes: Attributes = { ...attributes };
    if (batchSize !== undefined) {
      spanAttributes['db.operation.batch.size'] = batchSize;
    }
    if (this.#captureQueryText && text !== null) {
      spanAttributes['db.query.text'] = text;
    }
    const span = this.#tracer.startSpan(name, { kind: SPAN_KIND_CLIENT, attributes: spanAttributes }, this.#api.context.active());
    const started = performance.now();
    let ended = false;
    return {
      end: (error: unknown, cancelled = false) => {
        if (ended) {
          return;
        }
        ended = true;
        // The duration carries the span's attributes but the query text and the batch size.
        const measured: Attributes = { ...attributes };
        if (error !== null && error !== undefined) {
          const own = error instanceof Error && error.name === 'TimeoutError' ? 'Timeout' : 'Cancelled';
          const type = cancelled && !(error instanceof MnemicError) ? own : errorType(error);
          measured['error.type'] = type;
          span.setAttribute('error.type', type);
          if (error instanceof MnemicError && !(error instanceof MnemicTransactionOutcomeUnknownError && error.cause !== undefined)) {
            measured['db.response.status_code'] = error.code;
            span.setAttribute('db.response.status_code', error.code);
          }
          span.setStatus({ code: STATUS_ERROR, message: error instanceof Error ? error.message : type });
        }
        span.end();
        this.#duration.record((performance.now() - started) / 1000, measured);
      },
    };
  }

  /**
   * The pool's instruments, observing its counts and recording its waits, each with the pool's name and the database, server and
   * port of its connections; `dispose` stops the observations. A connection leased, probed for a lease or reset on its return is
   * `used`, one being opened in neither state.
   */
  pool(name: string, endpoint: Endpoint, stats: () => { idle: number; used: number; pending: number; limit: number }): PoolTelemetry {
    const meter = this.#meter;
    const pool: Attributes = {
      'db.client.connection.pool.name': name,
      'db.system.name': 'mnemic',
      'server.address': endpoint.host,
      'server.port': endpoint.port,
    };
    if (!isBlank(endpoint.database)) {
      pool['db.namespace'] = endpoint.database;
    }
    const count = meter.createObservableUpDownCounter('db.client.connection.count', {
      description: 'The number of connections that are currently in the state described by the state attribute.',
      unit: '{connection}',
    });
    const limit = meter.createObservableUpDownCounter('db.client.connection.limit', {
      description: 'The maximum number of open connections allowed.',
      unit: '{connection}',
    });
    const pending = meter.createObservableUpDownCounter('db.client.connection.pending_requests', {
      description: 'The number of current pending requests for an open connection.',
      unit: '{request}',
    });
    const observeCount = (result: OtelObservableResult): void => {
      const now = stats();
      result.observe(now.idle, { ...pool, 'db.client.connection.state': 'idle' });
      result.observe(now.used, { ...pool, 'db.client.connection.state': 'used' });
    };
    const observeLimit = (result: OtelObservableResult): void => {
      result.observe(stats().limit, pool);
    };
    const observePending = (result: OtelObservableResult): void => {
      result.observe(stats().pending, pool);
    };
    count.addCallback(observeCount);
    limit.addCallback(observeLimit);
    pending.addCallback(observePending);
    const seconds = (instrument: string, description: string): { record(value: number, attributes?: Attributes): void } =>
      meter.createHistogram(instrument, { description, unit: 's', advice: { explicitBucketBoundaries: DURATION_BUCKETS } });
    const createTime = seconds('db.client.connection.create_time', 'The time it took to create a new connection.');
    const waitTime = seconds('db.client.connection.wait_time', 'The time it took to obtain an open connection from the pool.');
    const useTime = seconds('db.client.connection.use_time', 'The time between borrowing a connection and returning it to the pool.');
    const timeouts = meter.createCounter('db.client.connection.timeouts', {
      description: 'The number of connection timeouts that have occurred trying to obtain a connection from the pool.',
      unit: '{timeout}',
    });
    return {
      created: (milliseconds) => {
        createTime.record(milliseconds / 1000, pool);
      },
      waited: (milliseconds) => {
        waitTime.record(milliseconds / 1000, pool);
      },
      used: (milliseconds) => {
        useTime.record(milliseconds / 1000, pool);
      },
      timedOut: () => {
        timeouts.add(1, pool);
      },
      dispose: () => {
        count.removeCallback(observeCount);
        limit.removeCallback(observeLimit);
        pending.removeCallback(observePending);
      },
    };
  }
}

/** What a client reports of the servers of its group. */
export interface ServersTelemetry {
  /** A call waited until a server fitted it, without the opening of a connection, or found none in its time. */
  chose(milliseconds: number, reads: boolean, found: boolean): void;
  /** A call went on at another server than its attempt before. */
  moved(): void;
  /** Another server took over the writes. */
  changedWritable(): void;
  /** A call failed, and nobody knows whether its work took effect. */
  outcomeUnknown(): void;
}

/** What a pool reports. */
export interface PoolTelemetry {
  created(milliseconds: number): void;
  waited(milliseconds: number): void;
  used(milliseconds: number): void;
  timedOut(): void;
  dispose(): void;
}

/** The instruments the options ask for, or `null` when there is no API to report to. */
export async function resolveTelemetry(
  options: TelemetryOptions | undefined,
  load: (() => Promise<unknown>) | null,
): Promise<Telemetry | null> {
  if (options?.api === false) {
    return null;
  }
  let api: unknown = options?.api;
  if (api === undefined) {
    if (load === null) {
      return null;
    }
    try {
      api = await load();
    } catch {
      return null;
    }
  }
  const candidate = api as Partial<OpenTelemetryApi> | null;
  if (candidate?.trace === undefined || candidate.metrics === undefined || candidate.context === undefined) {
    return null;
  }
  return new Telemetry(candidate as OpenTelemetryApi, options ?? {});
}
