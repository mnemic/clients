// SPDX-License-Identifier: Apache-2.0
// Row documents (rows.md): [null bitmap][offset table][fixed-width region][variable-width region], laid out over one level of
// the result schema, with nested objects, arrays, polymorphic envelopes and pinned references.
import { PinnedReference, type MqlObject, type MqlValue, type PinnedKey } from '../values/value.ts';
import { malformed } from './bytes.ts';
import { foldCase } from './fold.ts';
import { guidFromBytes } from './guid.ts';
import { boolAt, dateOnlyAt, dateTimeAt, decimalAt, timeOnlyAt, vectorAt } from './scalars.ts';
import type { FieldType, PolymorphicMapping, ResultField, ResultSchema, ResultSubtype } from './schema.ts';
import { decodeStrictUtf8 } from './utf8.ts';

const FIXED_WIDTHS: Partial<Record<FieldType, number>> = {
  BOOL: 1,
  INT8: 1,
  INT16: 2,
  INT32: 4,
  FLOAT32: 4,
  DATEONLY: 4,
  INT64: 8,
  FLOAT64: 8,
  TIMEONLY: 8,
  DATETIME: 10,
  DECIMAL: 16,
  GUID: 16,
};

/** The width of a fixed-width value of the type, or `undefined` for a variable-width type. */
export function fixedWidth(type: FieldType): number | undefined {
  return FIXED_WIDTHS[type];
}

/** One field of a level, with its place in the document. */
interface FieldPlan {
  readonly field: ResultField;
  readonly name: string;
  /** Offset of a fixed field's slot from the document's start, or -1 for a variable field. */
  readonly fixedOffset: number;
  /** The width of a fixed field's slot, a pinned key's revision included, or 0 for a variable field. */
  readonly width: number;
  /** Index of a variable field's offset entry, or -1 for a fixed field. */
  readonly varIndex: number;
  /** A nested object's level, an element's plan or a polymorphic value's subtypes. */
  readonly level?: LevelPlan;
  readonly element?: ElementPlan;
  readonly envelope?: EnvelopePlan;
}

/** The layout of one level of the schema. */
interface LevelPlan {
  readonly fields: readonly FieldPlan[];
  readonly bitmapSize: number;
  readonly varCount: number;
  /** Where the variable-width region starts: the null bitmap, the offset table and the fixed region together. */
  readonly headerSize: number;
}

/** How an array's elements are framed and read. */
interface ElementPlan {
  readonly field: ResultField;
  readonly pinned: boolean;
  readonly level?: LevelPlan;
  readonly element?: ElementPlan;
  readonly envelope?: EnvelopePlan;
}

/** The subtypes a polymorphic envelope's discriminator selects among. */
interface EnvelopePlan {
  readonly base: LevelPlan;
  readonly discriminator: string;
  readonly subtypes: ReadonlyMap<string, { readonly value: string; readonly level: LevelPlan }>;
}

/** A compiled result schema, ready to decode its rows. */
export interface RowPlan {
  readonly schema: ResultSchema;
  readonly top: LevelPlan;
  /** For a polymorphic collection: the envelope over the declared fields and the index of the `Envelope` column. */
  readonly collectionEnvelope: { readonly plan: EnvelopePlan; readonly column: number } | null;
}

function compileLevel(fields: readonly ResultField[]): LevelPlan {
  const bitmapSize = Math.ceil(fields.length / 8);
  let varCount = 0;
  for (const field of fields) {
    if (slotWidth(field) === undefined) {
      varCount++;
    }
  }
  let fixedOffset = bitmapSize + 4 * varCount;
  let varIndex = 0;
  const plans: FieldPlan[] = [];
  for (const field of fields) {
    const width = slotWidth(field);
    const plan: { -readonly [K in keyof FieldPlan]: FieldPlan[K] } = {
      field,
      name: field.name,
      fixedOffset: width === undefined ? -1 : fixedOffset,
      width: width ?? 0,
      varIndex: width === undefined ? varIndex++ : -1,
    };
    if (width !== undefined) {
      fixedOffset += width;
    }
    if (field.type === 'OBJECT') {
      if (field.polymorphic) {
        plan.envelope = compileEnvelope(field.fields ?? [], field.discriminator ?? '', field.subtypes ?? []);
      } else {
        plan.level = compileLevel(field.fields ?? []);
      }
    } else if (field.type === 'ARRAY' && field.element !== undefined) {
      plan.element = compileElement(field.element, field.pinned);
    }
    plans.push(plan);
  }
  return { fields: plans, bitmapSize, varCount, headerSize: fixedOffset };
}

