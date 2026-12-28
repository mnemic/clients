// SPDX-License-Identifier: Apache-2.0
// The kit's sessions.json (conformance.md#sessionsjson): its scenarios, the outcomes a client reports in the kit's form, and a
// replay of a scenario against the protocol core, one ScenarioHarness per connection.
import { expect } from 'vitest';
import { ERROR_CLASSES, MnemicError } from '../../src/errors.ts';
import { ExecuteFlag, Opcode } from '../../src/protocol/constants.ts';
import type { ConnectRequest, ProtocolEvent } from '../../src/protocol/connection.ts';
import type { ResultField } from '../../src/protocol/schema.ts';
import { foldCase } from '../../src/protocol/fold.ts';
import { subscriptionKindByte } from '../../src/protocol/server-frames.ts';
import type { DateOnly } from '../../src/values/date-only.ts';
import type { DateTime } from '../../src/values/date-time.ts';
import type { Decimal } from '../../src/values/decimal.ts';
import type { TimeOnly } from '../../src/values/time-only.ts';
import { PinnedReference, type MqlObject, type MqlValue } from '../../src/values/value.ts';
import { annotationFields, keyFields, reportFields } from './frames.ts';
import { ScenarioHarness } from './harness.ts';
import { fromHex, parameterFromCanonical, readKit, toHex } from './kit.ts';

/** A frame of a step, in the frame shape of frames.json, or bytes that are not one whole frame. */
export interface StepFrame {
  readonly opcode?: number;
  readonly payload?: string;
  readonly frame?: string;
  readonly fields?: Record<string, unknown>;
  readonly bytes?: string;
}

export interface Step {
  readonly connection?: number;
  readonly send?: StepFrame;
  readonly raw?: boolean;
  readonly receive?: StepFrame;
  readonly expect?: Record<string, unknown>;
  readonly close?: 'client' | 'server';
}

export interface Scenario {
  readonly name: string;
  readonly about: string;
  readonly section: string;
  readonly kind: 'server' | 'client';
  readonly requires?: readonly string[];
  readonly gate?: string;
  readonly varies?: readonly string[];
  readonly steps: readonly Step[];
}

export interface SessionsSetup {
  readonly users: readonly { readonly user: string; readonly password: string; readonly administrator: boolean }[];
  readonly server: readonly string[];
  readonly database: string;
  readonly statements: readonly string[];
  readonly clock: string;
}

export const sessions = readKit('sessions.json') as { setup: SessionsSetup; scenarios: Scenario[] };

/** Whether a scenario has a step no conforming client writes, which only a run against a live server sends as written. */
export function hasRawStep(scenario: Scenario): boolean {
  return scenario.steps.some((step) => step.raw === true);
}

/** The bytes of a step's frame: the whole frame, or the bytes that are not one. */
export function stepBytes(frame: StepFrame): Uint8Array {
  return fromHex(frame.frame ?? frame.bytes ?? '');
}

/**
 * A decoded value in the kit's canonical form (conformance.md#canonical-values). The scenarios' rows hold no floating-point
 * value, whose text form this does not write.
 */
export function canonicalOf(value: MqlValue | undefined, field: ResultField, pinned = field.pinned): unknown {
  if (value === null || value === undefined) {
    return null;
  }
  if (pinned && field.type !== 'ARRAY' && value instanceof PinnedReference) {
    return { Id: canonicalOf(value.id, field, false), Revision: value.revision.toString() };
  }
  switch (field.type) {
    case 'INT8':
    case 'INT16':
    case 'INT32':
    case 'BOOL':
    case 'STRING':
    case 'GUID':
      return value;
    case 'INT64':
      return (value as bigint).toString();
    case 'DECIMAL':
    case 'DATETIME':
    case 'DATEONLY':
    case 'TIMEONLY':
      // Each of these types writes its canonical text as its own toString.
      return (value as Decimal | DateTime | DateOnly | TimeOnly).toString();
    case 'BYTES':
      return toHex(value as Uint8Array);
    case 'OBJECT': {
      const object = value as MqlObject;
      const discriminator = field.polymorphic ? object[field.discriminator ?? ''] : undefined;
      const subtype = field.subtypes?.find((s) => typeof discriminator === 'string' && foldCase(s.value) === foldCase(discriminator));
      const fields = [...(field.fields ?? []), ...(subtype?.fields ?? [])];
      return Object.fromEntries(
        Object.entries(object).map(([name, inner]) => {
          const innerField = fields.find((f) => f.name === name);
          if (innerField === undefined) {
            throw new Error(`The row holds '${name}', which its schema does not name.`);
          }
          return [name, canonicalOf(inner, innerField)];
        }),
      );
    }
    case 'ARRAY': {
      const element = field.element;
      if (element === undefined) {
        throw new Error(`The ARRAY '${field.name}' has no element field.`);
      }
      return (value as MqlValue[]).map((item) => canonicalOf(item, element, field.pinned));
    }
    default:
      throw new Error(`The scenarios' rows hold no ${field.type} value, so its canonical text is not written here.`);
  }
}

