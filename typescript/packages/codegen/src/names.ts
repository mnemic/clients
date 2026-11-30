// SPDX-License-Identifier: Apache-2.0
// Names: MQL's bracketed names read apart, TypeScript identifiers made from them, and string literals written out.
import { parseIdentifier, sameName } from '@mnemic/client';
import { IDENTIFIER_PART, IDENTIFIER_START, NAME_CASE_16_0 } from './tables.ts';

export { sameName };

/**
 * A bracketed MQL name as the catalog writes it, `[Ns].[Name]` or `[Name]`, each `]` of a name doubled, read into its namespace
 * (empty at the top level) and its name by the client's reader, so a `]`, a `.` or a `[` inside a name never splits it.
 */
export function parseName(name: string): { readonly namespace: string; readonly name: string } {
  let parts: string[];
  try {
    parts = parseIdentifier(name);
  } catch {
    parts = [];
  }
  const [first, second] = parts;
  if (first === undefined || parts.length > 2) {
    throw new TypeError(`'${name}' is not a name in the form [Namespace].[Name] or [Name].`);
  }
  return second === undefined ? { namespace: '', name: first } : { namespace: first, name: second };
}

/**
 * The order of a catalog's names: by their code points, as every client's generator orders the catalog it reads, never by a
 * server's collation, which orders STRING values without regard to case, nor by UTF-16 code units, which put a code point above
 * U+FFFF before U+E000 to U+FFFF.
 */
export function compareNames(a: string, b: string): number {
  const left = a[Symbol.iterator]();
  const right = b[Symbol.iterator]();
  for (;;) {
    const x = left.next();
    const y = right.next();
    if (x.done === true || y.done === true) {
      return x.done === true ? (y.done === true ? 0 : -1) : 1;
    }
    const difference = (x.value.codePointAt(0) ?? 0) - (y.value.codePointAt(0) ?? 0);
    if (difference !== 0) {
      return difference;
    }
  }
}

/** Entries in the order of their names, {@link compareNames}'s. */
export function byName<T extends { readonly name: string }>(entries: readonly T[]): T[] {
  return [...entries].sort((a, b) => compareNames(a.name, b.name));
}

/** Whether two bracketed names, such as a catalog's `[Ns].[Name]` and one a selection names, name the same thing in MQL. */
export function sameQualifiedName(a: string, b: string): boolean {
  const left = parseName(a);
  const right = parseName(b);
  return sameName(left.namespace, right.namespace) && sameName(left.name, right.name);
}

/** Runs of code points, "first-last" in hex, as a sorted list of first and last code points. */
function runs(rows: readonly string[]): Uint32Array {
  const bounds = rows.flatMap((row) => row.split(' ')).flatMap((run) => run.split('-').map((code) => Number.parseInt(code, 16)));
  return Uint32Array.from(bounds);
}

const START = runs(IDENTIFIER_START);
const PART = runs(IDENTIFIER_PART);

/** Whether a code point lies in one of the sorted runs. */
function within(bounds: Uint32Array, code: number): boolean {
  let low = 0;
  let high = bounds.length / 2 - 1;
  while (low <= high) {
    const middle = (low + high) >> 1;
    if (code < (bounds[middle * 2] ?? 0)) {
      high = middle - 1;
    } else if (code > (bounds[middle * 2 + 1] ?? 0)) {
      low = middle + 1;
    } else {
      return true;
    }
  }
  return false;
}

/**
 * Whether TypeScript reads a code point as the first of an identifier, by the compiler's own tables embedded here rather than the
 * runtime's Unicode properties, whose version varies by runtime and release and need not be the compiler's.
 */
function isIdentifierStart(code: number): boolean {
  return within(START, code);
}

/** Whether TypeScript reads a code point as a later one of an identifier, by the compiler's own tables. */
function isIdentifierPart(code: number): boolean {
  return within(PART, code);
}

/** The code points of an identifier that separate words, as `_` does: `$`, the connector punctuation, U+200C and U+200D. */
const SEPARATORS: ReadonlySet<number> = new Set([
  0x24, 0x5f, 0x200c, 0x200d, 0x203f, 0x2040, 0x2054, 0xfe33, 0xfe34, 0xfe4d, 0xfe4e, 0xfe4f, 0xff3f,
]);

/** Unicode 16.0's simple uppercase mappings, from the repository's shared table, whatever the runtime's own case tables are. */
const UPPERCASE: ReadonlyMap<number, number> = new Map(
  NAME_CASE_16_0.flatMap((row) => row.split(' ')).map((pair) => {
    const [from = '', to = ''] = pair.split(':');
    return [Number.parseInt(from, 16), Number.parseInt(to, 16)] as const;
  }),
);

/** A word's first code point upper-cased by Unicode 16.0, unless TypeScript would not read its uppercase in an identifier. */
function capital(code: number): string {
  const upper = UPPERCASE.get(code);
  return String.fromCodePoint(upper !== undefined && isIdentifierStart(upper) ? upper : code);
}

