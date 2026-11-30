// SPDX-License-Identifier: Apache-2.0
// The result schema (result-schema.md): the description of a result's columns that precedes its rows.
import { ByteReader, malformed } from './bytes.ts';
import { MAX_TICKS } from './constants.ts';
import { foldCase, isBlank } from './fold.ts';
import { guidFromBytes, isZeroGuid } from './guid.ts';

/** The MQL type of a result field. */
export type FieldType =
  | 'BOOL'
  | 'INT32'
  | 'INT64'
  | 'FLOAT64'
  | 'DECIMAL'
  | 'GUID'
  | 'DATETIME'
  | 'DATEONLY'
  | 'TIMEONLY'
  | 'INT8'
  | 'INT16'
  | 'FLOAT32'
  | 'STRING'
  | 'BYTES'
  | 'OBJECT'
  | 'ARRAY'
  | 'VECTOR';

/** The field types by their schema byte. */
export const FIELD_TYPES: readonly FieldType[] = [
  'BOOL',
  'INT32',
  'INT64',
  'FLOAT64',
  'DECIMAL',
  'GUID',
  'DATETIME',
  'DATEONLY',
  'TIMEONLY',
  'INT8',
  'INT16',
  'FLOAT32',
  'STRING',
  'BYTES',
  'OBJECT',
  'ARRAY',
  'VECTOR',
];

/** The field flag bits. */
export const FieldFlag = {
  Nullable: 0x0001,
  PrimaryKey: 0x0002,
  Polymorphic: 0x0004,
  Reference: 0x0008,
  Discriminator: 0x0010,
  Subtypes: 0x0020,
  Enum: 0x0040,
  AutoIncrement: 0x0080,
  EngineManaged: 0x0100,
  Pinned: 0x0200,
  Default: 0x0400,
  Computed: 0x0800,
  Sequential: 0x1000,
  MatchFull: 0x2000,
  NamedType: 0x4000,
  ObjectChecks: 0x8000,
} as const;

const KEY_TYPES: ReadonlySet<FieldType> = new Set<FieldType>(['INT8', 'INT16', 'INT32', 'INT64', 'GUID', 'STRING', 'BYTES']);
const ENUM_TYPES: ReadonlySet<FieldType> = new Set<FieldType>(['INT8', 'INT16', 'INT32', 'INT64', 'GUID']);
const REMOVE_ACTIONS: ReadonlySet<string> = new Set(['', 'Restrict', 'Cascade', 'SetNull']);

const MAX_FIELDS = 1028;
const MAX_DEPTH = 32;
const MAX_SUBTYPES = 1024;
const MAX_CHECKS = 256;
const MAX_BINDINGS = 4096;
const MAX_VECTOR_DIMENSIONS = 32_768;

/** A foreign key a field declares. */
export interface ResultReference {
  /** The target's `CollectionId` in `[Mnemic].[Collections]`, or 0 for a pending reference. */
  readonly targetCollectionId: number;
  /** The name a pending reference names its target by, or `null`. */
  readonly pendingTarget: string | null;
  /** The remove action: `''` (the default action), `Restrict`, `Cascade` or `SetNull`. */
  readonly removeAction: string;
  readonly matchFull: boolean;
}

/** Which catalog object a name inside an expression refers to. */
export interface ReferenceBinding {
  readonly path: string;
  readonly kind: 'collection' | 'enum' | 'namedType' | 'view' | 'materializedView' | 'enumMember';
  readonly collectionId: number;
  readonly definitionId: string;
  readonly member: string | null;
}

/** A computed column's expression. */
export interface ResultComputed {
  readonly expression: string;
  readonly storage: 'virtual' | 'stored';
  readonly bindings: readonly ReferenceBinding[];
}

/** A `CHECK` constraint of an object's named type. */
export interface ResultCheck {
  /** The check's name, empty for an anonymous check. */
  readonly name: string;
  readonly expression: string;
  readonly bindings: readonly ReferenceBinding[];
}

/** One subtype of a polymorphic field: its discriminator value and its extension fields. */
export interface ResultSubtype {
  readonly value: string;
  readonly fields: readonly ResultField[];
}

