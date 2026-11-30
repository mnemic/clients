// SPDX-License-Identifier: Apache-2.0
// Bracketed names and what each `[` of MQL text opens, by the syntax page's rules ("Characters in a bracketed name" and "Square
// brackets: names and arrays"), and the client's one scanner of MQL text: the one owner of all three in the client, which
// `identifier`, `parseIdentifier`, the `mql` template, the telemetry's operation name, the subscription's check and the code
// generator go through.
import { foldCase, isBlank } from '../protocol/fold.ts';

/** Why a name cannot be written in brackets: the rules names.json names, and UTF-16 that is not well-formed. */
export type NameRefusal = 'empty' | 'white-space' | 'nul' | 'utf16';

/** Why text is not one bracketed name, by the rules names.json names, and `empty` for `[]`, which is no name. */
export type NameReadFailure = 'unclosed' | 'trailing' | 'empty' | 'white-space' | 'nul';

/** What a `[` opens. */
export type BracketKind = 'name' | 'element' | 'array';

/** Whether text is well-formed UTF-16: every surrogate one of a high and a low surrogate in that order. */
function isWellFormed(text: string): boolean {
  for (let i = 0; i < text.length; i++) {
    const unit = text.charCodeAt(i);
    if (unit < 0xd800 || unit > 0xdfff) {
      continue;
    }
    const next = text.charCodeAt(i + 1);
    if (unit > 0xdbff || !(next >= 0xdc00 && next <= 0xdfff)) {
      return false;
    }
    i++;
  }
  return true;
}

/**
 * Why `name` cannot be written in brackets, or `null` when it can: MQL reads every name as one but the empty name (`[]` is an
 * element marker or an empty array), a name of white space alone, one that holds NUL, which no statement text holds, and one that
 * is not well-formed UTF-16, which no statement text is.
 */
export function nameRefusal(name: string): NameRefusal | null {
  if (name === '') {
    return 'empty';
  }
  if (name.includes('\u0000')) {
    return 'nul';
  }
  if (!isWellFormed(name)) {
    return 'utf16';
  }
  return isBlank(name) ? 'white-space' : null;
}

const REFUSALS: Readonly<Record<NameRefusal, string>> = {
  empty: 'it is empty',
  'white-space': 'it is white space alone',
  nul: 'it holds NUL',
  utf16: 'it is not well-formed UTF-16',
};

/**
 * The text that names `name` in MQL: `[`, the name with each `]` doubled, and `]`, so `O'Brien` is `[O'Brien]` and `a]b` is
 * `[a]]b]`. Throws a `TypeError` for a name {@link nameRefusal} refuses, which MQL reads as no name.
 */
export function bracketName(name: string): string {
  const refusal = nameRefusal(name);
  if (refusal !== null) {
    throw new TypeError(`A name cannot be written in MQL when ${REFUSALS[refusal]}.`);
  }
  return `[${name.replaceAll(']', ']]')}]`;
}

/**
 * Where the bracketed name whose characters start at `start`, just past its `[`, ends: the index of its closing `]`, the first `]`
 * that no other `]` follows, or -1 when the text ends first. Two `]` in a row stand for one `]` of the name; every other character,
 * a `[`, a `'` and a NUL included, stands for itself.
 */
export function nameClose(text: string, start: number): number {
  let from = start;
  for (;;) {
    const close = text.indexOf(']', from);
    if (close < 0) {
      return -1;
    }
    if (text.charCodeAt(close + 1) !== 0x5d) {
      return close;
    }
    from = close + 2;
  }
}

/**
 * Reads the bracketed name whose `[` is at `at`: the name and the offset just past its closing `]`, or why no name is there. The
 * text must hold a `[` at `at`.
 */
function readNameAt(text: string, at: number): { name: string; end: number } | { rule: Exclude<NameReadFailure, 'trailing'> } {
  const close = nameClose(text, at + 1);
  const body = text.slice(at + 1, close < 0 ? text.length : close);
  if (body.includes('\u0000')) {
    return { rule: 'nul' };
  }
  if (close < 0) {
    return { rule: 'unclosed' };
  }
  if (body === '') {
    return { rule: 'empty' };
  }
  if (isBlank(body)) {
    return { rule: 'white-space' };
  }
  return { name: body.replaceAll(']]', ']'), end: close + 1 };
}

const UNREAD: Readonly<Record<Exclude<NameReadFailure, 'trailing'>, string>> = {
  unclosed: 'is never closed',
  empty: 'is empty',
  'white-space': 'is white space alone',
  nul: 'holds NUL',
};

