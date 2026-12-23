// SPDX-License-Identifier: Apache-2.0
// The conformance kit, read from the pinned manual at test time, and the canonical value forms it writes (conformance.md).
import { readFileSync } from 'node:fs';
import { expect } from 'vitest';
import {
  DateOnly,
  DateTime,
  Decimal,
  PinnedReference,
  TimeOnly,
  guid,
  int16,
  int32,
  int8,
  type MqlValue,
  type ParameterValue,
} from '../../src/index.ts';
import { Feature, FEATURES_READ } from '../../src/protocol/connect.ts';
import { foldCase } from '../../src/protocol/fold.ts';
import type { ReadSources, ResultField } from '../../src/protocol/schema.ts';

const CONFORMANCE = new URL('../../../../../spec/Protocol/Conformance/', import.meta.url);

/** A file of the pinned kit, parsed. */
export function readKit(file: string): unknown {
  return JSON.parse(readFileSync(new URL(file, CONFORMANCE), 'utf8'));
}

export function fromHex(hex: string): Uint8Array {
  const bytes = new Uint8Array(hex.length / 2);
  for (let i = 0; i < bytes.length; i++) {
    bytes[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return bytes;
}

export function toHex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

/** A float's canonical text read back as its value. */
export function floatFromText(text: string): number {
  switch (text) {
    case 'NaN':
      return Number.NaN;
    case 'Infinity':
      return Number.POSITIVE_INFINITY;
    case '-Infinity':
      return Number.NEGATIVE_INFINITY;
    default:
      return Number(text);
  }
}

/** Whether two floats are the same value: the same bits, except that any NaN matches any NaN. */
export function sameFloat(a: number, b: number): boolean {
  return (Number.isNaN(a) && Number.isNaN(b)) || Object.is(a, b);
}

/** The parameter value a kit vector's type and canonical value name. */
export function parameterFromCanonical(type: string, value: unknown): ParameterValue {
  switch (type) {
    case 'NULL':
      return null;
    case 'STRING':
      return value as string;
    case 'INT8':
      return int8(value as number);
    case 'INT16':
      return int16(value as number);
    case 'INT32':
      return int32(value as number);
    case 'INT64':
      return BigInt(value as string);
    case 'FLOAT64':
      return floatFromText(value as string);
    case 'BOOL':
      return value as boolean;
    case 'GUID':
      return guid(value as string);
    case 'DATETIME':
      return DateTime.parse(value as string);
    case 'BYTES':
      return fromHex(value as string);
    case 'DATEONLY':
      return DateOnly.parse(value as string);
    case 'TIMEONLY':
      return TimeOnly.parse(value as string);
    case 'DECIMAL':
      return Decimal.parse(value as string);
    case 'VECTOR':
      return new Float32Array((value as string[]).map((v) => Math.fround(floatFromText(v))));
    default:
      throw new Error(`The kit names the unknown type ${type}.`);
  }
}

/** The `answers` of an Error entry whose request asked for its commit's outcome. */
export const ANSWERS_OUTCOME = 'ExecuteMql with flag 0x08';

/**
 * Whether the client asks for every feature an entry or a scenario needs; a name it does not know is one it does not ask for
 * (conformance.md, the features a client asks for).
 */
export function askedFor(entry: { readonly requires?: readonly string[] }): boolean {
  const features: Readonly<Record<string, number>> = Feature;
  return (entry.requires ?? []).every((name) => ((features[name] ?? 0) & FEATURES_READ) !== 0);
}

/** Asserts that a decoded value equals the kit's canonical form of a value of `type`. */
export function expectCanonical(actual: unknown, expected: unknown, type: string, field?: ResultField, path = 'value'): void {
  if (expected === null) {
    expect(actual, path).toBeNull();
    return;
  }
  if (field?.pinned === true && type !== 'ARRAY') {
    expect(actual, path).toBeInstanceOf(PinnedReference);
    const pin = actual as PinnedReference;
    const { Id, Revision } = expected as { Id: unknown; Revision: string };
    expectCanonical(pin.id, Id, type, undefined, `${path}.Id`);
    expect(pin.revision.toString(), `${path}.Revision`).toBe(Revision);
    return;
  }
  switch (type) {
    case 'INT8':
    case 'INT16':
    case 'INT32':
    case 'BOOL':
    case 'STRING':
    case 'GUID':
      expect(actual, path).toBe(expected);
      return;
    case 'INT64':
      expect(typeof actual, path).toBe('bigint');
      expect(String(actual), path).toBe(expected);
      return;
    case 'FLOAT64':
    case 'FLOAT32': {
      const want = type === 'FLOAT32' ? Math.fround(floatFromText(expected as string)) : floatFromText(expected as string);
      expect(typeof actual, path).toBe('number');
      expect(sameFloat(actual as number, want), `${path}: ${String(actual)} is not ${JSON.stringify(expected)}`).toBe(true);
      return;
    }
    case 'DECIMAL':
      expect(actual, path).toBeInstanceOf(Decimal);
      expect(String(actual), path).toBe(expected);
      return;
    case 'DATETIME':
      expect(actual, path).toBeInstanceOf(DateTime);
      expect(String(actual), path).toBe(expected);
      return;
    case 'DATEONLY':
      expect(actual, path).toBeInstanceOf(DateOnly);
      expect(String(actual), path).toBe(expected);
      return;
    case 'TIMEONLY':
      expect(actual, path).toBeInstanceOf(TimeOnly);
      expect(String(actual), path).toBe(expected);
      return;
    case 'BYTES':
      expect(actual, path).toBeInstanceOf(Uint8Array);
      expect(toHex(actual as Uint8Array), path).toBe(expected);
      return;
    case 'VECTOR': {
      expect(actual, path).toBeInstanceOf(Float32Array);
      const components = expected as string[];
      const vector = actual as Float32Array;
      expect(vector.length, path).toBe(components.length);
      components.forEach((component, i) => {
        expect(sameFloat(vector[i]!, Math.fround(floatFromText(component))), `${path}[${i}]`).toBe(true);
      });
      return;
    }
    case 'OBJECT': {
      const fields = field?.fields ?? [];
      const object = expected as Record<string, unknown>;
      // A polymorphic object's value holds its base fields and the extension fields of the subtype its discriminator names.
      const discriminator = field?.polymorphic === true ? object[field.discriminator ?? ''] : undefined;
      const subtype = field?.subtypes?.find((s) => typeof discriminator === 'string' && foldCase(s.value) === foldCase(discriminator));
      expectObject(actual, object, [...fields, ...(subtype?.fields ?? [])], path);
      return;
    }
    case 'ARRAY': {
      expect(Array.isArray(actual), path).toBe(true);
      const element = field?.element;
      const items = expected as unknown[];
      const values = actual as MqlValue[];
      expect(values.length, path).toBe(items.length);
      const elementField = element === undefined ? undefined : { ...element, pinned: element.pinned || field?.pinned === true };
      items.forEach((item, i) => {
        expectCanonical(values[i], item, elementField?.type ?? 'NULL', elementField, `${path}[${i}]`);
      });
      return;
    }
    default:
      throw new Error(`No canonical form for ${type}.`);
  }
}

/** Asserts that a decoded object holds exactly the expected fields, in schema order. */
export function expectObject(actual: unknown, expected: Record<string, unknown>, fields: readonly ResultField[], path: string): void {
  expect(typeof actual, path).toBe('object');
  const object = actual as Record<string, unknown>;
  expect(Object.keys(object), path).toEqual(Object.keys(expected));
  for (const [name, value] of Object.entries(expected)) {
    const field = fields.find((f) => f.name === name);
    expect(field, `${path}.${name} is a field of the schema`).toBeDefined();
    expectCanonical(object[name], value, field!.type, field, `${path}.${name}`);
  }
}

/** The kit's `expected.schema.readSources` form of decoded read sources, its instants in canonical DATETIME text. */
export function projectReadSources(sources: ReadSources): Record<string, unknown> {
  const instant = (ticks: bigint): string => DateTime.fromTicks(ticks).toString();
  return {
    reads: sources.reads.map((read) => ({
      mode: read.mode,
      collectionId: read.collectionId,
      ...(read.at === undefined ? {} : { at: instant(read.at) }),
      ...(read.from === undefined ? {} : { from: instant(read.from) }),
      ...(read.to === undefined ? {} : { to: instant(read.to) }),
      validFrom: read.validFrom,
      validTo: read.validTo,
    })),
    entries: sources.entries.map((entry) => ({ path: entry.path, kind: entry.kind === 'row' ? 'Row' : 'Computed', reads: entry.reads })),
  };
}

/** The kit's `expected.schema` form of a decoded field: what applies to it, and nothing else. */
export function projectField(field: ResultField): Record<string, unknown> {
  const projected: Record<string, unknown> = { name: field.name, type: field.type, nullable: field.nullable };
  if (field.primaryKey) {
    projected['primaryKey'] = true;
  }
  if (field.dimensions !== undefined) {
    projected['dimensions'] = field.dimensions;
  }
  if (field.type === 'OBJECT') {
    projected['fields'] = (field.fields ?? []).map(projectField);
  }
  if (field.element !== undefined) {
    projected['element'] = projectField(field.element);
  }
  if (field.pinned) {
    projected['pinned'] = true;
  }
  if (field.reference !== undefined) {
    if (field.reference.pendingTarget === null) {
      projected['targetId'] = field.reference.targetCollectionId;
    } else {
      projected['targetName'] = field.reference.pendingTarget;
    }
  }
  if (field.enumId !== undefined) {
    projected['enumId'] = field.enumId;
  }
  if (field.typeId !== undefined) {
    projected['typeId'] = field.typeId;
  }
  if (field.computed !== undefined) {
    projected['computed'] = field.computed.storage;
  }
  if (field.polymorphic) {
    // A polymorphic ARRAY may repeat its element's discriminator, or its discriminator and subtypes.
    projected['discriminator'] = field.discriminator;
    projected['subtypes'] = (field.subtypes ?? []).map((s) => ({ value: s.value, fields: s.fields.map(projectField) }));
  }
  return projected;
}