/** One field of a result, at any level. */
export interface ResultField {
  readonly name: string;
  readonly type: FieldType;
  /** The raw flags word. */
  readonly flags: number;
  readonly nullable: boolean;
  readonly primaryKey: boolean;
  readonly polymorphic: boolean;
  readonly autoIncrement: boolean;
  readonly sequential: boolean;
  /** Filled by the engine, such as `Meta` or `Envelope`; the collection does not declare it. */
  readonly engineManaged: boolean;
  /** Each value is a pinned reference, a key and a revision. */
  readonly pinned: boolean;
  /** The field holds a row's CreatedBy attribution bytes. */
  readonly createdBy: boolean;
  /** A `VECTOR`'s dimensions. */
  readonly dimensions?: number;
  /** An `OBJECT`'s nested fields; for a polymorphic object, its base fields. */
  readonly fields?: readonly ResultField[];
  /** An `ARRAY`'s element field. */
  readonly element?: ResultField;
  readonly reference?: ResultReference;
  /** The enum's GUID, the `Id` of its `[Mnemic].[Enums]` row. */
  readonly enumId?: string;
  /** The named type's GUID, the `Id` of its `[Mnemic].[Types]` row. */
  readonly typeId?: string;
  /** A polymorphic field's discriminator field name. */
  readonly discriminator?: string;
  readonly subtypes?: readonly ResultSubtype[];
  /** The declared default, as MQL text. */
  readonly defaultValue?: string;
  readonly computed?: ResultComputed;
  readonly checks?: readonly ResultCheck[];
}

/** One subtype of a polymorphic collection. */
export interface PolymorphicSubtype {
  readonly value: string;
  readonly extensionVersion: number;
  readonly fields: readonly ResultField[];
}

/** The polymorphic mapping of a polymorphic collection's rows. */
export interface PolymorphicMapping {
  readonly discriminator: string;
  readonly subtypes: readonly PolymorphicSubtype[];
}

/** One read of a statement, which read sources name. */
export interface ReadSource {
  readonly mode: 'Current' | 'AsOf' | 'Range' | 'LastPer' | 'PerRow' | 'Unknown';
  /** The stored collection read, or 0 for a relation that is no stored collection. */
  readonly collectionId: number;
  /** The instant of an `AsOf` read, in UTC ticks. */
  readonly at?: bigint;
  /** The bounds of a `Range` or `LastPer` read, in UTC ticks. */
  readonly from?: bigint;
  readonly to?: bigint;
  /** Where the read's `Meta.ValidFrom` lies in each row, as field ordinals, or `null`. */
  readonly validFrom: readonly number[] | null;
  readonly validTo: readonly number[] | null;
}

/** Which reads a place in the rows came from. */
export interface ReadSourceEntry {
  readonly path: readonly number[];
  readonly kind: 'row' | 'computed';
  readonly reads: readonly number[];
}

export interface ReadSources {
  readonly reads: readonly ReadSource[];
  readonly entries: readonly ReadSourceEntry[];
}

/** A decoded result schema. */
export interface ResultSchema {
  /** The version of the collection schema the rows were read under; informative only. */
  readonly version: number;
  /** The raw collection flags. */
  readonly flags: number;
  readonly fields: readonly ResultField[];
  /** The polymorphic mapping of a polymorphic collection's rows, or `null`. */
  readonly polymorphism: PolymorphicMapping | null;
  /** The read sources, when the request asked for them, or `null`. */
  readonly readSources: ReadSources | null;
}

const WHAT = 'ResultSchema';

interface Context {
  readonly reader: ByteReader;
  readonly extended: boolean;
  sawExtendedFlag: boolean;
}

