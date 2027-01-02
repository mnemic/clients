// SPDX-License-Identifier: Apache-2.0
// The frames a server sends, each parsed completely and refused when its body breaks a rule of its page. Field names follow
// the protocol pages.
import { ERROR_CLASSES, type ErrorClass } from '../errors.ts';
import { ByteReader, malformed } from './bytes.ts';
import { isDefinedSessionState, MAX_TICKS, PROTOCOL_VERSION, Tag } from './constants.ts';
import { isBlank } from './fold.ts';
import { readServerReport, type ServerReport } from './server-group.ts';
import { guidFromBytes, isZeroGuid } from './guid.ts';
import { readTaggedValue, type TaggedValue } from './parameters.ts';
import { decodeResultSchema, type ResultSchema } from './schema.ts';

/** The request identifier a correlated frame names in its first four bytes. */
export function correlatedRequestId(payload: Uint8Array, what: string): number {
  if (payload.length < 4) {
    malformed(`${what}: the body of ${payload.length} bytes is too short to carry a request identifier.`);
  }
  return new DataView(payload.buffer, payload.byteOffset, payload.byteLength).getUint32(0, true);
}

function sessionState(reader: ByteReader, what: string): number {
  const state = reader.u8('sessionState');
  if (!isDefinedSessionState(state)) {
    malformed(`${what}: the session state ${state} is not defined.`);
  }
  return state;
}

function errorClass(reader: ByteReader, what: string): ErrorClass {
  const byte = reader.u8('errorClass');
  const name = ERROR_CLASSES[byte];
  if (name === undefined) {
    malformed(`${what}: the error class ${byte} is not defined.`);
  }
  return name;
}

function code(reader: ByteReader, what: string): string {
  const text = reader.text8('code');
  if (text === '') {
    malformed(`${what}: the error code is empty.`);
  }
  return text;
}

/** The most bytes a subscription identifier holds, in every frame that carries one. */
export const MAX_SUBSCRIPTION_ID_BYTES = 255;

function subscriptionId(reader: ByteReader, what: string): string {
  const length = reader.u16('subscriptionIdLen');
  if (length < 1 || length > MAX_SUBSCRIPTION_ID_BYTES) {
    malformed(`${what}: the subscription identifier of ${length} bytes is not 1 to ${MAX_SUBSCRIPTION_ID_BYTES} bytes long.`);
  }
  return reader.utf8(length, 'subscriptionId');
}

/** The kind of a subscription, which decides the pushes its identifier carries. */
export type SubscriptionKind = 'change' | 'dependency' | 'plugin';

/** The subscription kinds by their MqlOk byte. */
const SUBSCRIPTION_KINDS: readonly (SubscriptionKind | undefined)[] = [undefined, 'change', 'dependency', 'plugin'];

/** The MqlOk byte of a subscription kind. */
export function subscriptionKindByte(kind: SubscriptionKind): number {
  return SUBSCRIPTION_KINDS.indexOf(kind);
}

/** Reads the class and code a frame always carries with the same values, refusing any other. */
function fixedClassAndCode(reader: ByteReader, what: string, expectedClass: ErrorClass, expectedCode: string): void {
  const cls = errorClass(reader, what);
  const errorCode = code(reader, what);
  if (cls !== expectedClass || errorCode !== expectedCode) {
    malformed(`${what}: ${cls} / ${errorCode} is not ${expectedClass} / ${expectedCode}, the class and code it always carries.`);
  }
}

/** Connect-Ok: the answer to a successful `Connect`. */
export interface ConnectOkFrame {
  readonly requestId: number;
  readonly schemaLevel: number;
  readonly protocolVersion: number;
  readonly serverVersion: string;
  /** What the server told of its server group, `null` when it told of none. */
  readonly serverGroup: ServerReport | null;
}

function schemaLevel(reader: ByteReader, what: string): number {
  const level = reader.i32('schemaLevel');
  if (level < 0) {
    malformed(`${what}: the schema level ${level} is negative.`);
  }
  return level;
}