/**
 * The plan of an array's element field. The array's own pinned flag frames its elements as pins; the element's flag is its own, as
 * on the inner ARRAY of an array of arrays of pins, which frames that array's elements and leaves the outer array's framed.
 */
function compileElement(field: ResultField, arrayPinned: boolean): ElementPlan {
  const pinned = arrayPinned;
  if (field.type === 'OBJECT') {
    if (field.polymorphic) {
      return { field, pinned, envelope: compileEnvelope(field.fields ?? [], field.discriminator ?? '', field.subtypes ?? []) };
    }
    return { field, pinned, level: compileLevel(field.fields ?? []) };
  }
  if (field.type === 'ARRAY' && field.element !== undefined) {
    return { field, pinned, element: compileElement(field.element, field.pinned) };
  }
  return { field, pinned };
}

function compileEnvelope(
  base: readonly ResultField[],
  discriminator: string,
  subtypes: readonly (ResultSubtype | { value: string; fields: readonly ResultField[] })[],
): EnvelopePlan {
  const map = new Map<string, { value: string; level: LevelPlan }>();
  for (const subtype of subtypes) {
    map.set(foldCase(subtype.value), { value: subtype.value, level: compileLevel(subtype.fields) });
  }
  // The schema matches the discriminator's name to its field without regard to case; the row is keyed by the field's own name.
  const key = foldCase(discriminator);
  const name = base.find((f) => foldCase(f.name) === key)?.name ?? discriminator;
  return { base: compileLevel(base), discriminator: name, subtypes: map };
}

/** The width of a field's fixed slot, a pinned key's revision included, or `undefined` for a variable-width field. */
function slotWidth(field: ResultField): number | undefined {
  const width = FIXED_WIDTHS[field.type];
  if (width === undefined) {
    return undefined;
  }
  return field.pinned ? width + 8 : width;
}

/** Compiles a result schema into the plan its rows are decoded with. */
export function compileRowPlan(schema: ResultSchema): RowPlan {
  const top = compileLevel(schema.fields);
  return { schema, top, collectionEnvelope: compileCollectionEnvelope(schema.fields, schema.polymorphism) };
}

function compileCollectionEnvelope(fields: readonly ResultField[], mapping: PolymorphicMapping | null): RowPlan['collectionEnvelope'] {
  if (mapping === null) {
    return null;
  }
  const column = fields.findIndex((f) => f.engineManaged && f.type === 'BYTES' && f.name === 'Envelope');
  if (column < 0) {
    return null;
  }
  return {
    plan: compileEnvelope(
      fields.filter((f) => !f.engineManaged),
      mapping.discriminator,
      mapping.subtypes,
    ),
    column,
  };
}

/** Sets a property even when its name is `__proto__`, which plain assignment would treat as the prototype. */
export function put(target: MqlObject, name: string, value: MqlValue): void {
  if (name === '__proto__') {
    Object.defineProperty(target, name, { value, enumerable: true, writable: true, configurable: true });
  } else {
    target[name] = value;
  }
}

/** Decodes one row document, the Row frame's body from `start` to `end`, refusing any row that does not fit its schema. */
export function decodeRow(plan: RowPlan, bytes: Uint8Array, start = 0, end: number = bytes.length): MqlObject {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const row = decodeDocument(plan.top, bytes, view, start, end, 'row');
  const envelope = plan.collectionEnvelope;
  if (envelope !== null) {
    const name = plan.top.fields[envelope.column]?.name ?? 'Envelope';
    const stored = row[name];
    if (!(stored instanceof Uint8Array)) {
      return malformed(`row: the ${name} column of a polymorphic collection's row is NULL.`);
    }
    const sub = new DataView(stored.buffer, stored.byteOffset, stored.byteLength);
    const decoded = decodeEnvelope(envelope.plan, stored, sub, 0, stored.length, 'row envelope');
    checkBaseColumns(plan.top, readLayout(plan.top, view, start, end, 'row'), bytes, envelope.plan.base, decoded.baseLayout, stored);
    for (const [key, value] of Object.entries(decoded.extension)) {
      put(row, key, value);
    }
  }
  return row;
}

/** Where one document lies and the entries of its offset table, checked against its level. */
interface Layout {
  readonly start: number;
  readonly end: number;
  readonly offsets: readonly number[];
}

