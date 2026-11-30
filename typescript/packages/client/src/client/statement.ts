// SPDX-License-Identifier: Apache-2.0
// Statements whose values travel only as parameters. The `mql` tagged template turns each interpolation into a named
// parameter and never splices a value into the text.
import type { ParameterValue } from '../values/value.ts';
import { bracketName, scanTokens, type Token, type TokenKind } from './brackets.ts';

/** A statement's text as a template reads it, each value a parameter, with its tokens. */
interface Scan {
  /** The text, with `@p` where a value stands. */
  readonly text: string;
  readonly tokens: readonly Token[];
  /** The `@pN` names the statement's own text uses outside its strings, names and comments, as it writes them. */
  readonly parameters: readonly string[];
}

/** What a value stands as while a template reads its text: a parameter, as it does in the statement sent. */
const PLACEHOLDER = '@p';
const NAME_CHAR = /[\p{L}\p{N}_@]/u;
/** A name the numbering takes, `@p` and digits exactly: parameter names are case-sensitive, so `@P1` is not `@p1`. */
const OWN_PARAMETER = /^@p\d+$/u;

/** The tokens inside which no parameter can stand. */
const ENCLOSING: Partial<Record<TokenKind, string>> = {
  string: 'a string literal',
  name: 'a bracketed name',
  'line-comment': 'a line comment',
  'block-comment': 'a block comment',
};

/** The token of `tokens`, in text order, that holds the offset `at`, or `undefined` where white space does. */
function tokenAt(tokens: readonly Token[], at: number): Token | undefined {
  let low = 0;
  let high = tokens.length - 1;
  while (low <= high) {
    const middle = (low + high) >> 1;
    const token = tokens[middle];
    if (token === undefined) {
      return undefined;
    }
    if (token.end <= at) {
      low = middle + 1;
    } else if (token.start > at) {
      high = middle - 1;
    } else {
      return token;
    }
  }
  return undefined;
}

/** The `@pN` names among `tokens` that are the text's own, outside the ranges `skip` excludes, without the `@`. */
function ownParameters(text: string, tokens: readonly Token[], skip: (token: Token) => boolean): string[] {
  const names: string[] = [];
  for (const token of tokens) {
    if (token.kind === 'parameter' && !skip(token)) {
      const name = text.slice(token.start, token.end);
      if (OWN_PARAMETER.test(name)) {
        names.push(name.slice(1));
      }
    }
  }
  return names;
}

/** One statement and its named parameters. */
export class Statement {
  readonly #strings: readonly string[];
  readonly #values: readonly (ParameterValue | Statement)[];
  #scan: Scan | undefined;
  #text: string | undefined;
  #parameters: ReadonlyMap<string, ParameterValue> | undefined;

  private constructor(strings: readonly string[], values: readonly (ParameterValue | Statement)[], scan?: Scan) {
    this.#strings = strings;
    this.#values = values;
    this.#scan = scan;
  }

  /** @internal A statement of text alone, without parameters. */
  static text(text: string): Statement {
    return new Statement([text], []);
  }