/** Decodes a result schema payload, the ResultSchema frame's body after its request id, refusing anything malformed. */
export function decodeResultSchema(payload: Uint8Array, start = 0): ResultSchema {
  const reader = new ByteReader(payload, WHAT, start);
  if (reader.u8('magic') !== 0xff) {
    malformed(`${WHAT}: the magic byte is not FF.`);
  }
  const format = reader.u8('format version');
  if (format !== 1) {
    malformed(`${WHAT}: format version ${format} is not 1.`);
  }
  const version = reader.i32('schema version');
  if (version < 0) {
    malformed(`${WHAT}: the schema version ${version} is negative.`);
  }
  const flags = reader.u16('collection flags');
  if ((flags & 0xfff2) !== 0) {
    malformed(`${WHAT}: collection flags ${flags.toString(16)} set an undefined bit.`);
  }
  const context: Context = { reader, extended: (flags & 0x0008) !== 0, sawExtendedFlag: false };

  let polymorphism: PolymorphicMapping | null = null;
  if ((flags & 0x0001) !== 0) {
    polymorphism = readMappingHead(context);
  }
  const fields = readFields(context, 0, 'top-level');
  if (polymorphism !== null) {
    checkMapping(polymorphism, fields);
    // The rows of a result with the mapping carry their stored envelope in the engine-managed BYTES column Envelope.
    if (!fields.some((f) => f.name === 'Envelope' && f.engineManaged && f.type === 'BYTES')) {
      malformed(`${WHAT}: the polymorphic mapping comes without the engine-managed BYTES column Envelope.`);
    }
  }
  let readSources: ReadSources | null = null;
  if ((flags & 0x0004) !== 0) {
    readSources = readReadSources(reader, fields);
  }
  reader.end();
  if (context.extended && !context.sawExtendedFlag) {
    malformed(`${WHAT}: collection flag bit 3 is set while no field sets an extended flag.`);
  }
  return { version, flags, fields, polymorphism, readSources };
}

function readCount(reader: ByteReader, field: string, min: number, max: number): number {
  const count = reader.i16(field);
  if (count < min || count > max) {
    malformed(`${WHAT}: ${field} is ${count}, outside ${min} to ${max}.`);
  }
  return count;
}

function readMappingHead(context: Context): PolymorphicMapping {
  const { reader } = context;
  const discriminator = reader.shortText('discriminator field name');
  if (isBlank(discriminator)) {
    malformed(`${WHAT}: the polymorphic mapping's discriminator name is blank.`);
  }
  const count = readCount(reader, 'subtype count', 1, MAX_SUBTYPES);
  const subtypes: PolymorphicSubtype[] = [];
  const values = new Set<string>();
  for (let i = 0; i < count; i++) {
    const value = reader.shortText('discriminator value');
    checkSubtypeValue(value, values);
    const extensionVersion = reader.i32('extension version');
    if (extensionVersion < 0) {
      malformed(`${WHAT}: subtype '${value}' has the negative extension version ${extensionVersion}.`);
    }
    subtypes.push({ value, extensionVersion, fields: readFields(context, 0, `subtype '${value}'`) });
  }
  return { discriminator, subtypes };
}

function checkSubtypeValue(value: string, seen: Set<string>): void {
  if (isBlank(value)) {
    malformed(`${WHAT}: a discriminator value is blank.`);
  }
  const key = foldCase(value);
  if (seen.has(key)) {
    malformed(`${WHAT}: the discriminator value '${value}' repeats.`);
  }
  seen.add(key);
}

function checkMapping(mapping: PolymorphicMapping, fields: readonly ResultField[]): void {
  checkDiscriminatorField(mapping.discriminator, fields, 'the polymorphic mapping');
  const names = new Set(fields.map((f) => foldCase(f.name)));
  for (const subtype of mapping.subtypes) {
    for (const field of subtype.fields) {
      if (names.has(foldCase(field.name))) {
        malformed(`${WHAT}: extension field '${field.name}' of subtype '${subtype.value}' has a top-level field's name.`);
      }
    }
  }
}

function checkDiscriminatorField(name: string, fields: readonly ResultField[], owner: string): void {
  const key = foldCase(name);
  const field = fields.find((f) => foldCase(f.name) === key);
  if (field?.type !== 'STRING' || field.computed !== undefined || field.engineManaged || field.defaultValue !== undefined) {
    malformed(`${WHAT}: ${owner}'s discriminator '${name}' names no stored STRING field without a default.`);
  }
}

/**
 * Whether a result's field may have the name: one that is not blank and holds none of `.`, `[` and `]`, which a field path reads
 * as its separator and its element markers (result-schema.md, fields).
 */
export function isFieldName(name: string): boolean {
  return !isBlank(name) && !/[.[\]]/u.test(name);
}

