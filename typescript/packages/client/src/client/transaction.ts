// SPDX-License-Identifier: Apache-2.0
// Transactions and batches over one connection, as the requests page prescribes: statements only behind a successful BEGIN,
// COMMIT only once every statement succeeded, and on the first failure cancel what is unanswered and roll back.
import {
  COMMIT_OUTCOME_UNKNOWN,
  MnemicConnectionError,
  MnemicError,
  MnemicProtocolError,
  MnemicSessionEndedError,
  MnemicTransactionOutcomeUnknownError,
  refusedWithoutEnding,
  type ErrorClass,
} from '../errors.ts';
import { maySave, type Ending } from '../groups/sent-again.ts';
import { SessionState } from '../protocol/constants.ts';
import type { Parameters, Row } from '../values/value.ts';
import { abortReason, isAbortOf, pause } from './abort.ts';
import { leadingWord } from './brackets.ts';
import type { Connection, Delivery } from './connection.ts';
import { endingOf } from './ending.ts';
import { ExecuteSink, ResultStream, type ExecuteResult, type QueryOptions, type QueryResult } from './results.ts';
import { MnemicNoServerError } from './servers.ts';
import { Statement, statementText } from './statement.ts';
import type { Operation } from './telemetry.ts';

/** The isolation of a transaction: `snapshot`, the default, or `serializable`. */
export type Isolation = 'snapshot' | 'serializable';

/**
 * How often, and how patiently, a transaction runs again after a failure that a retry can cure. A client of several servers holds to
 * these after a `Conflict` or a `ResourcePressure` alone: while the servers change it runs the work again for up to `selectTimeoutMs`.
 */
export interface RetryOptions {
  /** The most times the work runs, the first included; 5 by default. With 1, work that ran never runs again, whatever ended it. */
  readonly maxAttempts?: number;
  /** The ceiling of the first backoff, in milliseconds; 20 by default. Each later ceiling doubles. */
  readonly initialDelay?: number;
  /** The largest backoff ceiling, in milliseconds; 1,000 by default. */
  readonly maxDelay?: number;
}

export interface TransactionOptions {
  readonly isolation?: Isolation;
  /** Retries after a failure of a retryable class, as the options say; `false` runs the work once. */
  readonly retry?: RetryOptions | false;
  /** Cancels the transaction: the statement running, and the transaction with it, which rolls back. */
  readonly signal?: AbortSignal;
}

export interface BatchOptions {
  readonly isolation?: Isolation;
  /** Cancels the batch, which then commits nothing, unless its `COMMIT` already succeeded. */
  readonly signal?: AbortSignal;
}

/** One statement of a batch: an `mql` template, text without parameters, or text and its parameters. */
export type BatchStatement = Statement | string | readonly [text: string, parameters: Parameters];

/**
 * A batch that stopped: the statement at `index` failed, or was cancelled, and nothing the batch sent committed, but for what its
 * statements commit by themselves, as a `COMMIT` or a `GRANT` among them does. `index` is -1 when `BEGIN TRANSACTION` failed and the
 * number of statements when `COMMIT` did; `results` holds the answers before it. A `COMMIT` of the client's whose outcome it cannot
 * know is no such error: the batch then throws a `MnemicTransactionOutcomeUnknownError`, naming the transaction that `COMMIT` was sent
 * into, or, for one written and never answered without `reportUnknownCommitOutcomes`, the connection's failure, whose message says that
 * it may have committed. Nor is a `COMMIT` among the statements that was written and never answered: it is that failure of the
 * connection whatever the options say, since what stands behind it is not saved and its transaction says nothing of the batch.
 */
export class MnemicBatchError extends Error {
  override readonly name: string = 'MnemicBatchError';
  readonly index: number;
  readonly results: readonly ExecuteResult[];

  constructor(index: number, results: readonly ExecuteResult[], cause: unknown) {
    const what = index < 0 ? 'BEGIN TRANSACTION' : `statement ${index}`;
    super(`The batch stopped at ${what}: ${cause instanceof Error ? cause.message : String(cause)}`, { cause });
    this.index = index;
    this.results = results;
  }
}

/**
 * A transaction function's attempt that failed, whose `ROLLBACK` was answered with an error too (conventions.md, "Retrying
 * transactions"). The session may still have held the transaction, so the client closed the connection, whose end rolls it back, and
 * ran nothing again. A `ROLLBACK` lost with its connection is none: the end of the session rolled the transaction back. It answers as
 * the attempt's failure would: `errorClass` and `code` are that failure's, `null` when the server reported none, and
 * `isRetryableError` tells whether a retry could cure it. `errors` holds the attempt's failure first, which is also `failure`
 * and `cause` and which the message names first, and the rollback's, which is also `rollback`.
 */
export class MnemicRollbackFailedError extends AggregateError {
  override readonly name: string = 'MnemicRollbackFailedError';
  /** The attempt's failure. */
  readonly failure: unknown;
  /** The failure of the `ROLLBACK` that followed it. */
  readonly rollback: Error;
  /** The class of the attempt's failure, when the server reported it, such as `Conflict`; otherwise `null`. */
  readonly errorClass: ErrorClass | null;
  /** The code of the attempt's failure, when the server reported it, such as `TX_CONFLICT_FWW`; otherwise `null`. */
  readonly code: string | null;