/** The outcomes one connection's events reach, in the kit's form, collecting each answer's rows until its end. */
export class OutcomeRecorder {
  /** The values of a StatementAnnotations, until the answer it came before. */
  readonly #annotations = new Map<number, unknown>();
  /** Whether the core sent a Connect on its own in place of a refused one, since the last `takeRepeated()`. */
  #repeated = false;
  readonly #rows = new Map<number, { readonly fields: readonly ResultField[]; readonly rows: unknown[] }>();

  takeRepeated(): boolean {
    const repeated = this.#repeated;
    this.#repeated = false;
    return repeated;
  }

  outcomes(events: readonly ProtocolEvent[]): Record<string, unknown>[] {
    const out: Record<string, unknown>[] = [];
    for (const event of events) {
      const outcome = this.#outcome(event);
      if (outcome !== null) {
        const answer = outcome['answer'] as number | undefined;
        const annotations = answer === undefined ? undefined : this.#annotations.get(answer);
        if (answer !== undefined && annotations !== undefined && 'sessionState' in outcome) {
          this.#annotations.delete(answer);
          outcome['annotations'] = annotations;
        }
        out.push(outcome);
      }
    }
    return out;
  }

  #outcome(event: ProtocolEvent): Record<string, unknown> | null {
    switch (event.type) {
      case 'connected':
        return {
          answer: event.requestId,
          result: 'connected',
          schemaLevel: event.frame.schemaLevel,
          serverVersion: event.frame.serverVersion,
          ...(event.frame.serverGroup === null ? {} : { serverGroup: reportFields(event.frame.serverGroup) }),
        };
      case 'reset':
        return { answer: event.requestId, result: 'reset', schemaLevel: event.frame.schemaLevel };
      case 'connectRepeated':
        this.#repeated = true;
        return null;
      case 'statementAnnotations':
        this.#annotations.set(
          event.requestId,
          Object.fromEntries(annotationFields(event.frame.annotations).map(({ name, type, value }) => [name, { type, value }])),
        );
        return null;
      case 'resultSchema':
        this.#rows.set(event.requestId, { fields: event.schema.fields, rows: [] });
        return null;
      case 'row': {
        const answer = this.#rows.get(event.requestId);
        if (answer !== undefined) {
          answer.rows.push(
            Object.fromEntries(answer.fields.filter((f) => f.name in event.row).map((f) => [f.name, canonicalOf(event.row[f.name], f)])),
          );
        }
        return null;
      }
      case 'resultEnd': {
        const answer = this.#rows.get(event.requestId);
        this.#rows.delete(event.requestId);
        if (event.cancelled) {
          return { answer: event.requestId, result: 'cancelled', sessionState: event.frame.sessionState };
        }
        return {
          answer: event.requestId,
          result: 'rows',
          sessionState: event.frame.sessionState,
          ...(event.frame.totalCount === -1n ? {} : { totalCount: event.frame.totalCount.toString() }),
          rows: answer?.rows ?? [],
        };
      }
      case 'mqlOk': {
        const ok = event.frame;
        return {
          answer: event.requestId,
          result: 'ok',
          sessionState: ok.sessionState,
          resultKind: ok.resultKind === 'affected' ? 1 : 2,
          affectedCount: ok.affectedCount.toString(),
          ...(ok.txId === null ? {} : { txId: ok.txId }),
          ...(ok.subscriptionId === null || ok.subscriptionKind === null
            ? {}
            : { subscriptionId: ok.subscriptionId, subscriptionKind: subscriptionKindByte(ok.subscriptionKind) }),
        };
      }
      case 'error':
        if (event.cancelled) {
          return { answer: event.requestId, result: 'cancelled', sessionState: event.frame.sessionState };
        }
        return {
          answer: event.requestId,
          result: 'error',
          sessionState: event.frame.sessionState,
          errorClass: ERROR_CLASSES.indexOf(event.frame.errorClass),
          code: event.frame.code,
        };
      case 'requestFailed':
        this.#rows.delete(event.requestId);
        if (event.error instanceof MnemicError) {
          return {
            answer: event.requestId,
            result: 'error',
            errorClass: ERROR_CLASSES.indexOf(event.error.errorClass),
            code: event.error.code,
          };
        }
        return { answer: event.requestId, result: event.outcome === 'unknown' ? 'unknown' : 'not-sent' };
      case 'pong':
        return { pong: toHex(event.echo) };
      case 'changeNotification': {
        const change = event.frame;
        return {
          pushed: 'ChangeNotification',
          subscriptionId: change.subscriptionId,
          collection: change.collection,
          key: keyFields(change.key),
          changeType: change.changeType,
          timestamp: change.timestamp.toString(),
          sourceCollection: change.sourceCollection,
          sourceKey: keyFields(change.sourceKey),
        };
      }
      case 'pluginNotification': {
        const plugin = event.frame;
        return {
          pushed: 'PluginNotification',
          subscriptionId: plugin.subscriptionId,
          pluginId: plugin.pluginId,
          channel: plugin.channel,
          payload: toHex(plugin.payload),
        };
      }
      case 'subscriptionEnded':
        return {
          pushed: 'SubscriptionEnded',
          subscriptionId: event.frame.subscriptionId,
          errorClass: ERROR_CLASSES.indexOf(event.frame.errorClass),
          code: event.frame.code,
        };
      case 'serverGroup':
        return { pushed: 'ServerGroup', ...reportFields(event.report) };
      case 'schemaChanged':
        return { pushed: 'SchemaChanged', schemaLevel: event.schemaLevel };
      case 'sessionTerminated':
        return { terminated: true, errorClass: ERROR_CLASSES.indexOf(event.frame.errorClass), code: event.frame.code };
      case 'sessionEnded':
        return {
          terminated: true,
          errorClass: ERROR_CLASSES.indexOf(event.frame.errorClass),
          code: event.frame.code,
          reason: event.frame.reason,
        };
      case 'fault':
        return { fault: event.error.category };
      case 'end':
        return { closed: true };
      case 'closes':
        return { closes: true };
    }
  }
}

