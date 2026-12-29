// SPDX-License-Identifier: Apache-2.0
// What follows an attempt that ended without its result, for a pool that follows a server group (server-groups.md#what-is-sent-again):
// nothing is sent a second time unless it is known not to have happened, or to have read alone.
import { leadingWord } from '../client/brackets.ts';
import type { ErrorClass } from '../errors.ts';

/**
 * What ran: a `statement` that declares no read, or a batch that saves nothing by itself (`maySave`), a `declaredRead`, a
 * `transaction` function, or what is `pinned` to its connection, on a lease, in a transaction begun by hand or on a connection alone.
 */
export type Work = 'statement' | 'declaredRead' | 'transaction' | 'pinned';

/**
 * How its attempt ended: `notWritten` before a byte of it was, `notRun` by the notice that ended the session, `lost` once written
 * without an answer, or `answered` by an error of a class, with whether its commit is in doubt where the error says so.
 */
export type Ending =
  | { readonly end: 'notWritten' | 'notRun' | 'lost' }
  | { readonly end: 'answered'; readonly errorClass: ErrorClass | 'unknown'; readonly outcome: 0 | 1 | null };

/**
 * What follows: `again`, as one of the few attempts a conflict may end, `changed`, again within a time, since the server changed or went
 * away, `uncounted`, again as if there had been no attempt, `onWritable`, once on the server that takes writes, `settle`, ask what became
 * of the transaction, `unknown`, fail with an unknown outcome, or `fail` with the attempt's own error.
 */
export type Next = AnotherAttempt | 'settle' | 'unknown' | 'fail';
export type AnotherAttempt = 'again' | 'changed' | 'uncounted' | 'onWritable';

export interface Attempt {
  readonly work: Work;
  readonly ending: Ending;
  /** Whether the application was handed a row of a statement or a declared read. */
  readonly rows: boolean;
  /** Whether a server that only reads refused the user of a declared read. */
  readonly refusedUser: boolean;
  /** Whether a transaction's `COMMIT` was written. */
  readonly commitWritten: boolean;
}

export function whatFollows({ work, ending, rows, refusedUser, commitWritten }: Attempt): Next {
  if (work === 'pinned') {
    return 'fail';
  }
  const handedOut = rows && work !== 'transaction';
  switch (ending.end) {
    case 'notWritten':
      return handedOut ? 'fail' : 'uncounted';
    case 'notRun':
      return handedOut ? 'fail' : 'changed';
    case 'lost':
      if (work === 'transaction') {
        return commitWritten ? 'settle' : 'changed';
      }
      return work === 'statement' ? 'unknown' : handedOut ? 'fail' : 'changed';
    case 'answered':
      break;
  }
  const { errorClass, outcome } = ending;
  if (work === 'transaction') {
    if (outcome === 1 || (outcome === null && commitWritten)) {
      return 'settle';
    }
    return errorClass === 'Transient' ? 'changed' : errorClass === 'Conflict' || errorClass === 'ResourcePressure' ? 'again' : 'fail';
  }
  if (work === 'statement') {
    return outcome === 1 ? 'unknown' : outcome === 0 && errorClass === 'Transient' && !handedOut ? 'changed' : 'fail';
  }
  if (handedOut) {
    return 'fail';
  }
  return refusedUser ? 'onWritable' : outcome !== 1 && errorClass === 'Transient' ? 'changed' : 'fail';
}

/**
 * The first words of the statements that the end of a session takes back with their transaction. Any other may commit by itself: a
 * `COMMIT`, what stands behind a `ROLLBACK`, and what commits beside an open transaction, such as `GRANT` or a statement a plugin adds.
 * No list of those stays complete.
 */
const TAKEN_BACK = new Set(['FROM', 'WITH', 'INSERT', 'UPDATE', 'REPLACE', 'DELETE', 'SEAL', 'UNSEAL']);

/**
 * Whether something of a batch of these statements may be saved before the `COMMIT` its client sends, so that all of it sent again might
 * be saved twice. Such a batch is sent again only when nothing of it was written.
 */
export function maySave(texts: readonly string[]): boolean {
  return !texts.every((text) => TAKEN_BACK.has(leadingWord(text)?.toUpperCase() ?? ''));
}

/** Whether a statement only takes back what its transaction did. */
export function isRollback(text: string): boolean {
  return leadingWord(text)?.toUpperCase() === 'ROLLBACK';
}

/** Whether an end says nothing about the server, which then does not count as one the work failed on. */
export function saysNothingOfTheServer(ending: Ending): boolean {
  return ending.end === 'answered' && (ending.errorClass === 'Conflict' || ending.errorClass === 'ResourcePressure');
}

/**
 * What came of asking what became of a transaction: the word of the answer, the class of an error, no answer, `lost`, or
 * `notAnswered`, since the server does not answer such questions or the time is over.
 */
export type Asked = { readonly answer: string } | { readonly refused: ErrorClass | 'unknown' } | 'lost' | 'notAnswered';

/**
 * What a transaction function does then: `return` its value, run again as after any other attempt whose server `changed`, `ask` once more
 * after a pause, or fail as `unknown`.
 */
export type AfterAsking = 'return' | 'changed' | 'ask' | 'unknown';

export function afterAsking(asked: Asked): AfterAsking {
  if (asked === 'lost') {
    return 'ask';
  }
  if (asked === 'notAnswered') {
    return 'unknown';
  }
  if ('refused' in asked) {
    return asked.refused === 'Transient' ? 'ask' : 'unknown';
  }
  switch (asked.answer) {
    case 'committed':
      return 'return';
    case 'not-committed':
      return 'changed';
    case 'running':
      return 'ask';
    default:
      return 'unknown';
  }
}
