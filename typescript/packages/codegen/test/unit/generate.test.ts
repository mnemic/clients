// SPDX-License-Identifier: Apache-2.0
// The generator offline: the catalog every client's generator is tested on generates the golden file, which MNEMIC_UPDATE_GOLDEN=1
// writes anew, the same catalog in any order generates the same bytes, and selection, naming, quoting and the catalog's own
// mistakes behave as the ADR says.
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';
import { describe, expect, it } from 'vitest';
import { generate, isCurrent, type Catalog, type CatalogCollection, type CatalogField } from '../../src/index.ts';
import { buildTree, type FieldNode } from '../../src/model.ts';
import { docCode, identifierOf, parseName, pascal, propertyName, quote } from '../../src/names.ts';
import { sharedCatalog } from '../support/catalog.ts';
import { loadGenerated } from '../support/load.ts';

/** The catalog every client's generator is tested on, which the Python client records; the golden file is what it generates. */
const fixture = sharedCatalog();
const goldenFile = new URL('../golden/catalog.ts', import.meta.url);
if (process.env['MNEMIC_UPDATE_GOLDEN'] === '1') {
  writeFileSync(goldenFile, generate(fixture), 'utf8');
}
const golden = readFileSync(goldenFile, 'utf8');

/** The syntax errors TypeScript's own parser reports for generated code. */
function syntaxErrors(code: string): string[] {
  const { diagnostics = [] } = ts.transpileModule(code, { reportDiagnostics: true, compilerOptions: { target: ts.ScriptTarget.ESNext } });
  return diagnostics.map((diagnostic) => ts.flattenDiagnosticMessageText(diagnostic.messageText, '\n'));
}

/** The errors the TypeScript compiler reports for generated code, type errors included, against the client's own declarations. */
function typeErrors(code: string): string[] {
  const path = fileURLToPath(new URL('./generated.ts', import.meta.url)).replaceAll('\\', '/');
  const options: ts.CompilerOptions = {
    strict: true,
    noEmit: true,
    skipLibCheck: true,
    target: ts.ScriptTarget.ESNext,
    module: ts.ModuleKind.ESNext,
    moduleResolution: ts.ModuleResolutionKind.Bundler,
    types: [],
  };
  const host = ts.createCompilerHost(options);
  const files = ts.createCompilerHost(options);
  const generated = (name: string): boolean => name.replaceAll('\\', '/') === path;
  host.getSourceFile = (name, version, ...rest) =>
    generated(name) ? ts.createSourceFile(name, code, version, true) : files.getSourceFile(name, version, ...rest);
  host.fileExists = (name) => generated(name) || files.fileExists(name);
  host.readFile = (name) => (generated(name) ? code : files.readFile(name));
  const program = ts.createProgram([path], options, host);
  return ts.getPreEmitDiagnostics(program).map((diagnostic) => {
    const line = diagnostic.file?.getLineAndCharacterOfPosition(diagnostic.start ?? 0).line;
    const where = line === undefined ? '' : `${String(line + 1)}: ${code.split('\n')[line]?.trim() ?? ''}: `;
    return where + ts.flattenDiagnosticMessageText(diagnostic.messageText, '\n');
  });
}

/** Every JSDoc tag TypeScript reads in generated code, such as `deprecated`. */
function docTags(code: string): string[] {
  const file = ts.createSourceFile('generated.ts', code, ts.ScriptTarget.ESNext, true, ts.ScriptKind.TS);
  const tags: string[] = [];
  const visit = (node: ts.Node): void => {
    tags.push(...ts.getJSDocTags(node).map((tag) => tag.tagName.text));
    ts.forEachChild(node, visit);
  };
  visit(file);
  return tags;
}

/**
 * Runs generated code as JavaScript, its import of the client answered by a stand-in whose `rowDecoder` returns the shape it is
 * given, and returns what the module exports.
 */
function load(code: string): Record<string, unknown> {
  return loadGenerated(code, { rowDecoder: (shape: unknown) => shape, metaShape: 'meta' });
}

function field(path: string, type: string, extra: Partial<CatalogField> = {}): CatalogField {
  const name = path.slice(path.lastIndexOf('.') + 1);
  return {
    fieldPath: path,
    subType: null,
    fieldName: name,
    fieldType: type,
    isNullable: false,
    isPrimaryKey: false,
    enumName: null,
    typeName: null,
    arrayElementType: null,
    arrayDimensions: null,
    vectorDimensions: null,
    isPolymorphic: false,
    discriminatorFieldName: null,
    subTypes: [],
    referencedCollection: null,
    isPinned: false,
    isComputed: false,
    ...extra,
  };
}

