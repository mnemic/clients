// SPDX-License-Identifier: Apache-2.0
// Work on the servers of a group (server-groups.md#what-is-sent-again): the attempts of one call and where each goes, and what a
// transaction function does when the answer to its COMMIT is lost or in doubt.
import { COMMIT_OUTCOME_UNKNOWN, MnemicError, MnemicTransactionOutcomeUnknownError, unansweredCommit } from '../errors.ts';
import type { CallAsk, GroupCall, GroupServer } from '../groups/group-server.ts';
import { moment } from '../groups/position.ts';
import type { GroupRules } from '../groups/rules.ts';
import {
  afterAsking,
  saysNothingOfTheServer,
  whatFollows,
  type AfterAsking,
  type Asked,
  type Ending,
  type Next,
} from '../groups/sent-again.ts';
import type { GroupTimers } from '../groups/timers.ts';
import type { DeclaredRead } from '../protocol/client-frames.ts';
import { abortReason, pause } from './abort.ts';
import type { Connection, Delivery } from './connection.ts';
import { endingOf } from './ending.ts';
import { MnemicNoServerError, type FindOptions } from './servers.ts';
import {
  attempt,
  AttemptFailure,
  backoff,
  beginText,
  resolveRetry,
  type AttemptConnection,
  type RetryOptions,
  type Transaction,
  type TransactionOptions,
} from './transaction.ts';

/** A connection leased for one attempt, with the server it is to and the call that found it. */
export interface GroupLease extends AttemptConnection {
  readonly server: GroupServer;
  readonly call: GroupCall | null;
}

/** What an attempt is found a server by. */
export type Finds = Pick<FindOptions<never>, 'goesOnFrom' | 'sentBefore' | 'last'>;

/** The pool work runs in. */
export interface GroupHost {
  readonly rules: GroupRules;
  readonly timers: GroupTimers;
  readonly database: string;
  /** Aborted once the pool closes. */
  readonly closed: AbortSignal;
  lease(ask: CallAsk, signal: AbortSignal | undefined, finds?: Finds): Promise<GroupLease>;
  /**
   * Leases for a statement with `lease`, whose failure is that of the statement's operation, but for the failure of the last of its
   * `attempts`, which was told with that attempt.
   */
  leaseFor(mql: string, signal: AbortSignal | undefined, lease: () => Promise<GroupLease>, attempts?: Attempts): Promise<GroupLease>;
}

/** The longest one question waits at the server for a transaction that runs, and the longest a server remembers one for sure. */
const MOST_WAIT_MS = 5_000;
export const DAY_MS = 86_400_000;

/** The attempts of one call. */
export class Attempts {
  readonly #host: GroupHost;
  readonly #ask: CallAsk;
  readonly #retry: Required<RetryOptions> | null;
  readonly #signal: AbortSignal | undefined;
  /** The call of the last attempt, by which the rules know what the attempts came to until now. */
  #last: GroupCall | null = null;
  #failure: unknown = null;
  /** Whether an attempt may have reached a server. */
  #sent = false;
  /** Whether a server that only reads refused the user, after which the one that takes writes has the last word. */
  #refused = false;

  /** With `retry`, the number of attempts a conflict may end, and the pauses after them, are the caller's own. */
  constructor(host: GroupHost, ask: CallAsk, signal: AbortSignal | undefined, retry: Required<RetryOptions> | null = null) {
    this.#host = host;
    this.#ask = ask;
    this.#signal = signal;
    this.#retry = retry;
  }

