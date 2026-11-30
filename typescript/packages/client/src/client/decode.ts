// SPDX-License-Identifier: Apache-2.0
// Decoders that hold a row to a shape (conventions.md#decoding-rows-into-models): the models `@mnemic/codegen` writes and an
// application's own types decode through one, which matches columns to fields by name as MQL compares names, returns the row
// keyed by the shape's names and refuses a row of another shape, naming where it first differs.
import { foldCase } from '../protocol/fold.ts';
import { put } from '../protocol/rows.ts';
import type { FieldType } from '../protocol/schema.ts';
import { DateOnly } from '../values/date-only.ts';
import { DateTime } from '../values/date-time.ts';
import { Decimal } from '../values/decimal.ts';
import { TimeOnly } from '../values/time-only.ts';
import { PinnedReference, type MqlObject, type MqlValue } from '../values/value.ts';

/** The shape of one field's values, as a model declares it. */
export interface FieldShape {
  /** The value's MQL type; an enum's is its underlying type, a named type's `OBJECT`. */
  readonly type: FieldType;
  /** Whether the field may be NULL. An array's element never is, so its shape never sets it. */
  readonly nullable?: boolean;
  /** Whether each value is a pinned reference whose key has `type`. */
  readonly pinned?: boolean;
  /** An object's fields, its base fields when it is polymorphic. */
  readonly fields?: Readonly<Record<string, FieldShape>>;
  /** An array's element, which is never NULL. */
  readonly element?: FieldShape & { readonly nullable?: false };
  /** A vector's dimensions. */
  readonly dimensions?: number;
  /** A polymorphic object's discriminator field. */
  readonly discriminator?: string;
  /** A polymorphic object's subtypes, by discriminator value: each subtype's own fields. */
  readonly subtypes?: Readonly<Record<string, Readonly<Record<string, FieldShape>>>>;
  /** An enum field's member values, the only values it may hold. */
  readonly values?: readonly (number | bigint | string)[];
}

/** The shape of a row: its columns, and for a polymorphic collection its discriminator and each subtype's own fields. */
export interface RowShape {
  readonly fields: Readonly<Record<string, FieldShape>>;
  readonly discriminator?: string;
  readonly subtypes?: Readonly<Record<string, Readonly<Record<string, FieldShape>>>>;
}

/** A row that does not have the shape its decoder holds it to. */
export class MnemicRowShapeError extends TypeError {
  override readonly name: string = 'MnemicRowShapeError';
  /** Where the row differs from its shape, such as `row.Lines[0].Qty`. */
  readonly path: string;

  constructor(path: string, problem: string) {
    super(`${path} ${problem}`);
    this.path = path;
  }
}

/** The shape of the engine-managed `Meta` column every collection row carries. */
export const metaShape: FieldShape = {
  type: 'OBJECT',
  fields: {
    ValidFrom: { type: 'DATETIME', nullable: true },
    ValidTo: { type: 'DATETIME', nullable: true },
    Revision: { type: 'INT64' },
    CreatedBy: { type: 'BYTES', nullable: true },
    Sealed: { type: 'BOOL' },
    CreatedAt: { type: 'DATETIME' },
    SchemaVersion: { type: 'INT32' },
  },
};

const INTEGER_RANGES: Partial<Record<FieldType, readonly [number, number]>> = {
  INT8: [-128, 127],
  INT16: [-32_768, 32_767],
  INT32: [-2_147_483_648, 2_147_483_647],
};
const INT64_MIN = -(2n ** 63n);
const INT64_MAX = 2n ** 63n - 1n;
const GUID_TEXT = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/u;

function describe(value: unknown): string {
  if (value === null) {
    return 'NULL';
  }
  if (typeof value === 'object') {
    return value.constructor.name;
  }
  return typeof value;
}

function refuse(path: string, problem: string): never {
  throw new MnemicRowShapeError(path, problem);
}

function isPlainObject(value: unknown): value is MqlObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value) && !ArrayBuffer.isView(value);
}