function collection(name: string, fields: CatalogField[], extra: Partial<CatalogCollection> = {}): CatalogCollection {
  return { name, primaryKey: 'Id', isTemporal: false, discriminator: null, subTypes: [], fields, ...extra };
}

function catalog(collections: CatalogCollection[], extra: Partial<Catalog> = {}): Catalog {
  return { serverVersion: '1.0.0', database: 'db', schemaLevel: 1, collections, enums: [], types: [], ...extra };
}

describe('the golden catalog', () => {
  it('generates the golden file', () => {
    expect(generate(fixture)).toBe(golden);
  });

  it('generates the same bytes whatever order the catalog lists its entries in', () => {
    const shuffled: Catalog = {
      ...fixture,
      collections: [...fixture.collections].reverse(),
      enums: [...fixture.enums].reverse(),
      types: [...fixture.types].reverse(),
    };
    expect(generate(shuffled)).toBe(golden);
  });

  it('leaves the [Mnemic] namespace out unless it is chosen', () => {
    const withSystem = catalog([
      collection('[Mnemic].[Migrations]', [field('Level', 'INT32', { isPrimaryKey: true })]),
      collection('[A].[B]', [field('Id', 'INT32')]),
    ]);
    expect(generate(withSystem)).not.toContain('MnemicMigrations');
    expect(generate(withSystem, { namespaces: ['Mnemic'] })).toContain('export interface MnemicMigrations');
  });

  it('generates the namespaces and collections chosen, with the enums and named types they use', () => {
    const chosen = generate(fixture, { collections: ['[kit].[ORDERS]'] });
    expect(chosen).toContain('export interface KitOrders');
    expect(chosen).not.toContain('KitScalars');
    expect(chosen).not.toContain('BillingStatus');
    const billing = generate(fixture, { namespaces: ['Billing'] });
    expect(billing).toContain('export interface BillingPriced');
    expect(billing).toContain('export const BillingKind');
    expect(billing).toContain('export const Big');
    expect(billing).not.toContain('KitOrders');
    expect(() => generate(fixture, { collections: ['[Kit].[Missing]'] })).toThrow(/no collection/u);
    // A namespace chosen that holds nothing is refused, never left out of the file.
    expect(() => generate(fixture, { namespaces: ['Billing', 'Nowhere'] })).toThrow(/'Nowhere' holds no collection, enum or named type/u);
  });
});

