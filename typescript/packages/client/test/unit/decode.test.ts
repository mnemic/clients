// SPDX-License-Identifier: Apache-2.0
// The decoders generated models and an application's own types decode through (conventions.md#decoding-rows-into-models): a
// column fills the field of its name as MQL compares names, a row whose every column has its field's exact name is returned as it
// is and any other as a copy keyed by the model's names, and a row of another shape is refused at its first difference, naming
// where: the discriminator, then the columns in the row's order, then the first missing field, then the values in the model's
// order, depth first.
import { describe, expect, it } from 'vitest';
import {
  DateTime,
  Decimal,
  MnemicRowShapeError,
  metaShape,
  PinnedReference,
  rowDecoder,
  type FieldShape,
  type MqlObject,
  type RowShape,
} from '../../src/index.ts';

const META = {
  ValidFrom: null,
  ValidTo: null,
  Revision: 1n,
  CreatedBy: null,
  Sealed: false,
  CreatedAt: DateTime.parse('2024-06-15T08:30:00.0000000+00:00'),
  SchemaVersion: 1,
};

const ORDERS: RowShape = {
  fields: {
    Id: { type: 'GUID' },
    Count: { type: 'INT32' },
    Big: { type: 'INT64', nullable: true },
    Total: { type: 'DECIMAL' },
    Lines: { type: 'ARRAY', nullable: true, element: { type: 'OBJECT', fields: { Sku: { type: 'STRING' }, Qty: { type: 'INT16' } } } },
    Pin: { type: 'INT64', pinned: true, nullable: true },
    Embedding: { type: 'VECTOR', dimensions: 2, nullable: true },
    Meta: metaShape,
  },
};

function order(overrides: MqlObject = {}): MqlObject {
  return {
    Id: '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13',
    Count: 3,
    Big: null,
    Total: Decimal.parse('12.50'),
    Lines: [{ Sku: 'A-1', Qty: 2 }],
    Pin: new PinnedReference(7n, 1n),
    Embedding: Float32Array.of(1, 2),
    Meta: META,
    ...overrides,
  };
}

const VEHICLES: RowShape = {
  fields: { _type: { type: 'STRING' }, Id: { type: 'INT32' }, Meta: metaShape, Envelope: { type: 'BYTES' } },
  discriminator: '_type',
  subtypes: { Car: { Doors: { type: 'INT32', nullable: true } }, Bike: {} },
};