  constructor(failure: unknown, rollback: Error) {
    const message = failure instanceof Error ? failure.message : String(failure);
    super([failure, rollback], `The transaction failed, and so did its ROLLBACK: ${message}`, { cause: failure });
    this.failure = failure;
    this.rollback = rollback;
    const answered = failure instanceof MnemicError || failure instanceof MnemicRollbackFailedError ? failure : null;
    this.errorClass = answered?.errorClass ?? null;
    this.code = answered?.code ?? null;
  }
}

/**
 * Whether a failure is of a class a retry of the whole transaction can cure: an error the server reported of a retryable class,
 * `Transient`, `Conflict` or `ResourcePressure`, decided by its class alone, never another class, such as `TX_ABORTED`'s `User`,
 * whose first failure's own class decides, and never an unknown outcome, whatever its class, since a retry could apply the work
 * twice; a `MnemicRollbackFailedError` answers as its attempt's failure. A transaction function
 * runs its work again after such a failure, but not once the `ROLLBACK` after it failed too, and also runs it again, on a new
 * connection, when the connection ended before its `COMMIT` was written. A `MnemicNoServerError` is of a retryable class too, unless
 * the addresses are not of one group: a later call may find a server.
 */
export function isRetryableError(error: unknown): boolean {
  const failure = error instanceof MnemicRollbackFailedError ? error.failure : error;
  if (failure instanceof MnemicTransactionOutcomeUnknownError) {
    return false;
  }
  if (failure instanceof MnemicNoServerError) {
    return failure.errorClass === 'Transient';
  }
  const errorClass = error instanceof MnemicError || error instanceof MnemicRollbackFailedError ? error.errorClass : null;
  return errorClass === 'Transient' || errorClass === 'Conflict' || errorClass === 'ResourcePressure';
}

/**
 * Whether a failure is the end of the session: the connection failed, faulted or ended, or the server ended the session with a
 * SessionTerminated or SessionEnded notice; a refusal on a connection that has not ended, or on a client the application closed, is none.
 */
function endedTheSession(error: unknown): boolean {
  return (
    (error instanceof MnemicConnectionError && !refusedWithoutEnding(error)) ||
    error instanceof MnemicProtocolError ||
    error instanceof MnemicSessionEndedError ||
    (error instanceof MnemicError && error.sessionState === null && error.code === 'SESSION_TERMINATED')
  );
}

/** A statement's delivery before the client has taken it: refused, until `submit` says otherwise. */
function delivery(): Delivery {
  return { state: 'refused' };
}

/**
 * The failure of the `COMMIT` of the transaction `txId`, which its `BEGIN TRANSACTION` returned: one answered
 * `COMMIT_OUTCOME_UNKNOWN` is a `MnemicTransactionOutcomeUnknownError` naming the transaction, and any other is itself.
 */
function commitFailure(error: unknown, txId: string | null): unknown {
  if (
    txId === null ||
    !(error instanceof MnemicError) ||
    error instanceof MnemicTransactionOutcomeUnknownError ||
    error.code !== COMMIT_OUTCOME_UNKNOWN
  ) {
    return error;
  }
  return new MnemicTransactionOutcomeUnknownError(error.message, error.errorClass, error.code, error.sessionState, txId);
}

/**
 * Whether a failed `COMMIT` may have committed: its outcome is unknown, or it was written and its answer never came, because the
 * connection ended. Any other Error answering it committed nothing, nor did a `COMMIT` the client never sent, nor one a SessionTerminated notice failed, which the
 * session never started.
 */
function commitMayHaveCommitted(error: unknown, sent: Delivery, connection: Connection, signal: AbortSignal | undefined): boolean {
  if (error instanceof MnemicTransactionOutcomeUnknownError) {
    return true;
  }
  if (sent.state !== 'sent' || error instanceof MnemicError) {
    return false;
  }
  if (error instanceof MnemicConnectionError || error instanceof MnemicProtocolError) {
    return error.outcome === 'unknown';
  }
  return !(signal?.aborted === true && isAbortOf(error, signal) && !connection.closed);
}

/**
 * @internal The lease a transaction or a batch runs on (conventions.md, "Connection pools"): once it was given back, its connection
 * may already be the next holder's, so they send nothing more on it, and what they would send is refused.
 */
export interface LeaseGuard {
  /** Whether the lease was given back. */
  readonly released: boolean;
}

/** @internal The refusal of a call on a lease given back, a transaction or a batch it made included. */
export function leaseReleased(): TypeError {
  return new TypeError('The lease was released; its connection belongs to the pool again.');
}

/**
 * Refuses a statement of a transaction or a batch whose lease was given back, before it is sent, recorded as an operation that
 * failed when `recorded`; nothing while the lease is held.
 */