  /** Leases a connection for the attempt that comes now. */
  lease(): Promise<GroupLease> {
    const finds: Finds = { goesOnFrom: this.#last, sentBefore: this.#sent, last: this.#failure };
    return this.#host.lease(this.#refused ? { ...this.#ask, reads: null } : this.#ask, this.#signal, finds);
  }

  /** What the last attempt failed with, `null` before one did. */
  get failure(): unknown {
    return this.#failure;
  }

  /** What a statement of the attempt is sent with when it is a declared read, by what the pool knows at this moment. */
  read(): DeclaredRead | undefined {
    return this.#host.rules.bounds({ ask: this.#ask }) ?? undefined;
  }

  /** Whether a declared read ended with a refusal of its user that the server that takes writes may lift. */
  refusedUser(error: unknown, on: GroupServer): boolean {
    return (
      error instanceof MnemicError &&
      (error.code === 'AUTHENTICATION_FAILED' || error.code === 'INSUFFICIENT_PRIVILEGE') &&
      on.report?.takesWrites === false
    );
  }

  /**
   * Whether another attempt follows the one of `call` that ended so, with `failure`; waits until it may begin. That is the pause after a
   * conflict, which holds for every server. After a change the next attempt asks at once, and waits only while no other server fits.
   */
  async goOn(next: Next, ending: Ending, { call }: GroupLease, failure: unknown): Promise<boolean> {
    if (
      call === null ||
      (this.#refused && ending.end === 'answered') ||
      !(next === 'again' || next === 'changed' || next === 'uncounted' || next === 'onWritable')
    ) {
      return false;
    }
    if (this.#signal?.aborted === true) {
      // It is the caller who ends the row of attempts, in whichever instant, and not what the last one failed with.
      throw abortReason(this.#signal);
    }
    const wait = this.#host.rules.attemptEnded(performance.now(), call, next, this.#retry?.maxAttempts);
    if (wait === null) {
      return false;
    }
    this.#last = call;
    this.#failure = failure;
    this.#sent ||= next !== 'uncounted';
    this.#refused ||= next === 'onWritable';
    if (next === 'again') {
      await pause(this.#retry === null ? wait : backoff(call.attempts.counted, this.#retry), this.#signal, this.#host.closed);
    }
    return true;
  }
}

/** How long ago something began, by the clock timers use and by the wall clock, since either may stand still or be set back. */
export class Since {
  readonly #steady = performance.now();
  readonly #wall = Date.now();

  /** The longer of the two in whole milliseconds, 1 at least. */
  get ms(): number {
    return Math.max(1, Math.ceil(Math.max(performance.now() - this.#steady, Date.now() - this.#wall)));
  }
}

/** The answer to the question what became of a transaction. */
export interface OutcomeAnswer {
  readonly state: string;
  readonly position: bigint | null;
  readonly reason: string | null;
}

/** Asks the server what became of a transaction, whose id is known to be one. */
export async function askOutcome(
  connection: Connection,
  txId: string,
  ageMs: number | null,
  waitMs: number | null,
  signal: AbortSignal | undefined,
  sent: Delivery,
): Promise<OutcomeAnswer> {
  const options = [...(ageMs === null ? [] : [`AGE '${ageMs}ms'`]), ...(waitMs === null ? [] : [`WAIT '${waitMs}ms'`])];
  const mql = `SHOW TRANSACTION OUTCOME '${txId}'${options.length === 0 ? '' : ` OPTION(${options.join(', ')})`}`;
  const { rows } = await connection.run(mql, undefined, signal === undefined ? undefined : { signal }, true, sent);
  const { Outcome: state, Position: position, Reason: reason } = rows[0] ?? {};
  return {
    state: typeof state === 'string' ? state : 'unknown',
    position: typeof position === 'bigint' ? position : null,
    reason: typeof reason === 'string' ? reason : null,
  };
}

/** The error for a transaction nobody can tell the outcome of, whatever other one, such as a question's own, `error` names. */
export function inDoubt(error: unknown, txId: string): MnemicTransactionOutcomeUnknownError {
  if (error instanceof MnemicTransactionOutcomeUnknownError && error.txId === txId) {
    return error;
  }
  return error instanceof MnemicError
    ? new MnemicTransactionOutcomeUnknownError(error.message, error.errorClass, error.code, error.sessionState, txId, { cause: error })
    : unansweredCommit(txId, error instanceof Error ? error : new Error(String(error)));
}

/** The same for one that was being asked about when the client closed. */
export function closedInDoubt(txId: string, closed: AbortSignal): MnemicTransactionOutcomeUnknownError {
  const message = 'The client was closed before a server told what became of the transaction, so it may have committed.';
  return new MnemicTransactionOutcomeUnknownError(message, 'Cancellation', COMMIT_OUTCOME_UNKNOWN, null, txId, {
    cause: abortReason(closed),
  });
}

const WRITE = { reads: null, stalenessMs: null, after: null } as const;

/**
 * Asks with `once` for as long as that gives `null`, with a pause after each, until the settling time ends (server-groups.md#a-lost-commit).
 * Then it gives `null` itself, as it does when the caller cancels or the pool closes, which `until` tells `once` too.
 */
export async function askUntilSettled<T>(
  host: GroupHost,
  signal: AbortSignal | undefined,
  once: (until: AbortSignal, end: number) => Promise<T | null>,
): Promise<T | null> {
  const { settleMs, pauseFirstMs, pauseMostMs, attempts } = host.timers;
  const end = performance.now() + settleMs;
  const over = new AbortController();
  // The application waits for the answer, so the timer keeps the process alive until then.
  const timer = setTimeout(() => {
    over.abort();
  }, settleMs);
  const until = AbortSignal.any([over.signal, host.closed, ...(signal === undefined ? [] : [signal])]);
  try {
    for (let asked = 1; ; asked++) {
      const answer = await once(until, end);
      if (answer !== null) {
        return answer;
      }
      await pause(backoff(asked, { maxAttempts: attempts, initialDelay: pauseFirstMs, maxDelay: pauseMostMs }), until);
    }
  } catch (error) {
    if (until.aborted) {
      return null;
    }
    throw error;
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Whether a question that was given no connection waits for one: while no server takes writes, or the one that does has its places
 * taken. A refusal of the client or its addresses stays one.
 */
export function waitsForServer(error: unknown): boolean {
  const { errorClass } = error instanceof MnemicError || error instanceof MnemicNoServerError ? error : { errorClass: 'Transient' };
  return errorClass === 'Transient' || errorClass === 'ResourcePressure';
}

/** Finds out what became of a transaction within the settling time. */
async function settle(host: GroupHost, txId: string, began: Since, signal: AbortSignal | undefined): Promise<Exclude<AfterAsking, 'ask'>> {
  const ask = async (until: AbortSignal, end: number): Promise<Asked> => {
    let lease: GroupLease;
    try {
      lease = await host.lease({ ...WRITE, database: host.database }, until, { sentBefore: true });
    } catch (error) {
      return waitsForServer(error) ? 'lost' : 'notAnswered';
    }
    const sent: Delivery = { state: 'refused', asks: true };
    try {
      const ageMs = began.ms;
      const waitMs = Math.floor(Math.min(MOST_WAIT_MS, end - performance.now()));
      if (lease.server.report?.answersOutcomes !== true || ageMs > DAY_MS || waitMs < 1) {
        return 'notAnswered';
      }
      const sentAt = moment();
      const { state, position } = await askOutcome(lease.connection, txId, ageMs, waitMs, until, sent);
      if (state === 'committed') {
        if (position === null) {
          host.rules.positionLost(performance.now(), host.database, moment());
        } else {
          host.rules.positioned(performance.now(), host.database, position, false, sentAt);
        }
      }
      return { answer: state };
    } catch (error) {
      const ending = endingOf(error, sent);
      return ending?.end === 'answered' ? { refused: ending.errorClass } : ending === null ? 'notAnswered' : 'lost';
    } finally {
      await lease.release();
    }
  };
  const settled = await askUntilSettled(host, signal, async (until, end) => {
    const after = afterAsking(await ask(until, end));
    return after === 'ask' ? null : after;
  });
  return settled ?? 'unknown';
}

/**
 * Runs a transaction function over the servers of a group, its first attempt on `first`. Each later one chooses its server anew, but
 * stays where it is after a conflict, which says nothing of the server, for as long as that takes writes.
 */
export async function followTransaction<T>(
  host: GroupHost,
  first: GroupLease,
  work: (transaction: Transaction) => Promise<T>,
  options: TransactionOptions,
): Promise<T> {
  const { signal } = options;
  const attempts = new Attempts(host, { ...WRITE, database: host.database }, signal, resolveRetry(options.retry));
  let lease: GroupLease | null = first;
  try {
    for (;;) {
      lease ??= await host.leaseFor(beginText(options.isolation), signal, () => attempts.lease(), attempts);
      const began = new Since();
      let failure: AttemptFailure;
      try {
        return await attempt(lease.connection, work, options, null, true);
      } catch (thrown) {
        if (!(thrown instanceof AttemptFailure)) {
          throw thrown;
        }
        failure = thrown;
      }
      let { error } = failure;
      const { ending, commit } = failure;
      if (ending === null) {
        if (commit?.inDoubt === true) {
          host.rules.positionLost(performance.now(), host.database, moment());
        }
        throw error;
      }
      const ended = lease;
      let next = whatFollows({ work: 'transaction', ending, rows: false, refusedUser: false, commitWritten: commit !== null });
      const stays = saysNothingOfTheServer(ending) && !ended.connection.closed && ended.server === host.rules.writable;
      if (!stays) {
        lease = null;
        await ended.release();
      }
      if (next === 'settle') {
        const txId = commit?.txId ?? null;
        if (commit === null || txId === null) {
          host.rules.positionLost(performance.now(), host.database, moment());
          throw error;
        }
        switch (signal?.aborted === true ? 'unknown' : await settle(host, txId, began, signal)) {
          case 'return':
            return commit.value as T;
          case 'unknown':
            host.rules.positionLost(performance.now(), host.database, moment());
            throw host.closed.aborted ? closedInDoubt(txId, host.closed) : inDoubt(error, txId);
          case 'changed':
            // It did not commit, so what ended the attempt is all there is to tell.
            error = error instanceof MnemicTransactionOutcomeUnknownError ? (error.cause ?? error) : error;
            next = 'changed';
        }
      }
      if (!(await attempts.goOn(next, ending, ended, error))) {
        throw error;
      }
      if (lease !== null && (next !== 'again' || lease.connection.closed || lease.server !== host.rules.writable)) {
        // During the pause its server went away, or another took over.
        lease = null;
        await ended.release();
      }
    }
  } finally {
    await lease?.release();
  }
}