function readFields(context: Context, depth: number, level: string): ResultField[] {
  if (depth > MAX_DEPTH) {
    malformed(`${WHAT}: the schema nests deeper than ${MAX_DEPTH} levels.`);
  }
  const count = readCount(context.reader, `${level} field count`, 0, MAX_FIELDS);
  const fields: ResultField[] = [];
  const names = new Set<string>();
  for (let i = 0; i < count; i++) {
    const field = readField(context, depth);
    const key = foldCase(field.name);
    if (names.has(key)) {
      malformed(`${WHAT}: the field name '${field.name}' repeats in ${level}.`);
    }
    names.add(key);
    fields.push(field);
  }
  return fields;
}

type MutableField = { -readonly [K in keyof ResultField]: ResultField[K] };

function readField(context: Context, depth: number): ResultField {
  const { reader } = context;
  const typeByte = reader.u8('field type');
  const type = FIELD_TYPES[typeByte];
  if (type === undefined) {
    malformed(`${WHAT}: the type byte ${typeByte} names no type.`);
  }
  const flags = reader.u16('field flags');
  let extendedFlags = 0;
  if (context.extended) {
    extendedFlags = reader.u8('extended flags');
    if ((extendedFlags & 0xfe) !== 0) {
      malformed(`${WHAT}: extended flags ${extendedFlags} set an undefined bit.`);
    }
    if (extendedFlags !== 0) {
      context.sawExtendedFlag = true;
    }
  }
  const name = reader.shortText('field name');
  if (!isFieldName(name)) {
    malformed(`${WHAT}: '${name}' is not a field name.`);
  }
  const has = (bit: number): boolean => (flags & bit) !== 0;
  const field: MutableField = {
    name,
    type,
    flags,
    nullable: has(FieldFlag.Nullable),
    primaryKey: has(FieldFlag.PrimaryKey),
    polymorphic: has(FieldFlag.Polymorphic),
    autoIncrement: has(FieldFlag.AutoIncrement),
    sequential: has(FieldFlag.Sequential),
    engineManaged: has(FieldFlag.EngineManaged),
    pinned: has(FieldFlag.Pinned),
    createdBy: (extendedFlags & 0x01) !== 0,
  };

  // Type-specific data.
  if (type === 'VECTOR') {
    const dimensions = reader.i32('vector dimensions');
    if (dimensions < 1 || dimensions > MAX_VECTOR_DIMENSIONS) {
      malformed(`${WHAT}: '${name}' is a VECTOR of ${dimensions} dimensions.`);
    }
    field.dimensions = dimensions;
  } else if (type === 'OBJECT') {
    field.fields = readFields(context, depth + 1, `'${name}'`);
  } else if (type === 'ARRAY') {
    if (depth + 1 > MAX_DEPTH) {
      malformed(`${WHAT}: the schema nests deeper than ${MAX_DEPTH} levels.`);
    }
    field.element = readField(context, depth + 1);
    // No element is ever NULL, so no element field is nullable, at any depth and in any shape: each ARRAY holds its own element to
    // it here, the inner ARRAY of an array of arrays included.
    if (field.element.nullable) {
      malformed(`${WHAT}: the element field of '${name}' sets the nullable flag, which no array's element sets.`);
    }
    // The pinned flag sits on the ARRAY whose elements are the pins, the inner ARRAY of an array of arrays of pins included; the
    // element field below it names their key type and never sets it.
    if (field.element.pinned && field.element.type !== 'ARRAY') {
      malformed(`${WHAT}: the element field of '${name}' sets the pinned flag, which only an ARRAY sets.`);
    }
  }

  // Flag-gated sections, in their order.
  if (has(FieldFlag.Reference)) {
    const targetCollectionId = reader.i32('reference target');
    if (targetCollectionId < 0) {
      malformed(`${WHAT}: '${name}' references the negative collection ${targetCollectionId}.`);
    }
    let pendingTarget: string | null = null;
    if (targetCollectionId === 0) {
      pendingTarget = reader.shortText('pending reference target');
      if (isBlank(pendingTarget)) {
        malformed(`${WHAT}: '${name}' is a pending reference with a blank target.`);
      }
    }
    const removeAction = reader.shortText('remove action');
    if (!REMOVE_ACTIONS.has(removeAction)) {
      malformed(`${WHAT}: '${removeAction}' is not a remove action.`);
    }
    field.reference = { targetCollectionId, pendingTarget, removeAction, matchFull: has(FieldFlag.MatchFull) };
  }
  if (has(FieldFlag.Enum)) {
    field.enumId = readIdentity(reader, `'${name}' enum identity`);
  }
  if (has(FieldFlag.NamedType)) {
    field.typeId = readIdentity(reader, `'${name}' named-type identity`);
  }
  if (has(FieldFlag.Discriminator)) {
    field.discriminator = reader.shortText('discriminator');
  }
  if (has(FieldFlag.Subtypes)) {
    const count = readCount(reader, 'subtype count', 1, MAX_SUBTYPES);
    const subtypes: ResultSubtype[] = [];
    const values = new Set<string>();
    for (let i = 0; i < count; i++) {
      const value = reader.shortText('discriminator value');
      checkSubtypeValue(value, values);
      subtypes.push({ value, fields: readFields(context, depth + 1, `subtype '${value}'`) });
    }
    field.subtypes = subtypes;
  }
  if (has(FieldFlag.Default)) {
    const text = reader.shortText('default');
    if (isBlank(text)) {
      malformed(`${WHAT}: '${name}' declares a blank default.`);
    }
    field.defaultValue = text;
  }
  if (has(FieldFlag.Computed)) {
    const expression = reader.shortText('computed expression');
    if (isBlank(expression)) {
      malformed(`${WHAT}: '${name}' is computed by a blank expression.`);
    }
    const storage = reader.u8('computed storage');
    if (storage > 1) {
      malformed(`${WHAT}: '${name}' has the computed storage ${storage}.`);
    }
    field.computed = { expression, storage: storage === 0 ? 'virtual' : 'stored', bindings: readBindings(reader) };
  }
  if (has(FieldFlag.ObjectChecks)) {
    const count = readCount(reader, 'object check count', 1, MAX_CHECKS);
    const checks: ResultCheck[] = [];
    for (let i = 0; i < count; i++) {
      const checkName = reader.shortText('check name');
      const expression = reader.shortText('check expression');
      if (isBlank(expression)) {
        malformed(`${WHAT}: '${name}' has a check with a blank expression.`);
      }
      checks.push({ name: checkName, expression, bindings: readBindings(reader) });
    }
    field.checks = checks;
  }
  checkField(field, flags);
  return field;
}