/** Connect-Ok, whose `Connect` asked for the report of the server's group unless `asked` is `false`. */
export function parseConnectOk(payload: Uint8Array, asked = true): ConnectOkFrame {
  const what = 'Connect-Ok';
  const reader = new ByteReader(payload, what);
  const requestId = reader.u32('requestId');
  const level = schemaLevel(reader, what);
  const protocolVersion = reader.u16('protocolVersion');
  if (protocolVersion !== PROTOCOL_VERSION) {
    malformed(`${what}: the protocol version ${protocolVersion} is not 1.`);
  }
  const serverVersion = reader.text16('serverVersion');
  if (isBlank(serverVersion)) {
    malformed(`${what}: the server version is blank.`);
  }
  // A report ends the body of a session that asked for one, on a server that has one; every other body ends here.
  const serverGroup = asked && reader.remaining > 0 ? readServerReport(reader, what) : null;
  reader.end();
  return { requestId, schemaLevel: level, protocolVersion, serverVersion, serverGroup };
}

/** Reset-Ok: the answer to a successful `ResetSession`. */
export interface ResetOkFrame {
  readonly requestId: number;
  readonly schemaLevel: number;
}

export function parseResetOk(payload: Uint8Array): ResetOkFrame {
  const what = 'Reset-Ok';
  const reader = new ByteReader(payload, what);
  const requestId = reader.u32('requestId');
  const level = schemaLevel(reader, what);
  reader.end();
  return { requestId, schemaLevel: level };
}

/** An `Error` answer. */
export interface ErrorFrame {
  readonly requestId: number;
  readonly sessionState: number;
  readonly message: string;
  readonly errorClass: ErrorClass;
  readonly code: string;
  /**
   * For a request that asked for its commit's outcome, whether the commit of `txId` may have taken effect; `null` for any other
   * request, and for an Error that ends after its code, the answer of a server that does not know the flag or had not read the request.
   */
  readonly outcomeUnknown: boolean | null;
  /** The transaction whose commit may have taken effect, or `null`. */
  readonly txId: string | null;
}

/** Parses an `Error`, whose layout `withOutcome`, whether the request it answers asked for its commit's outcome, decides. */
export function parseError(payload: Uint8Array, withOutcome = false): ErrorFrame {
  const what = 'Error';
  const reader = new ByteReader(payload, what);
  const requestId = reader.u32('requestId');
  const state = sessionState(reader, what);
  const message = reader.text16('message');
  const cls = errorClass(reader, what);
  const errorCode = code(reader, what);
  let outcomeUnknown: boolean | null = null;
  let txId: string | null = null;
  if (withOutcome && reader.remaining > 0) {
    outcomeUnknown = reader.marker('outcome');
    if (outcomeUnknown) {
      const transaction = reader.view(16, 'txId');
      if (isZeroGuid(transaction)) {
        malformed(`${what}: the transaction in doubt is the all-zero GUID.`);
      }
      txId = guidFromBytes(transaction);
    }
  }
  reader.end();
  return { requestId, sessionState: state, message, errorClass: cls, code: errorCode, outcomeUnknown, txId };
}

/** A `ResultEnd`, which ends an answer with rows. A total count the request did not ask for is refused by its connection. */
export interface ResultEndFrame {
  readonly requestId: number;
  readonly sessionState: number;
  /** `true` when the rows are the outcome of a statement that ran to completion, such as a write's `RETURNING`. */
  readonly statementOutcome: boolean;
  /** The total count, or -1 when there is none. */
  readonly totalCount: bigint;
}

export function parseResultEnd(payload: Uint8Array): ResultEndFrame {
  const what = 'ResultEnd';
  const reader = new ByteReader(payload, what);
  const requestId = reader.u32('requestId');
  const state = sessionState(reader, what);
  const outcome = reader.u8('statementOutcome');
  if (outcome > 1) {
    malformed(`${what}: the statement outcome ${outcome} is not defined.`);
  }
  const totalCount = reader.i64('totalCount');
  if (totalCount < -1n) {
    malformed(`${what}: the total count ${totalCount} is negative and not -1.`);
  }
  reader.end();
  return { requestId, sessionState: state, statementOutcome: outcome === 1, totalCount };
}

