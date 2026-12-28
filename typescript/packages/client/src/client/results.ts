// SPDX-License-Identifier: Apache-2.0
import type { ExecuteOptions } from '../protocol/client-frames.ts';
import type { ResultSchema } from '../protocol/schema.ts';
import type { MqlOkFrame, ResultEndFrame } from '../protocol/server-frames.ts';
import type { Row } from '../values/value.ts';

/** How a statement's result is delivered, and when to stop waiting for it. */
export interface QueryOptions extends ExecuteOptions {
  /**
   * Cancels the statement. One not yet sent is never sent; one sent is cancelled on the server, and its own answer settles it:
   * a statement that completed before the cancel took effect, such as a committed write, reports its result rather than the
   * cancellation, and every other outcome rejects with the signal's reason.
   */
  readonly signal?: AbortSignal;
}

/** How a statement's answer ended. */
export interface ResultSummary {
  /** `rows` for an answer with rows, `affected` for a count of the documents a statement changed, `done` for neither. */
  readonly kind: 'rows' | 'affected' | 'done';
  /** The session-state byte: what the session holds once the statement settled (`SessionState` names the bits). */
  readonly sessionState: number;
  /**
   * For rows: `true` when they are the outcome of a statement that ran to completion, such as a write's `RETURNING` or a
   * `LIST`, and `false` for the rows of a query.
   */
  readonly statementOutcome: boolean;
  /** The number of rows the statement returns, when the request asked for it and the statement reports one. */
  readonly totalCount: bigint | null;
  /** The number of documents the statement affected, for `affected`. */
  readonly affectedCount: bigint | null;
  /** The server's message for people; never parse it. */
  readonly message: string;
  /** The transaction `BEGIN TRANSACTION` began or `JOIN TRANSACTION` joined. */
  readonly txId: string | null;
  /** The subscription `SUBSCRIBE` made. */
  readonly subscriptionId: string | null;
  /**
   * How far the database had come, as text another client's read takes as `after`; `null` when the server told none, as one that belongs
   * to no server group.
   */
  readonly position: string | null;
}

/** The whole answer to a statement run with `execute`. */
export interface ExecuteResult extends ResultSummary {
  /** The result schema of an answer with rows, or `null`. */
  readonly schema: ResultSchema | null;
  /** The rows of an answer with rows, such as a `RETURNING`; empty otherwise. */
  readonly rows: readonly Row[];
}

/**
 * The answer to a statement run with `query`, read as it streams: iterate it for its rows. Rows wait in a bounded buffer, and
 * a full buffer stops the connection reading, so a result is read to its end, or left early with `break`, which cancels the
 * rest of it; a query left before it was sent is never sent, and `summary()` rejects with an `AbortError`. An error that ends
 * the answer is thrown by the iteration: rows read before it are not a result.
 */
export interface QueryResult<R extends object = Row> extends AsyncIterable<R> {
  /** The result schema, once it arrived; `null` when the statement answered without rows. */
  schema(): Promise<ResultSchema | null>;
  /** How the answer ended, once it did. */
  summary(): Promise<ResultSummary>;
  /** Every row, read to the end of the answer. */
  all(): Promise<R[]>;
}

export function summaryOfEnd(frame: ResultEndFrame, position: string | null): ResultSummary {
  return {
    kind: 'rows',
    sessionState: frame.sessionState,
    statementOutcome: frame.statementOutcome,
    totalCount: frame.totalCount < 0n ? null : frame.totalCount,
    affectedCount: null,
    message: '',
    txId: null,
    subscriptionId: null,
    position,
  };
}

export function summaryOfOk(frame: MqlOkFrame, position: string | null): ResultSummary {
  return {
    kind: frame.resultKind,
    sessionState: frame.sessionState,
    statementOutcome: true,
    totalCount: null,
    affectedCount: frame.resultKind === 'affected' ? frame.affectedCount : null,
    message: frame.message,
    txId: frame.txId,
    subscriptionId: frame.subscriptionId,
    position,
  };
}