function readIdentity(reader: ByteReader, field: string): string {
  const bytes = reader.view(16, field);
  if (isZeroGuid(bytes)) {
    malformed(`${WHAT}: ${field} is all zeros.`);
  }
  return guidFromBytes(bytes);
}

const BINDING_KINDS: readonly (ReferenceBinding['kind'] | undefined)[] = [
  undefined,
  'collection',
  'enum',
  'namedType',
  'view',
  'materializedView',
  'enumMember',
];

function readBindings(reader: ByteReader): ReferenceBinding[] {
  const length = reader.i32('reference bindings length');
  if (length < 5) {
    malformed(`${WHAT}: reference bindings of ${length} bytes are shorter than 5.`);
  }
  const body = new ByteReader(reader.bytes, `${WHAT} reference bindings`, reader.offset, reader.offset + length);
  reader.view(length, 'reference bindings');
  if (body.u8('format') !== 1) {
    malformed(`${WHAT}: reference bindings of a format other than 1.`);
  }
  const count = body.i32('binding count');
  if (count < 0 || count > MAX_BINDINGS) {
    malformed(`${WHAT}: ${count} reference bindings, outside 0 to ${MAX_BINDINGS}.`);
  }
  const bindings: ReferenceBinding[] = [];
  const paths = new Set<string>();
  for (let i = 0; i < count; i++) {
    const pathLength = body.i32('binding path length');
    if (pathLength < 1 || pathLength > 4096) {
      malformed(`${WHAT}: a binding path of ${pathLength} bytes.`);
    }
    const path = body.utf8(pathLength, 'binding path');
    if (!path.startsWith('$') || paths.has(path)) {
      malformed(`${WHAT}: the binding path '${path}' does not start with $ or repeats.`);
    }
    paths.add(path);
    const kindByte = body.u8('binding kind');
    const kind = BINDING_KINDS[kindByte];
    if (kind === undefined) {
      malformed(`${WHAT}: the binding kind ${kindByte} is not defined.`);
    }
    const collectionId = body.i32('binding collection');
    const definition = body.view(16, 'binding definition');
    const isCollection = kind === 'collection';
    if (isCollection ? collectionId <= 0 || !isZeroGuid(definition) : collectionId !== 0 || isZeroGuid(definition)) {
      malformed(`${WHAT}: a ${kind} binding with collection ${collectionId} has the wrong identities.`);
    }
    let member: string | null = null;
    if (kind === 'enumMember') {
      const memberLength = body.i32('binding member length');
      if (memberLength < 1 || memberLength > 1024) {
        malformed(`${WHAT}: an enum-member binding of ${memberLength} bytes.`);
      }
      member = body.utf8(memberLength, 'binding member');
    }
    bindings.push({ path, kind, collectionId, definitionId: guidFromBytes(definition), member });
  }
  body.end();
  return bindings;
}