/** Holds a scalar value, a key or a vector, to its type. */
function checkScalar(value: unknown, shape: FieldShape, path: string): void {
  const mismatch = (): never => refuse(path, `is a ${describe(value)}, not a ${shape.type}.`);
  const range = INTEGER_RANGES[shape.type];
  if (range !== undefined) {
    if (typeof value !== 'number' || !Number.isInteger(value) || value < range[0] || value > range[1]) {
      mismatch();
    }
    return;
  }
  switch (shape.type) {
    case 'BOOL':
      return typeof value === 'boolean' ? undefined : mismatch();
    case 'INT64':
      return typeof value === 'bigint' && value >= INT64_MIN && value <= INT64_MAX ? undefined : mismatch();
    case 'FLOAT32':
    case 'FLOAT64':
      return typeof value === 'number' ? undefined : mismatch();
    case 'DECIMAL':
      return value instanceof Decimal ? undefined : mismatch();
    case 'GUID':
      return typeof value === 'string' && GUID_TEXT.test(value) ? undefined : mismatch();
    case 'DATETIME':
      return value instanceof DateTime ? undefined : mismatch();
    case 'DATEONLY':
      return value instanceof DateOnly ? undefined : mismatch();
    case 'TIMEONLY':
      return value instanceof TimeOnly ? undefined : mismatch();
    case 'STRING':
      return typeof value === 'string' ? undefined : mismatch();
    case 'BYTES':
      return value instanceof Uint8Array ? undefined : mismatch();
    case 'VECTOR':
      if (!(value instanceof Float32Array)) {
        return mismatch();
      }
      if (shape.dimensions !== undefined && value.length !== shape.dimensions) {
        refuse(path, `is a VECTOR of ${value.length} dimensions, not ${shape.dimensions}.`);
      }
      return undefined;
    default:
      return mismatch();
  }
}

/** A field's shape, with the plans of the objects and elements it holds, made once with its decoder. */
interface ValuePlan {
  readonly shape: FieldShape;
  readonly object: ObjectPlan | null;
  readonly element: ValuePlan | null;
}

/**
 * The names of one level of a row or an object: its fields in the model's order, a polymorphic level's base fields before its
 * subtype's own, each found by its exact name or by its name as MQL compares names (`foldCase`).
 */
interface Level {
  readonly fields: readonly Field[];
  readonly exact: ReadonlyMap<string, number>;
  readonly folded: ReadonlyMap<string, number>;
}

interface Field {
  readonly name: string;
  readonly plan: ValuePlan;
}

/** An object's names: one level, or for a polymorphic object its discriminator and a level for each subtype, by its folded name. */
interface ObjectPlan {
  readonly base: Level;
  readonly polymorphic: {
    readonly discriminator: string;
    readonly folded: string;
    readonly subtypes: ReadonlyMap<string, Level>;
  } | null;
}

/**
 * Plans one level of fields, refusing a shape whose two fields are one name as MQL compares names, exactly or not: no result holds
 * two such columns (result-schema.md#names), so a column finds at most one field.
 */
function planLevel(fields: readonly Field[], path: string): Level {
  const exact = new Map<string, number>();
  const folded = new Map<string, number>();
  for (const [index, { name }] of fields.entries()) {
    const key = foldCase(name);
    const other = folded.get(key);
    if (other !== undefined) {
      throw new TypeError(
        `The shape of ${path} has two fields of one name as MQL compares names: ${fields[other]?.name ?? ''} and ${name}.`,
      );
    }
    folded.set(key, index);
    exact.set(name, index);
  }
  return { fields, exact, folded };
}

/**
 * Plans an object's fields, and a polymorphic object's subtypes, each subtype's level its base fields and then its own, refusing two
 * subtypes of one name as MQL compares names and a subtype's own field of the name of a base field.
 */
function planObject(
  fields: Readonly<Record<string, FieldShape>>,
  discriminator: string | undefined,
  subtypes: Readonly<Record<string, Readonly<Record<string, FieldShape>>>> | undefined,
  path: string,
): ObjectPlan {
  const own = (shapes: Readonly<Record<string, FieldShape>>, at: string): Field[] =>
    Object.entries(shapes).map(([name, shape]) => ({ name, plan: planValue(shape, `${at}.${name}`) }));
  const baseFields = own(fields, path);
  const base = planLevel(baseFields, path);
  if (discriminator === undefined || subtypes === undefined) {
    return { base, polymorphic: null };
  }
  const levels = new Map<string, Level>();
  const values = new Map<string, string>();
  for (const [value, shapes] of Object.entries(subtypes)) {
    const key = foldCase(value);
    const other = values.get(key);
    if (other !== undefined) {
      throw new TypeError(`The shape of ${path} has two subtypes of one name as MQL compares names: ${other} and ${value}.`);
    }
    values.set(key, value);
    const at = `${path}(${value})`;
    levels.set(key, planLevel([...baseFields, ...own(shapes, at)], at));
  }
  return { base, polymorphic: { discriminator, folded: foldCase(discriminator), subtypes: levels } };
}