/** What the connection delivers to the owner of one request. */
export interface RequestSink {
  onSchema(schema: ResultSchema): void;
  onRow(row: Row, size: number): void;
  /** How the answer ended, with the position it told. */
  onEnd(frame: ResultEndFrame, position: string | null): void;
  onOk(frame: MqlOkFrame, position: string | null): void;
  /** The server's Error answer, or a failure of the connection; either is the request's last delivery. */
  onFail(error: Error): void;
  /** The request was cancelled: rows that follow may still be the outcome of a statement that completed. */
  onCancelling?(): void;
  /** The bytes of the row bodies received and not yet delivered to the application. */
  undeliveredBytes?(): number;
}

/** What a streaming result asks of its connection. */
export interface ResultHost {
  cancel(requestId: number): void;
  backlogChanged(): void;
}

interface Deferred<T> {
  readonly promise: Promise<T>;
  readonly resolve: (value: T) => void;
  readonly reject: (error: Error) => void;
}

function deferred<T>(): Deferred<T> {
  const { promise, resolve, reject } = Promise.withResolvers<T>();
  // The owner may never ask; a rejection nobody awaits must not become an unhandled one.
  promise.catch(() => undefined);
  return { promise, resolve, reject };
}

/** Rows a result buffers before it stops the connection reading. */
export const RESULT_HIGH_WATER_ROWS = 1024;
/** Row bytes a result buffers before it stops the connection reading. */
export const RESULT_HIGH_WATER_BYTES: number = 4 * 1024 * 1024;

/** The streaming result of one query, fed by its connection. */
export class ResultStream<R extends object = Row> implements QueryResult<R>, RequestSink {
  readonly #host: ResultHost;
  #requestId = 0;
  #rows: R[] = [];
  #sizes: number[] = [];
  #head = 0;
  #bufferedBytes = 0;
  #finished = false;
  #error: Error | null = null;
  #discarding = false;
  #holding = false;
  #unbounded = false;
  #iterated = false;
  #wake: (() => void) | null = null;
  readonly #schema = deferred<ResultSchema | null>();
  #started = false;
  #handedOut = false;
  #gathers = false;
  readonly #summary = deferred<ResultSummary>();

  constructor(host: ResultHost) {
    this.#host = host;
  }

  attach(requestId: number): void {
    this.#requestId = requestId;
  }

  /** Whether the buffer holds as much as a result may before the connection stops reading. */
  get backlogged(): boolean {
    if (this.#holding || this.#unbounded) {
      // The answer to a cancel, or to a transaction's statement, must arrive, so these rows never stop the reading.
      return false;
    }
    const rows = this.#rows.length - this.#head;
    return rows >= RESULT_HIGH_WATER_ROWS || this.#bufferedBytes >= RESULT_HIGH_WATER_BYTES;
  }

  /** Whether the buffer has drained enough for the connection to read again. */
  get drained(): boolean {
    const rows = this.#rows.length - this.#head;
    return rows < RESULT_HIGH_WATER_ROWS / 2 && this.#bufferedBytes < RESULT_HIGH_WATER_BYTES / 2;
  }