function checkField(field: ResultField, flags: number): void {
  const bad = (rule: string): never => malformed(`${WHAT}: field '${field.name}' ${rule}.`);
  const isComputed = field.computed !== undefined;
  const hasDefault = field.defaultValue !== undefined;
  const reference = field.reference;
  if (
    field.primaryKey &&
    (field.nullable || isComputed || field.engineManaged || field.pinned || hasDefault || !KEY_TYPES.has(field.type))
  ) {
    bad('is a primary key that is nullable, computed, engine-managed, pinned, defaulted or of no key type');
  }
  if (field.autoIncrement && (!field.primaryKey || (field.type !== 'INT32' && field.type !== 'INT64'))) {
    bad('is auto-increment without being an INT32 or INT64 primary key');
  }
  if (field.sequential && (!field.primaryKey || field.type !== 'GUID' || field.autoIncrement)) {
    bad('is sequential without being a GUID primary key, or is also auto-increment');
  }
  if (isComputed && (hasDefault || field.pinned || reference !== undefined)) {
    bad('is computed and declares a default, a pin or a reference');
  }
  if (field.pinned && hasDefault) {
    bad('is pinned and declares a default');
  }
  if (field.pinned && reference?.removeAction === 'Cascade') {
    bad('is a pinned reference with the remove action Cascade');
  }
  if (reference?.removeAction === 'SetNull' && !field.nullable) {
    bad('uses SetNull without being nullable');
  }
  if ((flags & FieldFlag.MatchFull) !== 0 && reference === undefined) {
    bad('sets match full without a reference');
  }
  if (field.pinned || reference !== undefined) {
    const keyType = field.type === 'ARRAY' ? field.element?.type : field.type;
    if (keyType === undefined || !KEY_TYPES.has(keyType)) {
      bad('is pinned or a reference over no key type');
    }
  }
  if (field.enumId !== undefined && (!ENUM_TYPES.has(field.type) || field.typeId !== undefined)) {
    bad('carries an enum identity on a type no enum has, or with a named-type identity');
  }
  if (field.typeId !== undefined && field.type !== 'OBJECT') {
    bad('carries a named-type identity without being an OBJECT');
  }
  if (field.checks !== undefined && field.type !== 'OBJECT') {
    bad('carries object checks without being an OBJECT');
  }
  if (field.createdBy && (field.type !== 'BYTES' || field.pinned || reference !== undefined || isComputed)) {
    bad('carries the CreatedBy marker without being a plain BYTES field');
  }
  checkPolymorphism(field, bad);
}

