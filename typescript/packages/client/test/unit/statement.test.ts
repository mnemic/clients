// SPDX-License-Identifier: Apache-2.0
// The mql template binds every interpolated value as a parameter and never splices one into the text.
import { describe, expect, it } from 'vitest';
import { bracketsOf, scanTokens } from '../../src/client/brackets.ts';
import { identifier, int32, mql, parseIdentifier, sameName } from '../../src/index.ts';

describe('mql', () => {
  it('turns each interpolation into a named parameter', () => {
    const minimum = 100;
    const statement = mql`FROM [Shop].[Orders] WHERE [Total] > ${minimum} AND [Status] IN (${'open'}, ${'held'}) SELECT [Id]`;
    expect(statement.text).toBe('FROM [Shop].[Orders] WHERE [Total] > @p1 AND [Status] IN (@p2, @p3) SELECT [Id]');
    expect([...statement.parameters]).toEqual([
      ['p1', 100],
      ['p2', 'open'],
      ['p3', 'held'],
    ]);
  });

  it('never puts a value into the text, whatever the value holds', () => {
    const hostile = "x'; DROP DATABASE [Shop]; --";
    const statement = mql`FROM [Shop].[Users] WHERE [Name] = ${hostile}`;
    expect(statement.text).not.toContain('DROP');
    expect(statement.parameters.get('p1')).toBe(hostile);
  });

  it('composes interpolated statements, renumbering their parameters', () => {
    const filter = mql`[Total] > ${int32(5)} AND [Region] = ${'north'}`;
    const statement = mql`FROM [Shop].[Orders] WHERE ${filter} AND [Id] <> ${7} LIMIT ${10}`;
    expect(statement.text).toBe('FROM [Shop].[Orders] WHERE [Total] > @p1 AND [Region] = @p2 AND [Id] <> @p3 LIMIT @p4');
    expect([...statement.parameters.keys()]).toEqual(['p1', 'p2', 'p3', 'p4']);
  });

  it('keeps string literals, bracketed names and comments as written', () => {
    const statement = mql`FROM [A].[B] -- a comment with ' and [
WHERE [Name] = 'it''s' /* nested /* comment */ ] */ AND [X] = ${1}`;
    expect(statement.text.endsWith('@p1')).toBe(true);
  });

  it('ends a line comment at a CR as well as an LF, so a value on the next line is a parameter', () => {
    expect(mql`FROM [A].[B] -- note\rWHERE [X] = ${1}`.text).toBe('FROM [A].[B] -- note\rWHERE [X] = @p1');
    expect(mql`FROM [A].[B] -- note\r\nWHERE [X] = ${1}`.text).toBe('FROM [A].[B] -- note\r\nWHERE [X] = @p1');
  });

  it.each([
    ['inside a string literal', () => mql`FROM [A].[B] WHERE [Name] = '${'x'}'`],
    ['inside a bracketed name', () => mql`FROM [A].[${'B'}]`],
    ['inside a line comment', () => mql`FROM [A].[B] -- ${1}`],
    ['inside a block comment', () => mql`FROM [A].[B] /* ${1} */`],
    ['inside a block comment that a nested one does not close', () => mql`FROM [A].[B] /* a /* b */ ${1} */`],
    ['touching a name before it', () => mql`FROM [A].[B] LIMIT x${1}`],
    ['touching a name after it', () => mql`FROM [A].[B] LIMIT ${1}x`],
    ['after an @', () => mql`FROM [A].[B] WHERE [X] = @${1}`],
  ])('refuses a value %s', (_, make) => {
    expect(make).toThrow(TypeError);
  });

  it('skips every @pN the template text already uses, so it combines with the application’s own parameters', () => {
    const statement = mql`FROM [A].[B] WHERE [X] = @p2 AND [Y] = ${1} AND [Z] = ${2} AND [W] = @p4 AND [V] = ${3}`;
    expect(statement.text).toBe('FROM [A].[B] WHERE [X] = @p2 AND [Y] = @p1 AND [Z] = @p3 AND [W] = @p4 AND [V] = @p5');
    expect([...statement.parameters.keys()]).toEqual(['p1', 'p3', 'p5']);
    // A name inside a string literal, a bracketed name or a comment is no parameter.
    expect(mql`FROM [A].[@p1] WHERE [X] = '@p1' AND [Y] = ${1} -- @p2`.text).toBe("FROM [A].[@p1] WHERE [X] = '@p1' AND [Y] = @p1 -- @p2");
    expect(mql`FROM [A].[B] WHERE [Y] = ${1} -- @p2\n AND [Z] = ${2} /* @p3 */ AND [W] = ${3}`.text).toBe(
      'FROM [A].[B] WHERE [Y] = @p1 -- @p2\n AND [Z] = @p2 /* @p3 */ AND [W] = @p3',
    );
    const inner = mql`[Y] = @p1 AND [Z] = ${2}`;
    expect(mql`FROM [A].[B] WHERE ${inner} AND [X] = ${1}`.text).toBe('FROM [A].[B] WHERE [Y] = @p1 AND [Z] = @p2 AND [X] = @p3');
  });

  it.each([
    ['@P1', () => mql`FROM [A].[B] WHERE [X] = @P1 AND [Y] = ${1}`, 'FROM [A].[B] WHERE [X] = @P1 AND [Y] = @p1', ['p1']],
    [
      '@P2',
      () => mql`FROM [A].[B] WHERE [X] = @P2 AND [Y] = ${1} AND [Z] = ${2}`,
      'FROM [A].[B] WHERE [X] = @P2 AND [Y] = @p1 AND [Z] = @p2',
      ['p1', 'p2'],
    ],
    [
      '@P1 beside @p1',
      () => mql`FROM [A].[B] WHERE [X] = @P1 AND [W] = @p1 AND [Y] = ${1}`,
      'FROM [A].[B] WHERE [X] = @P1 AND [W] = @p1 AND [Y] = @p2',
      ['p2'],
    ],
  ] as const)(
    'numbers a template whose text uses %s by its exact name, since parameter names are case-sensitive',
    (_, make, text, names) => {
      const statement = make();
      expect(statement.text).toBe(text);
      expect([...statement.parameters.keys()]).toEqual(names);
    },
  );

  it('refuses a template that ends inside a string', () => {
    expect(() => mql`FROM [A].[B] WHERE [X] = 'open`).toThrow(TypeError);
  });

  it('allows a named parameter of its own spelling beside interpolations', () => {
    expect(mql`FROM [A].[B] WHERE [X] = @minimum`.text).toBe('FROM [A].[B] WHERE [X] = @minimum');
  });

  it('reads a bracketed name to the first ] that no other ] follows, every other character standing for itself', () => {
    expect(mql`FROM [x[y].[a'b]]c] WHERE [it''s] = ${1}`.text).toBe("FROM [x[y].[a'b]]c] WHERE [it''s] = @p1");
    expect(mql`FROM [A].[O'Brien] WHERE [Name] = ${'x'}`.text).toBe("FROM [A].[O'Brien] WHERE [Name] = @p1");
    expect(mql`FROM [A].[a]]b] WHERE [a]]] = ${1}`.text).toBe('FROM [A].[a]]b] WHERE [a]]] = @p1');
    // A ' inside a name opens no string, so the ' after the value does, and the template ends inside it.
    expect(() => mql`FROM [a'] ${1} ']`).toThrow(TypeError);
    expect(() => mql`FROM [A].[a]]${1}]`).toThrow(/bracketed name/u);
  });

  it('hides no parameter of its own behind a name holding an apostrophe or a doubled closing bracket', () => {
    expect(mql`FROM [A].[O'Brien] WHERE [X] = @p1 AND [Y] = ${1}`.text).toBe("FROM [A].[O'Brien] WHERE [X] = @p1 AND [Y] = @p2");
    expect(mql`FROM [A].[a]]b] WHERE [X] = @p1 AND [Y] = ${1}`.text).toBe('FROM [A].[a]]b] WHERE [X] = @p1 AND [Y] = @p2');
    expect(mql`FROM [A].[B] WHERE [X] = [@p1] AND [Y] = ${1}`.text).toBe('FROM [A].[B] WHERE [X] = [@p1] AND [Y] = @p1');
  });

  it('places values inside array literals, nested ones and the arrays of array edits', () => {
    const tags = mql`UPDATE [A].[B] SET ([Tags]: [${'a'}, ${'b'}], [Grid]: [[${1}], [ ${2} ]]) WHERE [Id] = ${7}`;
    expect(tags.text).toBe('UPDATE [A].[B] SET ([Tags]: [@p1, @p2], [Grid]: [[@p3], [ @p4 ]]) WHERE [Id] = @p5');
    expect([...tags.parameters.values()]).toEqual(['a', 'b', 1, 2, 7]);
    const edits = mql`UPDATE [A].[B] SET (ALTER [Tags] (APPEND [${'x'}], INSERT [${'y'}, ${'z'}] AT ${0}, REPLACE [${'w'}] AT 1))`;
    expect(edits.text).toBe('UPDATE [A].[B] SET (ALTER [Tags] (APPEND [@p1], INSERT [@p2, @p3] AT @p4, REPLACE [@p5] AT 1))');
    expect(mql`INSERT INTO [A].[B] ([Id]: ${1}, [Notes]: [/* first */ ${'n'}])`.text).toBe(
      'INSERT INTO [A].[B] ([Id]: @p1, [Notes]: [/* first */ @p2])',
    );
    expect(mql`INSERT INTO [A].[B] ([F]: [([K]: ${1}), SUBTYPE [s] ([K]: ${2})])`.text).toBe(
      'INSERT INTO [A].[B] ([F]: [([K]: @p1), SUBTYPE [s] ([K]: @p2)])',
    );
  });

  it.each([
    ['a name after a colon that begins as no value does', () => mql`UPDATE [A].[B] SET ([Copy]: [Src ${1}])`],
    ['a name after a colon and a no-break space', () => mql`UPDATE [A].[B] SET ([Copy]: [\u00a0${1}])`],
    ['a name after a statement verb', () => mql`REPLACE [${'B'}] SET ([X]: 1)`],
    ['an element marker’s place', () => mql`FROM [A].[B] WHERE [Tags][${1}] = 2`],
  ])('refuses a value inside %s', (_, make) => {
    expect(make).toThrow(/bracketed name/u);
  });

  it('reads only the six characters MQL skips as white space between tokens, so any other is a token of its own', () => {
    // After a colon, the rule for what a `[` opens looks past U+0020 and U+0009 to U+000D alone.
    expect(mql`UPDATE [A].[B] SET ([Tags]: \t\v\f[${1}])`.text).toBe('UPDATE [A].[B] SET ([Tags]: \t\v\f[@p1])');
    expect(() => mql`UPDATE [A].[B] SET ([Tags]:\u0085[${1}])`).toThrow(/bracketed name/u);
    expect(() => mql`UPDATE [A].[B] SET ([Tags]:\u00a0[${1}])`).toThrow(/bracketed name/u);
    expect(() => mql`UPDATE [A].[B] SET ([Tags]:\u2028[${1}])`).toThrow(/bracketed name/u);
    expect(() => mql`UPDATE [A].[B] SET ([Tags]:\u3000[${1}])`).toThrow(/bracketed name/u);
    expect(scanTokens('\u00a0FROM [A]').map(({ kind, start, end }) => [kind, start, end])).toEqual([
      ['symbol', 0, 1],
      ['word', 1, 5],
      ['name', 6, 9],
    ]);
    expect(bracketsOf('[X]:\u3000[1]')).toEqual([
      { at: 0, end: 3, kind: 'name' },
      { at: 5, end: 8, kind: 'name' },
    ]);
  });

  it('composes a statement only where its text reads as it does alone', () => {
    // After a colon, [TRUE] is an array, not the field TRUE: the copy is written in parentheses.
    expect(() => mql`UPDATE [A].[B] SET ([Flag]: ${identifier('TRUE')})`).toThrow(/parentheses/u);
    expect(mql`UPDATE [A].[B] SET ([Flag]: (${identifier('TRUE')}))`.text).toBe('UPDATE [A].[B] SET ([Flag]: ([TRUE]))');
    expect(mql`UPDATE [A].[B] SET ([Copy]: ${identifier('Source')})`.text).toBe('UPDATE [A].[B] SET ([Copy]: [Source])');
    // Inside an array, right after its [ or a comma, a [ opens an inner array.
    expect(() => mql`INSERT INTO [A].[B] ([Tags]: [${mql`[x], [y]`}])`).toThrow(TypeError);
    // A - before a composed -1 would open a line comment.
    expect(() => mql`FROM [A].[B] WHERE [X] = 1 -${mql`-1`}`).toThrow(TypeError);
    expect(mql`FROM [A].[B] WHERE [X] = 1 - ${mql`-${1}`}`.text).toBe('FROM [A].[B] WHERE [X] = 1 - -@p1');
    // A composed statement ending in a line comment ends the line it is on.
    expect(() => mql`FROM [A].[B] ${mql`-- note`} WHERE [X] = ${1}`).toThrow(TypeError);
    expect(mql`FROM [A].[B] ${mql`-- note`}\nWHERE [X] = ${1}`.text).toBe('FROM [A].[B] -- note\nWHERE [X] = @p1');
  });
});

