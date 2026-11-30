// SPDX-License-Identifier: Apache-2.0
// The frames a client sends: Connect, ResetSession, CancelRequest, Ping and ExecuteMql.
import type { ParameterValue, Parameters } from '../values/value.ts';
import { ByteWriter } from './bytes.ts';
import { ExecuteFlag, MAX_FRAME_LENGTH, MAX_REQUEST_ID, Opcode, PROTOCOL_VERSION } from './constants.ts';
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

/** The fields of a `Connect` frame. */
export interface ConnectFields {
  readonly requestId: number;
  /** The database to bind; empty for a server-level connection. */
  readonly dbName: string;
  readonly user: string;
  readonly password: string;
}

export function buildConnect(fields: ConnectFields): ClientFrame {
  checkRequestId(fields.requestId);
  const writer = startFrame(Opcode.Connect).u32(fields.requestId).u16(PROTOCOL_VERSION);
  writer.text16(fields.dbName, 'The database name').text16(fields.user, 'The user name').text16(fields.password, 'The password');
  return finishFrame(writer, Opcode.Connect);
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

/** The delivery options of an `ExecuteMql` request. */
export interface ExecuteOptions {
  /** The terminal `ResultEnd` carries the number of rows the statement returns. */
  readonly includeTotalCount?: boolean;
  /** The result schema carries the read sources of its columns. */
  readonly readSources?: boolean;
  /** Only this page of the result is sent. */
  readonly page?: ResultPage;
}

/** The fields of an `ExecuteMql` frame. */
export interface ExecuteMqlFields extends ExecuteOptions {
  readonly requestId: number;
  readonly mql: string;
  readonly parameters?: Parameters | readonly (readonly [string, ParameterValue])[];
}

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
