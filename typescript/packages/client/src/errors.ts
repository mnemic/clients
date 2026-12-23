// SPDX-License-Identifier: Apache-2.0

/** The class of a server error, which says what kind of failure it is and how to react to it. */
export type ErrorClass =
  | 'User'
  | 'Transient'
  | 'Conflict'
  | 'Cancellation'
  | 'Validation'
  | 'ResourcePressure'
  | 'StructuralCorruption'
  | 'ContractViolation'
  | 'PluginFault'
  | 'Internal';

/** The error classes by their wire byte, in byte order. */
export const ERROR_CLASSES: readonly ErrorClass[] = [
  'User',
  'Transient',
  'Conflict',
  'Cancellation',
  'Validation',
  'ResourcePressure',
  'StructuralCorruption',
  'ContractViolation',
  'PluginFault',
  'Internal',
];

/**
 * What a request whose connection failed is known to have done: `not-sent` when the client never wrote it, so it never ran,
 * and `unknown` when it was written and its answer never came, so a write it carried may have committed.
 */
export type RequestOutcome = 'not-sent' | 'unknown';

/**
 * A failure the server reported: an `Error` answer to a request, a `SessionTerminated` notice, or a subscription the server
 * ended. Decide what to do from `errorClass` and `code`, never from the message.
 */
export class MnemicError extends Error {
  override readonly name: string = 'MnemicError';
  /** The error's class. */
  readonly errorClass: ErrorClass;
  /** The error's stable code, such as `UNIQUE_VIOLATION`. */
  readonly code: string;
  /** The session-state byte the answer reported, or `null` for a failure that belongs to the whole session. */
  readonly sessionState: number | null;

  constructor(message: string, errorClass: ErrorClass, code: string, sessionState: number | null, options?: ErrorOptions) {
    super(message, options);
    this.errorClass = errorClass;
    this.code = code;
    this.sessionState = sessionState;
  }
}

/**
 * The end of a session that a server plugin ended for a reason of its own, once the session ran no request and held no transaction
 * or migration: `Transient / SESSION_ENDED`. None of the requests it fails ran, so each may be sent again on a new connection.
 */
export class MnemicSessionEndedError extends MnemicError {
  override readonly name: string = 'MnemicSessionEndedError';
  /** The plugin's reason, a stable code such as `MAINTENANCE`. */
  readonly reason: string;

  constructor(message: string, reason: string) {
    super(message, 'Transient', 'SESSION_ENDED', null);
    this.reason = reason;
  }
}

/**
 * Whether a commit took effect cannot be known (conventions.md#unknown-commit-outcomes): running the work again may apply it twice,
 * and dropping it may lose it. `txId` names the transaction that may have committed. It is still the error the server answered, with
 * its class and code, for an error the server marked with the transaction it left in doubt and for a `COMMIT` answered
 * `COMMIT_OUTCOME_UNKNOWN`. On a connection opened with `reportUnknownCommitOutcomes` it is also the failure of a `COMMIT`, or of a
 * statement sent on its own, that was written and never answered: `Cancellation / COMMIT_OUTCOME_UNKNOWN`, whose `cause` is the
 * connection's failure. No transaction function runs its work again after one, and `isRetryableError` says no.
 */
export class MnemicTransactionOutcomeUnknownError extends MnemicError {
  override readonly name: string = 'MnemicTransactionOutcomeUnknownError';
  /** The transaction that may have committed. */
  readonly txId: string;

  constructor(message: string, errorClass: ErrorClass, code: string, sessionState: number | null, txId: string, options?: ErrorOptions) {
    super(message, errorClass, code, sessionState, options);
    this.txId = txId;
  }
}

/** The unknown outcome of `txId`'s commit whose request was written and never answered, since the connection failed with `cause`. */
export function unansweredCommit(txId: string, cause: Error): MnemicTransactionOutcomeUnknownError {
  return new MnemicTransactionOutcomeUnknownError(
    'The connection ended after the request was written and before its answer arrived, so its transaction may have committed.',
    'Cancellation',
    COMMIT_OUTCOME_UNKNOWN,
    null,
    txId,
    { cause },
  );
}

