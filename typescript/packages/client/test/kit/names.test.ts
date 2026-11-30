// SPDX-License-Identifier: Apache-2.0
// Every vector of names.json: each written name as its bracketed text, each refused name refused by its rule, each read text read
// as its name, each unread text refused by its rule, and what each `[` of each bracket statement opens (conformance.md#namesjson).
import { describe, expect, it } from 'vitest';
import { identifier, parseIdentifier } from '../../src/index.ts';
import { bracketName, bracketsOf, nameRefusal, readName } from '../../src/client/brackets.ts';
import { isFieldName } from '../../src/protocol/schema.ts';
import { readKit } from '../support/kit.ts';

interface Written {
  readonly case: string;
  readonly name: string;
  readonly text: string;
  readonly field: boolean;
  readonly subtype: boolean;
}

interface Refused {
  readonly case: string;
  readonly name: string;
  readonly rule: string;
}

interface Read {
  readonly case: string;
  readonly text: string;
  readonly name: string;
}

interface Unread {
  readonly case: string;
  readonly text: string;
  readonly rule: string;
}

interface Brackets {
  readonly case: string;
  readonly text: string;
  readonly opens: readonly { readonly at: number; readonly end: number; readonly kind: string }[];
}

const kit = readKit('names.json') as {
  written: Written[];
  refused: Refused[];
  read: Read[];
  unread: Unread[];
  brackets: Brackets[];
};

describe('names.json', () => {
  it('holds every kind of vector', () => {
    expect(kit.written.length).toBeGreaterThan(0);
    expect(kit.refused.length).toBeGreaterThan(0);
    expect(kit.read.length).toBeGreaterThan(0);
    expect(kit.unread.length).toBeGreaterThan(0);
    expect(kit.brackets.length).toBeGreaterThan(0);
  });

  it.each(kit.written)('writes $case', (vector) => {
    expect(bracketName(vector.name)).toBe(vector.text);
    expect(identifier(vector.name).text).toBe(vector.text);
    // What is written reads back as the name.
    expect(readName(vector.text)).toEqual({ name: vector.name });
    expect(parseIdentifier(vector.text)).toEqual([vector.name]);
    // A result's field name holds none of a field path's structure, which the result-schema decoder refuses.
    expect(isFieldName(vector.name)).toBe(vector.field);
  });

  it.each(kit.refused)('refuses to write $case by the rule $rule', (vector) => {
    expect(nameRefusal(vector.name)).toBe(vector.rule);
    expect(() => identifier(vector.name)).toThrow(TypeError);
  });

  it.each(kit.read)('reads $case', (vector) => {
    expect(readName(vector.text)).toEqual({ name: vector.name });
    expect(parseIdentifier(vector.text)).toEqual([vector.name]);
  });

  it.each(kit.unread)('refuses to read $case by the rule $rule', (vector) => {
    expect(readName(vector.text)).toEqual({ rule: vector.rule });
    expect(() => parseIdentifier(vector.text)).toThrow(TypeError);
  });

  it.each(kit.brackets)('finds what each [ opens in $case', (vector) => {
    expect(bracketsOf(vector.text)).toEqual(vector.opens.map(({ at, end, kind }) => ({ at, end, kind })));
  });
});
