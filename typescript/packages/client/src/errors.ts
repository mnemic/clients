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
