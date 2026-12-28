// SPDX-License-Identifier: Apache-2.0
// The frames a client sends: Connect, ConnectWithSessionParameters, ResetSession, CancelRequest, Ping and ExecuteMql.
import type { ParameterValue, Parameters } from '../values/value.ts';
import { ByteWriter } from './bytes.ts';
import { orderSessionParameters, type ConnectAsk } from './connect.ts';
import { ExecuteFlag, MAX_FRAME_LENGTH, MAX_REQUEST_ID, Opcode, PROTOCOL_VERSION } from './constants.ts';
import { guidToBytes, isZeroGuid } from './guid.ts';
import { writeParameterValue } from './parameters.ts';
import { encodeStrictUtf8 } from './utf8.ts';

/** A frame ready to write: its bytes, the length prefix included. */
export interface ClientFrame {
  readonly opcode: number;
  readonly bytes: Uint8Array;
}

/** The bytes after a frame's opcode. */
export function framePayload(frame: ClientFrame): Uint8Array {
  return frame.bytes.subarray(5);
}

function startFrame(opcode: number, capacity = 64): ByteWriter {
  return new ByteWriter(capacity).u32(0).u8(opcode);
}

function finishFrame(writer: ByteWriter, opcode: number): ClientFrame {
  const length = writer.length - 4;
  if (length > MAX_FRAME_LENGTH) {
    throw new RangeError(`The frame would be ${length} bytes long; a frame carries at most ${MAX_FRAME_LENGTH}.`);
  }
  writer.patchU32(0, length);
  return { opcode, bytes: writer.finish() };
}

function checkRequestId(requestId: number): void {
  if (!Number.isInteger(requestId) || requestId < 1 || requestId > MAX_REQUEST_ID) {
    throw new RangeError(`${requestId} is not a request identifier, 1 to ${MAX_REQUEST_ID}.`);
  }
}

/** The fields of a `Connect` frame, or of a `ConnectWithSessionParameters` when it gives any session parameter. */
export interface ConnectFields extends ConnectAsk {
  readonly requestId: number;
  /** The database to bind; empty for a server-level connection. */
  readonly dbName: string;
  readonly user: string;
  readonly password: string;
}

export function buildConnect(fields: ConnectFields): ClientFrame {
  checkRequestId(fields.requestId);
  const parameters = orderSessionParameters(fields.parameters ?? []);
  const features = fields.features ?? 0;
  const opcode = parameters.length > 0 ? Opcode.ConnectWithSessionParameters : Opcode.Connect;
  const writer = startFrame(opcode).u32(fields.requestId).u16(PROTOCOL_VERSION);
  writer.text16(fields.dbName, 'The database name').text16(fields.user, 'The user name').text16(fields.password, 'The password');
  if (features !== 0 || parameters.length > 0) {
    // A plain Connect that asks for nothing is the one every client of the 1.0 releases sends.
    writer.u32(features);
  }
  if (parameters.length > 0) {
    writer.u16(parameters.length);
    for (const { name, value, optional } of parameters) {
      writer
        .u8(optional === true ? 1 : 0)
        .text16(name, 'The name')
        .text16(value, `The value of the session parameter '${name}'`);
    }
  }
  return finishFrame(writer, opcode);
}

export function buildResetSession(requestId: number): ClientFrame {
  checkRequestId(requestId);
  return finishFrame(startFrame(Opcode.ResetSession).u32(requestId), Opcode.ResetSession);
}

export function buildCancelRequest(targetRequestId: number): ClientFrame {
  checkRequestId(targetRequestId);
  return finishFrame(startFrame(Opcode.CancelRequest).u32(targetRequestId), Opcode.CancelRequest);
}

export function buildPing(payload: Uint8Array): ClientFrame {
  return finishFrame(startFrame(Opcode.Ping, 5 + payload.length).bytes(payload), Opcode.Ping);
}

/** A page of a statement's result: rows `[offset, offset + limit)`. */
export interface ResultPage {
  readonly offset: number;
  readonly limit: number;
}

/** How an `ExecuteMql` request is answered, what its failure says of a commit, and which transaction it commits in. */
export interface ExecuteOptions {
  /** The terminal `ResultEnd` carries the number of rows the statement returns. */
  readonly includeTotalCount?: boolean;
  /** The result schema carries the read sources of its columns. */
  readonly readSources?: boolean;
  /** Only this page of the result is sent. */
  readonly page?: ResultPage;
  /**
   * An error answering the statement says whether its failure left a commit in doubt, and is then a
   * `MnemicTransactionOutcomeUnknownError` naming the transaction. A server of the 1.0 releases refuses the statement as malformed,
   * so set it only for a server known to take it.
   */
  readonly reportCommitOutcome?: boolean;
  /**
   * The transaction the statement commits in on its own, a GUID other than the all-zero one, so the program knows it before the
   * commit. The server refuses it, and ends what the session holds, inside a transaction or a migration, and a server of the 1.0
   * releases refuses it as malformed. It identifies the commit and deduplicates nothing.
   */
  readonly txId?: string;
}