describe('a row decoder', () => {
  const decode = rowDecoder<MqlObject>(ORDERS);

  it('returns a row of its shape as it is', () => {
    const row = order();
    expect(decode(row)).toBe(row);
    expect(decode(order({ Big: 9007199254740993n, Lines: null, Pin: null, Embedding: null }))).toBeDefined();
  });

  it.each([
    ['a missing column', (row: MqlObject) => delete row['Count'], 'row.Count'],
    ['an extra column', (row: MqlObject) => (row['Extra'] = 1), 'row.Extra'],
    ['NULL where the field is not nullable', (row: MqlObject) => (row['Total'] = null), 'row.Total'],
    ['a number where an INT64 is', (row: MqlObject) => (row['Big'] = 5), 'row.Big'],
    ['a fraction where an INT32 is', (row: MqlObject) => (row['Count'] = 1.5), 'row.Count'],
    ['an INT32 out of range', (row: MqlObject) => (row['Count'] = 2 ** 31), 'row.Count'],
    ['text that is no GUID', (row: MqlObject) => (row['Id'] = 'x'), 'row.Id'],
    ['a string where a DECIMAL is', (row: MqlObject) => (row['Total'] = '12.50'), 'row.Total'],
    ['an element of another shape', (row: MqlObject) => (row['Lines'] = [{ Sku: 'A-1' }]), 'row.Lines[0].Qty'],
    ['a NULL element', (row: MqlObject) => (row['Lines'] = [null]), 'row.Lines[0]'],
    ['a key where a pin is', (row: MqlObject) => (row['Pin'] = 7n), 'row.Pin'],
    ['a pin of another key type', (row: MqlObject) => (row['Pin'] = new PinnedReference('7', 1n)), 'row.Pin.id'],
    ['a vector of other dimensions', (row: MqlObject) => (row['Embedding'] = Float32Array.of(1)), 'row.Embedding'],
    ['a Meta of another shape', (row: MqlObject) => (row['Meta'] = { ...META, Revision: 1 }), 'row.Meta.Revision'],
  ])('refuses %s, naming where', (_, change, path) => {
    const row = order();
    change(row);
    let error: unknown = null;
    try {
      decode(row);
    } catch (thrown) {
      error = thrown;
    }
    expect(error).toBeInstanceOf(MnemicRowShapeError);
    expect(error).toBeInstanceOf(TypeError);
    expect((error as MnemicRowShapeError).path).toBe(path);
  });

  it('decodes a polymorphic row by its subtype, the subtype’s fields only', () => {
    const vehicles = rowDecoder<MqlObject>(VEHICLES);
    const car = { _type: 'Car', Id: 1, Meta: META, Envelope: Uint8Array.of(1), Doors: 4 };
    expect(vehicles(car)).toBe(car);
    expect(vehicles({ ...car, Doors: null })).toBeDefined();
    expect(vehicles({ _type: 'bike', Id: 2, Meta: META, Envelope: Uint8Array.of(1) })).toBeDefined();
    expect(() => vehicles({ _type: 'Bike', Id: 2, Meta: META, Envelope: Uint8Array.of(1), Doors: 4 })).toThrow(MnemicRowShapeError);
    expect(() => vehicles({ _type: 'Boat', Id: 3, Meta: META, Envelope: Uint8Array.of(1) })).toThrow(MnemicRowShapeError);
    expect(() => vehicles({ ...car, Envelope: null })).toThrow(MnemicRowShapeError);
  });

  it('decodes a polymorphic object field by its discriminator', () => {
    const parts = rowDecoder<MqlObject>({
      fields: {
        Part: {
          type: 'OBJECT',
          nullable: true,
          fields: { _type: { type: 'STRING' }, Power: { type: 'INT32', nullable: true } },
          discriminator: '_type',
          subtypes: { solar: { Efficiency: { type: 'DECIMAL', nullable: true } }, wind: { Blades: { type: 'INT32' } } },
        },
      },
    });
    expect(parts({ Part: { _type: 'wind', Power: 3, Blades: 3 } })).toBeDefined();
    expect(parts({ Part: null })).toBeDefined();
    expect(() => parts({ Part: { _type: 'wind', Power: 3, Blades: null } })).toThrow(MnemicRowShapeError);
    expect(() => parts({ Part: { _type: 'solar', Power: 3, Blades: 3 } })).toThrow(MnemicRowShapeError);
  });

  it('refuses an enum value no member names, in a field and in an array', () => {
    const statuses = rowDecoder<MqlObject>({
      fields: {
        Status: { type: 'INT32', values: [1, 2] },
        Kinds: { type: 'ARRAY', element: { type: 'GUID', values: ['550e8400-e29b-41d4-a716-446655440000'] } },
      },
    });
    expect(statuses({ Status: 2, Kinds: ['550e8400-e29b-41d4-a716-446655440000'] })).toBeDefined();
    expect(() => statuses({ Status: 3, Kinds: [] })).toThrow(MnemicRowShapeError);
    expect(() => statuses({ Status: 1, Kinds: ['6ba7b810-9dad-11d1-80b4-00c04fd430c8'] })).toThrow(MnemicRowShapeError);
  });

  it('finds columns by name, whatever order the row holds them in', () => {
    const row = order();
    const reversed = Object.fromEntries(Object.entries(row).reverse());
    expect(decode(reversed)).toBe(reversed);
  });

  it('refuses what is no row', () => {
    expect(() => decode(null as unknown as MqlObject)).toThrow(MnemicRowShapeError);
  });

  it('refuses a column that is undefined, which is no value and no NULL', () => {
    expect(() => decode(order({ Big: undefined as unknown as null }))).toThrow(MnemicRowShapeError);
  });
});