/** An `MqlOk`, which answers a statement that returns no rows. */
export interface MqlOkFrame {
  readonly requestId: number;
  readonly sessionState: number;
  /** `affected` for a statement that counts the documents it changed, `done` for one without a count. */
  readonly resultKind: 'affected' | 'done';
  readonly affectedCount: bigint;
  readonly message: string;
  /** The transaction `BEGIN TRANSACTION` began or `JOIN TRANSACTION` joined. */
  readonly txId: string | null;
  /** The subscription `SUBSCRIBE` made. */
  readonly subscriptionId: string | null;
  /** The kind of the subscription `SUBSCRIBE` made, which decides the pushes its identifier carries. */
  readonly subscriptionKind: SubscriptionKind | null;
}

export function parseMqlOk(payload: Uint8Array): MqlOkFrame {
  const what = 'MqlOk';
  const reader = new ByteReader(payload, what);
  const requestId = reader.u32('requestId');
  const state = sessionState(reader, what);
  const kind = reader.u8('resultKind');
  if (kind !== 1 && kind !== 2) {
    malformed(`${what}: the result kind ${kind} is not defined.`);
  }
  const affectedCount = reader.i64('affectedCount');
  if (affectedCount < 0n) {
    malformed(`${what}: the affected count ${affectedCount} is negative.`);
  }
  if (kind === 2 && affectedCount !== 0n) {
    malformed(`${what}: a result without a count carries the count ${affectedCount}.`);
  }
  const message = reader.text16('message');
  const txId = reader.marker('hasTxId') ? guidFromBytes(reader.view(16, 'txId')) : null;
  let subscription: string | null = null;
  let subscriptionKind: SubscriptionKind | null = null;
  if (reader.marker('hasSubscriptionId')) {
    subscription = subscriptionId(reader, what);
    const kindByte = reader.u8('subscriptionKind');
    const named = SUBSCRIPTION_KINDS[kindByte];
    if (named === undefined) {
      malformed(`${what}: the subscription kind ${kindByte} is not defined.`);
    }
    subscriptionKind = named;
  }
  reader.end();
  return {
    requestId,
    sessionState: state,
    resultKind: kind === 1 ? 'affected' : 'done',
    affectedCount,
    message,
    txId,
    subscriptionId: subscription,
    subscriptionKind,
  };
}

/** A `ResultSchema`, which opens an answer with rows. */
export interface ResultSchemaFrame {
  readonly requestId: number;
  readonly schema: ResultSchema;
}

export function parseResultSchemaFrame(payload: Uint8Array): ResultSchemaFrame {
  const requestId = correlatedRequestId(payload, 'ResultSchema');
  return { requestId, schema: decodeResultSchema(payload, 4) };
}

/** A `Pong`, which answers a `Ping`. */
export interface PongFrame {
  /** The Ping's payload, cut to its first 64 bytes. */
  readonly echo: Uint8Array;
}

export function parsePong(payload: Uint8Array): PongFrame {
  if (payload.length > 64) {
    malformed(`Pong: the echo of ${payload.length} bytes is longer than 64.`);
  }
  return { echo: payload.slice() };
}

/** The kinds of change a change notification names. */
export type ChangeType =
  'Insert' | 'Update' | 'Delete' | 'TemporalEnd' | 'InsertVersion' | 'VersionActivated' | 'VersionExpired' | 'Seal' | 'Unseal';

const CHANGE_TYPES: ReadonlySet<string> = new Set([
  'Insert',
  'Update',
  'Delete',
  'TemporalEnd',
  'InsertVersion',
  'VersionActivated',
  'VersionExpired',
  'Seal',
  'Unseal',
]);

/** A document's primary key in a change notification. */
export interface DocumentKey {
  readonly type: 'INT8' | 'INT16' | 'INT32' | 'INT64' | 'GUID' | 'STRING' | 'BYTES';
  readonly value: number | bigint | string | Uint8Array;
}

const KEY_TYPES: ReadonlySet<TaggedValue['type']> = new Set(['INT8', 'INT16', 'INT32', 'INT64', 'GUID', 'STRING', 'BYTES']);

function documentKey(reader: ByteReader, field: string): DocumentKey {
  const tagged = readTaggedValue(reader, `ChangeNotification: ${field}`);
  if (!KEY_TYPES.has(tagged.type)) {
    malformed(`ChangeNotification: ${field} is a ${tagged.type}, which is no primary-key type.`);
  }
  return tagged as DocumentKey;
}