/** The fields of an `ExecuteMql` frame. */
export interface ExecuteMqlFields extends ExecuteOptions {
  readonly requestId: number;
  readonly mql: string;
  readonly parameters?: Parameters | readonly (readonly [string, ParameterValue])[];
  /** Declares that the statement only reads, which a server refuses for one that writes, and how old its data may be. */
  readonly read?: DeclaredRead;
}

/** What a declared read asks of its data (server-groups.md#declared-reads). */
export interface DeclaredRead {
  /** How many milliseconds the data may be behind, 0 for current data. */
  readonly maxStalenessMs: number;
  /** The position the data must have reached, or -1 for none. */
  readonly minPosition: bigint;
}

/** The most milliseconds the data of a declared read may be behind, an hour. */
export const MAX_STALENESS_MS = 3_600_000;

function parameterEntries(parameters: ExecuteMqlFields['parameters']): readonly (readonly [string, ParameterValue])[] {
  if (parameters === undefined) {
    return [];
  }
  if (Array.isArray(parameters)) {
    return parameters as readonly (readonly [string, ParameterValue])[];
  }
  if (parameters instanceof Map) {
    return [...(parameters as ReadonlyMap<string, ParameterValue>)];
  }
  return Object.entries(parameters as Readonly<Record<string, ParameterValue>>);
}

const MAX_INT32 = 2_147_483_647;
const MAX_INT64 = 9_223_372_036_854_775_807n;
const GUID_TEXT = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/iu;

/** The bytes of the transaction a statement names, refusing what names none. */
function transactionBytes(txId: string): Uint8Array {
  if (!GUID_TEXT.test(txId)) {
    throw new TypeError(`The transaction '${txId}' a statement names is not a GUID in the form xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx.`);
  }
  const bytes = guidToBytes(txId);
  if (isZeroGuid(bytes)) {
    throw new RangeError('The transaction a statement names is not the all-zero GUID.');
  }
  return bytes;
}

/** Builds an `ExecuteMql` frame, refusing any option, name or value without an encoding before the frame exists. */
export function buildExecuteMql(fields: ExecuteMqlFields): ClientFrame {
  checkRequestId(fields.requestId);
  let flags = 0;
  if (fields.includeTotalCount === true) {
    flags |= ExecuteFlag.TotalCount;
  }
  if (fields.readSources === true) {
    flags |= ExecuteFlag.ReadSources;
  }
  const page = fields.page;
  if (page !== undefined) {
    if (!Number.isInteger(page.offset) || page.offset < 0 || page.offset > MAX_INT32) {
      throw new RangeError(`The page offset ${page.offset} is not an integer from 0 to ${MAX_INT32}.`);
    }
    if (!Number.isInteger(page.limit) || page.limit < 1 || page.limit > MAX_INT32) {
      throw new RangeError(`The page limit ${page.limit} is not an integer from 1 to ${MAX_INT32}.`);
    }
    flags |= ExecuteFlag.Page;
  }
  if (fields.reportCommitOutcome === true) {
    flags |= ExecuteFlag.CommitOutcome;
  }
  const transaction = fields.txId === undefined ? null : transactionBytes(fields.txId);
  if (transaction !== null) {
    flags |= ExecuteFlag.Transaction;
  }
  const read = fields.read;
  if (read !== undefined) {
    if (transaction !== null) {
      throw new TypeError('A declared read commits nothing, so it names no transaction.');
    }
    if (!Number.isInteger(read.maxStalenessMs) || read.maxStalenessMs < 0 || read.maxStalenessMs > MAX_STALENESS_MS) {
      throw new RangeError(`The staleness ${read.maxStalenessMs} is not an integer from 0 to ${MAX_STALENESS_MS}.`);
    }
    if (read.minPosition < -1n || read.minPosition > MAX_INT64) {
      throw new RangeError(`The position ${read.minPosition} is neither -1 nor a signed 64-bit integer of 0 or more.`);
    }
    flags |= ExecuteFlag.Read;
  }
  const mql = encodeStrictUtf8(fields.mql, 'The statement');
  const entries = parameterEntries(fields.parameters);
  if (entries.length > 0xffff) {
    throw new RangeError(`${entries.length} parameters; a request carries at most 65535.`);
  }
  const writer = startFrame(Opcode.ExecuteMql, 32 + mql.length)
    .u32(fields.requestId)
    .u8(flags);
  if (page !== undefined) {
    writer.i32(page.offset).i32(page.limit);
  }
  if (transaction !== null) {
    writer.bytes(transaction);
  }
  if (read !== undefined) {
    writer.u32(read.maxStalenessMs).i64(read.minPosition);
  }
  writer.i32(mql.length).bytes(mql).u16(entries.length);
  const names = new Set<string>();
  for (const [name, value] of entries) {
    if (names.has(name)) {
      throw new TypeError(`The parameter '${name}' is bound twice.`);
    }
    names.add(name);
    const encodedName = encodeStrictUtf8(name, `The parameter name '${name}'`);
    if (encodedName.length > 255) {
      throw new RangeError(`The parameter name '${name}' is ${encodedName.length} bytes of UTF-8; at most 255 fit.`);
    }
    writer.u8(encodedName.length).bytes(encodedName);
    writeParameterValue(writer, value, `@${name}`);
  }
  return finishFrame(writer, Opcode.ExecuteMql);
}