describe('identifier', () => {
  it('writes each part as a bracketed name, joined by dots, with no parameter', () => {
    const name = identifier('Shop', 'Products');
    expect(name.text).toBe('[Shop].[Products]');
    expect(name.parameters.size).toBe(0);
    expect(mql`FROM ${identifier('Odd Names', 'Line items')} WHERE ${identifier('unit price')} > ${5}`.text).toBe(
      'FROM [Odd Names].[Line items] WHERE [unit price] > @p1',
    );
  });

  it.each([
    ['x[y', '[x[y]'],
    ["O'Brien", "[O'Brien]"],
    ["it''s", "[it''s]"],
    ['a]b', '[a]]b]'],
    ['a]]b', '[a]]]]b]'],
    ['a]', '[a]]]'],
    ['[open', '[[open]'],
    ["'", "[']"],
    ['ä ö', '[ä ö]'],
    ['a;b--c', '[a;b--c]'],
    [' lead', '[ lead]'],
    ['Core.Billing', '[Core.Billing]'],
  ])('writes %j as %s', (part, text) => {
    expect(identifier(part).text).toBe(text);
    expect(parseIdentifier(text)).toEqual([part]);
  });

  it.each([[''], [' '], ['\u3000\u00a0'], [`a${String.fromCharCode(0)}b`], ['a\ud800b'], ['\udc00']])(
    'refuses %j, which MQL reads as no name',
    (part) => {
      expect(() => identifier(part)).toThrow(TypeError);
    },
  );
});

describe('parseIdentifier', () => {
  it('reads names joined by dots back into their parts', () => {
    expect(parseIdentifier('[Shop].[Products]')).toEqual(['Shop', 'Products']);
    expect(parseIdentifier('[Sales [EU]]].[a]]b]')).toEqual(['Sales [EU]', 'a]b']);
    expect(parseIdentifier('[x]].[y]')).toEqual(['x].[y']);
  });

  it.each([['Shop.Products'], ['[Shop].'], ['[Shop]..[P]'], ['[Shop] .[P]'], ['[]'], ['[ ]'], ['[a]b'], ['']])('refuses %j', (text) => {
    expect(() => parseIdentifier(text)).toThrow(TypeError);
  });
});

describe('sameName', () => {
  it('compares names as MQL does, by Unicode 16.0 and never by the runtime', () => {
    expect(sameName('Straße', 'STRAßE')).toBe(true);
    expect(sameName('ǆ', 'ǅ')).toBe(true);
    // A runtime's full uppercase mapping writes ß as SS; MQL's names keep them apart.
    expect(sameName('Straße', 'STRASSE')).toBe(false);
    expect(sameName('ı', 'I')).toBe(false);
  });
});