function readLayout(level: LevelPlan, view: DataView, start: number, end: number, what: string): Layout {
  const length = end - start;
  if (length < level.headerSize) {
    malformed(`${what}: the document of ${length} bytes is shorter than its null bitmap, offset table and fixed region.`);
  }
  if (level.varCount === 0 && length !== level.headerSize) {
    malformed(`${what}: the document of ${length} bytes is longer than its fixed layout of ${level.headerSize}.`);
  }
  const offsets: number[] = [];
  for (let i = 0; i < level.varCount; i++) {
    const offset = view.getInt32(start + level.bitmapSize + 4 * i, true);
    const previous = i === 0 ? level.headerSize : (offsets[i - 1] ?? 0);
    if (i === 0 ? offset !== level.headerSize : offset < previous) {
      malformed(`${what}: offset entry ${i} is ${offset}, out of order.`);
    }
    if (offset > length) {
      malformed(`${what}: offset entry ${i} is ${offset}, beyond the document's ${length} bytes.`);
    }
    offsets.push(offset);
  }
  return { start, end, offsets };
}

function isNullAt(bytes: Uint8Array, layout: Layout, index: number): boolean {
  return ((bytes[layout.start + (index >> 3)] ?? 0) & (1 << (index & 7))) !== 0;
}

/** The bytes a field of the level takes in a document: its fixed slot, or its stretch of the variable-width region. */
function spanOf(plan: FieldPlan, layout: Layout): readonly [from: number, to: number] {
  if (plan.fixedOffset >= 0) {
    return [layout.start + plan.fixedOffset, layout.start + plan.fixedOffset + plan.width];
  }
  const length = layout.end - layout.start;
  const from = layout.offsets[plan.varIndex] ?? length;
  const to = plan.varIndex + 1 < layout.offsets.length ? (layout.offsets[plan.varIndex + 1] ?? length) : length;
  return [layout.start + from, layout.start + to];
}

function decodeDocument(level: LevelPlan, bytes: Uint8Array, view: DataView, start: number, end: number, what: string): MqlObject {
  const layout = readLayout(level, view, start, end, what);
  const document: MqlObject = {};
  for (let i = 0; i < level.fields.length; i++) {
    const plan = level.fields[i];
    if (plan === undefined) {
      continue;
    }
    const fieldWhat = `${what}.${plan.name}`;
    const [from, to] = spanOf(plan, layout);
    if (isNullAt(bytes, layout, i)) {
      // A NULL keeps its slot, every byte of it zero, and a NULL variable-width field is zero bytes long.
      if (plan.fixedOffset >= 0 ? bytes.subarray(from, to).some((b) => b !== 0) : to !== from) {
        malformed(`${fieldWhat}: a NULL field holds bytes.`);
      }
      put(document, plan.name, null);
      continue;
    }
    if (plan.fixedOffset >= 0) {
      put(document, plan.name, decodeFixed(plan.field.type, plan.field.pinned, bytes, view, from, fieldWhat));
    } else {
      put(document, plan.name, decodeVariable(plan, bytes, view, from, to, fieldWhat));
    }
  }
  return document;
}

/**
 * Refuses a polymorphic collection's row whose stored envelope disagrees with its own columns: the envelope's base document lays
 * out the row's fields that are not engine-managed, in their order, and repeats each one's presence and bytes.
 */
function checkBaseColumns(
  top: LevelPlan,
  rowLayout: Layout,
  rowBytes: Uint8Array,
  base: LevelPlan,
  baseLayout: Layout,
  envelopeBytes: Uint8Array,
): void {
  let j = 0;
  for (let i = 0; i < top.fields.length; i++) {
    const column = top.fields[i];
    if (column === undefined || column.field.engineManaged) {
      continue;
    }
    const repeated = base.fields[j];
    if (repeated === undefined) {
      malformed(`row: the envelope's base document has no field for the column '${column.name}'.`);
    }
    const rowNull = isNullAt(rowBytes, rowLayout, i);
    const [rowFrom, rowTo] = spanOf(column, rowLayout);
    const [baseFrom, baseTo] = spanOf(repeated, baseLayout);
    const same =
      rowNull === isNullAt(envelopeBytes, baseLayout, j) &&
      rowTo - rowFrom === baseTo - baseFrom &&
      rowBytes.subarray(rowFrom, rowTo).every((b, k) => b === envelopeBytes[baseFrom + k]);
    if (!same) {
      malformed(`row: the column '${column.name}' differs from the value its envelope's base document repeats.`);
    }
    j++;
  }
}

