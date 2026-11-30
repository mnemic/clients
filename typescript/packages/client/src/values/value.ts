// SPDX-License-Identifier: Apache-2.0
import type { DateOnly } from './date-only.ts';
import type { DateTime } from './date-time.ts';
import type { Decimal } from './decimal.ts';
import type { TimeOnly } from './time-only.ts';
import type { TypedParameter } from './typed.ts';

/** The key of a pinned reference: the target's primary key, in the type that key decodes to. */
export type PinnedKey = number | bigint | string | Uint8Array;

/** A pinned reference: the key of a document and the revision of it the reference was written against. */
export class PinnedReference<K extends PinnedKey = PinnedKey> {
  /** The referenced document's primary key; a `GUID` key is its canonical text. */
  readonly id: K;
  /** The revision, 0 or more. */
  readonly revision: bigint;

  constructor(id: K, revision: bigint) {
    this.id = id;
    this.revision = revision;
  }
}

/** The engine-managed `Meta` column a stored collection's rows carry when a query selects no columns, or selects `[Meta]`. */
export interface RowMeta {
  /** When the version became valid, on a temporal collection; `null` otherwise. */
  ValidFrom: DateTime | null;
  /** When the version stopped being valid; `null` for the current version. */
  ValidTo: DateTime | null;
  Revision: bigint;
  /** The version's CreatedBy attribution, or `null` without one. */
  CreatedBy: Uint8Array | null;
  Sealed: boolean;
  CreatedAt: DateTime;
  /** The collection's schema version the row was written under. */
  SchemaVersion: number;
}

/**
 * A value as the client decodes it from a row:
 *
 * - `BOOL` → `boolean`; `INT8`, `INT16`, `INT32`, `FLOAT32`, `FLOAT64` → `number`; `INT64` → `bigint`;
 * - `DECIMAL` → `Decimal`; `DATETIME` → `DateTime`; `DATEONLY` → `DateOnly`; `TIMEONLY` → `TimeOnly`;
 * - `GUID` → its lowercase hyphenated text; `STRING` → `string`; `BYTES` → `Uint8Array`; `VECTOR` → `Float32Array`;
 * - `OBJECT` → a plain object of its fields; `ARRAY` → an array; a pinned reference → `PinnedReference`; `NULL` → `null`.
 */
export type MqlValue =
  | null
  | boolean
  | number
  | bigint
  | string
  | Decimal
  | DateTime
  | DateOnly
  | TimeOnly
  | Uint8Array
  | Float32Array
  | PinnedReference
  | MqlValue[]
  | MqlObject;

/** An `OBJECT` value, or a row: its fields by name, in schema order. */
export interface MqlObject {
  [field: string]: MqlValue;
}

/** One row of a result. */
export type Row = MqlObject;

/**
 * A value a statement's parameter binds. A JavaScript value's own type selects its MQL type, never its value:
 *
 * - `string` → `STRING`; `boolean` → `BOOL`; `number` → `FLOAT64`; `bigint` → `INT64`;
 * - `Decimal` → `DECIMAL`; `DateTime` and `Date` → `DATETIME` (a `Date` with offset 0); `DateOnly` → `DATEONLY`;
 *   `TimeOnly` → `TIMEONLY`; `Uint8Array` → `BYTES`; `Float32Array` → `VECTOR`; `null` → the NULL tag;
 * - a `TypedParameter` from `int8`, `int16`, `int32`, `int64`, `float32`, `float64` or `guid` → the type it names.
 */
export type ParameterValue =
  null | string | boolean | number | bigint | Decimal | DateTime | Date | DateOnly | TimeOnly | Uint8Array | Float32Array | TypedParameter;

/** A statement's named parameters, without their `@`. */
export type Parameters = Readonly<Record<string, ParameterValue>> | ReadonlyMap<string, ParameterValue>;