/** A JSON text of a value with its object keys sorted, so two outcomes compare as text whatever order their fields came in. */
export function sortedJson(value: unknown): string {
  return JSON.stringify(value, (_, inner: unknown) =>
    inner !== null && typeof inner === 'object' && !Array.isArray(inner)
      ? Object.fromEntries(Object.entries(inner as Record<string, unknown>).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)))
      : inner,
  );
}

/** What an offline replay found: the send steps the client's API never issues, which it therefore did not compare. */
export interface ReplayReport {
  readonly notIssued: readonly { readonly step: number; readonly why: string }[];
}

/** What a Connect's fields ask for and give, its session parameters in another order, since the frame orders them by name. */
export function connectFieldsOf(f: Readonly<Record<string, unknown>>): ConnectRequest {
  const parameters = (f['parameters'] ?? []) as readonly { readonly name: string; readonly value: string; readonly flags: number }[];
  return {
    dbName: f['dbName'] as string,
    user: f['user'] as string,
    password: f['password'] as string,
    features: (f['features'] ?? 0) as number,
    parameters: parameters.map(({ name, value, flags }) => ({ name, value, optional: flags === 1 })).reverse(),
  };
}

/** Issues the command a send step's fields describe on a connection's core, and returns whether the core wrote a frame. */
function issue(harness: ScenarioHarness, frame: StepFrame, repeated: boolean): boolean {
  if (repeated) {
    // The Connect the core sent on its own in place of a refused one is the next send step.
    return true;
  }
  const f = frame.fields ?? {};
  const core = harness.connection;
  switch (frame.opcode) {
    case Opcode.Connect:
    case Opcode.ConnectWithSessionParameters:
      core.connect(connectFieldsOf(f));
      return true;
    case Opcode.ResetSession:
      core.reset();
      return true;
    case Opcode.ExecuteMql: {
      const parameters = (f['parameters'] as { name: string; type: string; value: unknown }[]).map(
        (p) => [p.name, parameterFromCanonical(p.type, p.value)] as const,
      );
      const page = f['pageOffset'] === undefined ? undefined : { offset: f['pageOffset'] as number, limit: f['pageLimit'] as number };
      core.execute({
        mql: f['mql'] as string,
        parameters,
        includeTotalCount: f['includeTotalCount'] as boolean,
        readSources: f['readSources'] as boolean,
        reportCommitOutcome: ((f['flags'] as number) & ExecuteFlag.CommitOutcome) !== 0,
        ...(typeof f['txId'] === 'string' ? { txId: f['txId'] } : {}),
        ...(f['maxStalenessMs'] === undefined
          ? {}
          : { read: { maxStalenessMs: f['maxStalenessMs'] as number, minPosition: BigInt(f['minPosition'] as string) } }),
        ...(page === undefined ? {} : { page }),
      });
      return true;
    }
    case Opcode.CancelRequest:
      core.cancel(f['targetRequestId'] as number);
      return harness.written().length > 0;
    case Opcode.Ping:
      core.ping(fromHex(f['payload'] as string));
      return true;
    default:
      throw new Error(`No command issues a frame of opcode ${String(frame.opcode)}.`);
  }
}

