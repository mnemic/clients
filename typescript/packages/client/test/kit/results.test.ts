// SPDX-License-Identifier: Apache-2.0
// Every case of results.json decoded offline: its result schema payload decodes to the expected schema, its row documents to
// the expected rows, and a polymorphic case's envelopes to the expected extensions.
import { describe, expect, it } from 'vitest';
import { MnemicProtocolError } from '../../src/index.ts';
import { foldCase } from '../../src/protocol/fold.ts';
import { compileRowPlan, decodeRow } from '../../src/protocol/rows.ts';
import { decodeResultSchema } from '../../src/protocol/schema.ts';
import { expectObject, fromHex, projectField, projectReadSources, readKit } from '../support/kit.ts';

export interface ResultCase {
  readonly name: string;
  readonly mql: string;
  readonly parameters: readonly { name: string; type: string; value: unknown }[];
  readonly options: { includeTotalCount: boolean; readSources: boolean; pageOffset?: number; pageLimit?: number };
  readonly schema: string;
  readonly rows: readonly string[];
  readonly end: { statementOutcome: boolean; totalCount: string };
  /** JSON Pointers, from the case, of the values in `expected` a server chooses by its database's history. */
  readonly varies: readonly string[];
  readonly expected: {
    readonly schema: {
      version: number;
      fields: unknown[];
      discriminator?: string;
      subtypes?: { value: string; fields: unknown[] }[];
      readSources?: unknown;
    };
    readonly rows: readonly Record<string, unknown>[];
    readonly extensions?: readonly (Record<string, unknown> | null)[];
  };
}

/** A result schema and rows the decoders must refuse: the schema itself when there are no rows, otherwise its one row. */
interface MalformedResult {
  readonly name: string;
  readonly schema: string;
  readonly rows?: readonly string[];
}

const kit = readKit('results.json') as { setup: string[]; cases: ResultCase[]; malformed: MalformedResult[] };

describe('results.json', () => {
  it('holds cases', () => {
    expect(kit.cases.length).toBeGreaterThan(0);
  });

  describe.each(kit.cases)('$name', (kase) => {
    const schema = decodeResultSchema(fromHex(kase.schema));

    it('decodes the schema', () => {
      expect(schema.version).toBe(kase.expected.schema.version);
      expect(schema.fields.map(projectField)).toEqual(kase.expected.schema.fields);
      if (kase.expected.schema.readSources === undefined) {
        expect(schema.readSources).toBeNull();
      } else {
        expect(schema.readSources === null ? null : projectReadSources(schema.readSources)).toEqual(kase.expected.schema.readSources);
      }
      if (kase.expected.schema.discriminator === undefined) {
        expect(schema.polymorphism).toBeNull();
      } else {
        expect(schema.polymorphism?.discriminator).toBe(kase.expected.schema.discriminator);
        expect(schema.polymorphism?.subtypes.map((s) => ({ value: s.value, fields: s.fields.map(projectField) }))).toEqual(
          kase.expected.schema.subtypes,
        );
      }
    });

    it('decodes the rows', () => {
      const plan = compileRowPlan(schema);
      expect(kase.rows).toHaveLength(kase.expected.rows.length);
      kase.rows.forEach((hex, i) => {
        const row = decodeRow(plan, fromHex(hex));
        const expected = kase.expected.rows[i]!;
        const columns = Object.fromEntries(Object.keys(expected).map((name) => [name, row[name]]));
        expectObject(columns, expected, schema.fields, `row ${i}`);
        const mapping = schema.polymorphism;
        if (mapping === null) {
          expect(Object.keys(row)).toEqual(Object.keys(expected));
          return;
        }
        const extension = kase.expected.extensions?.[i] ?? null;
        const discriminator = row[mapping.discriminator];
        const subtype = mapping.subtypes.find((s) => typeof discriminator === 'string' && foldCase(s.value) === foldCase(discriminator));
        const extra = Object.keys(row).filter((name) => !(name in expected));
        if (extension === null) {
          expect(extra).toEqual([]);
          return;
        }
        expect(extra).toEqual(Object.keys(extension));
        expectObject(Object.fromEntries(extra.map((name) => [name, row[name]])), extension, subtype?.fields ?? [], `row ${i} extension`);
      });
    });
  });
});

describe('results.json malformed schemas and rows', () => {
  it('holds malformed entries', () => {
    expect(kit.malformed.length).toBeGreaterThan(0);
  });

  it.each(kit.malformed)('refuses $name', (entry) => {
    const rows = entry.rows ?? [];
    if (rows.length === 0) {
      expect(() => decodeResultSchema(fromHex(entry.schema))).toThrow(MnemicProtocolError);
      return;
    }
    const plan = compileRowPlan(decodeResultSchema(fromHex(entry.schema)));
    expect(rows).toHaveLength(1);
    expect(() => decodeRow(plan, fromHex(rows[0]!))).toThrow(MnemicProtocolError);
  });
});