  #notify(): void {
    const wake = this.#wake;
    this.#wake = null;
    wake?.();
  }

  schema(): Promise<ResultSchema | null> {
    return this.#schema.promise;
  }

  /** Whether the answer's rows began, which the application may read already. */
  get started(): boolean {
    return this.#started;
  }

  /** Whether the application was handed a row, or left the rest of them. */
  get handedOut(): boolean {
    return this.#handedOut;
  }

  onSchema(schema: ResultSchema): void {
    this.#started = true;
    this.#schema.resolve(schema);
  }

  onRow(row: Row, size: number): void {
    if (this.#discarding) {
      return;
    }
    this.#rows.push(row as R);
    this.#sizes.push(size);
    this.#bufferedBytes += size;
    this.#notify();
    if (this.backlogged) {
      this.#host.backlogChanged();
    }
  }

  /** Buffers every row from now on, so the answer's end arrives whether or not anyone reads the rows. */
  unbound(): void {
    this.#unbounded = true;
    this.#host.backlogChanged();
  }

  /** The bytes of the rows buffered and not yet read by the application. */
  undeliveredBytes(): number {
    return this.#bufferedBytes;
  }

  onCancelling(): void {
    // Until the answer says whether the rows are a statement's outcome, none of them is handed out.
    this.#holding = true;
  }

  onEnd(frame: ResultEndFrame, position: string | null): void {
    this.#holding = false;
    this.#finish(summaryOfEnd(frame, position));
  }

  onOk(frame: MqlOkFrame, position: string | null): void {
    this.#holding = false;
    this.#schema.resolve(null);
    this.#finish(summaryOfOk(frame, position));
  }

  #finish(summary: ResultSummary): void {
    this.#finished = true;
    this.#summary.resolve(summary);
    this.#notify();
  }

  onFail(error: Error): void {
    this.#error = error;
    this.#finished = true;
    // An answer that ends in an Error is no result: the rows not yet read are discarded.
    this.#clear();
    this.#schema.reject(error);
    this.#summary.reject(error);
    this.#notify();
    this.#host.backlogChanged();
  }

  #clear(): void {
    this.#rows = [];
    this.#sizes = [];
    this.#head = 0;
    this.#bufferedBytes = 0;
  }

  summary(): Promise<ResultSummary> {
    return this.#summary.promise;
  }

  async all(): Promise<R[]> {
    const rows: R[] = [];
    // Gathered first, they reach the application all together or not at all.
    this.#gathers = true;
    for await (const row of this) {
      rows.push(row);
    }
    return rows;
  }

  [Symbol.asyncIterator](): AsyncIterator<R> {
    if (this.#iterated) {
      throw new TypeError('A query result is read once; it holds no rows for a second iteration.');
    }
    this.#iterated = true;
    return {
      next: async (): Promise<IteratorResult<R>> => {
        for (;;) {
          const row = this.#holding ? undefined : this.#rows[this.#head];
          if (row !== undefined) {
            this.#handedOut = !this.#gathers;
            this.#bufferedBytes -= this.#sizes[this.#head] ?? 0;
            this.#head++;
            if (this.#head > 256 && this.#head * 2 > this.#rows.length) {
              this.#rows = this.#rows.slice(this.#head);
              this.#sizes = this.#sizes.slice(this.#head);
              this.#head = 0;
            }
            if (this.drained) {
              this.#host.backlogChanged();
            }
            return { value: row, done: false };
          }
          if (this.#error !== null) {
            throw this.#error;
          }
          if (this.#finished) {
            return { value: undefined, done: true };
          }
          await new Promise<void>((resolve) => {
            // Another call may wait already, and what comes may be for either.
            const before = this.#wake;
            this.#wake = () => {
              before?.();
              resolve();
            };
          });
        }
      },
      return: (): Promise<IteratorResult<R>> => {
        this.#handedOut = true;
        if (!this.#finished) {
          // Leaving early cancels the rest of the answer; its rows are discarded as they arrive.
          this.#discarding = true;
          this.#host.cancel(this.#requestId);
        }
        this.#clear();
        this.#host.backlogChanged();
        return Promise.resolve({ value: undefined, done: true });
      },
    };
  }
}

/** Collects the whole answer to a statement run with `execute`. */
export class ExecuteSink implements RequestSink {
  #schema: ResultSchema | null = null;
  readonly #rows: Row[] = [];
  #bytes = 0;
  readonly #result = Promise.withResolvers<ExecuteResult>();

  get result(): Promise<ExecuteResult> {
    return this.#result.promise;
  }

  onSchema(schema: ResultSchema): void {
    this.#schema = schema;
  }

  onRow(row: Row, size: number): void {
    this.#rows.push(row);
    this.#bytes += size;
  }

  /** The bytes of the rows gathered, none of which reach the application before the answer ends. */
  undeliveredBytes(): number {
    return this.#bytes;
  }

  onEnd(frame: ResultEndFrame, position: string | null): void {
    this.#result.resolve({ ...summaryOfEnd(frame, position), schema: this.#schema, rows: this.#rows });
  }

  onOk(frame: MqlOkFrame, position: string | null): void {
    this.#result.resolve({ ...summaryOfOk(frame, position), schema: null, rows: [] });
  }

  onFail(error: Error): void {
    this.#result.reject(error);
  }
}