describe('a row decoder over arrays', () => {
  const lists = rowDecoder<MqlObject>({
    fields: {
      Tags: { type: 'ARRAY', element: { type: 'STRING' } },
      Grid: { type: 'ARRAY', nullable: true, element: { type: 'ARRAY', element: { type: 'INT32' } } },
    },
  });

  it('returns an empty array as it is, never as NULL, and a NULL array as NULL, never as empty', () => {
    const row = { Tags: [], Grid: null };
    expect(lists(row)).toBe(row);
    expect(row).toEqual({ Tags: [], Grid: null });
    const empty = { Tags: ['a'], Grid: [[], [1]] };
    expect(lists(empty)).toBe(empty);
    expect(empty).toEqual({ Tags: ['a'], Grid: [[], [1]] });
  });

  it.each([
    ['NULL in an array that is not nullable', { Tags: null, Grid: null }, 'row.Tags'],
    ['a NULL element', { Tags: ['a', null], Grid: null }, 'row.Tags[1]'],
    ['an undefined element', { Tags: [undefined], Grid: null }, 'row.Tags[0]'],
    ['a hole in a sparse array', { Tags: new Array<string>(1), Grid: null }, 'row.Tags[0]'],
    ['a NULL inner array', { Tags: [], Grid: [null] }, 'row.Grid[0]'],
    ['a NULL element of an inner array', { Tags: [], Grid: [[1, null]] }, 'row.Grid[0][1]'],
  ])('refuses %s, naming where', (_, row, path) => {
    let error: unknown = null;
    try {
      lists(row);
    } catch (thrown) {
      error = thrown;
    }
    expect(error).toBeInstanceOf(MnemicRowShapeError);
    expect((error as MnemicRowShapeError).path).toBe(path);
  });

  // An element is never NULL, so a shape whose element may be is refused when its decoder is made, at every depth and in every shape.
  // @ts-expect-error An element's shape is never nullable.
  const scalars: FieldShape = { type: 'ARRAY', element: { type: 'STRING', nullable: true } };
  // @ts-expect-error An element's shape is never nullable.
  const inner: FieldShape = { type: 'ARRAY', element: { type: 'ARRAY', element: { type: 'INT32', nullable: true } } };
  // @ts-expect-error An element's shape is never nullable.
  const arrays: FieldShape = { type: 'ARRAY', element: { type: 'ARRAY', nullable: true, element: { type: 'INT32' } } };
  // @ts-expect-error An element's shape is never nullable.
  const pins: FieldShape = { type: 'ARRAY', element: { type: 'INT64', pinned: true, nullable: true } };
  // @ts-expect-error An element's shape is never nullable.
  const objects: FieldShape = { type: 'ARRAY', element: { type: 'OBJECT', nullable: true, fields: {} } };
  const nested: FieldShape = { type: 'OBJECT', fields: { Inner: scalars } };

  it.each([
    ['an array of scalars', { fields: { Tags: scalars } }],
    ['an inner array', { fields: { Grid: inner } }],
    ['an array of arrays', { fields: { Grid: arrays } }],
    ['an array of pins', { fields: { Pins: pins } }],
    ['an array of objects', { fields: { Lines: objects } }],
    ['an array in an object', { fields: { Part: nested } }],
    ['an array in an element object', { fields: { Parts: { type: 'ARRAY', element: { type: 'OBJECT', fields: { Tags: scalars } } } } }],
    [
      'an array in a subtype’s field',
      { fields: { _type: { type: 'STRING' } }, discriminator: '_type', subtypes: { Car: { Tags: scalars } } },
    ],
    [
      'an array in a polymorphic object’s subtype',
      {
        fields: {
          Part: { type: 'OBJECT', fields: { _type: { type: 'STRING' } }, discriminator: '_type', subtypes: { solar: { Tags: scalars } } },
        },
      },
    ],
  ] satisfies [string, RowShape][])('refuses a nullable element of %s when it is made', (_, shape) => {
    expect(() => rowDecoder<MqlObject>(shape)).toThrow(TypeError);
    expect(() => rowDecoder<MqlObject>(shape)).not.toThrow(MnemicRowShapeError);
  });
});