/** Reads `text` as exactly one bracketed name: the name, or the rule it breaks. */
export function readName(text: string): { name: string } | { rule: NameReadFailure } {
  if (!text.startsWith('[')) {
    return { rule: 'unclosed' };
  }
  const read = readNameAt(text, 0);
  if ('rule' in read) {
    return read;
  }
  return read.end === text.length ? { name: read.name } : { rule: 'trailing' };
}

/**
 * Reads text of bracketed names joined by `.`, as `identifier` writes them and the catalog names collections (`[Shop].[Products]`,
 * `[Sales [EU]]].[Orders]`), back into the names, in order. A `.` or `]` inside a name never splits it. Throws a `TypeError` for
 * text that is anything else, or holds a name `identifier` refuses to write.
 */
export function parseIdentifier(text: string): string[] {
  const names: string[] = [];
  for (let at = 0; ;) {
    if (text[at] !== '[') {
      throw new TypeError(`'${text}' is not names in brackets joined by dots: no [ opens a name at offset ${at}.`);
    }
    const read = readNameAt(text, at);
    if ('rule' in read) {
      throw new TypeError(`'${text}' is not names in brackets joined by dots: the name at offset ${at} ${UNREAD[read.rule]}.`);
    }
    if (nameRefusal(read.name) !== null) {
      throw new TypeError(`'${text}' holds a name MQL reads as no name.`);
    }
    names.push(read.name);
    if (read.end === text.length) {
      return names;
    }
    if (text[read.end] !== '.') {
      throw new TypeError(`'${text}' is not names in brackets joined by dots: text follows the name at offset ${at}.`);
    }
    at = read.end + 1;
  }
}

/** Whether two names are the same name in MQL, which compares names without regard to case by Unicode 16.0, on every runtime. */
export function sameName(a: string, b: string): boolean {
  return a === b || foldCase(a) === foldCase(b);
}

/**
 * Whether a code unit is white space MQL skips before and between tokens: U+0020 and U+0009 to U+000D, and no other (syntax.md,
 * "White space"). Every other character, any other white space of Unicode's included, is a token of its own, so a reader of
 * statement text agrees with the lexer on where each token begins; only text a page calls blank is judged by the whole
 * White_Space set, through `isBlank`.
 */
function isMqlSpace(unit: number): boolean {
  return unit === 0x20 || (unit >= 0x09 && unit <= 0x0d);
}

function isAsciiLetter(char: string | undefined): boolean {
  return char !== undefined && ((char >= 'a' && char <= 'z') || (char >= 'A' && char <= 'Z'));
}

function isAsciiDigit(char: string | undefined): boolean {
  return char !== undefined && char >= '0' && char <= '9';
}

function isWordChar(char: string | undefined): boolean {
  return isAsciiLetter(char) || isAsciiDigit(char) || char === '_';
}

const VALUE_WORDS: readonly string[] = ['TRUE', 'FALSE', 'NULL', 'DEFAULT', 'NOW', 'PIN', 'VECTOR', 'SUBTYPE'];

/**
 * Whether the text from `start`, just past a `[`, begins as a value does, which makes a `[` after `:` open an array rather than a
 * name: past the white space MQL skips between tokens and no other, a `]`, `[`, `(`, `'` or `@`, an ASCII digit, a `-` before a
 * digit or another `-`, `/*`, or one of the words `TRUE`, `FALSE`, `NULL`, `DEFAULT`, `NOW`, `PIN`, `VECTOR` and `SUBTYPE` in any
 * case that no ASCII letter, digit or `_` follows.
 */
export function beginsLikeValue(text: string, start: number): boolean {
  let i = start;
  while (i < text.length && isMqlSpace(text.charCodeAt(i))) {
    i++;
  }
  const first = text[i];
  const second = text[i + 1];
  if (first === undefined) {
    return false;
  }
  if ("](['@".includes(first) || isAsciiDigit(first)) {
    return true;
  }
  if (first === '-') {
    return isAsciiDigit(second) || second === '-';
  }
  if (first === '/') {
    return second === '*';
  }
  if (!isAsciiLetter(first)) {
    return false;
  }
  let end = i + 1;
  while (isWordChar(text[end])) {
    end++;
  }
  const word = foldCase(text.slice(i, end));
  return VALUE_WORDS.includes(word);
}

/** What a scanner reads: a comment, a string, a name, an element marker, an array's `[` or `]`, a parameter, a word, a number or another symbol. */
export type TokenKind =
  | 'line-comment'
  | 'block-comment'
  | 'string'
  | 'name'
  | 'element'
  | 'array-open'
  | 'array-close'
  | 'parameter'
  | 'word'
  | 'number'
  | 'symbol';