/** A `ChangeNotification` push. */
export interface ChangeNotificationFrame {
  readonly subscriptionId: string;
  readonly collection: string;
  readonly key: DocumentKey;
  readonly changeType: ChangeType;
  /** The UTC instant of the commit, in ticks since 0001-01-01. */
  readonly timestamp: bigint;
  readonly sourceCollection: string | null;
  readonly sourceKey: DocumentKey | null;
}

export function parseChangeNotification(payload: Uint8Array): ChangeNotificationFrame {
  const what = 'ChangeNotification';
  const reader = new ByteReader(payload, what);
  const subscription = subscriptionId(reader, what);
  const collection = reader.text16('collection');
  const key = documentKey(reader, 'key');
  const changeType = reader.text16('changeType');
  if (!CHANGE_TYPES.has(changeType)) {
    malformed(`${what}: '${changeType}' is not a change type.`);
  }
  const timestamp = reader.i64('timestamp');
  if (timestamp < 0n || timestamp > MAX_TICKS) {
    malformed(`${what}: the timestamp ${timestamp} lies outside the DATETIME range.`);
  }
  let sourceCollection: string | null = null;
  let sourceKey: DocumentKey | null = null;
  if (reader.marker('hasSource')) {
    sourceCollection = reader.text16('sourceCollection');
    sourceKey = documentKey(reader, 'sourceKey');
  }
  reader.end();
  return { subscriptionId: subscription, collection, key, changeType: changeType as ChangeType, timestamp, sourceCollection, sourceKey };
}

/** A `SchemaChanged` push. */
export interface SchemaChangedFrame {
  readonly schemaLevel: number;
}

export function parseSchemaChanged(payload: Uint8Array): SchemaChangedFrame {
  const what = 'SchemaChanged';
  const reader = new ByteReader(payload, what);
  const level = schemaLevel(reader, what);
  reader.end();
  return { schemaLevel: level };
}

/** A `PluginNotification` push. */
export interface PluginNotificationFrame {
  readonly subscriptionId: string;
  readonly pluginId: string;
  readonly channel: string;
  readonly payload: Uint8Array;
}

export function parsePluginNotification(payload: Uint8Array): PluginNotificationFrame {
  const what = 'PluginNotification';
  const reader = new ByteReader(payload, what);
  const subscription = subscriptionId(reader, what);
  const pluginId = guidFromBytes(reader.view(16, 'pluginId'));
  const channel = reader.text16('channel');
  const length = reader.i32('payloadLen');
  if (length < 0) {
    malformed(`${what}: the payload length ${length} is negative.`);
  }
  const body = reader.copy(length, 'payload');
  reader.end();
  return { subscriptionId: subscription, pluginId, channel, payload: body };
}

/** A `SessionTerminated` push, the last frame of a session the server ended: always `Cancellation / SESSION_TERMINATED`. */
export interface SessionTerminatedFrame {
  readonly message: string;
  readonly errorClass: 'Cancellation';
  readonly code: 'SESSION_TERMINATED';
}

export function parseSessionTerminated(payload: Uint8Array): SessionTerminatedFrame {
  const what = 'SessionTerminated';
  const reader = new ByteReader(payload, what);
  const message = reader.text16('message');
  fixedClassAndCode(reader, what, 'Cancellation', 'SESSION_TERMINATED');
  reader.end();
  return { message, errorClass: 'Cancellation', code: 'SESSION_TERMINATED' };
}

/**
 * A `SessionEnded` push, the last frame of a session a server plugin ended for a reason of its own, once it ran no request and held
 * no transaction or migration: always `Transient / SESSION_ENDED`. A server sends it only to a session that asked for it.
 */
export interface SessionEndedFrame {
  /** The plugin's reason, a stable code such as `MAINTENANCE`. */
  readonly reason: string;
  readonly message: string;
  readonly errorClass: 'Transient';
  readonly code: 'SESSION_ENDED';
}

