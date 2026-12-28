// SPDX-License-Identifier: Apache-2.0
// What a Connect asks its server for and gives its session beside the credentials: the features whose answers the client reads
// (connection.md#features) and the session parameters the session starts with (connection.md#connectwithsessionparameters).
import type { ErrorClass } from '../errors.ts';
import { foldCase } from './fold.ts';
import { encodeStrictUtf8 } from './utf8.ts';

/**
 * The features a Connect asks for, a bit each: answers beyond those every client gets, which a server gives the session for its
 * whole life. A server ignores a bit it does not know.
 */
export const Feature = {
  /** `Transient / STATEMENT_DRAINED` for a statement the database stopped as it drained its statements. */
  StatementDrained: 0x01,
  /** The SessionEnded frame, with a reason, when a server plugin ends the session. */
  SessionEnded: 0x02,
  /** The class and code the loss names, for each statement of a transaction the session lost, in place of `User / TX_ABORTED`. */
  LostTransactionRefusal: 0x04,
  /** A StatementAnnotations frame before the end of each answer whose values a server plugin set. */
  StatementAnnotations: 0x08,
  /** The report of the server's group in its Connect-Ok, and a ServerGroup frame whenever that changes. */
  ServerGroup: 0x10,
  /** The server the client reached serves the session itself and carries it on to no other. */
  ServedHere: 0x20,
} as const;

/** Every feature the client reads, which each of its connections asks for. */
export const FEATURES_READ: number =
  Feature.StatementDrained | Feature.SessionEnded | Feature.LostTransactionRefusal | Feature.StatementAnnotations | Feature.ServerGroup;

/** The most session parameters a Connect gives. */
export const MAX_SESSION_PARAMETERS = 64;

/** The most bytes a session parameter's value holds. */
export const MAX_SESSION_PARAMETER_VALUE_BYTES = 4_096;

const SESSION_PARAMETER_NAME = /^[A-Za-z0-9_.]{1,127}$/u;

/**
 * A session parameter a session starts with: the value `SET` would give it, which `SET` overrides and a reset returns to. It is
 * never a credential: `SHOW` reports it, and a server's refusal quotes it.
 */
export interface SessionParameter {
  /** The parameter's name as `SET` writes it, such as `slow_query_threshold`; its case makes no difference. */
  readonly name: string;
  /** Its value, the text between the quotes of a `SET`. */
  readonly value: string;
  /**
   * Starts the session without the parameter where the database does not have it or refuses its value, and where the server
   * predates session parameters at connect. A parameter that is not optional, as by default, fails the connect there.
   */
  readonly optional?: boolean;
}

/**
 * Session parameters in the order a Connect gives them, their names ascending as names compare without regard to case; refused
 * where no server takes them: more than 64 of them, a name twice, a name that is not 1 to 127 ASCII letters, digits, `_` and `.`,
 * or a value over 4,096 bytes of strict UTF-8. No refusal quotes a value.
 */
export function orderSessionParameters(parameters: readonly SessionParameter[]): readonly SessionParameter[] {
  if (parameters.length > MAX_SESSION_PARAMETERS) {
    throw new RangeError(`${parameters.length} session parameters are more than the ${MAX_SESSION_PARAMETERS} a connect takes.`);
  }
  const named = parameters.map(({ name, value, optional }) => {
    if (typeof name !== 'string' || typeof value !== 'string') {
      throw new TypeError("A session parameter's name and value are each a string.");
    }
    if (!SESSION_PARAMETER_NAME.test(name)) {
      throw new TypeError(`The session parameter name ${JSON.stringify(name)} is not 1 to 127 ASCII letters, digits, _ and '.'.`);
    }
    const size = encodeStrictUtf8(value, `The value of the session parameter '${name}'`).length;
    if (size > MAX_SESSION_PARAMETER_VALUE_BYTES) {
      throw new RangeError(
        `The value of the session parameter '${name}' is ${size} bytes, more than ${MAX_SESSION_PARAMETER_VALUE_BYTES}.`,
      );
    }
    return { key: foldCase(name), parameter: { name, value, optional: optional === true } };
  });
  // A name is ASCII, so its folded form compares as its code points do.
  named.sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
  for (const [i, { key, parameter }] of named.entries()) {
    if (named[i + 1]?.key === key) {
      throw new TypeError(`The session parameter '${parameter.name}' is given twice; its case makes no difference.`);
    }
  }
  return named.map(({ parameter }) => parameter);
}

/** What a Connect asks for and gives, beside the database and the credentials. */
export interface ConnectAsk {
  /** The features asked for (`Feature`), 0 and left out of a plain Connect by default. */
  readonly features?: number;
  /** The session parameters to start with; any at all make the frame a ConnectWithSessionParameters. */
  readonly parameters?: readonly SessionParameter[];
}

/**
 * What a Connect goes with once more when the server refused it for what the server does not know, or `null` when the refusal is
 * the answer. A server that predates session parameters at connect refuses their opcode, and one of the 1.0 releases the features
 * as malformed, each keeping the connection open: parameters that are all optional are left out first, and then the features.
 */
export function askWithoutRefused(ask: ConnectAsk, errorClass: ErrorClass, code: string): ConnectAsk | null {
  const parameters = ask.parameters ?? [];
  const features = ask.features ?? 0;
  if (errorClass !== 'User') {
    return null;
  }
  if (parameters.length > 0) {
    return code === 'UNKNOWN_OPCODE' && parameters.every((parameter) => parameter.optional === true) ? { features } : null;
  }
  return features !== 0 && code === 'MALFORMED_REQUEST' ? {} : null;
}