describe('the code', () => {
  it('names a row type and its descriptor alike, and a value of an enum by its underlying type', () => {
    const output = generate(fixture);
    expect(output).toContain('export interface KitOrders {');
    expect(output).toContain('export const KitOrders = {');
    expect(output).toContain('  Huge: 9007199254740993n,');
    expect(output).toContain("  Card: '550e8400-e29b-41d4-a716-446655440000',");
    expect(output).toContain("  'It\\'s refunded': 3,");
  });

  it('types nullable fields with null, arrays of any depth and pinned references by their key', () => {
    const output = generate(fixture);
    expect(output).toContain('  I64: bigint | null;');
    expect(output).toContain('  Matrix: number[][] | null;');
    expect(output).toContain('  Pin: mnemic.PinnedReference<bigint> | null;');
    expect(output).toContain('  Statuses: BillingStatus[] | null;');
  });

  it('parenthesizes a union of object variants inside an array', () => {
    const parts = field('Parts', 'ARRAY', {
      arrayElementType: 'OBJECT',
      arrayDimensions: 1,
      isPolymorphic: true,
      discriminatorFieldName: '_type',
      subTypes: ['a', 'b'],
    });
    const output = generate(
      catalog([
        collection('[A].[B]', [
          field('Id', 'INT32', { isPrimaryKey: true }),
          parts,
          field('Parts[]._type', 'STRING'),
          field('Parts[].X', 'INT32', { subType: 'a' }),
          field('Parts[].Y', 'STRING', { subType: 'b' }),
        ]),
      ]),
    );
    expect(output).toContain("  Parts: ({\n    _type: 'a';\n    X: number;\n  } | {\n    _type: 'b';\n    Y: string;\n  })[];");
  });

  it.each(['}', '{', ')', '(', '>', '<', "'}"])('parenthesizes that union whatever a subtype is named, %j among them', (name) => {
    const parts = field('Parts', 'ARRAY', {
      arrayElementType: 'OBJECT',
      arrayDimensions: 2,
      isPolymorphic: true,
      discriminatorFieldName: '_type',
      subTypes: [name, 'b'],
    });
    const output = generate(
      catalog([collection('[A].[B]', [field('Id', 'INT32', { isPrimaryKey: true }), parts, field('Parts[][]._type', 'STRING')])]),
    );
    expect(output).toContain(`  Parts: ({\n    _type: ${quote(name)};\n  } | {\n    _type: 'b';\n  })[][];`);
    expect(typeErrors(output)).toEqual([]);
  });

  /** Words TypeScript reserves or reads in a type, and keys every object inherits, each of which a catalog may name anything by. */
  const WORDS = [
    'class',
    'new',
    'function',
    'delete',
    'typeof',
    'keyof',
    'readonly',
    'get',
    'set',
    'async',
    'await',
    'yield',
    'let',
    'static',
    'enum',
    'interface',
    'type',
    'namespace',
    'declare',
    'abstract',
    'infer',
    'is',
    'asserts',
    'unique',
    'any',
    'unknown',
    'never',
    'string',
    'number',
    'object',
    'undefined',
    'null',
    'true',
    'constructor',
    'prototype',
    'toString',
    'valueOf',
    'hasOwnProperty',
    'isPrototypeOf',
    '__defineGetter__',
    '__lookupGetter__',
    '__proto__',
  ];

  it('keeps every name a reserved word or an inherited key can be an own property of what it names, and the module compiling', () => {
    const fields = WORDS.map((word) => field(word, 'INT32', { isNullable: true }));
    const subtypeFields = WORDS.map((word) => field(word, 'STRING', { subType: word }));
    const output = generate(
      catalog(
        [
          collection('[A].[Words]', [field('Id', 'INT32', { isPrimaryKey: true }), ...fields, field('K', 'INT32', { enumName: '[E]' })]),
          collection('[A].[Kinds]', [field('_type', 'STRING'), field('Id', 'INT32', { isPrimaryKey: true }), ...subtypeFields], {
            discriminator: '_type',
            subTypes: WORDS,
          }),
          ...WORDS.map((word) => collection(`[${word}]`, [field('Id', 'INT32', { isPrimaryKey: true })])),
          ...WORDS.map((word) => collection(`[${word}].[${word}]`, [field('Id', 'INT32', { isPrimaryKey: true })])),
        ],
        { enums: [{ name: '[E]', underlyingType: 'INT32', values: WORDS.map((word, i) => ({ value: String(i), description: word })) }] },
      ),
    );
    expect(syntaxErrors(output)).toEqual([]);
    expect(typeErrors(output)).toEqual([]);
    const module = load(output);
    interface Shape {
      readonly fields: Record<string, unknown>;
      readonly subtypes: Record<string, Record<string, unknown>>;
    }
    const words = module['AWords'] as { fields: Record<string, string>; decode: Shape };
    expect(Object.keys(words.fields)).toEqual(['Id', ...WORDS, 'K']);
    expect(Object.keys(words.decode.fields)).toEqual(['Id', ...WORDS, 'K', 'Meta']);
    for (const word of WORDS) {
      expect(Object.getOwnPropertyDescriptor(words.fields, word)?.value).toBe(`[${word}]`);
    }
    const values = module['E'] as Record<string, number>;
    expect(Object.keys(values)).toEqual(WORDS);
    WORDS.forEach((word, i) => {
      expect(Object.getOwnPropertyDescriptor(values, word)?.value).toBe(i);
    });
    const kinds = module['AKinds'] as { subtypes: Record<string, Record<string, string>>; decode: Shape };
    expect(Object.keys(kinds.subtypes)).toEqual(WORDS);
    expect(Object.keys(kinds.decode.subtypes)).toEqual(WORDS);
    for (const word of WORDS) {
      expect(Object.getOwnPropertyDescriptor(kinds.subtypes, word)?.value).toEqual({ [word]: `[${word}]` });
      expect(Object.keys(Object.getOwnPropertyDescriptor(kinds.decode.subtypes, word)?.value as object)).toEqual([word]);
    }
  });

  it('gives each entity its own identifier, numbering one that would collide', () => {
    const output = generate(
      catalog([collection('[Kit].[Orders]', [field('Id', 'INT32')]), collection('[KitOrders]', [field('Id', 'INT32')])]),
    );
    expect(output).toContain('export interface KitOrders {');
    expect(output).toContain('export interface KitOrders2 {');
    expect(output).toContain("  '[KitOrders]': KitOrders;");
    expect(output).toContain("  '[Kit].[Orders]': KitOrders2;");
  });

  it('types a collection-level subtype’s extension field as nullable exactly when the catalog declares it so', () => {
    const output = generate(
      catalog([
        collection(
          '[A].[Vehicles]',
          [
            field('_type', 'STRING'),
            field('Id', 'INT32', { isPrimaryKey: true }),
            field('Doors', 'INT32', { subType: 'Car' }),
            field('Gears', 'INT32', { subType: 'Bike', isNullable: true }),
          ],
          { discriminator: '_type', subTypes: ['Car', 'Bike'] },
        ),
      ]),
    );
    expect(output).toContain("      _type: 'Car';\n      Doors: number;");
    expect(output).toContain("      _type: 'Bike';\n      Gears: number | null;");
    expect(output).toContain("subtypes: { Car: { Doors: { type: 'INT32' } }, Bike: { Gears: { type: 'INT32', nullable: true } } },");
    expect(output).toContain("export interface AVehiclesBase {\n  _type: 'Car' | 'Bike';\n  /** The primary key. */\n  Id: number;");
    expect(output).toContain('  Meta: mnemic.RowMeta;\n  Envelope: Uint8Array;\n}');
  });

  it('writes each name into its descriptor by the bracket rule, each ] doubled', () => {
    const output = generate(
      catalog([
        collection('[Sales [EU]]].[a]]b]', [
          field('Id', 'INT32'),
          field("it''s", 'INT32'),
          field("O'Brien", 'INT32'),
          field('x[y', 'INT32'),
        ]),
      ]),
    );
    expect(output).toContain("  name: '[Sales [EU]]].[a]]b]',");
    expect(output).toContain(String.raw`    'it\'\'s': '[it\'\'s]',`);
    expect(output).toContain(String.raw`    'O\'Brien': '[O\'Brien]',`);
    expect(output).toContain(`    'x[y': '[x[y]',`);
    expect(output).toContain('export interface SalesEUAB {');
    expect(() => generate(catalog([collection('[A].[B]', [field('Id', 'INT32'), field(' ', 'INT32')])]))).toThrow(TypeError);
    expect(() => generate(catalog([collection('[A].[B', [field('Id', 'INT32')])]))).toThrow(TypeError);
  });

  it('writes every name into a comment so that it neither ends the comment, nor the line, nor starts a tag', () => {
    const output = generate(
      catalog(
        [
          collection('[A].[x*/y @deprecated z]', [
            field('Id', 'INT32', { isPrimaryKey: true }),
            field('Ref', 'INT32', { referencedCollection: '[R].[p*/q\n@internal]' }),
            field('Kind', 'INT32', { enumName: '[E].[k*/l]' }),
            field('Money', 'OBJECT', { typeName: '[T].[t*/u]' }),
          ]),
          collection(
            '[P].[m*/n]',
            [field('d*/e', 'STRING'), field('Id', 'INT32', { isPrimaryKey: true }), field('V', 'INT32', { subType: 's' })],
            { discriminator: 'd*/e', subTypes: ['s'] },
          ),
          collection('[B].[`tick`]', [field('Id', 'INT32', { isPrimaryKey: true })]),
        ],
        {
          serverVersion: '1.0 export const injected = 1;',
          enums: [{ name: '[E].[k*/l]', underlyingType: 'INT32', values: [{ value: '1', description: 'One' }] }],
          types: [{ name: '[T].[t*/u]', fields: [field('Amount', 'INT32')] }],
        },
      ),
    );
    expect(syntaxErrors(output)).toEqual([]);
    expect(docTags(output)).toEqual([]);
    expect(Object.keys(load(output))).not.toContain('injected');
    expect(output).toContain('/** A row of `[A].[x*\\/y \\@deprecated z]`, as `FROM [A].[x*\\/y \\@deprecated z]` returns it. */');
    expect(output).toContain('  /** References `[R].[p*\\/q \\@internal]`. */');
    expect(output).toContain('/** `[E].[k*\\/l]`, an enum of INT32 values');
    expect(output).toContain('/** `[T].[t*\\/u]`, a named type');
    expect(output).toContain('told apart by `d*\\/e`. */');
    expect(output).toContain('/** A row of ``[B].[`tick`]``, as ``FROM [B].[`tick`]`` returns it. */');
    expect(docCode('`a`')).toBe('`` `a` ``');
    expect(docCode(' a ')).toBe('`  a  `');
    expect(docCode('a\r\nb')).toBe('`a b`');
  });

  it('names no entity after a global the generated code calls', () => {
    const output = generate(
      catalog(
        [
          collection('[Things]', [field('Id', 'INT32', { isPrimaryKey: true }), field('K', 'INT32', { enumName: '[Object]' })]),
          collection('[Object]', [field('Id', 'INT32', { isPrimaryKey: true })]),
        ],
        { enums: [{ name: '[Object]', underlyingType: 'INT32', values: [{ value: '1', description: 'One' }] }] },
      ),
    );
    expect(output).toContain('export const Object2 = {');
    expect(output).toContain("K: { type: 'INT32', values: Object.values(Object2) }");
    expect(output).toContain('export interface Object3 {');
    expect(syntaxErrors(output)).toEqual([]);
    const module = load(output);
    expect(module['Object2']).toEqual({ One: 1 });
    expect((module['Things'] as { decode: { fields: Record<string, unknown> } }).decode.fields['K']).toEqual({
      type: 'INT32',
      values: [1],
    });
  });

  it('keeps a field, subtype or member named __proto__ an own property of every object it writes', () => {
    const module = load(
      generate(
        catalog(
          [
            collection('[A].[B]', [
              field('__proto__', 'STRING'),
              field('Id', 'INT32', { isPrimaryKey: true }),
              field('K', 'INT32', { enumName: '[E]' }),
              field('Part', 'OBJECT', { isPolymorphic: true, discriminatorFieldName: '_type', subTypes: ['__proto__'] }),
              field('Part._type', 'STRING'),
              field('Part.X', 'INT32', { subType: '__proto__' }),
            ]),
            collection(
              '[A].[P]',
              [
                field('_type', 'STRING'),
                field('Id', 'INT32', { isPrimaryKey: true }),
                field('__proto__', 'INT32', { subType: '__proto__' }),
              ],
              { discriminator: '_type', subTypes: ['__proto__'] },
            ),
          ],
          { enums: [{ name: '[E]', underlyingType: 'INT32', values: [{ value: '1', description: '__proto__' }] }] },
        ),
      ),
    );
    interface Shape {
      readonly fields: Record<string, Shape>;
      readonly subtypes: Record<string, Record<string, Shape>>;
    }
    const plain = module['AB'] as { fields: Record<string, string>; decode: Shape };
    expect(Object.keys(plain.fields)).toEqual(['__proto__', 'Id', 'K', 'Part']);
    expect(plain.fields['__proto__']).toBe('[__proto__]');
    expect(Object.keys(plain.decode.fields)).toEqual(['__proto__', 'Id', 'K', 'Part', 'Meta']);
    expect(Object.keys(plain.decode.fields['Part']?.subtypes ?? {})).toEqual(['__proto__']);
    expect(Object.keys(module['E'] as object)).toEqual(['__proto__']);
    const polymorphic = module['AP'] as { subtypes: Record<string, Record<string, string>>; decode: Shape };
    expect(Object.keys(polymorphic.subtypes)).toEqual(['__proto__']);
    expect(Object.keys(polymorphic.subtypes['__proto__'] ?? {})).toEqual(['__proto__']);
    expect(Object.keys(polymorphic.decode.subtypes['__proto__'] ?? {})).toEqual(['__proto__']);
  });

  it('makes identifiers and bare properties only of what TypeScript reads as one, the same on every runtime', () => {
    const output = generate(
      catalog([
        // ƛ gained its uppercase U+A7DC in Unicode 16.0, Ᲊ is of 16.0 and 𐥀 of 17.0, none of which TypeScript reads in a name.
        collection('[A].[ƛx]', [field('Id', 'INT32', { isPrimaryKey: true }), field('Ᲊa', 'INT32'), field('\u{10940}b', 'INT32')]),
        collection('[\u{10940}x]', [field('Id', 'INT32', { isPrimaryKey: true })]),
        collection('[हिन्दी].[ঠিকানা]', [field('Id', 'INT32', { isPrimaryKey: true }), field('नाम', 'STRING')]),
        collection('[ßa].[́b]', [field('Id', 'INT32', { isPrimaryKey: true })]),
      ]),
    );
    expect(syntaxErrors(output)).toEqual([]);
    expect(output).toContain('export interface Aƛx {');
    expect(output).toContain("  'Ᲊa': number;");
    expect(output).toContain("  '\u{10940}b': number;");
    expect(output).toContain('export interface X {');
    expect(output).toContain('export interface हिन्दीঠিকানা {');
    expect(output).toContain('  नाम: string;');
    expect(output).toContain('export interface ßáb {');
    expect(pascal('ɤx')).toBe('ɤx');
    expect(pascal('ǆungla')).toBe('Ǆungla');
    expect(pascal('́b')).toBe('_́b');
  });

  it('compares names as MQL does, by Unicode 16.0 rather than the runtime’s case mapping', () => {
    const streets = catalog(
      [
        collection('[Straße].[A]', [field('Id', 'INT32'), field('S', 'INT32', { enumName: '[straße].[KIND]' })]),
        collection('[STRASSE].[A]', [field('Id', 'INT32')]),
      ],
      {
        enums: [
          { name: '[Straße].[Kind]', underlyingType: 'INT32', values: [{ value: '1', description: 'One' }] },
          { name: '[STRASSE].[Kind]', underlyingType: 'INT32', values: [{ value: '2', description: 'Two' }] },
        ],
      },
    );
    const chosen = generate(streets, { namespaces: ['STRAßE'] });
    expect(chosen).toContain('export interface StraßeA {');
    expect(chosen).not.toContain('STRASSEA');
    expect(chosen).toContain('  One: 1,');
    expect(chosen).not.toContain('  Two: 2,');
    expect(generate(streets, { collections: ['[strasse].[a]'] })).toContain('export interface STRASSEA {');
  });

  it('refuses a catalog that names a type it does not know or an enum it does not list', () => {
    expect(() => generate(catalog([collection('[A].[B]', [field('Id', 'HYPERINT')])]))).toThrow(/does not know/u);
    expect(() => generate(catalog([collection('[A].[B]', [field('Id', 'INT32', { enumName: '[Gone]' })])]))).toThrow(/does not list/u);
    const withEnum = (underlyingType: string, values: { value: string; description: string }[]): Catalog =>
      catalog([collection('[A].[B]', [field('Id', 'INT32'), field('E', 'INT32', { enumName: '[E]' })])], {
        enums: [{ name: '[E]', underlyingType, values }],
      });
    expect(() => generate(withEnum('GUID', [{ value: 'not a guid', description: 'X' }]))).toThrow(/no GUID/u);
    expect(() => generate(withEnum('HYPERINT', []))).toThrow(/does not know/u);
  });
});

