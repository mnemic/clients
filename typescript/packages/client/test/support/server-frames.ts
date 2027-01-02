// SPDX-License-Identifier: Apache-2.0
// Server frames for tests, written the way the protocol pages lay them out. The client never builds these.
import { ByteWriter } from '../../src/protocol/bytes.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { guidToBytes } from '../../src/protocol/guid.ts';
import { subscriptionKindByte, type SubscriptionKind } from '../../src/protocol/server-frames.ts';
import { ReportFlag } from '../../src/protocol/server-group.ts';
import { ERROR_CLASSES, type ErrorClass } from '../../src/errors.ts';
import { fromHex } from './kit.ts';

/** A whole frame: the length prefix, the opcode and the body. */
export function frame(opcode: number, payload: Uint8Array): Uint8Array {
  const out = new Uint8Array(5 + payload.length);
  new DataView(out.buffer).setInt32(0, 1 + payload.length, true);
  out[4] = opcode;
  out.set(payload, 5);
  return out;
}

export function connectOk(requestId: number, schemaLevel = 0, serverVersion = '1.0.0'): Uint8Array {
  return new ByteWriter().u32(requestId).i32(schemaLevel).u16(1).text16(serverVersion, 'version').finish();
}

export function resetOk(requestId: number, schemaLevel = 0): Uint8Array {
  return new ByteWriter().u32(requestId).i32(schemaLevel).finish();
}

/**
 * An Error's body, which for a request that asked for its commit's outcome ends with the transaction it leaves in doubt, or with
 * `false` when it leaves none.
 */
export function errorBody(
  requestId: number,
  sessionState: number,
  message: string,
  errorClass: ErrorClass,
  code: string,
  inDoubt?: string | false,
): Uint8Array {
  const writer = new ByteWriter().u32(requestId).u8(sessionState).text16(message, 'message').u8(ERROR_CLASSES.indexOf(errorClass));
  const encoded = new TextEncoder().encode(code);
  writer.u8(encoded.length).bytes(encoded);
  if (inDoubt === false) {
    writer.u8(0);
  } else if (inDoubt !== undefined) {
    writer.u8(1).bytes(guidToBytes(inDoubt));
  }
  return writer.finish();
}

export interface MqlOkOptions {
  readonly sessionState?: number;
  readonly affectedCount?: bigint | null;
  readonly message?: string;
  readonly txId?: string | null;
  readonly subscriptionId?: string | null;
  /** The kind of the subscription named; `change` by default. */
  readonly subscriptionKind?: SubscriptionKind;
}

export function mqlOk(requestId: number, options: MqlOkOptions = {}): Uint8Array {
  const affected = options.affectedCount ?? null;
  const writer = new ByteWriter()
    .u32(requestId)
    .u8(options.sessionState ?? 0)
    .u8(affected === null ? 2 : 1)
    .i64(affected ?? 0n)
    .text16(options.message ?? '', 'message');
  if (options.txId === undefined || options.txId === null) {
    writer.u8(0);
  } else {
    writer.u8(1).bytes(guidToBytes(options.txId));
  }
  if (options.subscriptionId === undefined || options.subscriptionId === null) {
    writer.u8(0);
  } else {
    writer
      .u8(1)
      .text16(options.subscriptionId, 'subscription')
      .u8(subscriptionKindByte(options.subscriptionKind ?? 'change'));
  }
  return writer.finish();
}

export function resultEnd(requestId: number, sessionState = 0, statementOutcome = false, totalCount = -1n): Uint8Array {
  return new ByteWriter()
    .u32(requestId)
    .u8(sessionState)
    .u8(statementOutcome ? 1 : 0)
    .i64(totalCount)
    .finish();
}

/** A ResultSchema body: the request id and a schema payload. */
export function resultSchema(requestId: number, schema: Uint8Array): Uint8Array {
  return new ByteWriter().u32(requestId).bytes(schema).finish();
}

/** A Row body: the request id and a row document. */
export function row(requestId: number, document: Uint8Array): Uint8Array {
  return new ByteWriter().u32(requestId).bytes(document).finish();
}

/** The schema of one `INT32` primary key named `Id`. */
export const ID_SCHEMA: Uint8Array = Uint8Array.from([
  0xff, 0x01, 0x01, 0, 0, 0, 0, 0, 0x01, 0x00, 0x01, 0x02, 0x00, 0x02, 0x00, 0x49, 0x64,
]);

/** A row of `ID_SCHEMA`. */
export function idRow(id: number): Uint8Array {
  return new ByteWriter().u8(0).i32(id).finish();
}

export function changeNotification(
  subscriptionId: string,
  key: number,
  changeType = 'Insert',
  source?: { collection: string; key: number },
): Uint8Array {
  const writer = new ByteWriter()
    .text16(subscriptionId, 'sub')
    .text16('[Kit].[Things]', 'collection')
    .u8(2)
    .i32(key)
    .text16(changeType, 'type')
    .i64(638540370000000000n);
  if (source === undefined) {
    writer.u8(0);
  } else {
    writer.u8(1).text16(source.collection, 'source').u8(2).i32(source.key);
  }
  return writer.finish();
}

export function pluginNotification(subscriptionId: string, payload: Uint8Array = new Uint8Array()): Uint8Array {
  return new ByteWriter()
    .text16(subscriptionId, 'sub')
    .bytes(guidToBytes('3d9a6e21-5c47-4f0b-8e2a-91b7c4d05f13'))
    .text16('events', 'channel')
    .i32(payload.length)
    .bytes(payload)
    .finish();
}

