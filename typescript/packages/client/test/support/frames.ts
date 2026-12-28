// SPDX-License-Identifier: Apache-2.0
// Server frames parsed by the client's own parsers and laid out as the kit lays out a frame's `fields` (conformance.md):
// byte fields as numbers, counts and ticks as decimal strings, bytes as lowercase hex, document keys as their type and value.
import { ERROR_CLASSES } from '../../src/errors.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import {
  correlatedRequestId,
  parseChangeNotification,
  parseConnectOk,
  parseError,
  parseMqlOk,
  parsePluginNotification,
  parsePong,
  parseResetOk,
  parseResultEnd,
  parseSchemaChanged,
  parseSessionEnded,
  parseSessionTerminated,
  parseStatementAnnotations,
  parseSubscriptionEnded,
  subscriptionKindByte,
  type Annotation,
  type ConnectOkFrame,
  type DocumentKey,
} from '../../src/protocol/server-frames.ts';
import { parseServerGroup, ReportFlag, type GroupMember, type ServerReport } from '../../src/protocol/server-group.ts';
import { ANSWERS_OUTCOME, toHex } from './kit.ts';

/** A StatementAnnotations' values in the kit's form: each its name, its type and its value, an INT64 as decimal digits. */
export function annotationFields(annotations: readonly Annotation[]): { name: string; type: string; value: string | boolean }[] {
  return annotations.map(({ name, value }) => ({
    name,
    type: typeof value === 'string' ? 'STRING' : typeof value === 'bigint' ? 'INT64' : 'BOOL',
    value: typeof value === 'bigint' ? value.toString() : value,
  }));
}

/** A document key in the kit's form: its type and its value, an INT64 as decimal digits and BYTES as hex. */
export function keyFields(key: DocumentKey | null): unknown {
  if (key === null) {
    return null;
  }
  const value = key.value instanceof Uint8Array ? toHex(key.value) : typeof key.value === 'bigint' ? key.value.toString() : key.value;
  return { type: key.type, value };
}

/**
 * A server frame's fields, parsed by the client's parsers. An Ok is a Reset-Ok when its body is exactly a request identifier and a
 * schema level, eight bytes, and a Connect-Ok otherwise; a ResultSchema and a Row keep their bodies after the request identifier.
 * `answers` says what an entry's Error answers, which decides its layout.
 */
export function serverFrameFields(opcode: number, payload: Uint8Array, answers?: string): Record<string, unknown> {
  switch (opcode) {
    case Opcode.Ok:
      return payload.length === 8 ? { ...parseResetOk(payload) } : connectOkFields(parseConnectOk(payload));
    case Opcode.ServerGroup:
      return reportFields(parseServerGroup(payload));
    case Opcode.MqlOk: {
      const ok = parseMqlOk(payload);
      return {
        requestId: ok.requestId,
        sessionState: ok.sessionState,
        resultKind: ok.resultKind === 'affected' ? 1 : 2,
        affectedCount: ok.affectedCount.toString(),
        message: ok.message,
        txId: ok.txId,
        subscriptionId: ok.subscriptionId,
        subscriptionKind: ok.subscriptionKind === null ? null : subscriptionKindByte(ok.subscriptionKind),
      };
    }
    case Opcode.ResultSchema:
      return { requestId: correlatedRequestId(payload, 'ResultSchema'), schema: toHex(payload.subarray(4)) };
    case Opcode.Row:
      return { requestId: correlatedRequestId(payload, 'Row'), row: toHex(payload.subarray(4)) };
    case Opcode.ResultEnd: {
      const end = parseResultEnd(payload);
      return {
        requestId: end.requestId,
        sessionState: end.sessionState,
        statementOutcome: end.statementOutcome,
        totalCount: end.totalCount.toString(),
      };
    }
    case Opcode.Error: {
      const error = parseError(payload, answers === ANSWERS_OUTCOME);
      return {
        requestId: error.requestId,
        sessionState: error.sessionState,
        message: error.message,
        errorClass: ERROR_CLASSES.indexOf(error.errorClass),
        code: error.code,
        ...(error.outcomeUnknown === null ? {} : { outcome: error.outcomeUnknown ? 1 : 0, txId: error.txId }),
      };
    }
    case Opcode.StatementAnnotations: {
      const { requestId, annotations } = parseStatementAnnotations(payload);
      return { requestId, annotations: annotationFields(annotations) };
    }
    case Opcode.SessionEnded: {
      const ended = parseSessionEnded(payload);
      return { reason: ended.reason, message: ended.message, errorClass: ERROR_CLASSES.indexOf(ended.errorClass), code: ended.code };
    }
    case Opcode.Pong:
      return { echo: toHex(parsePong(payload).echo) };
    case Opcode.ChangeNotification: {
      const change = parseChangeNotification(payload);
      return {
        subscriptionId: change.subscriptionId,
        collection: change.collection,
        key: keyFields(change.key),
        changeType: change.changeType,
        timestamp: change.timestamp.toString(),
        sourceCollection: change.sourceCollection,
        sourceKey: keyFields(change.sourceKey),
      };
    }
    case Opcode.SchemaChanged:
      return { ...parseSchemaChanged(payload) };
    case Opcode.PluginNotification: {
      const plugin = parsePluginNotification(payload);
      return { subscriptionId: plugin.subscriptionId, pluginId: plugin.pluginId, channel: plugin.channel, payload: toHex(plugin.payload) };
    }
    case Opcode.SubscriptionEnded: {
      const ended = parseSubscriptionEnded(payload);
      return {
        subscriptionId: ended.subscriptionId,
        message: ended.message,
        errorClass: ERROR_CLASSES.indexOf(ended.errorClass),
        code: ended.code,
      };
    }
    case Opcode.SessionTerminated: {
      const terminated = parseSessionTerminated(payload);
      return { message: terminated.message, errorClass: ERROR_CLASSES.indexOf(terminated.errorClass), code: terminated.code };
    }
    default:
      throw new Error(`No parser for the server opcode ${opcode}.`);
  }
}

/** A Connect-Ok's fields as the kit lays them out, `serverGroup` among them only when the frame carried a report. */
function connectOkFields({ serverGroup, ...frame }: ConnectOkFrame): Record<string, unknown> {
  return serverGroup === null ? { ...frame } : { ...frame, serverGroup: reportFields(serverGroup) };
}

/** A report's fields as the kit lays them out: the bytes of its flags and indexes, and its numbers in decimal digits. */
export function reportFields(report: ServerReport): Record<string, unknown> {
  const flags =
    (report.takesWrites ? ReportFlag.TakesWrites : 0) |
    (report.servesCurrentReads ? ReportFlag.CurrentReads : 0) |
    (report.servesStaleReads ? ReportFlag.StaleReads : 0) |
    (report.answersOutcomes ? ReportFlag.Outcomes : 0);
  const index = (member: GroupMember | null): number => (member === null ? 255 : report.servers.indexOf(member));
  return {
    groupId: report.groupId,
    instance: report.instance,
    number: report.number.toString(),
    epoch: report.epoch.toString(),
    revision: report.revision,
    flags,
    stalenessMs: report.stalenessMs ?? 4_294_967_295,
    reason: report.reason,
    self: index(report.self),
    writable: index(report.writable),
    servers: report.servers.map(({ fingerprint, ...member }) => ({ ...member, fingerprint: fingerprint?.toLowerCase() ?? null })),
  };
}
