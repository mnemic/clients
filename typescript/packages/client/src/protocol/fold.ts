// SPDX-License-Identifier: Apache-2.0
// Names compared without regard to case, and blank text, as the protocol pages define them (result-schema.md#names,
// framing.md#white-space).

import { NAME_CASE_16_0 } from './name-case.ts';

/**
 * Unicode 16.0's simple uppercase mappings, from the repository's shared table, whatever version the runtime's own case tables
 * are of: names compare the same on every runtime, as the server compares them.
 */
const UPPERCASE: ReadonlyMap<number, number> = new Map(
  NAME_CASE_16_0.flatMap((row) => row.split(' ')).map((pair) => {
    const [from = '', to = ''] = pair.split(':');
    return [Number.parseInt(from, 16), Number.parseInt(to, 16)] as const;
  }),
);

/**
 * The key two names compare equal by "without regard to case": each code point replaced by its simple uppercase mapping in
 * Unicode 16.0, so `ß` stays `ß` rather than becoming `SS`, `ǆ`, `ǅ` and `Ǆ` meet, and `ı` and `ſ` stay apart from `i` and `s`.
 * Nothing is normalized, and no case function of the runtime is used.
 */
export function foldCase(text: string): string {
  let folded = '';
  for (const char of text) {
    const upper = UPPERCASE.get(char.codePointAt(0) ?? 0);
    folded += upper === undefined ? char : String.fromCodePoint(upper);
  }
  return folded;
}

/** Only characters of the Unicode White_Space property, and no other: not U+001C to U+001F, U+180E, U+200B or U+FEFF. */
// The class holds the controls U+0009 to U+000D of White_Space on purpose.
// eslint-disable-next-line no-control-regex
const BLANK = /^[\u0009-\u000d\u0020\u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]*$/u;

/** Whether text is blank: empty, or only characters of the Unicode White_Space property. */
export function isBlank(text: string): boolean {
  return BLANK.test(text);
}

/** Whether text holds a character of the Unicode White_Space property. */
export function holdsWhiteSpace(text: string): boolean {
  return Array.from(text).some(isBlank);
}