/**
 * The PascalCase identifier of words: each run of the code points TypeScript reads in an identifier, separators aside, begins with
 * its first code point upper-cased, and an identifier that would not begin as one does begins with `_`. The tables are the
 * compiler's and Unicode 16.0's, never the runtime's, so every runtime makes the same identifier and the compiler reads it.
 */
export function pascal(text: string): string {
  let joined = '';
  let wordStart = true;
  for (const char of text) {
    const code = char.codePointAt(0) ?? 0;
    if (!isIdentifierPart(code) || SEPARATORS.has(code)) {
      wordStart = true;
    } else {
      joined += wordStart ? capital(code) : char;
      wordStart = false;
    }
  }
  if (joined === '') {
    return 'Unnamed';
  }
  return isIdentifierStart(joined.codePointAt(0) ?? 0) ? joined : `_${joined}`;
}

/** The identifier of a bracketed MQL name: its namespace's words and then its own, `[Kit].[Orders]` becoming `KitOrders`. */
export function identifierOf(name: string): string {
  const parsed = parseName(name);
  const base = pascal(parsed.name);
  return parsed.namespace === '' ? base : pascal(parsed.namespace) + base.replace(/^_/u, '');
}

/** A TypeScript string literal in single quotes. */
export function quote(text: string): string {
  let out = "'";
  for (const char of text) {
    const code = char.codePointAt(0) ?? 0;
    if (char === "'" || char === '\\') {
      out += `\\${char}`;
    } else if (char === '\n') {
      out += '\\n';
    } else if (char === '\r') {
      out += '\\r';
    } else if (code < 0x20 || code === 0x7f || code === 0x2028 || code === 0x2029) {
      out += `\\u${code.toString(16).padStart(4, '0')}`;
    } else {
      out += char;
    }
  }
  return `${out}'`;
}

/** Whether TypeScript reads text as one identifier, by the compiler's own tables. */
function isIdentifier(text: string): boolean {
  let first = true;
  for (const char of text) {
    const code = char.codePointAt(0) ?? 0;
    if (!(first ? isIdentifierStart(code) : isIdentifierPart(code))) {
      return false;
    }
    first = false;
  }
  return !first;
}

/** A property name of an interface or a type, as TypeScript writes it: bare when it is an identifier, quoted otherwise. */
export function propertyName(name: string): string {
  return isIdentifier(name) ? name : quote(name);
}

/**
 * A key of an object literal: as `propertyName` writes it, except `__proto__`, which as a plain key would set the object's
 * prototype rather than a property, and is computed.
 */
export function objectKey(name: string): string {
  return name === '__proto__' ? `[${quote(name)}]` : propertyName(name);
}

/** JavaScript's line terminators, which end a line comment. */
const LINE_TERMINATOR = /\r\n?|[\n\u2028\u2029]/gu;

/** Text inside a line comment, which it cannot end: each line terminator becomes a space. */
export function lineText(text: string): string {
  return text.replace(LINE_TERMINATOR, ' ');
}

/**
 * Text as a Markdown code span inside a JSDoc comment, which it can neither end nor give a tag: a line terminator becomes the
 * space a code span shows it as, `@` becomes `\@`, which starts no tag, and a `/` after `*` becomes `\/`, so the comment goes on.
 * The fence is one backtick longer than any run of backticks inside, with a space inside it where the text begins or ends with a
 * backtick, or begins and ends with a space and is not only spaces, which a code span would otherwise take off.
 */
export function docCode(text: string): string {
  // eslint-disable-next-line no-restricted-syntax -- this writes the text of a JSDoc comment, and reads no MQL.
  const safe = lineText(text).replaceAll('@', '\\@').replaceAll('*/', '*\\/');
  const longest = Math.max(0, ...(safe.match(/`+/gu) ?? []).map((run) => run.length));
  const fence = '`'.repeat(longest + 1);
  const spaced = /^`|`$/u.test(safe) || (/^ .* $/u.test(safe) && /[^ ]/u.test(safe));
  return spaced ? `${fence} ${safe} ${fence}` : `${fence}${safe}${fence}`;
}

/** Hands out identifiers, each once: a name already taken gets the lowest free number appended. */
export class IdentifierTable {
  readonly #taken = new Set<string>();

  constructor(reserved: readonly string[]) {
    for (const name of reserved) {
      this.#taken.add(name);
    }
  }

  take(wanted: string, companions: readonly string[] = []): string {
    for (let n = 1; ; n++) {
      const candidate = n === 1 ? wanted : `${wanted}${n}`;
      const names = [candidate, ...companions.map((suffix) => candidate + suffix)];
      if (names.every((name) => !this.#taken.has(name))) {
        for (const name of names) {
          this.#taken.add(name);
        }
        return candidate;
      }
    }
  }
}