/** The row with one column renamed in its place, so the row keeps its order of columns. */
function renamed(row: MqlObject, from: string, to: string): MqlObject {
  return Object.fromEntries(Object.entries(row).map(([name, value]) => [name === from ? to : name, value]));
}

/** The row without some of its columns. */
function without(row: MqlObject, ...names: string[]): MqlObject {
  return Object.fromEntries(Object.entries(row).filter(([name]) => !names.includes(name)));
}

/** What the decoder refuses a row with: the error, which names where the row differs. */
function refusal(decode: (row: object) => unknown, row: object): MnemicRowShapeError {
  try {
    decode(row);
  } catch (thrown) {
    expect(thrown).toBeInstanceOf(MnemicRowShapeError);
    return thrown as MnemicRowShapeError;
  }
  throw new Error('The row decoded.');
}

function car(overrides: MqlObject = {}): MqlObject {
  return { _type: 'Car', Id: 1, Meta: META, Envelope: Uint8Array.of(1), Doors: 4, ...overrides };
}

describe('a row decoder matching names as MQL compares them', () => {
  const decode = rowDecoder<MqlObject>(ORDERS);
  const vehicles = rowDecoder<MqlObject>(VEHICLES);

  it('fills a field from a column of its name in another case, keyed by the model’s name in a copy that keeps the row’s order', () => {
    const row = renamed(order(), 'Count', 'count');
    const decoded = decode(row);
    expect(decoded).not.toBe(row);
    expect(decoded).toEqual(order());
    expect(Object.keys(decoded)).toEqual(Object.keys(order()));
    expect(decoded['Total']).toBe(row['Total']);
    expect(Object.keys(row)).toContain('count');
  });

  it('keys an object’s and an array element’s fields by the model’s names at any depth, copying only what it re-keys', () => {
    const row = order({ Lines: [{ Qty: 2, sKU: 'A-1' }], Meta: renamed(META, 'Revision', 'revision') });
    const decoded = decode(row);
    expect(decoded['Lines']).toEqual([{ Qty: 2, Sku: 'A-1' }]);
    expect(Object.keys((decoded['Lines'] as MqlObject[])[0] ?? {})).toEqual(['Qty', 'Sku']);
    expect(decoded['Meta']).toEqual(META);
    expect(decoded['Id']).toBe(row['Id']);
    expect(row['Lines']).toEqual([{ Qty: 2, sKU: 'A-1' }]);
    const exact = order({
      Lines: [
        { Sku: 'A-1', Qty: 2 },
        { sku: 'B-2', Qty: 1 },
      ],
    });
    const lines = decode(exact)['Lines'] as MqlObject[];
    expect(lines[0]).toBe((exact['Lines'] as MqlObject[])[0]);
    expect(lines[1]).toEqual({ Sku: 'B-2', Qty: 1 });
  });

  it('finds a polymorphic row’s discriminator and its subtype’s own fields by the comparison', () => {
    const row = { _TYPE: 'car', id: 1, Meta: META, ENVELOPE: Uint8Array.of(1), doors: 4 };
    expect(vehicles(row)).toEqual({ _type: 'car', Id: 1, Meta: META, Envelope: Uint8Array.of(1), Doors: 4 });
    const parts = rowDecoder<MqlObject>({
      fields: {
        Part: {
          type: 'OBJECT',
          fields: { _type: { type: 'STRING' }, Power: { type: 'INT32' } },
          discriminator: '_type',
          subtypes: { wind: { Blades: { type: 'INT32' } } },
        },
      },
    });
    expect(parts({ part: { _Type: 'WIND', power: 3, BLADES: 3 } })).toEqual({ Part: { _type: 'WIND', Power: 3, Blades: 3 } });
  });

  it('takes the discriminator of exactly its name, or else the first column of its name by the comparison', () => {
    const exact = refusal(vehicles, { _TYPE: 'Boat', _type: 'Car', Id: 1, Meta: META, Envelope: Uint8Array.of(1), Doors: 4 });
    expect(exact.path).toBe('row._type');
    expect(exact.message).toContain('_TYPE');
    const first = refusal(vehicles, { _TYPE: 'Car', _Type: 'Boat', Id: 1, Meta: META, Envelope: Uint8Array.of(1), Doors: 4 });
    expect(first.path).toBe('row._Type');
    expect(first.message).toContain('_TYPE');
  });

  it('compares by Unicode 16.0’s mappings in its own table, never the runtime’s case functions', () => {
    expect(rowDecoder<MqlObject>({ fields: { ǅ: { type: 'INT32' } } })({ ǆ: 1 })).toEqual({ ǅ: 1 });
    expect(refusal(rowDecoder<MqlObject>({ fields: { Straße: { type: 'STRING' } } }), { STRASSE: 'x' }).path).toBe('row.STRASSE');
    expect(refusal(rowDecoder<MqlObject>({ fields: { Id: { type: 'INT32' } } }), { ıd: 1 }).path).toBe('row.ıd');
    expect(rowDecoder<MqlObject>({ fields: { ß: { type: 'STRING' }, SS: { type: 'STRING' } } })({ ß: 'a', ss: 'b' })).toEqual({
      ß: 'a',
      SS: 'b',
    });
  });

  it('keeps a field named __proto__ an own field of the copy', () => {
    const decoded = rowDecoder<MqlObject>({ fields: { ['__proto__']: { type: 'INT32' }, Id: { type: 'INT32' } } })(
      JSON.parse('{"__PROTO__": 1, "id": 2}') as MqlObject,
    );
    expect(Object.keys(decoded)).toEqual(['__proto__', 'Id']);
    expect(Object.getPrototypeOf(decoded)).toBe(Object.prototype);
  });
});

