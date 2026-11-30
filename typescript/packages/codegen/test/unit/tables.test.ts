// SPDX-License-Identifier: Apache-2.0
// The tables the generator makes identifiers by are the TypeScript compiler's and the repository's shared Unicode 16.0 table, as
// scripts/generate-tables.ts copied them: run it again when this fails.
import { readFileSync } from 'node:fs';
import ts from 'typescript';
import { describe, expect, it } from 'vitest';
import { IDENTIFIER_PART, IDENTIFIER_START, NAME_CASE_16_0 } from '../../src/tables.ts';

/** Every code point of "first-last" runs in hex. */
function codePoints(rows: readonly string[]): Set<number> {
  const points = new Set<number>();
  for (const run of rows.flatMap((row) => row.split(' '))) {
    const [first = '', last = ''] = run.split('-');
    for (let code = Number.parseInt(first, 16); code <= Number.parseInt(last, 16); code++) {
      points.add(code);
    }
  }
  return points;
}

/** The code points of all Unicode for which `test` holds. */
function holding(test: (code: number) => boolean): Set<number> {
  const points = new Set<number>();
  for (let code = 0; code < 0x110000; code++) {
    if (test(code)) {
      points.add(code);
    }
  }
  return points;
}

describe('the embedded tables', () => {
  it('read in an identifier exactly what the TypeScript compiler reads in one', () => {
    expect(codePoints(IDENTIFIER_START)).toEqual(holding((code) => ts.isIdentifierStart(code, ts.ScriptTarget.ESNext)));
    expect(codePoints(IDENTIFIER_PART)).toEqual(holding((code) => ts.isIdentifierPart(code, ts.ScriptTarget.ESNext)));
  });

  it('upper-case exactly by the shared table of unicode/name-case-16.0.0.txt', () => {
    const file = readFileSync(new URL('../../../../../unicode/name-case-16.0.0.txt', import.meta.url), 'utf8')
      .split('\n')
      .filter((line) => line !== '' && !line.startsWith('#'))
      .map((line) => line.toLowerCase().replace(';', ':'));
    expect(NAME_CASE_16_0.flatMap((row) => row.split(' '))).toEqual(file);
    expect(file).toHaveLength(1475);
  });
});