  /**
   * @internal Reads a template's text by the lexer's rules, with each value standing as a parameter where it stands (syntax.md,
   * "Square brackets: names and arrays"; conventions.md, "Statements from templates"). A value may stand where a parameter can,
   * inside an array literal included, and never inside a string, a bracketed name or a comment; a composed statement only where
   * its text reads as it does alone, so a name it writes is never read as an array, nor its text taken into a comment.
   */
  static template(strings: readonly string[], values: readonly (ParameterValue | Statement)[]): Statement {
    let text = '';
    const slots: number[] = [];
    const parts: { readonly start: number; readonly scan: Scan }[] = [];
    for (let i = 0; i < strings.length; i++) {
      const segment = strings[i] ?? '';
      text += segment;
      if (i < values.length) {
        const before = segment.at(-1);
        const after = strings[i + 1]?.[0];
        if ((before !== undefined && NAME_CHAR.test(before)) || (after !== undefined && NAME_CHAR.test(after))) {
          throw new TypeError('An mql template interpolates a value touching a name; separate it with a space or punctuation.');
        }
        const value = values[i];
        if (value instanceof Statement) {
          const scan = value.#scanned();
          parts.push({ start: text.length, scan });
          text += scan.text;
        } else {
          slots.push(text.length);
          text += PLACEHOLDER;
        }
      }
    }
    const tokens = scanTokens(text);
    for (const slot of slots) {
      const token = tokenAt(tokens, slot);
      const enclosing = token === undefined ? undefined : ENCLOSING[token.kind];
      if (enclosing !== undefined) {
        throw new TypeError(`An mql template interpolates a value inside ${enclosing}, where no parameter can stand.`);
      }
    }
    for (const part of parts) {
      Statement.#checkComposed(text, tokens, part.start, part.scan);
    }
    const last = tokens.at(-1);
    if (last !== undefined && !last.closed && last.kind !== 'line-comment' && ENCLOSING[last.kind] !== undefined) {
      throw new TypeError(`An mql template ends inside ${ENCLOSING[last.kind] ?? ''}.`);
    }
    // The text's own parameters are the tokens outside the values and the composed statements, which count their own; both lists
    // are in text order, as the tokens are.
    const slotStarts = new Set(slots);
    let next = 0;
    const notOwn = (token: Token): boolean => {
      while (next < parts.length && (parts[next]?.start ?? 0) + (parts[next]?.scan.text.length ?? 0) <= token.start) {
        next++;
      }
      const part = parts[next];
      return slotStarts.has(token.start) || (part !== undefined && token.start >= part.start);
    };
    return new Statement(strings, values, { text, tokens, parameters: ownParameters(text, tokens, notOwn) });
  }

  /** Refuses a statement composed at `start` whose tokens there are not the ones it reads as alone. */
  static #checkComposed(text: string, tokens: readonly Token[], start: number, scan: Scan): void {
    const end = start + scan.text.length;
    // The first token that ends past the start, and every one after it that starts before the end.
    let first = 0;
    for (let high = tokens.length; first < high;) {
      const middle = (first + high) >> 1;
      if ((tokens[middle]?.end ?? 0) <= start) {
        first = middle + 1;
      } else {
        high = middle;
      }
    }
    let count = 0;
    let same = true;
    for (let k = first; k < tokens.length; k++) {
      const token = tokens[k];
      if (token === undefined || token.start >= end) {
        break;
      }
      const alone = scan.tokens[count++];
      same &&= token.kind === alone?.kind && token.start === alone.start + start && token.end === alone.end + start;
    }
    if (same && count === scan.tokens.length) {
      return;
    }
    const opening = tokens[first];
    if (
      opening?.kind === 'array-open' &&
      opening.start === start &&
      scan.tokens[0]?.kind === 'name' &&
      Statement.#afterColon(text, tokens, first)
    ) {
      throw new TypeError(
        `An mql template composes ${scan.text} after ':', where its [ opens an array and its name would read as a value; write it in parentheses, such as (${scan.text}).`,
      );
    }
    throw new TypeError(
      `An mql template composes ${JSON.stringify(scan.text)} where it reads otherwise than alone: a [ in it would open something else, or a string, a name or a comment would run across it.`,
    );
  }

  /** Whether the token before `tokens[index]`, past comments, is a `:`. */
  static #afterColon(text: string, tokens: readonly Token[], index: number): boolean {
    for (let k = index - 1; k >= 0; k--) {
      const token = tokens[k];
      if (token !== undefined && token.kind !== 'line-comment' && token.kind !== 'block-comment') {
        return text.slice(token.start, token.end) === ':';
      }
    }
    return false;
  }

  /** The statement's text as a template reads it, and its tokens. */
  #scanned(): Scan {
    if (this.#scan === undefined) {
      // A statement of text alone, which `identifier` makes; a template's is read when it is made.
      const text = this.#strings.join('');
      const tokens = scanTokens(text);
      this.#scan = { text, tokens, parameters: ownParameters(text, tokens, () => false) };
    }
    return this.#scan;
  }

  #flatten(): void {
    let text = '';
    const parameters = new Map<string, ParameterValue>();
    // The numbering skips every @pN the template's own text uses, so it combines with the application's own parameters.
    const used = new Set<string>();
    const collect = (statement: Statement): void => {
      for (const name of statement.#scanned().parameters) {
        used.add(name);
      }
      for (const value of statement.#values) {
        if (value instanceof Statement) {
          collect(value);
        }
      }
    };
    collect(this);
    let next = 1;
    const walk = (statement: Statement): void => {
      const strings = statement.#strings;
      for (let i = 0; i < strings.length; i++) {
        text += strings[i] ?? '';
        if (i < statement.#values.length) {
          const value = statement.#values[i];
          if (value instanceof Statement) {
            walk(value);
          } else {
            // Numbered from 1, in the order the values appear, as every client names them.
            while (used.has(`p${String(next)}`)) {
              next++;
            }
            const name = `p${String(next++)}`;
            // An undefined value is refused when the statement is encoded, with its parameter's name.
            parameters.set(name, value as ParameterValue);
            text += `@${name}`;
          }
        }
      }
    };
    walk(this);
    this.#text = text;
    this.#parameters = parameters;
  }

  /** The statement's MQL text, with `@p1`, `@p2`, … where the template interpolated values. */
  get text(): string {
    if (this.#text === undefined) {
      this.#flatten();
    }
    return this.#text ?? '';
  }

  /** The parameters, by name without the `@`, in the order the text names them. */
  get parameters(): ReadonlyMap<string, ParameterValue> {
    if (this.#parameters === undefined) {
      this.#flatten();
    }
    return this.#parameters ?? new Map();
  }
}