export function parseSessionEnded(payload: Uint8Array): SessionEndedFrame {
  const what = 'SessionEnded';
  const reader = new ByteReader(payload, what);
  const reason = reader.text8('reason');
  if (!/^[A-Z][A-Z0-9_]{0,63}$/u.test(reason)) {
    malformed(`${what}: the reason is not 1 to 64 of the letters A to Z, digits and _ behind a letter.`);
  }
  const message = reader.text16('message');
  fixedClassAndCode(reader, what, 'Transient', 'SESSION_ENDED');
  reader.end();
  return { reason, message, errorClass: 'Transient', code: 'SESSION_ENDED' };
}

/** A value a server plugin set on the answer to a statement; the protocol gives no name a meaning. */
export interface Annotation {
  /** The plugin's namespace, a dot and a name of the plugin's own. */
  readonly name: string;
  /** Text, an `INT64` or a flag. */
  readonly value: string | bigint | boolean;
}

/**
 * A `StatementAnnotations` frame: the values server plugins set on a statement's answer, right before the answer's terminal frame,
 * at most once for a statement. A server sends it only to a session that asked for it.
 */
export interface StatementAnnotationsFrame {
  readonly requestId: number;
  readonly annotations: readonly Annotation[];
}

const MAX_ANNOTATIONS = 16;
const MAX_ANNOTATIONS_BODY = 4_096;
const MAX_ANNOTATION_TEXT_BYTES = 256;
const ANNOTATION_NAME = /^[a-z_][a-z0-9_]{0,62}\.[a-z_][a-z0-9_]{0,62}$/u;

function annotationValue(reader: ByteReader, what: string): string | bigint | boolean {
  const tag = reader.u8('valueTag');
  switch (tag) {
    case Tag.String: {
      const length = reader.i32('value length');
      if (length < 0 || length > MAX_ANNOTATION_TEXT_BYTES) {
        malformed(`${what}: a value's text of ${length} bytes is not 0 to ${MAX_ANNOTATION_TEXT_BYTES} bytes long.`);
      }
      return reader.utf8(length, 'value');
    }
    case Tag.Int64:
      return reader.i64('value');
    case Tag.Bool:
      return reader.marker('value');
    default:
      return malformed(`${what}: a value has the tag ${tag}, which is no text, INT64 or flag.`);
  }
}

export function parseStatementAnnotations(payload: Uint8Array): StatementAnnotationsFrame {
  const what = 'StatementAnnotations';
  if (payload.length > MAX_ANNOTATIONS_BODY) {
    malformed(`${what}: the body of ${payload.length} bytes is longer than ${MAX_ANNOTATIONS_BODY}.`);
  }
  const reader = new ByteReader(payload, what);
  const requestId = reader.u32('requestId');
  const count = reader.u8('count');
  if (count < 1 || count > MAX_ANNOTATIONS) {
    malformed(`${what}: ${count} values are not 1 to ${MAX_ANNOTATIONS}.`);
  }
  const annotations: Annotation[] = [];
  for (let i = 0; i < count; i++) {
    const name = reader.text8('name');
    if (!ANNOTATION_NAME.test(name)) {
      malformed(`${what}: a value's name is not a namespace, a dot and a name.`);
    }
    if (annotations.some((annotation) => annotation.name === name)) {
      malformed(`${what}: the value '${name}' is named twice.`);
    }
    annotations.push({ name, value: annotationValue(reader, what) });
  }
  reader.end();
  return { requestId, annotations };
}

/**
 * A `SubscriptionEnded` push, the last frame of a change subscription the server ended on its own because the relation it needs
 * was dropped: always `User / COLLECTION_NOT_FOUND`.
 */
export interface SubscriptionEndedFrame {
  readonly subscriptionId: string;
  readonly message: string;
  readonly errorClass: 'User';
  readonly code: 'COLLECTION_NOT_FOUND';
}

export function parseSubscriptionEnded(payload: Uint8Array): SubscriptionEndedFrame {
  const what = 'SubscriptionEnded';
  const reader = new ByteReader(payload, what);
  const subscription = subscriptionId(reader, what);
  const message = reader.text16('message');
  fixedClassAndCode(reader, what, 'User', 'COLLECTION_NOT_FOUND');
  reader.end();
  return { subscriptionId: subscription, message, errorClass: 'User', code: 'COLLECTION_NOT_FOUND' };
}