/** One token or comment of MQL text, from `start` to `end`; `closed` is false where the text ends inside a string, a name or a comment. */
export interface Token {
  readonly kind: TokenKind;
  readonly start: number;
  readonly end: number;
  readonly closed: boolean;
}

/** The cue a token gives what the next `[` opens. */
type Cue = 'left-paren' | 'right-paren' | 'comma' | 'colon' | 'array-open' | 'array-close' | 'default' | 'vector' | 'edit-verb' | 'other';

function cueOfWord(word: string): Cue {
  switch (foldCase(word)) {
    case 'DEFAULT':
      return 'default';
    case 'VECTOR':
      return 'vector';
    case 'APPEND':
    case 'INSERT':
    case 'REPLACE':
      return 'edit-verb';
    default:
      return 'other';
  }
}

function cueOfSymbol(symbol: string): Cue {
  switch (symbol) {
    case '(':
      return 'left-paren';
    case ')':
      return 'right-paren';
    case ',':
      return 'comma';
    case ':':
      return 'colon';
    default:
      return 'other';
  }
}

/** The end of a block comment opened at `start`, which nests; the end of the text, and not closed, when it never closes. */
function blockCommentEnd(text: string, start: number): { end: number; closed: boolean } {
  let depth = 1;
  let i = start + 2;
  while (i < text.length) {
    if (text[i] === '/' && text[i + 1] === '*') {
      depth++;
      i += 2;
    } else if (text[i] === '*' && text[i + 1] === '/') {
      i += 2;
      if (--depth === 0) {
        return { end: i, closed: true };
      }
    } else {
      i++;
    }
  }
  return { end: text.length, closed: false };
}

/** The end of a string literal opened at `start`, past every doubled `'`; the end of the text, and not closed, when it never closes. */
function stringEnd(text: string, start: number): { end: number; closed: boolean } {
  let i = start + 1;
  while (i < text.length) {
    if (text[i++] !== "'") {
      continue;
    }
    if (text[i] === "'") {
      i++;
      continue;
    }
    return { end: i, closed: true };
  }
  return { end: text.length, closed: false };
}

/**
 * Reads MQL text into its tokens and comments by the lexer's rules for where each ends, passing over only the six characters MQL
 * skips between tokens, so any other character, any other white space included, is a token of its own, and deciding at each `[`
 * outside a string, a comment and a name what it opens by the first of the syntax page's five rules that holds, from the two
 * tokens before it and the innermost open construct, a `(` or an array:
 *
 * 1. inside an array, right after its `[` or one of its commas: an array;
 * 2. after `DEFAULT` or `VECTOR`: an array;
 * 3. after `APPEND`, `INSERT` or `REPLACE` that follows `(` or a comma: an array;
 * 4. after `:`: an array when the text after the `[` begins as a value does ({@link beginsLikeValue}), else a name;
 * 5. anywhere else, `[]` before anything but another `]` is an element marker, and every other `[` opens a name.
 *
 * An array's elements are ordinary tokens: a `]` closes the innermost construct where that is an array, and a `)` closes it only
 * where that is a `(`. The scanner never refuses: a string, name or block comment the text ends inside runs to its end, not
 * closed, and a closer that closes nothing is a symbol. It reads lazily, so a caller that needs only the first tokens reads no
 * further.
 */