describe('the field tree', () => {
  it('puts nested object, array-element and subtype fields under their parents', () => {
    const tree = buildTree([
      field('Grid', 'ARRAY', { arrayElementType: 'OBJECT', arrayDimensions: 2 }),
      field('Grid[][].X', 'INT32'),
      field('Part', 'OBJECT', { isPolymorphic: true, subTypes: ['s'] }),
      field('Part.Power', 'INT32'),
      field('Part.Eff', 'DECIMAL', { subType: 's' }),
      field('Extra', 'INT32', { subType: 'car' }),
    ]);
    expect(tree.fields.map((n) => n.field.fieldName)).toEqual(['Grid', 'Part']);
    expect(tree.fields[0]?.children.map((n) => n.field.fieldName)).toEqual(['X']);
    expect(tree.fields[1]?.extensions.get('s')?.map((n) => n.field.fieldName)).toEqual(['Eff']);
    expect(tree.extensions.get('car')?.map((n) => n.field.fieldName)).toEqual(['Extra']);
  });

  it('keeps apart a base field and a subtype’s field whose subtype and path the ] in their names make read alike', () => {
    const tree = buildTree([
      field('x]y', 'OBJECT'),
      field('y', 'OBJECT', { subType: ']x' }),
      field('x]y.W', 'INT32'),
      field('y.Z', 'INT32', { subType: ']x' }),
    ]);
    expect(tree.fields.map((n) => n.field.fieldName)).toEqual(['x]y']);
    expect(tree.fields[0]?.children.map((n) => n.field.fieldName)).toEqual(['W']);
    expect(tree.extensions.get(']x')?.[0]?.children.map((n) => n.field.fieldName)).toEqual(['Z']);
  });

  /**
   * The fields of `[P].[V]` as a live server lists them, for `[Id] INT32 PRIMARY KEY, [Part] OBJECT ([Power] INT32) WITH SUBTYPE
   * [solar] ([Eff] OBJECT ([A] INT32, [B] OBJECT ([C] INT32)))` and a collection subtype `[car]` of `[Addr] OBJECT ([City] STRING,
   * [Geo] OBJECT ([Lat] FLOAT64))`, `[Parts] ARRAY OBJECT ([X] INT32)` and `[Inner] OBJECT ([K] INT32) WITH SUBTYPE [k1] ([Q]
   * INT32)`: a subtype's field and every field nested in it carry the subtype.
   */
  const SUBTYPE_OBJECTS: CatalogField[] = [
    field('_type', 'STRING'),
    field('Id', 'INT32', { isPrimaryKey: true }),
    field('Part', 'OBJECT', { isNullable: true, isPolymorphic: true, discriminatorFieldName: '_type', subTypes: ['solar'] }),
    field('Part.Power', 'INT32', { isNullable: true }),
    field('Part._type', 'STRING'),
    field('Part.Eff', 'OBJECT', { subType: 'solar', isNullable: true }),
    field('Part.Eff.A', 'INT32', { subType: 'solar', isNullable: true }),
    field('Part.Eff.B', 'OBJECT', { subType: 'solar', isNullable: true }),
    field('Part.Eff.B.C', 'INT32', { subType: 'solar', isNullable: true }),
    field('Addr', 'OBJECT', { subType: 'car', isNullable: true }),
    field('Addr.City', 'STRING', { subType: 'car', isNullable: true }),
    field('Addr.Geo', 'OBJECT', { subType: 'car', isNullable: true }),
    field('Addr.Geo.Lat', 'FLOAT64', { subType: 'car', isNullable: true }),
    field('Parts', 'ARRAY', { subType: 'car', isNullable: true, arrayElementType: 'OBJECT', arrayDimensions: 1 }),
    field('Parts[].X', 'INT32', { subType: 'car', isNullable: true }),
    field('Inner', 'OBJECT', { subType: 'car', isNullable: true, isPolymorphic: true, discriminatorFieldName: '_type', subTypes: ['k1'] }),
    field('Inner.K', 'INT32', { subType: 'car', isNullable: true }),
    field('Inner._type', 'STRING', { subType: 'car' }),
    field('Inner.Q', 'INT32', { subType: 'k1', isNullable: true }),
  ];

  it('puts the fields nested in a subtype’s field under it, and a polymorphic field’s own subtypes’ fields beside', () => {
    const tree = buildTree(SUBTYPE_OBJECTS);
    const names = (nodes: readonly FieldNode[] | undefined): string[] => (nodes ?? []).map((n) => n.field.fieldName);
    expect(names(tree.fields)).toEqual(['_type', 'Id', 'Part']);
    const part = tree.fields[2];
    expect(names(part?.children)).toEqual(['Power', '_type']);
    const eff = part?.extensions.get('solar')?.[0];
    expect(names(part?.extensions.get('solar'))).toEqual(['Eff']);
    expect(names(eff?.children)).toEqual(['A', 'B']);
    expect(names(eff?.children[1]?.children)).toEqual(['C']);
    const car = tree.extensions.get('car');
    expect(names(car)).toEqual(['Addr', 'Parts', 'Inner']);
    expect(names(car?.[0]?.children)).toEqual(['City', 'Geo']);
    expect(names(car?.[0]?.children[1]?.children)).toEqual(['Lat']);
    expect(names(car?.[1]?.children)).toEqual(['X']);
    expect(names(car?.[2]?.children)).toEqual(['K', '_type']);
    expect(names(car?.[2]?.extensions.get('k1'))).toEqual(['Q']);
    for (const node of [eff, car?.[0], car?.[1]]) {
      expect(node?.extensions.size).toBe(0);
    }
  });

  it('types and shapes the objects a subtype’s fields hold with their nested fields', () => {
    const output = generate(catalog([collection('[P].[V]', SUBTYPE_OBJECTS, { discriminator: '_type', subTypes: ['car'] })]));
    expect(output).toContain(
      '      Addr: {\n        City: string | null;\n        Geo: {\n          Lat: number | null;\n        } | null;\n      } | null;',
    );
    expect(output).toContain('      Parts: {\n        X: number | null;\n      }[] | null;');
    expect(output).toContain(
      "  Part: {\n    Power: number | null;\n    _type: 'solar';\n    Eff: {\n      A: number | null;\n      B: {\n        C: number | null;\n      } | null;\n    } | null;\n  } | null;",
    );
    expect(output).toContain("      Inner: {\n        K: number | null;\n        _type: 'k1';\n        Q: number | null;\n      } | null;");
    expect(output).toContain(
      "Addr: { type: 'OBJECT', nullable: true, fields: { City: { type: 'STRING', nullable: true }, Geo: { type: 'OBJECT', nullable: true, fields: { Lat: { type: 'FLOAT64', nullable: true } } } } }",
    );
    expect(typeErrors(output)).toEqual([]);
  });

  it('refuses a field listed before its parent, or under the wrong number of array levels', () => {
    expect(() => buildTree([field('A.B', 'INT32')])).toThrow(/before its parent/u);
    expect(() => buildTree([field('A', 'ARRAY', { arrayElementType: 'OBJECT', arrayDimensions: 2 }), field('A[].B', 'INT32')])).toThrow(
      /array level/u,
    );
  });

  it.each([
    ['a subtype’s field under an object that is not polymorphic', [field('A', 'OBJECT'), field('A.B', 'INT32', { subType: 's' })]],
    [
      'a field of a subtype its polymorphic parent does not declare',
      [field('A', 'OBJECT', { isPolymorphic: true, subTypes: ['s'] }), field('A.B', 'INT32', { subType: 't' })],
    ],
    ['a base field under a subtype’s field', [field('A', 'OBJECT', { subType: 's' }), field('A.B', 'INT32')]],
  ])('refuses %s, which no type it writes would hold', (_, fields) => {
    expect(() => buildTree(fields)).toThrow(TypeError);
  });
});