export function subscriptionEnded(subscriptionId: string): Uint8Array {
  const code = new TextEncoder().encode('COLLECTION_NOT_FOUND');
  return new ByteWriter().text16(subscriptionId, 'sub').text16('dropped', 'message').u8(0).u8(code.length).bytes(code).finish();
}

export function sessionTerminated(message = 'The server is shutting down.'): Uint8Array {
  const code = new TextEncoder().encode('SESSION_TERMINATED');
  return new ByteWriter().text16(message, 'message').u8(3).u8(code.length).bytes(code).finish();
}

/** A SessionEnded's body: its reason, its message and the class and code it always carries. */
export function sessionEnded(reason = 'MAINTENANCE', message = 'The session was ended by the server.'): Uint8Array {
  const encoded = new TextEncoder().encode(reason);
  return new ByteWriter()
    .u8(encoded.length)
    .bytes(encoded)
    .text16(message, 'message')
    .u8(1)
    .u8(13)
    .bytes(new TextEncoder().encode('SESSION_ENDED'))
    .finish();
}

/** A StatementAnnotations' body of one text value, `kit.note`. */
export function statementAnnotations(requestId: number, note = 'annotated'): Uint8Array {
  const name = new TextEncoder().encode('kit.note');
  const value = new TextEncoder().encode(note);
  return new ByteWriter().u32(requestId).u8(1).u8(name.length).bytes(name).u8(1).i32(value.length).bytes(value).finish();
}

/** A StatementAnnotations' body that tells the position of an answer whose data is current. */
export function positionAnnotations(requestId: number, position: bigint): Uint8Array {
  const writer = new ByteWriter().u32(requestId).u8(2);
  text8(writer, 'mnemic.position');
  writer.u8(3).i64(position);
  text8(writer, 'mnemic.current');
  return writer.u8(5).u8(1).finish();
}

/** The schema of an answer that tells what became of a transaction. */
export const OUTCOME_SCHEMA: Uint8Array = fromHex(
  'ff0101000000000003000c000007004f7574636f6d650201000800506f736974696f6e0c01000600526561736f6e',
);

/** The row of such an answer. */
export function outcomeRow(state: string, position: bigint | null, reason: string | null): Uint8Array {
  const [word, why] = [state, reason ?? ''].map((text) => new TextEncoder().encode(text)) as [Uint8Array, Uint8Array];
  const writer = new ByteWriter()
    .u8((position === null ? 2 : 0) | (reason === null ? 4 : 0))
    .i32(17)
    .i32(21 + word.length)
    .i64(position ?? 0n)
    .i32(word.length)
    .bytes(word);
  return (reason === null ? writer : writer.i32(why.length).bytes(why)).finish();
}

export function schemaChanged(level: number): Uint8Array {
  return new ByteWriter().i32(level).finish();
}

/** The flags of a server's report by the kit's names for them. */
const REPORT_FLAGS = {
  writes: ReportFlag.TakesWrites,
  reads: ReportFlag.CurrentReads,
  staleReads: ReportFlag.StaleReads,
  outcomes: ReportFlag.Outcomes,
} as const;

export type ReportFlagName = keyof typeof REPORT_FLAGS;

export interface ReportFields {
  /** The group's GUID. */
  readonly group: string;
  /** What the server drew at its start, up to eight letters. */
  readonly instance: string;
  readonly number: bigint;
  readonly epoch: number;
  readonly revision?: number;
  readonly flags: readonly ReportFlagName[];
  /** `null` when the server does not know. */
  readonly stalenessMs?: number | null;
  readonly reason?: string;
  /** The ids of the server that reports and of the one it believes takes writes, which count as none when the list lacks them. */
  readonly self: string;
  readonly writable: string | null;
  readonly servers: readonly { readonly id: string; readonly host: string; readonly port: number }[];
}

function text8(writer: ByteWriter, value: string): void {
  const encoded = new TextEncoder().encode(value);
  writer.u8(encoded.length).bytes(encoded);
}

/** A ServerGroup's body, which a `Connect`'s answer also ends with. */
export function reportBody(fields: ReportFields): Uint8Array {
  const { servers } = fields;
  const at = (id: string | null): number => {
    const index = servers.findIndex((server) => server.id === id);
    return index < 0 ? 255 : index;
  };
  const revision = new Uint8Array(16);
  new DataView(revision.buffer).setUint32(12, fields.revision ?? 1);
  const writer = new ByteWriter()
    .bytes(guidToBytes(fields.group))
    .bytes(new TextEncoder().encode(fields.instance.padEnd(8, '-').slice(0, 8)))
    .i64(fields.number)
    .i64(BigInt(fields.epoch))
    .bytes(revision)
    .u8(fields.flags.reduce((flags, name) => flags | REPORT_FLAGS[name], 0))
    .u32(fields.stalenessMs === null ? 0xffff_ffff : (fields.stalenessMs ?? 0));
  text8(writer, fields.reason ?? '');
  writer.u8(at(fields.self)).u8(at(fields.writable)).u8(servers.length);
  for (const { id, host, port } of servers) {
    text8(writer, id);
    text8(writer, host);
    writer.u16(port).u8(0);
  }
  return writer.finish();
}

export { Opcode };