/** The server's code for a commit whose outcome it cannot know, which the client gives one it never heard answered. */
export const COMMIT_OUTCOME_UNKNOWN = 'COMMIT_OUTCOME_UNKNOWN';

const STOPPED_WITHOUT_OUTCOME: ReadonlySet<string> = new Set(['STATEMENT_DRAINED', 'CATALOG_PUBLICATION_RETRY', 'SESSION_ENDED']);

/**
 * Whether an error answering a request its caller cancelled is that cancellation (conventions.md#cancellation): one of class
 * `Cancellation`, and the retryable answer of a drain or a catalog publication that stopped the statement as its caller cancelled
 * it, or of the end of its session, which left no outcome of its own either. One that leaves a commit in doubt never is, since a
 * cancellation says that nothing took effect.
 */
export function answersCancellation(error: {
  readonly errorClass: ErrorClass;
  readonly code: string;
  readonly txId?: string | null;
}): boolean {
  if (error.code === COMMIT_OUTCOME_UNKNOWN || (error.txId ?? null) !== null) {
    return false;
  }
  return error.errorClass === 'Cancellation' || STOPPED_WITHOUT_OUTCOME.has(error.code);
}

/**
 * The rule a malformed frame broke, as the conformance kit names them: `framing` (a length out of range, or a stream that ended
 * inside a frame), `opcode` (no opcode a server sends), `correlation` (a request identifier no request awaits the answer of, or a
 * Pong no Ping awaits), `order` (an answer to a request sent behind one still awaiting its terminal frame), `grammar` (a frame out
 * of place in its request's answer) and `body` (a body that breaks its layout or its rules).
 */
export type ProtocolFaultCategory = 'framing' | 'opcode' | 'correlation' | 'order' | 'grammar' | 'body';

/**
 * A violation of the protocol: a frame the server sent that the pages do not allow. It faults the whole connection, fails every
 * request still awaiting its answer and is never retried on that connection.
 */
export class MnemicProtocolError extends Error {
  override readonly name: string = 'MnemicProtocolError';
  /** The rule the frame broke. */
  readonly category: ProtocolFaultCategory;
  /** What a request that failed with this error is known to have done, or `undefined` for the fault itself. */
  readonly outcome: RequestOutcome | undefined;

  constructor(message: string, options?: ErrorOptions & { readonly outcome?: RequestOutcome; readonly category?: ProtocolFaultCategory }) {
    super(message, options);
    this.category = options?.category ?? (options?.cause instanceof MnemicProtocolError ? options.cause.category : 'body');
    this.outcome = options?.outcome;
  }
}

/** Why a connection could not be opened or stopped working. */
export type ConnectionErrorReason =
  | 'closed'
  | 'connect-failed'
  | 'timeout'
  | 'tls-failed'
  | 'certificate-fingerprint-mismatch'
  | 'certificate-expired'
  | 'request-ids-exhausted'
  | 'session-unusable'
  | 'cancellation-timeout'
  | 'cancelled-rows-limit'
  | 'pool-closed'
  | 'io';

/** A failure of the connection itself, such as a socket that closed, a TLS handshake that failed or a certificate whose fingerprint did not match. */
export class MnemicConnectionError extends Error {
  override readonly name: string = 'MnemicConnectionError';
  /** Why the connection failed. */
  readonly reason: ConnectionErrorReason;
  /** What a request that failed with this error is known to have done, or `undefined` when no request was involved. */
  readonly outcome: RequestOutcome | undefined;

  constructor(message: string, reason: ConnectionErrorReason, options?: ErrorOptions & { readonly outcome?: RequestOutcome }) {
    super(message, options);
    this.reason = reason;
    this.outcome = options?.outcome;
  }
}

/**
 * Whether a connection error refused a request without the connection ending: on a connection that used every request identifier,
 * which takes no further request, or on a client the application closed. Telemetry reports it as `Refused`, and a transaction
 * decides by it as by a refusal, never as by the connection's end (conventions.md#telemetry, conventions.md#retrying-transactions).
 */
export function refusedWithoutEnding(error: MnemicConnectionError): boolean {
  return error.reason === 'request-ids-exhausted' || error.reason === 'pool-closed';
}