describe('a row decoder giving each field one column', () => {
  const decode = rowDecoder<MqlObject>(ORDERS);

  it.each([
    ['of another case after the column of the field’s exact name', { ...order(), count: 4 }, 'row.count', 'Count'],
    ['of the field’s exact name after one of another case', { count: 4, ...order() }, 'row.Count', 'count'],
    ['of another case after another of another case', { ...renamed(order(), 'Count', 'COUNT'), count: 4 }, 'row.count', 'COUNT'],
  ])('refuses a second column %s, keeping the first', (_, row, path, earlier) => {
    const error = refusal(decode, row);
    expect(error.path).toBe(path);
    expect(error.message).toContain(earlier);
  });
});

describe('a row decoder refusing at the first difference', () => {
  const decode = rowDecoder<MqlObject>(ORDERS);
  const vehicles = rowDecoder<MqlObject>(VEHICLES);

  it.each([
    ['a missing discriminator before a column no field takes', vehicles, { ...without(car(), '_type'), Extra: 1 }, 'row._type'],
    ['a NULL discriminator before a column no field takes', vehicles, car({ _type: null, Extra: 1 }), 'row._type'],
    ['a discriminator that is no STRING before a missing field', vehicles, without(car({ _type: 1 }), 'Id'), 'row._type'],
    ['a discriminator naming no subtype before a value of another type', vehicles, car({ _type: 'Boat', Id: 'x' }), 'row._type'],
    ['a column no field takes before a missing field', decode, { ...without(order(), 'Count'), Extra: 1 }, 'row.Extra'],
    ['a column no field takes before a value of another type', decode, { Extra: 1, ...order({ Id: 'x' }) }, 'row.Extra'],
    ['the first column no field takes, in the row’s order', decode, { Zeta: 1, ...order(), Alpha: 2 }, 'row.Zeta'],
    ['a column a subtype does not have before a missing base field', vehicles, without(car({ _type: 'Bike' }), 'Id'), 'row.Doors'],
    ['a missing field before a value of another type in an earlier field', decode, without(order({ Id: 'x' }), 'Total'), 'row.Total'],
    ['the first missing field, in the model’s order', decode, without(order(), 'Total', 'Count'), 'row.Count'],
    ['a missing subtype field before a base value of another type', vehicles, without(car({ Id: 'x' }), 'Doors'), 'row.Doors'],
    [
      'NULL in a field before a column no field takes inside a later object',
      decode,
      order({ Total: null, Lines: [{ Sku: 'A', Qty: 1, X: 1 }] }),
      'row.Total',
    ],
    [
      'a column no field takes inside an object before a value of another type in a later field',
      decode,
      order({ Lines: [{ Sku: 'A', Qty: 1, X: 1 }], Pin: 7n }),
      'row.Lines[0].X',
    ],
    [
      'a missing field inside an element before a value of another type in it',
      decode,
      order({ Lines: [{ Qty: 'x' }] }),
      'row.Lines[0].Sku',
    ],
    ['the first value of another type, in the model’s order', decode, order({ Embedding: Float32Array.of(1), Count: 1.5 }), 'row.Count'],
  ] as const)('reports %s', (_, decoder, row, path) => {
    expect(refusal(decoder, row).path).toBe(path);
  });
});