function decodeScalar(type: FieldType, bytes: Uint8Array, view: DataView, at: number, what: string): MqlValue {
  switch (type) {
    case 'BOOL':
      return boolAt(view, at, what);
    case 'INT8':
      return view.getInt8(at);
    case 'INT16':
      return view.getInt16(at, true);
    case 'INT32':
      return view.getInt32(at, true);
    case 'INT64':
      return view.getBigInt64(at, true);
    case 'FLOAT32':
      return view.getFloat32(at, true);
    case 'FLOAT64':
      return view.getFloat64(at, true);
    case 'DATEONLY':
      return dateOnlyAt(view, at, what);
    case 'TIMEONLY':
      return timeOnlyAt(view, at, what);
    case 'DATETIME':
      return dateTimeAt(view, at, what);
    case 'DECIMAL':
      return decimalAt(view, at, what);
    case 'GUID':
      return guidFromBytes(bytes.subarray(at, at + 16));
    default:
      return malformed(`${what}: ${type} is no fixed-width type.`);
  }
}

function decodeFixed(type: FieldType, pinned: boolean, bytes: Uint8Array, view: DataView, at: number, what: string): MqlValue {
  const value = decodeScalar(type, bytes, view, at, what);
  if (!pinned) {
    return value;
  }
  return new PinnedReference(value as PinnedKey, revisionAt(view, at + (FIXED_WIDTHS[type] ?? 0), what));
}

function revisionAt(view: DataView, at: number, what: string): bigint {
  const revision = view.getBigInt64(at, true);
  if (revision < 0n) {
    malformed(`${what}: the pin's revision ${revision} is negative.`);
  }
  return revision;
}

function lengthAt(view: DataView, at: number, end: number, what: string): number {
  if (end - at < 4) {
    malformed(`${what}: a 4-byte length runs past its payload.`);
  }
  const length = view.getInt32(at, true);
  if (length < 0 || length > end - at - 4) {
    malformed(`${what}: the length ${length} is negative or runs past its payload.`);
  }
  return length;
}

/** A pinned `STRING` or `BYTES` key, `[4 n][n bytes key][8 revision]`, exactly filling `start` to `end`. */
function decodeVariablePin(type: FieldType, bytes: Uint8Array, view: DataView, start: number, end: number, what: string): PinnedReference {
  const length = lengthAt(view, start, end, what);
  if (end - start !== 12 + length) {
    malformed(`${what}: a pinned key of ${length} bytes in a field of ${end - start}.`);
  }
  const keyBytes = bytes.subarray(start + 4, start + 4 + length);
  const key = type === 'STRING' ? decodeStrictUtf8(keyBytes, what) : keyBytes.slice();
  return new PinnedReference(key, revisionAt(view, start + 4 + length, what));
}

function decodeVariable(
  plan: FieldPlan | ElementPlan,
  bytes: Uint8Array,
  view: DataView,
  start: number,
  end: number,
  what: string,
): MqlValue {
  const field = plan.field;
  const length = end - start;
  switch (field.type) {
    case 'STRING': {
      if (field.pinned) {
        return decodeVariablePin('STRING', bytes, view, start, end, what);
      }
      if (length < 4) {
        malformed(`${what}: a STRING field of ${length} bytes lacks its length.`);
      }
      const n = view.getInt32(start, true);
      if (n !== length - 4) {
        malformed(`${what}: a STRING of length ${n} in a field of ${length} bytes.`);
      }
      return decodeStrictUtf8(bytes.subarray(start + 4, end), what);
    }
    case 'BYTES':
      if (field.pinned) {
        return decodeVariablePin('BYTES', bytes, view, start, end, what);
      }
      return bytes.slice(start, end);
    case 'VECTOR': {
      const dimensions = field.dimensions ?? 0;
      if (length !== 4 * dimensions) {
        malformed(`${what}: a VECTOR(${dimensions}) field of ${length} bytes.`);
      }
      return vectorAt(view, start, dimensions, what);
    }
    case 'OBJECT':
      if (plan.envelope !== undefined) {
        const { base, extension } = decodeEnvelope(plan.envelope, bytes, view, start, end, what);
        for (const [key, value] of Object.entries(extension)) {
          put(base, key, value);
        }
        return base;
      }
      return decodeDocument(plan.level ?? compileLevel([]), bytes, view, start, end, what);
    case 'ARRAY':
      if (plan.element === undefined) {
        return malformed(`${what}: an ARRAY without an element field.`);
      }
      return decodeArray(plan.element, bytes, view, start, end, what);
    default:
      return malformed(`${what}: ${field.type} is no variable-width type.`);
  }
}

