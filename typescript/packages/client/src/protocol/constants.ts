// SPDX-License-Identifier: Apache-2.0

/** The one protocol version, which the `Connect` frame and Connect-Ok carry. */
export const PROTOCOL_VERSION = 1;

/** The largest frame `length` (opcode and body) a client may send before a `Connect` has succeeded. */
export const MAX_FRAME_LENGTH_BEFORE_CONNECT = 16_384;

/** The largest frame `length` in either direction once a `Connect` has succeeded, and from the server always. */
export const MAX_FRAME_LENGTH = 16_777_216;

/** The most requests a client keeps awaiting their terminal answers on one connection. */
export const MAX_PENDING_REQUESTS = 64;

/** The most body bytes, opcode excluded, of the requests a client keeps awaiting their terminal answers. */
export const MAX_PENDING_REQUEST_BYTES = 16_777_216;

/** The largest request identifier; a connection that used it opens no further request. */
export const MAX_REQUEST_ID = 0xffff_ffff;

export const Opcode = {
  Connect: 0x60,
  ResetSession: 0x61,
  CancelRequest: 0x62,
  /** A Connect that gives session parameters. */
  ConnectWithSessionParameters: 0x63,
  Ping: 0x70,
  ExecuteMql: 0xa0,
  Pong: 0x71,
  ChangeNotification: 0x72,
  SchemaChanged: 0x73,
  PluginNotification: 0x74,
  SessionTerminated: 0x75,
  SubscriptionEnded: 0x76,
  SessionEnded: 0x77,
  ServerGroup: 0x78,
  Ok: 0x80,
  Error: 0x81,
  ResultEnd: 0xa2,
  MqlOk: 0xa3,
  Row: 0xa4,
  ResultSchema: 0xa5,
  StatementAnnotations: 0xa6,
} as const;

/** The `ExecuteMql` flag bits. */
export const ExecuteFlag = {
  TotalCount: 0x01,
  ReadSources: 0x02,
  Page: 0x04,
  CommitOutcome: 0x08,
  Transaction: 0x10,
  Read: 0x20,
} as const;

/** The parameter tags, which also type the keys of change notifications. */
export const Tag = {
  Null: 0,
  String: 1,
  Int32: 2,
  Int64: 3,
  Float64: 4,
  Bool: 5,
  Guid: 6,
  DateTime: 7,
  Bytes: 8,
  DateOnly: 9,
  TimeOnly: 10,
  Decimal: 11,
  Int8: 12,
  Int16: 13,
  Vector: 14,
} as const;

/** The bits of the session-state byte every terminal answer carries. */
export const SessionState = {
  /** A transaction the session began, abort-only or not, or one it lost, which refuses its statements until `ROLLBACK`. */
  Transaction: 0x01,
  /** Another session's transaction the session joined. */
  JoinedTransaction: 0x02,
  /** A migration begun with `BEGIN MIGRATION`. */
  Migration: 0x04,
  /** Settings `SET` changed: the statement timeout or a session parameter. */
  Settings: 0x08,
  /** One or more subscriptions the server has not begun to end. */
  Subscriptions: 0x10,
} as const;

/** Whether a session-state byte is one the protocol defines: no undefined bit, and at most one of the three scopes. */
export function isDefinedSessionState(value: number): boolean {
  if ((value & ~0x1f) !== 0) {
    return false;
  }
  const scopes = value & 0x07;
  return scopes === 0 || scopes === 0x01 || scopes === 0x02 || scopes === 0x04;
}

/** The largest `utcTicks` of a `DATETIME`, 9999-12-31T23:59:59.9999999Z. */
export const MAX_TICKS = 3_155_378_975_999_999_999n;

/** The largest day number of a `DATEONLY`, 9999-12-31. */
export const MAX_DAY_NUMBER = 3_652_058;

/** The largest tick count of a `TIMEONLY`, 23:59:59.9999999. */
export const MAX_TIME_TICKS = 863_999_999_999n;

/** The Unix epoch, 1970-01-01T00:00:00Z, in ticks since 0001-01-01. */
export const UNIX_EPOCH_TICKS = 621_355_968_000_000_000n;

/** The day number of 1970-01-01. */
export const UNIX_EPOCH_DAY = 719_162;