/**
 * Plans a field's values, refusing a shape no row can have: an array's element that may be NULL, at any depth, which the result
 * schema never declares (result-schema.md#field-flags), so a decoder never expects NULL where no row can hold it.
 */
function planValue(shape: FieldShape, path: string): ValuePlan {
  let element: ValuePlan | null = null;
  if (shape.element !== undefined) {
    // A shape written in JavaScript, or cast, may set what the type refuses.
    if ((shape.element.nullable as boolean | undefined) === true) {
      throw new TypeError(`The shape of ${path}[] is nullable, which no array's element is.`);
    }
    element = planValue(shape.element, `${path}[]`);
  }
  const object =
    shape.type === 'OBJECT' || shape.fields !== undefined || shape.subtypes !== undefined
      ? planObject(shape.fields ?? {}, shape.discriminator, shape.subtypes, path)
      : null;
  return { shape, object, element };
}

/**
 * Holds one value, never NULL here, to its field's plan, and returns it, or a copy of it whose objects are keyed by the model's
 * names where a column matched its field only as MQL compares names.
 */
function decodeValue(value: MqlValue, plan: ValuePlan, path: string): MqlValue {
  const shape = plan.shape;
  if (shape.pinned === true && shape.type !== 'ARRAY') {
    if (!(value instanceof PinnedReference)) {
      refuse(path, `is a ${describe(value)}, not a pinned reference.`);
    }
    checkScalar(value.id, shape, `${path}.id`);
    if (value.revision < 0n) {
      refuse(`${path}.revision`, 'is negative.');
    }
    return value;
  }
  if (shape.type === 'OBJECT') {
    if (!isPlainObject(value)) {
      refuse(path, `is a ${describe(value)}, not an OBJECT.`);
    }
    return decodeObject(value, plan.object ?? refuse(path, 'has a shape without fields.'), path);
  }
  if (shape.type === 'ARRAY') {
    if (!Array.isArray(value)) {
      refuse(path, `is a ${describe(value)}, not an ARRAY.`);
    }
    const element = plan.element ?? refuse(path, 'has a shape without an element.');
    let copy: MqlValue[] | null = null;
    // By index, so a hole of a sparse array is read as the undefined it is rather than passed over.
    for (let i = 0; i < value.length; i++) {
      const item: MqlValue | undefined = value[i];
      const itemPath = `${path}[${String(i)}]`;
      if (item === null) {
        refuse(itemPath, 'is NULL, which no element is.');
      }
      if (item === undefined) {
        refuse(itemPath, 'is undefined, which no element is.');
      }
      const decoded = decodeValue(item, element, itemPath);
      if (decoded !== item) {
        copy ??= value.slice();
        copy[i] = decoded;
      }
    }
    return copy ?? value;
  }
  checkScalar(value, shape, path);
  // A scalar the check above let through is a number, a bigint or a string, the kinds an enum's members hold.
  const member = value as number | bigint | string;
  if (shape.values !== undefined && !shape.values.includes(member)) {
    refuse(path, `is ${String(member)}, which no member of its enum names.`);
  }
  return value;
}

/**
 * The column a polymorphic object's discriminator is: the one of exactly its name, or else the first, in the object's order, of its
 * name as MQL compares names; `null` when there is none.
 */
function discriminatorColumn(object: MqlObject, discriminator: string, folded: string): string | null {
  if (Object.hasOwn(object, discriminator)) {
    return discriminator;
  }
  return Object.keys(object).find((name) => foldCase(name) === folded) ?? null;
}

/**
 * Holds an object to its plan, refusing it at the first difference, in the conventions' order (conventions.md#decoding-rows-into-models):
 * a polymorphic object's discriminator that is missing, no STRING or names no subtype; then each column, in the object's order, that
 * no field takes or whose field an earlier column took; then the first field, in the model's order, that no column fills; then each
 * field's value in the model's order, an object's or an element's own names and values before the next field's. A column takes the
 * field of exactly its name, or else the field of its name as MQL compares names. The object is returned as it is when every
 * column has its field's exact name and no value inside it changed, and otherwise as a copy keyed by the model's names, in the
 * object's order of keys.
 */