/**
 * A name written into MQL text: each part bracketed, joined by `.`, such as `identifier('Shop', 'Products')` for
 * `[Shop].[Products]`, each `]` of a part doubled (syntax.md, "Characters in a bracketed name"), so `identifier("O'Brien", 'a]b')`
 * is `[O'Brien].[a]]b]`. It composes into an `mql` template as text, never as a parameter, and refuses only a part MQL reads as no
 * name: an empty one, one of white space alone, one that holds NUL and one that is not well-formed UTF-16.
 */
export function identifier(...parts: readonly string[]): Statement {
  if (parts.length === 0) {
    throw new TypeError('identifier names at least one part.');
  }
  return Statement.text(parts.map(bracketName).join('.'));
}

/**
 * Writes a statement whose interpolated values travel as parameters: each `${value}` becomes a named parameter, never text, so
 * no value can change what the statement means. An interpolated `mql` statement is composed into this one, its values still
 * parameters. A value may stand wherever MQL takes a parameter, an element of an array literal included, never inside a string
 * literal, a bracketed name or a comment; the template tells a name from an array by the syntax page's rules, so a name holding a
 * `'` or a doubled `]` hides no parameter after it.
 *
 * ```ts
 * const rows = await db.query(mql`FROM [Shop].[Orders] WHERE [Total] > ${minimum} SELECT [Id]`).all();
 * ```
 */
export function mql(strings: TemplateStringsArray, ...values: readonly (ParameterValue | Statement)[]): Statement {
  const cooked: (string | undefined)[] = [...strings];
  if (cooked.includes(undefined)) {
    throw new SyntaxError('An mql template holds an invalid escape sequence.');
  }
  return Statement.template(cooked as string[], values);
}

/** @internal The text of a call's statement, for the operation of a call refused before it was sent; `null` when it has none. */
export function statementText(statement: unknown): string | null {
  if (statement instanceof Statement) {
    return statement.text;
  }
  return typeof statement === 'string' ? statement : null;
}