function decodeArray(element: ElementPlan, bytes: Uint8Array, view: DataView, start: number, end: number, what: string): MqlValue[] {
  const length = end - start;
  if (length < 4) {
    malformed(`${what}: an ARRAY payload of ${length} bytes lacks its count.`);
  }
  const count = view.getInt32(start, true);
  if (count < 0) {
    malformed(`${what}: an ARRAY with the negative count ${count}.`);
  }
  const type = element.field.type;
  const width = FIXED_WIDTHS[type];
  const values: MqlValue[] = [];
  let at = start + 4;
  if (element.pinned) {
    for (let i = 0; i < count; i++) {
      const elementWhat = `${what}[${i}]`;
      if (width !== undefined) {
        if (end - at < width + 8) {
          malformed(`${elementWhat}: a pin runs past the payload.`);
        }
        values.push(decodeFixed(type, true, bytes, view, at, elementWhat));
        at += width + 8;
      } else {
        const keyLength = lengthAt(view, at, end, elementWhat);
        if (end - at < 12 + keyLength) {
          malformed(`${elementWhat}: a pin runs past the payload.`);
        }
        values.push(decodeVariablePin(type, bytes, view, at, at + 12 + keyLength, elementWhat));
        at += 12 + keyLength;
      }
    }
  } else if (width !== undefined) {
    if (length !== 4 + count * width) {
      malformed(`${what}: an ARRAY of ${count} ${type} values in ${length} bytes.`);
    }
    for (let i = 0; i < count; i++) {
      values.push(decodeScalar(type, bytes, view, at, `${what}[${i}]`));
      at += width;
    }
  } else {
    // Every framed element takes at least its 4-byte length, which bounds the loop by the payload, not the count.
    for (let i = 0; i < count; i++) {
      const elementWhat = `${what}[${i}]`;
      const elementLength = lengthAt(view, at, end, elementWhat);
      const from = at + 4;
      const to = from + elementLength;
      values.push(decodeElement(element, bytes, view, from, to, elementWhat));
      at = to;
    }
  }
  if (at !== end) {
    malformed(`${what}: ${end - at} byte(s) follow the ARRAY's last element.`);
  }
  return values;
}

function decodeElement(element: ElementPlan, bytes: Uint8Array, view: DataView, start: number, end: number, what: string): MqlValue {
  switch (element.field.type) {
    case 'STRING':
      return decodeStrictUtf8(bytes.subarray(start, end), what);
    case 'BYTES':
      return bytes.slice(start, end);
    default:
      return decodeVariable(element, bytes, view, start, end, what);
  }
}

function decodeEnvelope(
  envelope: EnvelopePlan,
  bytes: Uint8Array,
  view: DataView,
  start: number,
  end: number,
  what: string,
): { base: MqlObject; extension: MqlObject; baseLayout: Layout } {
  if (end - start < 4) {
    malformed(`${what}: an envelope of ${end - start} bytes lacks its base length.`);
  }
  const baseLength = view.getInt32(start, true);
  if (baseLength < 1 || baseLength > end - start - 4) {
    malformed(`${what}: the envelope's base length ${baseLength} is below 1 or runs past it.`);
  }
  const baseEnd = start + 4 + baseLength;
  const base = decodeDocument(envelope.base, bytes, view, start + 4, baseEnd, `${what} base`);
  const baseLayout = readLayout(envelope.base, view, start + 4, baseEnd, `${what} base`);
  const discriminator = base[envelope.discriminator];
  if (typeof discriminator !== 'string') {
    return malformed(`${what}: the envelope's discriminator is NULL.`);
  }
  const subtype = envelope.subtypes.get(foldCase(discriminator));
  if (subtype === undefined) {
    return malformed(`${what}: the discriminator '${discriminator}' names no subtype.`);
  }
  // The extension is empty exactly when the subtype has no extension fields; otherwise it is a document over every one of them.
  if (subtype.level.fields.length === 0) {
    if (end !== baseEnd) {
      return malformed(`${what}: subtype '${subtype.value}' has no extension fields, yet its extension is not empty.`);
    }
    return { base, extension: {}, baseLayout };
  }
  if (end === baseEnd) {
    return malformed(`${what}: subtype '${subtype.value}' has extension fields, yet its extension is empty.`);
  }
  return { base, extension: decodeDocument(subtype.level, bytes, view, baseEnd, end, `${what} extension`), baseLayout };
}