function decodeObject(object: MqlObject, plan: ObjectPlan, path: string): MqlObject {
  let level = plan.base;
  const polymorphic = plan.polymorphic;
  if (polymorphic !== null) {
    const where = `${path}.${polymorphic.discriminator}`;
    const column = discriminatorColumn(object, polymorphic.discriminator, polymorphic.folded);
    if (column === null) {
      refuse(where, 'is missing: no column names the subtype.');
    }
    const value = object[column];
    const named = typeof value === 'string' ? polymorphic.subtypes.get(foldCase(value)) : undefined;
    if (named === undefined) {
      const shown = typeof value === 'string' ? `'${value}'` : describe(value);
      refuse(where, `is ${shown}${column === polymorphic.discriminator ? '' : ` in the column ${column}`}, which names no subtype.`);
    }
    level = named;
  }
  const names = Object.keys(object);
  // The column each field takes, and the field each column takes, by which a copy keys the column's value.
  const columns = new Array<string | undefined>(level.fields.length);
  const taken: number[] = [];
  let renamed = false;
  for (const name of names) {
    let index = level.exact.get(name);
    if (index === undefined) {
      index = level.folded.get(foldCase(name));
      renamed = true;
    }
    if (index === undefined) {
      refuse(`${path}.${name}`, 'is a column the shape does not have.');
    }
    const earlier = columns[index];
    if (earlier !== undefined) {
      refuse(
        `${path}.${name}`,
        `is a column of the field ${level.fields[index]?.name ?? ''}, which the column ${earlier} before it fills.`,
      );
    }
    columns[index] = name;
    taken.push(index);
  }
  for (const [index, { name }] of level.fields.entries()) {
    if (columns[index] === undefined) {
      refuse(`${path}.${name}`, 'is missing.');
    }
  }
  const values: MqlValue[] = [];
  let changed = renamed;
  for (const [index, { name, plan }] of level.fields.entries()) {
    const fieldPath = `${path}.${name}`;
    const value = object[columns[index] ?? name];
    if (value === undefined) {
      refuse(fieldPath, 'is undefined, which is no value and no NULL.');
    }
    if (value === null) {
      if (plan.shape.nullable !== true) {
        refuse(fieldPath, 'is NULL, which the field is not.');
      }
      values.push(null);
      continue;
    }
    const decoded = decodeValue(value, plan, fieldPath);
    changed ||= decoded !== value;
    values.push(decoded);
  }
  if (!changed) {
    return object;
  }
  const copy: MqlObject = {};
  for (const index of taken) {
    const field = level.fields[index];
    if (field !== undefined) {
      put(copy, field.name, values[index] ?? null);
    }
  }
  return copy;
}

/**
 * A decoder holding rows to a shape, typed as `T`, that matches a row's columns to the shape's fields by name and refuses a row of
 * another shape with a `MnemicRowShapeError` naming where it first differs (conventions.md#decoding-rows-into-models). A column
 * fills the field of exactly its name, or else the field of its name as MQL compares names, by Unicode 16.0's simple uppercase
 * mappings (`foldCase`), so a column `sku` fills the field `Sku`; a polymorphic row's discriminator is the column of exactly its
 * name, or else the first of its name so, and names its subtype the same way. It refuses, in this order, a discriminator that is
 * missing, no STRING or names no subtype; a column, in the row's order, that no field takes or whose field an earlier column took;
 * the first field, in the shape's order, that no column fills; and then the values, field by field in the shape's order: NULL in a
 * field that is not nullable or in an array's element, a value of another type, `undefined`, or an enum value no member names, with
 * an object's and an element's own names and values checked, in the same order, before the next field's. A row whose every
 * column, at every depth, has its field's exact name is returned as it is; any other is returned as a copy keyed by the shape's
 * names, the row it was given left unchanged. An object's order is its order of keys, in which JavaScript puts integer-like keys
 * such as `0` first. An empty array is an array, never NULL. A shape whose array element is nullable, or that has two fields, or
 * two subtypes, of one name as MQL compares names, a subtype's own field and a base field included, is refused with a `TypeError`
 * when the decoder is made.
 */
// The type parameter names the model a row decodes to, generated or the application's own; the decoder checks the row against
// the shape, not T.
// eslint-disable-next-line @typescript-eslint/no-unnecessary-type-parameters
export function rowDecoder<T>(shape: RowShape): (row: object) => T {
  const plan = planObject(shape.fields, shape.discriminator, shape.subtypes, 'row');
  return (row: object): T => {
    if (!isPlainObject(row)) {
      refuse('row', `is a ${describe(row)}, not a row.`);
    }
    return decodeObject(row, plan, 'row') as T;
  };
}