/**
 * Replays a scenario without a raw step against the protocol core: each send step issued as the command its fields describe and
 * its written frame compared byte for byte, each receive step handed to the core, each close ended, and after each step the
 * outcomes the core reports compared with the expect steps that follow it, in any order.
 */
export function replayOffline(scenario: Scenario): ReplayReport {
  const harnesses = new Map<number, { harness: ScenarioHarness; recorder: OutcomeRecorder; ended: boolean }>();
  const connection = (number: number): { harness: ScenarioHarness; recorder: OutcomeRecorder; ended: boolean } => {
    let entry = harnesses.get(number);
    if (entry === undefined) {
      entry = { harness: new ScenarioHarness(), recorder: new OutcomeRecorder(), ended: false };
      harnesses.set(number, entry);
    }
    return entry;
  };
  const notIssued: { step: number; why: string }[] = [];
  let reached: string[] = [];
  let expected: string[] = [];
  let after = 'the start';
  const compare = (): void => {
    expect([...reached].sort(), `${scenario.name}: the outcomes after ${after}`).toEqual([...expected].sort());
    reached = [];
    expected = [];
  };
  for (const [index, step] of scenario.steps.entries()) {
    const number = step.connection ?? 1;
    if (step.expect !== undefined) {
      expected.push(sortedJson({ connection: number, ...step.expect }));
      continue;
    }
    compare();
    after = `step ${index}`;
    const entry = connection(number);
    const { harness } = entry;
    if (step.send !== undefined) {
      const repeated = entry.recorder.takeRepeated();
      if (!repeated) {
        harness.clear();
      }
      if (issue(harness, step.send, repeated)) {
        expect(toHex(harness.written()), `${scenario.name}: the frame step ${index} writes`).toBe(toHex(stepBytes(step.send)));
      } else {
        notIssued.push({ step: index, why: 'a CancelRequest for no request awaiting its answer, which the client never writes' });
      }
    } else if (step.receive !== undefined) {
      harness.clear().feed(stepBytes(step.receive));
    } else if (step.close === 'server') {
      harness.clear().end();
    } else if (step.close === 'client') {
      harness.clear();
      harness.connection.abandon();
      entry.ended = true;
    }
    // Once the client ends its side of a connection, the scenario lists no more outcomes on it.
    const events = entry.ended && step.close !== 'client' ? [] : harness.events();
    const outcomes = step.close === 'client' ? [] : entry.recorder.outcomes(events);
    reached.push(...outcomes.map((outcome) => sortedJson({ connection: number, ...outcome })));
  }
  compare();
  return { notIssued };
}
