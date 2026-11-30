// SPDX-License-Identifier: Apache-2.0
// The catalog the generator reads, through MQL alone: the rows of [Mnemic].[Collections], [Mnemic].[Enums] and [Mnemic].[Types]
// as the system-collections page lays them out, and what the connection's Connect-Ok reported.
import type { Connection, MqlObject, MqlValue } from '@mnemic/client';
import { byName } from './names.ts';

/** One entry of a `Fields` array: a declared field, a nested object, array-element or subtype field after its parent. */
export interface CatalogField {
  /** The field's path: `Name`, `Address.City`, `Lines[].Sku`, `Groups[][].Name`. */
  readonly fieldPath: string;
  /** The subtype that declares the field, or `null` for a base field. */
  readonly subType: string | null;
  readonly fieldName: string;
  /** The type the field is stored as, by its MQL name: `INT32`, `OBJECT`, `ARRAY`, the underlying type of an enum. */
  readonly fieldType: string;
  readonly isNullable: boolean;
  readonly isPrimaryKey: boolean;
  /** The enum of the field, or of an array's innermost elements, as MQL names it. */
  readonly enumName: string | null;
  /** The named type of the field, or of an array's innermost elements, as MQL names it. */
  readonly typeName: string | null;
  /** The type of an array's innermost elements. */
  readonly arrayElementType: string | null;
  /** The `ARRAY` levels an array declares. */
  readonly arrayDimensions: number | null;
  readonly vectorDimensions: number | null;
  readonly isPolymorphic: boolean;
  readonly discriminatorFieldName: string | null;
  /** The subtypes a polymorphic object, or an array's innermost polymorphic elements, declare, in declaration order. */
  readonly subTypes: readonly string[];
  /** The collection a reference names now. */
  readonly referencedCollection: string | null;
  readonly isPinned: boolean;
  readonly isComputed: boolean;
}

export interface CatalogCollection {
  /** The collection as MQL names it: `[Ns].[Name]`, or `[Name]` at the top level. */
  readonly name: string;
  readonly primaryKey: string;
  readonly isTemporal: boolean;
  /** The discriminator of a polymorphic collection, or `null`. */
  readonly discriminator: string | null;
  /** A polymorphic collection's subtypes, in declaration order. */
  readonly subTypes: readonly string[];
  readonly fields: readonly CatalogField[];
}

export interface CatalogEnumMember {
  /** The member's value in its canonical text: decimal for an integer type, lowercase hyphenated for a `GUID`. */
  readonly value: string;
  /** The member's label, which `ENUM_LABEL` returns. */
  readonly description: string;
}

export interface CatalogEnum {
  readonly name: string;
  /** `INT8`, `INT16`, `INT32`, `INT64` or `GUID`. */
  readonly underlyingType: string;
  readonly values: readonly CatalogEnumMember[];
}

export interface CatalogType {
  readonly name: string;
  /** The type's fields, those it inherits first, with nested fields after their parent. */
  readonly fields: readonly CatalogField[];
}

/** What the generator reads from one database. */
export interface Catalog {
  /** The server's release, as its Connect-Ok reported it. */
  readonly serverVersion: string;
  readonly database: string;
  readonly schemaLevel: number;
  readonly collections: readonly CatalogCollection[];
  readonly enums: readonly CatalogEnum[];
  readonly types: readonly CatalogType[];
}

function fail(what: string): never {
  throw new TypeError(`The catalog row is not as the system-collections page describes it: ${what}.`);
}

function text(row: MqlObject, name: string): string {
  const value = row[name];
  return typeof value === 'string' ? value : fail(`${name} is not a STRING`);
}

function optionalText(row: MqlObject, name: string): string | null {
  const value = row[name];
  return value === null || value === undefined ? null : typeof value === 'string' ? value : fail(`${name} is not a STRING`);
}

function flag(row: MqlObject, name: string): boolean {
  const value = row[name];
  return value === null || value === undefined ? false : typeof value === 'boolean' ? value : fail(`${name} is not a BOOL`);
}

function optionalCount(row: MqlObject, name: string): number | null {
  const value = row[name];
  if (value === null || value === undefined) {
    return null;
  }
  if (typeof value === 'number') {
    return value;
  }
  return typeof value === 'bigint' ? Number(value) : fail(`${name} is not an integer`);
}