describe('a row decoder made of a shape that names a column twice', () => {
  it.each([
    ['two fields of one name in another case', { fields: { Sku: { type: 'STRING' }, SKU: { type: 'STRING' } } }],
    ['two fields one name by Unicode 16.0’s mappings', { fields: { ǅ: { type: 'INT32' }, ǆ: { type: 'INT32' } } }],
    [
      'two fields of one name in an object',
      { fields: { Part: { type: 'OBJECT', fields: { A: { type: 'INT32' }, a: { type: 'INT32' } } } } },
    ],
    [
      'two fields of one name in an array’s element',
      { fields: { Lines: { type: 'ARRAY', element: { type: 'OBJECT', fields: { Sku: { type: 'STRING' }, sku: { type: 'STRING' } } } } } },
    ],
    [
      'a subtype’s own field of the name of a field every subtype has',
      {
        fields: { _type: { type: 'STRING' }, Doors: { type: 'INT32' } },
        discriminator: '_type',
        subtypes: { Car: { doors: { type: 'INT32' } } },
      },
    ],
    [
      'a subtype’s own field of exactly the name of a field every subtype has',
      {
        fields: { _type: { type: 'STRING' }, Doors: { type: 'INT32' } },
        discriminator: '_type',
        subtypes: { Car: { Doors: { type: 'INT64' } } },
      },
    ],
    [
      'two own fields of one subtype of one name',
      {
        fields: { _type: { type: 'STRING' } },
        discriminator: '_type',
        subtypes: { Car: { Doors: { type: 'INT32' }, DOORS: { type: 'INT32' } } },
      },
    ],
    ['two subtypes of one name', { fields: { _type: { type: 'STRING' } }, discriminator: '_type', subtypes: { Car: {}, CAR: {} } }],
    [
      'two subtypes of one name in a polymorphic object',
      {
        fields: {
          Part: { type: 'OBJECT', fields: { _type: { type: 'STRING' } }, discriminator: '_type', subtypes: { wind: {}, Wind: {} } },
        },
      },
    ],
    [
      'a polymorphic object’s subtype field of the name of a base field',
      {
        fields: {
          Part: {
            type: 'OBJECT',
            fields: { _type: { type: 'STRING' }, Power: { type: 'INT32' } },
            discriminator: '_type',
            subtypes: { wind: { power: { type: 'INT32' } } },
          },
        },
      },
    ],
  ] satisfies [string, RowShape][])('refuses %s with a TypeError when it is made', (_, shape) => {
    expect(() => rowDecoder<MqlObject>(shape)).toThrow(TypeError);
    expect(() => rowDecoder<MqlObject>(shape)).not.toThrow(MnemicRowShapeError);
  });

  it('takes two fields the comparison keeps apart, such as ß and SS, and one name in two subtypes', () => {
    const apart: RowShape = { fields: { ß: { type: 'STRING' }, SS: { type: 'STRING' }, ı: { type: 'BOOL' }, I: { type: 'BOOL' } } };
    expect(() => rowDecoder<MqlObject>(apart)).not.toThrow();
    const subtypes: RowShape = {
      fields: { _type: { type: 'STRING' } },
      discriminator: '_type',
      subtypes: { Car: { Doors: { type: 'INT32' } }, Bike: { Doors: { type: 'INT32' } } },
    };
    expect(() => rowDecoder<MqlObject>(subtypes)).not.toThrow();
  });
});