function refuseReleased(connection: Connection, lease: LeaseGuard | null, text: string, recorded = true): void {
  if (lease?.released === true) {
    const error = leaseReleased();
    if (recorded) {
      connection.refused(text, error);
    }
    throw error;
  }
}

/** @internal The `BEGIN TRANSACTION` of an isolation, the first statement of a transaction. */
export function beginText(isolation: Isolation | undefined): string {
  switch (isolation) {
    case undefined:
      return 'BEGIN TRANSACTION';
    case 'snapshot':
      return 'BEGIN TRANSACTION ISOLATION SNAPSHOT';
    case 'serializable':
      return 'BEGIN TRANSACTION ISOLATION SERIALIZABLE';
    default:
      throw new RangeError(`'${String(isolation)}' is not an isolation; use 'snapshot' or 'serializable'.`);
  }
}

/**
 * Runs a transaction-control statement, which takes no parameters, under the caller's signal; a batch's go untraced, `sent`
 * follows whether it was sent, and `commits` is the transaction a `COMMIT` commits.
 */
function control(
  connection: Connection,
  text: string,
  signal: AbortSignal | undefined,
  traced = true,
  sent: Delivery = delivery(),
  commits: string | null = null,
): Promise<ExecuteResult> {
  try {
    return connection.run(text, undefined, signal === undefined ? undefined : { signal }, traced, sent, commits);
  } catch (error) {
    return Promise.reject(error instanceof Error ? error : new Error(String(error)));
  }
}

function holdsTransaction(connection: Connection): boolean {
  return (connection.sessionState & SessionState.Transaction) !== 0;
}

/**
 * Rolls back what the session holds, only while it holds the transaction as the answer read last reports: a refused `COMMIT`
 * already ended it, and a session that ended before the `ROLLBACK` was written rolled it back, so neither sends one, and a
 * `ROLLBACK` the client never sent is no failed one. Nor does the transaction of a lease given back, whose pool's reset rolled it
 * back and whose connection may already be the next holder's. Nor is one lost with its connection, cut short by its end or failed by
 * the notice of the session's: that end rolls the transaction back, whether the `ROLLBACK` ran or not. One answered with an error may
 * leave the session its transaction, so it closes the connection, whose end rolls the session back, and is returned.
 */
async function rollback(connection: Connection, traced = true, lease: LeaseGuard | null = null): Promise<Error | null> {
  if (lease?.released === true || connection.closed || !holdsTransaction(connection)) {
    return null;
  }
  const sent = delivery();
  try {
    await control(connection, 'ROLLBACK', undefined, traced, sent);
    return null;
  } catch (error) {
    if (sent.state !== 'sent') {
      return null;
    }
    await connection.close();
    return endedTheSession(error) ? null : error instanceof Error ? error : new Error(String(error));
  }
}

function combine(a: AbortSignal | undefined, b: AbortSignal | undefined): AbortSignal | undefined {
  if (a === undefined) {
    return b;
  }
  return b === undefined ? a : AbortSignal.any([a, b]);
}

/**
 * The statements of one transaction, on the connection it runs on. A handle refuses statements once its transaction ended, and once
 * the lease it was made through was given back, whose pool's reset rolled the transaction back.
 */
export class Transaction {
  readonly #connection: Connection;
  readonly #signal: AbortSignal | undefined;
  readonly #lease: LeaseGuard | null;
  /** Every statement the work started, in the order it started them, with what became of each on its way to the server. */
  readonly #started: { readonly settled: Promise<unknown>; readonly delivery: Delivery; readonly text: string | null }[] = [];
  readonly #streams: ResultStream[] = [];
  #open = true;
  /** The transaction's identity, which `JOIN TRANSACTION` names. */
  readonly txId: string | null;

  /** @internal */
  constructor(connection: Connection, txId: string | null, signal: AbortSignal | undefined, lease: LeaseGuard | null) {
    this.#connection = connection;
    this.txId = txId;
    this.#signal = signal;
    this.#lease = lease;
  }