function checkPolymorphism(field: ResultField, bad: (rule: string) => never): void {
  const hasDiscriminator = field.discriminator !== undefined;
  const hasSubtypes = field.subtypes !== undefined;
  if (field.type === 'OBJECT') {
    if (!field.polymorphic) {
      if (hasDiscriminator || hasSubtypes) {
        bad('carries a discriminator or subtypes without being polymorphic');
      }
      return;
    }
    if (field.discriminator === undefined || field.subtypes === undefined) {
      bad('is a polymorphic OBJECT without a discriminator and subtypes');
    }
    const nested = field.fields ?? [];
    checkDiscriminatorField(field.discriminator, nested, `field '${field.name}'`);
    const names = new Set(nested.map((f) => foldCase(f.name)));
    for (const subtype of field.subtypes) {
      for (const extension of subtype.fields) {
        if (names.has(foldCase(extension.name))) {
          bad(`has an extension field '${extension.name}' with a nested field's name`);
        }
      }
    }
    return;
  }
  if (field.type === 'ARRAY') {
    const element = field.element;
    const elementPolymorphic = element?.type === 'OBJECT' && element.polymorphic;
    if (field.polymorphic !== elementPolymorphic) {
      bad('sets the polymorphic flag unlike its element');
    }
    if (!field.polymorphic) {
      if (hasDiscriminator || hasSubtypes) {
        bad('carries a discriminator or subtypes without being polymorphic');
      }
      return;
    }
    if (hasSubtypes && !hasDiscriminator) {
      bad('repeats its element subtypes without its discriminator');
    }
    if (hasDiscriminator && field.discriminator !== element?.discriminator) {
      bad('repeats a discriminator unlike its element');
    }
    if (hasSubtypes && !sameSubtypes(field.subtypes, element?.subtypes ?? [])) {
      bad('repeats subtypes unlike its element');
    }
    return;
  }
  if (field.polymorphic || hasDiscriminator || hasSubtypes) {
    bad('is polymorphic, or carries a discriminator or subtypes, without being an OBJECT or ARRAY');
  }
}

function sameSubtypes(a: readonly ResultSubtype[], b: readonly ResultSubtype[]): boolean {
  return a.length === b.length && a.every((subtype, i) => subtype.value === b[i]?.value && sameFields(subtype.fields, b[i].fields));
}

function sameFields(a: readonly ResultField[], b: readonly ResultField[]): boolean {
  return a.length === b.length && a.every((field, i) => sameField(field, b[i]));
}

function sameField(a: ResultField, b: ResultField | undefined): boolean {
  return (
    JSON.stringify(a, (_, v: unknown) => (typeof v === 'bigint' ? v.toString() : v)) ===
    JSON.stringify(b, (_, v: unknown) => (typeof v === 'bigint' ? v.toString() : v))
  );
}

const READ_MODES: readonly ReadSource['mode'][] = ['Current', 'AsOf', 'Range', 'LastPer', 'PerRow', 'Unknown'];

function readPath(reader: ByteReader, fields: readonly ResultField[], what: string): number[] {
  const depth = reader.u8(`${what} depth`);
  if (depth > 33) {
    malformed(`${WHAT}: a read-sources path of depth ${depth}, above 33.`);
  }
  const path: number[] = [];
  let level: readonly ResultField[] | undefined = fields;
  for (let i = 0; i < depth; i++) {
    const ordinal = reader.u16(`${what} ordinal`);
    const field: ResultField | undefined = level?.[ordinal];
    if (ordinal > 1027 || field === undefined) {
      malformed(`${WHAT}: a read-sources path names the field ordinal ${ordinal}, which its level does not have.`);
    }
    if (i < depth - 1 && field.type !== 'OBJECT') {
      malformed(`${WHAT}: a read-sources path passes through '${field.name}', which is no OBJECT.`);
    }
    level = field.fields;
    path.push(ordinal);
  }
  return path;
}

function fieldAt(fields: readonly ResultField[], path: readonly number[]): ResultField | undefined {
  let level: readonly ResultField[] | undefined = fields;
  let field: ResultField | undefined;
  for (const ordinal of path) {
    field = level?.[ordinal];
    level = field?.fields;
  }
  return field;
}

function readInstant(reader: ByteReader, what: string): bigint {
  const ticks = reader.i64(what);
  if (ticks < 0n || ticks > MAX_TICKS) {
    malformed(`${WHAT}: the read-sources instant ${ticks} lies outside the DATETIME range.`);
  }
  return ticks;
}

function readVersionPath(reader: ByteReader, fields: readonly ResultField[], what: string): number[] | null {
  const path = readPath(reader, fields, what);
  if (path.length === 0) {
    return null;
  }
  if (fieldAt(fields, path)?.type !== 'DATETIME') {
    malformed(`${WHAT}: the read-sources ${what} path ends at no DATETIME field.`);
  }
  return path;
}

