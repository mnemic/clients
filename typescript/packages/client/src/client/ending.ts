// SPDX-License-Identifier: Apache-2.0
import { MnemicError, MnemicTransactionOutcomeUnknownError } from '../errors.ts';
import type { Ending } from '../groups/sent-again.ts';
import type { Delivery } from './connection.ts';

/**
 * How an attempt at a statement ended, told by its failure and by what became of it on its way, which a pool that follows a server
 * group decides by; `null` for one the client refused itself, whose failure is its own.
 */
export function endingOf(error: unknown, sent: Delivery): Ending | null {
  if (sent.state === 'refused') {
    return null;
  }
  if (sent.state === 'ended') {
    return { end: 'notWritten' };
  }
  if (sent.answered !== undefined) {
    return { end: 'answered', ...sent.answered };
  }
  // The server's own word without an answer to the request is the notice that ended the session, which never ran it.
  return error instanceof MnemicError && !(error instanceof MnemicTransactionOutcomeUnknownError) ? { end: 'notRun' } : { end: 'lost' };
}
