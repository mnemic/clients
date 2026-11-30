// SPDX-License-Identifier: Apache-2.0
// results.json online: its setup on a fresh database, then every case, comparing the schema, the rows and the end with the kit,
// every column except those the server's clock writes.
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import type { Connection, Row } from '../../src/index.ts';
import { foldCase } from '../../src/protocol/fold.ts';
import { expectObject, parameterFromCanonical, projectField, projectReadSources, readKit } from '../support/kit.ts';
import type { ResultCase } from '../kit/results.test.ts';
import { dropDatabases, openDatabase, uniqueName } from './support.ts';

const kit = readKit('results.json') as { setup: string[]; cases: ResultCase[] };

/** Columns a server's clock writes, which an online run does not compare. */
function withoutClockColumns(row: Record<string, unknown>): Record<string, unknown> {
  const meta = row['Meta'];
  if (meta === null || typeof meta !== 'object') {
    return row;
  }
  const rest = { ...(meta as Record<string, unknown>) };
  delete rest['CreatedAt'];
  return { ...row, Meta: rest };
}

/** The value a JSON Pointer names inside a value, and a copy of the value with it replaced. */
function segments(pointer: string): string[] {
  return pointer
    .split('/')
    .slice(1)
    .map((segment) => segment.replaceAll('~1', '/').replaceAll('~0', '~'));
}

function at(root: unknown, pointer: string): unknown {
  return segments(pointer).reduce<unknown>((node, key) => (node as Record<string, unknown> | undefined)?.[key], root);
}

function replaced(root: unknown, pointer: string, value: unknown): unknown {
  const copy: unknown = structuredClone(root);
  const keys = segments(pointer);
  const parent = keys.slice(0, -1).reduce<unknown>((node, key) => (node as Record<string, unknown>)[key], copy) as Record<string, unknown>;
  parent[keys.at(-1)!] = value;
  return copy;
}

/**
 * The case's expected values with each place `varies` lists bound to what the server sent there, the same kit value always to
 * the same live value (conformance.md, results against a live server).
 */
function bindVaries(kase: ResultCase, live: { schema: unknown }): ResultCase['expected'] {
  let expected: unknown = kase.expected;
  const bound = new Map<string, unknown>();
  for (const pointer of kase.varies) {
    const relative = pointer.replace(/^\/expected/u, '');
    const kitValue = at(kase.expected, relative);
    const liveValue = at(live, relative);
    const key = JSON.stringify(kitValue);
    if (bound.has(key)) {
      expect(liveValue, `${pointer}, bound before`).toEqual(bound.get(key));
    } else {
      bound.set(key, liveValue);
    }
    expected = replaced(expected, relative, liveValue);
  }
  return expected as ResultCase['expected'];
}

describe('results.json against a live server', () => {
  const database = uniqueName('kit_results');
  let db: Connection;

  beforeAll(async () => {
    db = await openDatabase(database);
    for (const statement of kit.setup) {
      await db.execute(statement);
    }
  });

  afterAll(async () => {
    await db.close();
    await dropDatabases(database);
  });

  it.each(kit.cases)('$name', async (kase) => {
    const parameters = Object.fromEntries(kase.parameters.map((p) => [p.name, parameterFromCanonical(p.type, p.value)]));
    const { pageOffset, pageLimit, includeTotalCount, readSources } = kase.options;
    const result = db.query(kase.mql, parameters, {
      includeTotalCount,
      readSources,
      ...(pageOffset === undefined || pageLimit === undefined ? {} : { page: { offset: pageOffset, limit: pageLimit } }),
    });
    const rows: Row[] = await result.all();
    const schema = await result.schema();
    const summary = await result.summary();

    expect(schema).not.toBeNull();
    const fields = schema!.fields.map(projectField);
    const liveSources = schema!.readSources === null ? undefined : projectReadSources(schema!.readSources);
    const expected = bindVaries(kase, { schema: { fields, readSources: liveSources } });
    expect(fields).toEqual(expected.schema.fields);
    expect(liveSources).toEqual(expected.schema.readSources);
    expect(summary.statementOutcome).toBe(kase.end.statementOutcome);
    expect(summary.totalCount === null ? '-1' : summary.totalCount.toString()).toBe(kase.end.totalCount);

    expect(rows).toHaveLength(kase.expected.rows.length);
    rows.forEach((row, i) => {
      const expected = withoutClockColumns(kase.expected.rows[i]!);
      const fields = schema!.fields.map((f) =>
        f.name === 'Meta' ? { ...f, fields: (f.fields ?? []).filter((n) => n.name !== 'CreatedAt') } : f,
      );
      const columns = withoutClockColumns(Object.fromEntries(Object.keys(kase.expected.rows[i]!).map((name) => [name, row[name]])));
      expectObject(columns, expected, fields, `row ${i}`);
      const extension = kase.expected.extensions?.[i];
      if (extension !== undefined && extension !== null && schema!.polymorphism !== null) {
        const discriminator = row[schema!.polymorphism.discriminator];
        const subtype = schema!.polymorphism.subtypes.find(
          (s) => typeof discriminator === 'string' && foldCase(s.value) === foldCase(discriminator),
        );
        expectObject(
          Object.fromEntries(Object.keys(extension).map((name) => [name, row[name]])),
          extension,
          subtype?.fields ?? [],
          `row ${i} extension`,
        );
      }
    });
  });
});