describe('names', () => {
  it('read MQL names and make identifiers of them', () => {
    expect(parseName('[Kit].[Orders]')).toEqual({ namespace: 'Kit', name: 'Orders' });
    expect(parseName('[Big]')).toEqual({ namespace: '', name: 'Big' });
    expect(parseName('[Sales [EU]]].[a]]b]')).toEqual({ namespace: 'Sales [EU]', name: 'a]b' });
    expect(parseName('[x]].[y]')).toEqual({ namespace: '', name: 'x].[y' });
    expect(() => parseName('Kit.Orders')).toThrow(TypeError);
    expect(() => parseName('[A].[B].[C]')).toThrow(TypeError);
    expect(identifierOf('[Odd Names].[Line items]')).toBe('OddNamesLineItems');
    expect(identifierOf('[2024].[3rd quarter]')).toBe('_20243rdQuarter');
    expect(pascal('åsa-öberg')).toBe('ÅsaÖberg');
    expect(pascal('---')).toBe('Unnamed');
  });

  it('quote what is no identifier, and escape what a string literal cannot hold', () => {
    expect(propertyName('Total')).toBe('Total');
    expect(propertyName('unit price')).toBe("'unit price'");
    expect(propertyName('2nd')).toBe("'2nd'");
    expect(quote("it's \\ a\nb ")).toBe("'it\\'s \\\\ a\\nb\\u2028'");
  });
});

describe('isCurrent', () => {
  it('tells a current file from a stale or missing one', async () => {
    const directory = await mkdtemp(join(tmpdir(), 'mnemic-codegen-'));
    try {
      const path = join(directory, 'db.ts');
      expect(await isCurrent(path, 'x')).toBe(false);
      await writeFile(path, 'x', 'utf8');
      expect(await isCurrent(path, 'x')).toBe(true);
      expect(await isCurrent(path, 'y')).toBe(false);
    } finally {
      await rm(directory, { recursive: true, force: true });
    }
  });
});