export function* tokensOf(text: string): Generator<Token, void, undefined> {
  // The open constructs, innermost last: true for an array, false for a parenthesis.
  const open: boolean[] = [];
  let p1: Cue = 'other';
  let p2: Cue = 'other';
  const arrayInnermost = (): boolean => open.length > 0 && open[open.length - 1] === true;
  const classify = (at: number): BracketKind => {
    if (arrayInnermost() && (p1 === 'array-open' || p1 === 'comma')) {
      return 'array';
    }
    if (p1 === 'default' || p1 === 'vector') {
      return 'array';
    }
    if (p1 === 'edit-verb' && (p2 === 'left-paren' || p2 === 'comma')) {
      return 'array';
    }
    if (p1 === 'colon') {
      return beginsLikeValue(text, at + 1) ? 'array' : 'name';
    }
    return text[at + 1] === ']' && text[at + 2] !== ']' ? 'element' : 'name';
  };
  let i = 0;
  while (i < text.length) {
    if (isMqlSpace(text.charCodeAt(i))) {
      i++;
      continue;
    }
    const char = text[i] ?? '';
    const start = i;
    const next = text[i + 1];
    let kind: TokenKind;
    let closed = true;
    let cue: Cue = 'other';
    if (char === '-' && next === '-') {
      // A line comment runs to the line break that ends it, which is no part of it.
      while (i < text.length && text[i] !== '\n' && text[i] !== '\r') {
        i++;
      }
      closed = i < text.length;
      kind = 'line-comment';
    } else if (char === '/' && next === '*') {
      ({ end: i, closed } = blockCommentEnd(text, i));
      kind = 'block-comment';
    } else if (char === "'") {
      ({ end: i, closed } = stringEnd(text, i));
      kind = 'string';
    } else if (char === '[') {
      const opens = classify(i);
      if (opens === 'array') {
        i++;
        kind = 'array-open';
        cue = 'array-open';
      } else if (opens === 'element') {
        i += 2;
        kind = 'element';
      } else {
        const close = nameClose(text, i + 1);
        closed = close >= 0;
        i = closed ? close + 1 : text.length;
        kind = 'name';
      }
    } else if (char === ']') {
      i++;
      closed = arrayInnermost();
      kind = closed ? 'array-close' : 'symbol';
      cue = closed ? 'array-close' : 'other';
    } else if (char === '@' && isWordChar(next)) {
      i++;
      while (isWordChar(text[i])) {
        i++;
      }
      kind = 'parameter';
    } else if (isAsciiLetter(char) || char === '_') {
      while (isWordChar(text[i])) {
        i++;
      }
      kind = 'word';
      cue = cueOfWord(text.slice(start, i));
    } else if (isAsciiDigit(char)) {
      while (isAsciiDigit(text[i])) {
        i++;
      }
      if (text[i] === '.' && isAsciiDigit(text[i + 1])) {
        i++;
        while (isAsciiDigit(text[i])) {
          i++;
        }
      }
      kind = 'number';
    } else {
      const pair = char + (next ?? '');
      i += ['<=', '>=', '!=', '<>', '||'].includes(pair) ? 2 : 1;
      kind = 'symbol';
      if (i - start === 1) {
        cue = cueOfSymbol(char);
        if (char === ')') {
          closed = open.length > 0 && !arrayInnermost();
        }
      }
    }
    if (kind !== 'line-comment' && kind !== 'block-comment') {
      if (cue === 'left-paren') {
        open.push(false);
      } else if (cue === 'array-open') {
        open.push(true);
      } else if ((cue === 'right-paren' && open.length > 0 && !arrayInnermost()) || cue === 'array-close') {
        open.pop();
      }
      p2 = p1;
      p1 = cue;
    }
    yield { kind, start, end: i, closed };
  }
}

/** Every token and comment of MQL text, in order, as {@link tokensOf} reads them. */
export function scanTokens(text: string): Token[] {
  return [...tokensOf(text)];
}

/**
 * The word MQL text begins with, past what the lexer passes over before a statement's first token and nothing else: U+0020 and
 * U+0009 to U+000D, `--` line comments, which end at a CR or an LF alone, and nested `/* *\/` block comments (conventions.md, "A
 * statement's first word"). It is the whole run of ASCII letters, digits and `_` that starts with a letter or `_`, as the statement
 * writes it, or `null` when the first token is no word or there is none, as for text that begins with any other white space, such
 * as U+00A0 or U+3000. `SUBSCRIBE1` and `SUBSCRIBED` are words of their own, never `SUBSCRIBE`.
 */
export function leadingWord(text: string): string | null {
  for (const token of tokensOf(text)) {
    if (token.kind === 'line-comment' || token.kind === 'block-comment') {
      continue;
    }
    return token.kind === 'word' ? text.slice(token.start, token.end) : null;
  }
  return null;
}

/**
 * What each `[` of `text` outside its strings, comments and names opens, in order, as names.json's `brackets` lists it: its offset,
 * the offset just past the construct (the name's closing `]`, the marker's `]` or the `]` that closes the array) and its kind.
 */
export function bracketsOf(text: string): { at: number; end: number; kind: BracketKind }[] {
  const opens: { at: number; end: number; kind: BracketKind }[] = [];
  const arrays: { at: number; end: number; kind: BracketKind }[] = [];
  for (const token of scanTokens(text)) {
    if (token.kind === 'name' || token.kind === 'element') {
      opens.push({ at: token.start, end: token.end, kind: token.kind });
    } else if (token.kind === 'array-open') {
      const entry = { at: token.start, end: text.length, kind: 'array' as const };
      opens.push(entry);
      arrays.push(entry);
    } else if (token.kind === 'array-close') {
      const entry = arrays.pop();
      if (entry !== undefined) {
        entry.end = token.end;
      }
    }
  }
  return opens;
}