  /**
   * Refuses a statement once the transaction ended, or once the lease it was made through was given back, which is an operation
   * that failed all the same.
   */
  #check(statement: unknown): void {
    if (!this.#open) {
      const error = new TypeError('The transaction has ended; its handle runs no statement.');
      this.#connection.refused(statementText(statement), error);
      throw error;
    }
    if (this.#lease?.released === true) {
      const error = leaseReleased();
      this.#connection.refused(statementText(statement), error);
      throw error;
    }
  }

  #options(options: QueryOptions | undefined): QueryOptions {
    const signal = combine(this.#signal, options?.signal);
    return { ...options, ...(signal === undefined ? {} : { signal }) };
  }

  /** Runs a statement of the transaction and streams its rows. */
  query<R extends object = Row>(statement: Statement, options?: QueryOptions): QueryResult<R>;
  query<R extends object = Row>(text: string, parameters?: Parameters, options?: QueryOptions): QueryResult<R>;
  query<R extends object = Row>(statement: Statement | string, second?: Parameters | QueryOptions, third?: QueryOptions): QueryResult<R> {
    this.#check(statement);
    const sent = delivery();
    const result =
      statement instanceof Statement
        ? this.#connection.queryWith<R>(sent, statement, this.#options(second as QueryOptions | undefined), undefined)
        : this.#connection.queryWith<R>(sent, statement, second, this.#options(third));
    this.#started.push({ settled: result.summary(), delivery: sent, text: statementText(statement) });
    if (result instanceof ResultStream) {
      this.#streams.push(result as ResultStream);
    }
    return result;
  }

  /** Runs a statement of the transaction and returns its whole answer. */
  execute(statement: Statement, options?: QueryOptions): Promise<ExecuteResult>;
  execute(text: string, parameters?: Parameters, options?: QueryOptions): Promise<ExecuteResult>;
  execute(statement: Statement | string, second?: Parameters | QueryOptions, third?: QueryOptions): Promise<ExecuteResult> {
    this.#check(statement);
    const sent = delivery();
    const result =
      statement instanceof Statement
        ? this.#connection.executeWith(sent, statement, this.#options(second as QueryOptions | undefined), undefined)
        : this.#connection.executeWith(sent, statement, second, this.#options(third));
    this.#started.push({ settled: result, delivery: sent, text: statementText(statement) });
    return result;
  }

  /**
   * @internal Waits for every statement started to settle, and returns the first failure of a statement the client sent, in
   * sending order: an error the server answered, or the connection's end before its answer or while its rows arrived, whatever the
   * work caught, since a statement that fails makes the transaction abort-only. A statement the client never sent aborted nothing:
   * `ended` holds the failures of those it refused, or failed unwritten, because the connection had ended, which report that end
   * when the work throws one, and `refused` the failures of those it refused for anything else, which are the work's own; each is
   * nothing when the work catches it. `stopped` tells that nothing follows that first failure: its statement's caller had cancelled
   * it, whatever answered it, or nothing at all, or it is a `COMMIT` of the work's own, written and never answered, which may have
   * committed. `endedByWork` tells that the work ended the transaction itself, by a `COMMIT` or a `ROLLBACK` it sent before any
   * statement failed: what it did is done, so nothing is committed or run again. `cleanupFailed` tells whether any statement failed with `ROLLBACK_CLEANUP_FAILED`.
   */
  async settle(): Promise<{
    readonly failure: unknown;
    /** What became of the statement that failed so. */
    readonly failedAs: Delivery | null;
    readonly stopped: boolean;
    readonly endedByWork: boolean;
    readonly ended: ReadonlySet<unknown>;
    readonly refused: ReadonlySet<unknown>;
    readonly cleanupFailed: boolean;
  }> {
    // Rows nobody read must not stop the answers that follow them; they stay readable after the transaction.
    for (const stream of this.#streams) {
      stream.unbound();
    }
    let failure: unknown = null;
    let failedAs: Delivery | null = null;
    let stopped = false;
    let endedByWork = false;
    const ended = new Set<unknown>();
    const refused = new Set<unknown>();
    let cleanupFailed = false;
    for (const started of this.#started) {
      try {
        await started.settled;
        endedByWork ||= failure === null && started.delivery.leftNoTransaction === true;
      } catch (error) {
        // Why the client did not send a statement says what its failure is, never whether the connection had ended by then.
        switch (started.delivery.state) {
          case 'sent':
            if (failure === null) {
              failure = error;
              failedAs = started.delivery;
              stopped =
                started.delivery.cancelled === true ||
                (leadingWord(started.text ?? '')?.toUpperCase() === 'COMMIT' &&
                  commitMayHaveCommitted(error, started.delivery, this.#connection, undefined));
            }
            break;
          case 'ended':
            ended.add(error);
            break;
          case 'refused':
            refused.add(error);
            break;
        }
        cleanupFailed ||= isCleanupFailure(error);
      }
    }
    return { failure, failedAs, stopped, endedByWork, ended, refused, cleanupFailed };
  }

  /** @internal */
  end(): void {
    this.#open = false;
  }
}

/** Whether a failure is `ROLLBACK_CLEANUP_FAILED`, after which the database refuses ordinary statements until it is reopened. */
function isCleanupFailure(error: unknown): boolean {
  return error instanceof MnemicError && error.code === 'ROLLBACK_CLEANUP_FAILED';
}

/**
 * What follows an attempt that failed, as the failure that decides it says (conventions.md, "Retrying transactions"): `retry`, for
 * an error of a retryable class, runs it again on the same connection, or on another where the connection ended after it; `ended`,
 * for the connection's end before the `COMMIT` was written, a SessionTerminated notice that failed a statement or the `COMMIT`
 * included, runs it again on another connection; `stop` runs nothing again, also when the connection ended after the failure.
 */
type Next = 'retry' | 'ended' | 'stop';

/**
 * What follows a deciding failure of the attempt's own connection that committed nothing, its `BEGIN`'s, a statement's it sent or
 * its `COMMIT`'s: its class decides, and the end of the session decides as that end.
 */
function nextAfter(deciding: unknown): Next {
  if (isRetryableError(deciding)) {
    return 'retry';
  }
  return endedTheSession(deciding) ? 'ended' : 'stop';
}

/**
 * What follows the work's own failure, which decides when no statement the client sent failed: the failure of a statement the
 * client refused, or failed unwritten, because the attempt's connection had ended reports that end; one it refused for anything
 * else is the work's own, which no class of the server's makes retryable; and any other failure is the work's, which its class
 * alone decides. Nothing the work throws reports the attempt's connection's end but a failure of that connection's statements,
 * so a failure of another connection, its end or its SessionTerminated error, runs nothing again, nor does another client that found
 * no server, since it waited for one as long as it should.
 */
function nextAfterWork(failure: unknown, ended: ReadonlySet<unknown>, refused: ReadonlySet<unknown>): Next {
  if (ended.has(failure)) {
    return 'ended';
  }
  if (refused.has(failure) || failure instanceof MnemicNoServerError) {
    return 'stop';
  }
  return isRetryableError(failure) ? 'retry' : 'stop';
}

/**
 * One attempt's failure: what it reports, the work's own error when it threw one and otherwise the failure that decided, and what
 * follows it. Nothing follows an attempt whose `COMMIT` may have committed, one whose `ROLLBACK` was answered with an error, since the
 * session may still hold the transaction, or one that met `ROLLBACK_CLEANUP_FAILED`, its `BEGIN`'s, its `COMMIT`'s and its `ROLLBACK`'s
 * included.
 */
export class AttemptFailure extends Error {
  readonly error: unknown;
  readonly next: Next;
  /** How it ended, by which a pool that follows a server group decides instead; `null` when nothing follows it there either. */
  readonly ending: Ending | null;
  /** The transaction whose `COMMIT` was written, whether it may have committed, and what its work returned. */
  readonly commit: { readonly txId: string | null; readonly inDoubt: boolean; readonly value: unknown } | null;

  constructor(error: unknown, next: Next, ending: Ending | null = null, commit: AttemptFailure['commit'] = null) {
    super('A transaction attempt failed.', { cause: error });
    this.error = error;
    this.next = next;
    this.ending = ending;
    this.commit = commit;
  }
}

/** How an attempt ended whose work threw `failure`, when no statement of it failed: `next` says it as it does for a single server. */
function endingOfWork(failure: unknown, next: Next): Ending | null {
  switch (next) {
    case 'ended':
      return { end: 'lost' };
    case 'retry':
      return failure instanceof MnemicError ? { end: 'answered', errorClass: failure.errorClass, outcome: 0 } : null;
    case 'stop':
      return null;
  }
}

/**
 * The failure an attempt reports: its own, or, when its `ROLLBACK` failed too, both, in an error that answers as the attempt's
 * failure.
 */
function withRollback(failure: unknown, rollbackFailure: Error | null): unknown {
  return rollbackFailure === null ? failure : new MnemicRollbackFailedError(failure, rollbackFailure);
}

/**
 * Runs one attempt of a transaction on a connection, or on the connection of a lease, whose release ends the transaction: it then
 * sends nothing more, its `COMMIT` refused and its `ROLLBACK` the pool's reset. With `settles` the caller finds out what became of a
 * `COMMIT` in doubt.
 */
export async function attempt<T>(
  connection: Connection,
  work: (transaction: Transaction) => Promise<T>,
  options: TransactionOptions,
  lease: LeaseGuard | null,
  settles = false,
): Promise<T> {
  const text = beginText(options.isolation);
  try {
    refuseReleased(connection, lease, text);
  } catch (error) {
    throw new AttemptFailure(error, 'stop');
  }
  const exit = connection.enterScope('transaction');
  const signal = options.signal;
  try {
    let begin: ExecuteResult;
    const opened = delivery();
    try {
      begin = await control(connection, text, signal, true, opened);
    } catch (error) {
      // A BEGIN that failed began nothing to roll back; without a statement of the work, its failure decides.
      const final = isCleanupFailure(error);
      const next = final ? 'stop' : opened.state === 'ended' ? 'ended' : nextAfter(error);
      throw new AttemptFailure(error, next, final ? null : endingOf(error, opened));
    }
    const transaction = new Transaction(connection, begin.txId, signal, lease);
    let result: T | undefined;
    let thrown: { readonly error: unknown } | null = null;
    try {
      result = await work(transaction);
    } catch (error) {
      thrown = { error };
    }
    const settled = await transaction.settle();
    transaction.end();
    if (settled.endedByWork) {
      if (thrown !== null) {
        throw new AttemptFailure(thrown.error, 'stop');
      }
      return result as T;
    }
    // A statement the client sent that failed, even one the work caught, fails the attempt, since it made the transaction
    // abort-only, and so does a signal that aborted. What the attempt reports is the work's own error when it threw one.
    const reported =
      thrown ?? (settled.failure !== null ? { error: settled.failure } : signal?.aborted === true ? { error: abortReason(signal) } : null);
    if (reported !== null) {
      // The first failure of a statement the client sent decides, whatever the work threw after it; without one, the failure that
      // ended the attempt does: the work's own, a refusal it let through among them, or its signal's.
      const deciding = settled.failure ?? reported.error;
      const rollbackFailure = await rollback(connection, true, lease);
      const final = settled.stopped || rollbackFailure !== null || settled.cleanupFailed || isCleanupFailure(deciding);
      const next = settled.failure === null ? nextAfterWork(reported.error, settled.ended, settled.refused) : nextAfter(settled.failure);
      const ending = settled.failedAs === null ? endingOfWork(reported.error, next) : endingOf(settled.failure, settled.failedAs);
      throw new AttemptFailure(withRollback(reported.error, rollbackFailure), final ? 'stop' : next, final ? null : ending);
    }
    try {
      refuseReleased(connection, lease, 'COMMIT');
    } catch (error) {
      // The lease was given back while the work ran: the pool's reset rolled the transaction back.
      throw new AttemptFailure(error, 'stop');
    }
    const sent: Delivery = { ...delivery(), settles };
    try {
      await control(connection, 'COMMIT', signal, true, sent, begin.txId);
    } catch (answered) {
      const error = commitFailure(answered, begin.txId);
      // A COMMIT the server answered with an error, or one never written, committed nothing; one written and not answered may have.
      const committedNothing = !commitMayHaveCommitted(error, sent, connection, signal);
      const rollbackFailure = await rollback(connection, true, lease);
      const broken = rollbackFailure !== null || isCleanupFailure(error);
      const next = !committedNothing || broken ? 'stop' : sent.state === 'ended' ? 'ended' : nextAfter(error);
      // One never written left its transaction to the end of the connection, which rolls it back.
      const ending: Ending | null = broken ? null : sent.state === 'ended' ? { end: 'lost' } : endingOf(error, sent);
      const commit = sent.state === 'sent' ? { txId: begin.txId, inDoubt: !committedNothing, value: result } : null;
      throw new AttemptFailure(withRollback(error, rollbackFailure), next, ending, commit);
    }
    return result as T;
  } finally {
    exit();
  }
}

/** How long to wait after attempt `attemptNumber`, in milliseconds. */
export function backoff(attemptNumber: number, retry: Required<RetryOptions>): number {
  // Full jitter: a random wait below an exponentially growing ceiling, so retrying clients spread apart.
  return Math.floor(Math.random() * Math.min(retry.maxDelay, retry.initialDelay * 2 ** (attemptNumber - 1)));
}

export function resolveRetry(retry: RetryOptions | false | undefined): Required<RetryOptions> {
  if (retry === false) {
    return { maxAttempts: 1, initialDelay: 0, maxDelay: 0 };
  }
  const resolved = { maxAttempts: retry?.maxAttempts ?? 5, initialDelay: retry?.initialDelay ?? 20, maxDelay: retry?.maxDelay ?? 1_000 };
  if (!Number.isInteger(resolved.maxAttempts) || resolved.maxAttempts < 1) {
    throw new RangeError('retry.maxAttempts must be an integer of 1 or more.');
  }
  for (const [name, value] of [
    ['initialDelay', resolved.initialDelay],
    ['maxDelay', resolved.maxDelay],
  ] as const) {
    if (!Number.isFinite(value) || value < 0) {
      throw new RangeError(`retry.${name} must be a number of milliseconds, 0 or more.`);
    }
  }
  return resolved;
}

/** A connection to run one attempt on, and how to give it back. */
export interface AttemptConnection {
  readonly connection: Connection;
  release(): Promise<void>;
}

/**
 * Runs a transaction with retries, within the retry options, as the failure that decides each attempt says: after an error of a
 * retryable class on the same connection, which stays leased between attempts, or on the next connection `open` supplies where the
 * connection ended after it; after the session's end before `COMMIT` was written on the next connection, since a session that ends
 * rolls its transaction back; never after a `COMMIT` whose outcome is unknown. Without `reconnects` there is no other connection,
 * and a failure that would need one is thrown. On the connection of an application's `given` lease that it gave back there is no
 * connection at all, so no attempt runs again. Nor does one once `closed` is aborted, the end of the client.
 */
export async function retryTransaction<T>(
  open: () => Promise<AttemptConnection>,
  work: (transaction: Transaction) => Promise<T>,
  options: TransactionOptions,
  reconnects: boolean,
  given: LeaseGuard | null = null,
  closed?: AbortSignal,
): Promise<T> {
  const retry = resolveRetry(options.retry);
  beginText(options.isolation);
  let lease: AttemptConnection | null = null;
  try {
    for (let attemptNumber = 1; ; attemptNumber++) {
      options.signal?.throwIfAborted();
      lease ??= await open();
      try {
        return await attempt(lease.connection, work, options, given);
      } catch (thrown) {
        if (!(thrown instanceof AttemptFailure)) {
          throw thrown;
        }
        const elsewhere = thrown.next === 'ended' || (thrown.next === 'retry' && lease.connection.closed);
        const aborted = options.signal?.aborted === true;
        const released = given?.released === true;
        if (thrown.next === 'stop' || released || (elsewhere && !reconnects) || aborted || attemptNumber >= retry.maxAttempts) {
          throw thrown.error;
        }
        if (elsewhere) {
          const ended = lease;
          lease = null;
          await ended.release();
        }
      }
      await pause(backoff(attemptNumber, retry), options.signal, closed);
    }
  } finally {
    await lease?.release();
  }
}

/**
 * Runs a transaction on one connection, which is the connection of every attempt; one whose session ended reports it. On the
 * connection of a lease the transaction ends with the lease.
 */
export function runTransaction<T>(
  connection: Connection,
  work: (transaction: Transaction) => Promise<T>,
  options: TransactionOptions,
  lease: LeaseGuard | null = null,
): Promise<T> {
  return retryTransaction(() => Promise.resolve({ connection, release: () => Promise.resolve() }), work, options, false, lease);
}

/** @internal The texts of a batch's statements, which name its operation. */
export function batchTexts(statements: readonly BatchStatement[]): string[] {
  return statements.map((statement) => batchStatement(statement).mql);
}

function batchStatement(statement: BatchStatement): { mql: string; parameters: Parameters | undefined } {
  if (statement instanceof Statement) {
    return { mql: statement.text, parameters: statement.parameters };
  }
  if (typeof statement === 'string') {
    return { mql: statement, parameters: undefined };
  }
  return { mql: statement[0], parameters: statement[1] };
}

/**
 * @internal Where a batch runs: how its operation starts, and the connection it is sent on, leased only for a batch that sends
 * something.
 */
export interface BatchHost {
  startOperation(texts: readonly string[]): Operation | null;
  lease(): Promise<AttemptConnection>;
  /** The application's lease the batch runs on, which once given back refuses what the batch would send next. */
  readonly guard?: LeaseGuard;
  /**
   * Told how the batch ended when it failed, by which a pool that follows a server group sends it again. `null` says that it is not to be
   * sent again, as once anything was written of a batch whose statements may have saved something by themselves.
   */
  readonly ended?: (ending: Ending | null) => void;
}

/**
 * Runs statements as one atomic batch, following the batch recipe of the requests page. The batch is one operation for telemetry,
 * `BATCH` with its size, which starts once the batch has its connection, as a statement's does; its own statements, `BEGIN
 * TRANSACTION` and `COMMIT` included, are not operations of their own. A batch refused before it is sent, or given no connection,
 * is an operation that failed all the same, and an empty batch, which sends nothing, leases nothing.
 */
export async function runBatch(host: BatchHost, statements: readonly BatchStatement[], options: BatchOptions): Promise<ExecuteResult[]> {
  const signal = options.signal;
  const resolved = [...statements].map(batchStatement);
  const texts = resolved.map((statement) => statement.mql);
  let operation: Operation | null = null;
  let lease: AttemptConnection | null = null;
  try {
    signal?.throwIfAborted();
    const text = beginText(options.isolation);
    if (resolved.length === 0) {
      // An empty batch sends nothing, not even its BEGIN TRANSACTION, and is still reported, as a batch of size 0.
      host.startOperation([])?.end(null);
      return [];
    }
    lease = await host.lease();
    if (host.guard?.released === true) {
      // Given back before the batch sent anything: its connection may already be the next holder's.
      throw new MnemicBatchError(-1, [], leaseReleased());
    }
    operation = host.startOperation(texts);
    const exit = lease.connection.enterScope('batch');
    try {
      const results = await batchOn(lease.connection, resolved, text, signal, host);
      operation?.end(null);
      return results;
    } finally {
      exit();
    }
  } catch (error) {
    (operation ?? host.startOperation(texts))?.end(error instanceof MnemicBatchError ? error.cause : error, isAbortOf(error, signal));
    throw error;
  } finally {
    await lease?.release();
  }
}

/**
 * The connection's failure under `what`, a batch's `COMMIT` or one among its statements, written and never answered, where no
 * transaction is named: the same kind of error, whose message says what running the batch again may do.
 */
function batchInDoubt(error: unknown, what = "the batch's COMMIT"): Error {
  const message =
    `The connection ended before ${what} was answered, so the outcome of the commit is unknown, and running the batch again ` +
    `may apply it twice: ${error instanceof Error ? error.message : String(error)}`;
  return error instanceof MnemicProtocolError
    ? new MnemicProtocolError(message, { cause: error, outcome: 'unknown' })
    : new MnemicConnectionError(message, error instanceof MnemicConnectionError ? error.reason : 'closed', {
        cause: error,
        outcome: 'unknown',
      });
}

/**
 * The transaction a batch's session holds once it answered with `answer`, by its session state and the transaction it names, when it
 * held `held` before; `null` when it holds none it began, or none the client can name. A statement of the batch may end the
 * transaction and another begin the next.
 */
function heldAfter(held: string | null, answer: ExecuteResult): string | null {
  return (answer.sessionState & SessionState.Transaction) === 0 ? null : (answer.txId ?? held);
}

/**
 * Sends a batch's statements on its connection by the recipe. On a lease given back meanwhile it sends nothing more, refusing the
 * statement or the `COMMIT` it would send next and leaving the `ROLLBACK` to the pool's reset.
 */
async function batchOn(
  connection: Connection,
  statements: readonly { mql: string; parameters: Parameters | undefined }[],
  text: string,
  signal: AbortSignal | undefined,
  { guard, ended }: BatchHost,
): Promise<ExecuteResult[]> {
  const lease = guard ?? null;
  const opened = delivery();
  const tell = (ending: Ending | null): void => {
    ended?.(opened.state === 'sent' && maySave(statements.map(({ mql }) => mql)) ? null : ending);
  };
  // The end of a session takes back what a batch did before its COMMIT was written, so a connection that ends leaves nothing in doubt.
  const failed = (error: unknown, how: Delivery): void => {
    const ending = endingOf(error, how);
    tell(ending?.end === 'lost' ? { end: 'notRun' } : ending);
  };
  let begin: ExecuteResult;
  try {
    refuseReleased(connection, lease, text, false);
    begin = await control(connection, text, signal, false, opened);
  } catch (error) {
    failed(error, opened);
    if (signal?.aborted === true) {
      throw abortReason(signal);
    }
    throw new MnemicBatchError(-1, [], error);
  }
  // Every statement is sent behind the successful BEGIN, as the pending window has room, and answered in order.
  const sinks: ExecuteSink[] = [];
  const deliveries: Delivery[] = [];
  const ids: number[] = [];
  let failure: { index: number; error: unknown } | null = null;
  for (const [index, { mql, parameters }] of statements.entries()) {
    try {
      refuseReleased(connection, lease, mql, false);
      const sink = new ExecuteSink();
      const sent = delivery();
      deliveries.push(sent);
      ids.push(connection.submit(mql, parameters, undefined, sink, false, sent, null));
      sinks.push(sink);
    } catch (error) {
      failure = { index, error };
      break;
    }
  }
  const onAbort = (): void => {
    connection.cancelRequests(ids, signal === undefined ? new Error('aborted') : abortReason(signal));
  };
  signal?.addEventListener('abort', onAbort, { once: true });
  const results: ExecuteResult[] = [];
  try {
    for (const [index, sink] of sinks.entries()) {
      try {
        results.push(await sink.result);
      } catch (error) {
        failure = { index, error };
        break;
      }
    }
  } finally {
    signal?.removeEventListener('abort', onAbort);
  }
  const unanswered = (index: number, error: unknown): boolean =>
    !(error instanceof MnemicTransactionOutcomeUnknownError) &&
    commitMayHaveCommitted(error, deliveries[index] ?? delivery(), connection, signal);
  // The failure of the first COMMIT among the statements that was written and never answered, unless an error the server answered
  // stopped the batch, which aborted its transaction. The server may have run that COMMIT also when the batch stopped at a statement in
  // front of it, whose answer was lost first or whose rows ended early for the signal.
  const lostCommit = async (stopped: number): Promise<unknown> => {
    if (deliveries[stopped]?.answered !== undefined) {
      return null;
    }
    for (const [index, sink] of sinks.entries()) {
      if (index >= stopped && leadingWord(statements[index]?.mql ?? '')?.toUpperCase() === 'COMMIT') {
        const error: unknown = await sink.result.then(
          () => null,
          (reason: unknown) => reason,
        );
        if (error !== null && unanswered(index, error)) {
          return error;
        }
      }
    }
    return null;
  };
  if (failure !== null) {
    // One CancelRequest for every statement still unanswered, their answers read, then the transaction rolled back.
    connection.cancelRequests(ids.slice(failure.index + 1), new Error('The batch stopped at an earlier statement.'));
    await Promise.allSettled(sinks.slice(failure.index + 1).map((s) => s.result));
    const rolledBack = (await rollback(connection, false, lease)) === null;
    failed(failure.error, (rolledBack ? deliveries[failure.index] : undefined) ?? delivery());
    const lost = await lostCommit(failure.index);
    if (lost !== null) {
      throw batchInDoubt(lost, "a COMMIT among the batch's statements");
    }
    if (signal?.aborted === true && !(failure.error instanceof MnemicTransactionOutcomeUnknownError)) {
      throw abortReason(signal);
    }
    throw new MnemicBatchError(failure.index, results, failure.error);
  }
  const sent = delivery();
  try {
    refuseReleased(connection, lease, 'COMMIT', false);
  } catch (error) {
    throw new MnemicBatchError(statements.length, results, error);
  }
  // The transaction this COMMIT ends: the batch's own, unless its statements ended that one.
  const held = results.reduce(heldAfter, begin.txId);
  try {
    await control(connection, 'COMMIT', signal, false, sent, held);
  } catch (answered) {
    const error = commitFailure(answered, held);
    await rollback(connection, false, lease);
    tell(sent.state === 'ended' ? { end: 'notRun' } : endingOf(error, sent));
    // A batch's error says that nothing committed, which an unknown outcome does not.
    if (isAbortOf(error, signal) || error instanceof MnemicTransactionOutcomeUnknownError) {
      throw error;
    }
    if (commitMayHaveCommitted(error, sent, connection, signal)) {
      throw batchInDoubt(error);
    }
    throw new MnemicBatchError(statements.length, results, error);
  }
  return results;
}