function texts(row: MqlObject, name: string): string[] {
  const value: MqlValue | undefined = row[name];
  if (value === null || value === undefined) {
    return [];
  }
  return Array.isArray(value) && value.every((v) => typeof v === 'string') ? value : fail(`${name} is not an ARRAY STRING`);
}

function objects(row: MqlObject, name: string): MqlObject[] {
  const value: MqlValue | undefined = row[name];
  if (value === null || value === undefined) {
    return [];
  }
  return Array.isArray(value) ? (value as MqlObject[]) : fail(`${name} is not an ARRAY OBJECT`);
}

/** One `Fields` entry of `[Mnemic].[Collections]` or `[Mnemic].[Types]`. */
export function catalogField(row: MqlObject): CatalogField {
  return {
    fieldPath: text(row, 'FieldPath'),
    subType: optionalText(row, 'SubType'),
    fieldName: text(row, 'FieldName'),
    fieldType: text(row, 'FieldType'),
    isNullable: flag(row, 'IsNullable'),
    isPrimaryKey: flag(row, 'IsPrimaryKey'),
    enumName: optionalText(row, 'EnumName'),
    typeName: optionalText(row, 'TypeName'),
    arrayElementType: optionalText(row, 'ArrayElementType'),
    arrayDimensions: optionalCount(row, 'ArrayDimensions'),
    vectorDimensions: optionalCount(row, 'VectorDimensions'),
    isPolymorphic: flag(row, 'IsPolymorphic'),
    discriminatorFieldName: optionalText(row, 'DiscriminatorFieldName'),
    subTypes: texts(row, 'SubTypes'),
    referencedCollection: optionalText(row, 'ReferencedCollection'),
    isPinned: flag(row, 'IsPinned'),
    isComputed: flag(row, 'IsComputed'),
  };
}

/** A `[Mnemic].[Collections]` row. */
export function catalogCollection(row: MqlObject): CatalogCollection {
  return {
    name: text(row, 'Name'),
    primaryKey: text(row, 'PrimaryKey'),
    isTemporal: flag(row, 'IsTemporal'),
    discriminator: optionalText(row, 'Discriminator'),
    subTypes: texts(row, 'SubTypes'),
    fields: objects(row, 'Fields').map(catalogField),
  };
}

/** A `[Mnemic].[Enums]` row. */
export function catalogEnum(row: MqlObject): CatalogEnum {
  return {
    name: text(row, 'Name'),
    underlyingType: text(row, 'UnderlyingType'),
    values: objects(row, 'Values').map((member) => ({ value: text(member, 'Value'), description: text(member, 'Description') })),
  };
}

/** A `[Mnemic].[Types]` row. */
export function catalogType(row: MqlObject): CatalogType {
  return { name: text(row, 'Name'), fields: objects(row, 'Fields').map(catalogField) };
}

/**
 * Reads a database's catalog through MQL: its collections, enums and named types from the system collections, and the server's
 * release and schema level from the connection.
 */
export async function readCatalog(connection: Connection): Promise<Catalog> {
  // A migration that commits while the catalog is read raises the schema level; the catalog is then read again, so the three
  // system collections describe one schema.
  for (let attempt = 1; ; attempt++) {
    const level = connection.schemaLevel;
    const [collections, enums, types] = await Promise.all([
      connection
        .query(
          'FROM [Mnemic].[Collections] ORDER BY [Name] SELECT [Name], [PrimaryKey], [IsTemporal], [Discriminator], [SubTypes], [Fields]',
        )
        .all(),
      connection.query('FROM [Mnemic].[Enums] ORDER BY [Name] SELECT [Name], [UnderlyingType], [Values]').all(),
      connection.query('FROM [Mnemic].[Types] ORDER BY [Name] SELECT [Name], [Fields]').all(),
    ]);
    if (connection.schemaLevel === level) {
      // Each in the code point order of its names, as every client's generator reads them, so one catalog reads the same from any
      // server whatever its collation, which orders the names without regard to case.
      return {
        serverVersion: connection.serverVersion,
        database: connection.database,
        schemaLevel: level,
        collections: byName(collections.map(catalogCollection)),
        enums: byName(enums.map(catalogEnum)),
        types: byName(types.map(catalogType)),
      };
    }
    if (attempt === MAX_CATALOG_READS) {
      throw new Error(
        `The schema level changed during each of ${MAX_CATALOG_READS} reads of the catalog; try again once migrations settle.`,
      );
    }
  }
}

/** How many times the catalog is read while migrations keep raising the schema level. */
const MAX_CATALOG_READS = 5;