function comparePaths(a: readonly number[], b: readonly number[]): number {
  const length = Math.min(a.length, b.length);
  for (let i = 0; i < length; i++) {
    const difference = (a[i] ?? 0) - (b[i] ?? 0);
    if (difference !== 0) {
      return difference;
    }
  }
  return a.length - b.length;
}

function readReadSources(reader: ByteReader, fields: readonly ResultField[]): ReadSources {
  const readCount = reader.u16('read count');
  const reads: ReadSource[] = [];
  const identities = new Set<string>();
  for (let i = 0; i < readCount; i++) {
    const modeByte = reader.u8('read mode');
    const mode = READ_MODES[modeByte];
    if (mode === undefined) {
      malformed(`${WHAT}: the read mode ${modeByte} is not defined.`);
    }
    const collectionId = reader.i32('read collection');
    if (collectionId < 0) {
      malformed(`${WHAT}: a read of the negative collection ${collectionId}.`);
    }
    let instants: { at?: bigint; from?: bigint; to?: bigint } = {};
    if (mode === 'AsOf') {
      instants = { at: readInstant(reader, 'read instant') };
    } else if (mode === 'Range' || mode === 'LastPer') {
      const from = readInstant(reader, 'read from');
      const to = readInstant(reader, 'read to');
      if (from >= to) {
        malformed(`${WHAT}: a ${mode} read whose from is not before its to.`);
      }
      instants = { from, to };
    }
    const validFrom = readVersionPath(reader, fields, 'validFrom');
    const validTo = readVersionPath(reader, fields, 'validTo');
    const read: ReadSource = { mode, collectionId, ...instants, validFrom, validTo };
    const identity = JSON.stringify([
      mode,
      collectionId,
      String(instants.at),
      String(instants.from),
      String(instants.to),
      validFrom,
      validTo,
    ]);
    if (identities.has(identity)) {
      malformed(`${WHAT}: two reads hold the same values.`);
    }
    identities.add(identity);
    reads.push(read);
  }
  const entryCount = reader.u16('entry count');
  const entries: ReadSourceEntry[] = [];
  let named = 0;
  const seen = new Set<number>();
  const name = (index: number): void => {
    if (index >= readCount) {
      malformed(`${WHAT}: an entry names the read ${index} of ${readCount}.`);
    }
    if (!seen.has(index)) {
      if (index !== named) {
        malformed(`${WHAT}: the reads are not numbered in the order the entries first name them.`);
      }
      seen.add(index);
      named++;
    }
  };
  let previous: readonly number[] | null = null;
  for (let i = 0; i < entryCount; i++) {
    const path = readPath(reader, fields, 'entry path');
    if (path.length === 0) {
      malformed(`${WHAT}: a read-sources entry without a path.`);
    }
    if (previous !== null) {
      if (comparePaths(previous, path) >= 0) {
        malformed(`${WHAT}: the read-sources entries are not in strictly ascending order.`);
      }
      if (previous.length < path.length && previous.every((ordinal, j) => ordinal === path[j])) {
        malformed(`${WHAT}: one read-sources entry's path is a prefix of another's.`);
      }
    }
    previous = path;
    const kind = reader.u8('entry kind');
    if (kind === 0) {
      const read = reader.u16('entry read');
      name(read);
      entries.push({ path, kind: 'row', reads: [read] });
    } else if (kind === 1) {
      const count = reader.u16('entry read count');
      if (count < 1) {
        malformed(`${WHAT}: a computed entry names no read.`);
      }
      const indices: number[] = [];
      for (let j = 0; j < count; j++) {
        const read = reader.u16('entry read');
        if (j > 0 && read <= (indices[j - 1] ?? -1)) {
          malformed(`${WHAT}: a computed entry's reads are not strictly ascending.`);
        }
        indices.push(read);
        name(read);
      }
      entries.push({ path, kind: 'computed', reads: indices });
    } else {
      malformed(`${WHAT}: the entry kind ${kind} is not defined.`);
    }
  }
  if (named !== readCount) {
    malformed(`${WHAT}: a read that no entry names.`);
  }
  return { reads, entries };
}
