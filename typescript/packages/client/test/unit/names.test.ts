// SPDX-License-Identifier: Apache-2.0
// Names compared without regard to case and blank text, as result-schema.md#names and framing.md#white-space define them.
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { foldCase, isBlank } from '../../src/protocol/fold.ts';
import { NAME_CASE_16_0 } from '../../src/protocol/name-case.ts';

/** The repository's shared table of Unicode 16.0.0 simple uppercase mappings, as code point pairs. */
function sharedTable(): [number, number][] {
  return readFileSync(new URL('../../../../../unicode/name-case-16.0.0.txt', import.meta.url), 'utf8')
    .split('\n')
    .filter((line) => line !== '' && !line.startsWith('#'))
    .map((line) => line.split(';').map((hex) => Number.parseInt(hex, 16)) as [number, number]);
}

describe('names without regard to case', () => {
  it.each([
    ['ǆ', 'ǅ'],
    ['ǅ', 'Ǆ'],
    ['ς', 'Σ'],
    ['σ', 'Σ'],
    ['straße', 'STRAßE'],
    ['ᾀ', 'ᾈ'],
    ['ᾳ', 'ᾼ'],
    ['Id', 'ID'],
  ])('%s and %s are the same name', (a, b) => {
    expect(foldCase(a)).toBe(foldCase(b));
  });

  it.each([
    ['ı', 'i'],
    ['ı', 'I'],
    ['ſ', 's'],
    ['ſ', 'S'],
    ['\u212a', 'k'],
    ['ß', 'SS'],
    ['İ', 'i'],
  ])('%s and %s are different names', (a, b) => {
    expect(foldCase(a)).not.toBe(foldCase(b));
  });
});

describe('the Unicode 16.0 table', () => {
  it('embeds exactly the shared table of unicode/name-case-16.0.0.txt', () => {
    const embedded = NAME_CASE_16_0.flatMap((row) => row.split(' ')).map(
      (pair) => pair.split(':').map((hex) => Number.parseInt(hex, 16)) as [number, number],
    );
    const shared = sharedTable();
    expect(shared).toHaveLength(1475);
    expect(embedded).toEqual(shared);
  });

  it('maps every code point of the table, and nothing the table leaves out, whatever the runtime knows', () => {
    for (const [codePoint, upper] of sharedTable()) {
      expect(foldCase(String.fromCodePoint(codePoint)), codePoint.toString(16)).toBe(String.fromCodePoint(upper));
    }
    // Unicode 16.0 maps U+019B to U+A7DC; 17.0 added U+A7CF to U+A7CE and 18.0 U+0277 to U+A7DD, which names keep.
    expect(foldCase(String.fromCodePoint(0x019b))).toBe(String.fromCodePoint(0xa7dc));
    for (const kept of [0xa7cf, 0x0277, 0x16ebb, 0x0131, 0x017f, 0x00df, 0x1e9e]) {
      expect(foldCase(String.fromCodePoint(kept)), kept.toString(16)).toBe(String.fromCodePoint(kept));
    }
  });
});

describe('blank text', () => {
  it.each(['', ' ', '\t\n\v\f\r', '\u0085', '\u00a0', '\u1680', '\u2000\u200a', '\u2028\u2029', '\u202f', '\u205f', '\u3000'])(
    '%j is blank',
    (text) => {
      expect(isBlank(text)).toBe(true);
    },
  );

  it.each(['\u001c', '\u001f', '\u180e', '\u200b', '\ufeff', 'a', ' x ', '\u00a0x\u00a0'])('%j is not blank', (text) => {
    expect(isBlank(text)).toBe(false);
  });
});
