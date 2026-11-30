// SPDX-License-Identifier: Apache-2.0
// Parameter values: the tag a JavaScript value travels under and the bytes that tag defines (values.md, parameter tags).
import { DateOnly } from '../values/date-only.ts';
import { DateTime } from '../values/date-time.ts';
import { Decimal } from '../values/decimal.ts';
import { TimeOnly } from '../values/time-only.ts';
import { TypedParameter } from '../values/typed.ts';
import type { ParameterValue } from '../values/value.ts';
import { malformed, type ByteReader, type ByteWriter } from './bytes.ts';
import { Tag } from './constants.ts';
import { guidFromBytes, guidToBytes } from './guid.ts';
import {
  readBool,
  readDateOnly,
  readDateTime,
  readDecimal,
  readTimeOnly,
  readVectorComponents,
  writeDateTime,
  writeDecimal,
} from './scalars.ts';
import { decodeStrictUtf8, encodeStrictUtf8 } from './utf8.ts';

/** The most components a `VECTOR` has. */
export const MAX_VECTOR_DIMENSIONS = 32_768;

const INT64_MIN = -(1n << 63n);
const INT64_MAX = (1n << 63n) - 1n;

/** The MQL type a decoded parameter or key carries, by its tag. */
export type TaggedType =
  | 'NULL'
  | 'STRING'
  | 'INT32'
  | 'INT64'
  | 'FLOAT64'
  | 'BOOL'
  | 'GUID'
  | 'DATETIME'
  | 'BYTES'
  | 'DATEONLY'
  | 'TIMEONLY'
  | 'DECIMAL'
  | 'INT8'
  | 'INT16'
  | 'VECTOR';

const TAG_TYPES: readonly TaggedType[] = [
  'NULL',
  'STRING',
  'INT32',
  'INT64',
  'FLOAT64',
  'BOOL',
  'GUID',
  'DATETIME',
  'BYTES',
  'DATEONLY',
  'TIMEONLY',
  'DECIMAL',
  'INT8',
  'INT16',
  'VECTOR',
];

/** A value read behind its tag: its type and the value in the type the client decodes it to. */
export interface TaggedValue {
  readonly type: TaggedType;
  readonly value: null | string | number | bigint | boolean | DateTime | Uint8Array | DateOnly | TimeOnly | Decimal | Float32Array;
}

function writeLengthPrefixed(writer: ByteWriter, bytes: Uint8Array): void {
  writer.i32(bytes.length).bytes(bytes);
}

function writeVector(writer: ByteWriter, vector: Float32Array, field: string): void {
  if (vector.length < 1 || vector.length > MAX_VECTOR_DIMENSIONS) {
    throw new RangeError(`${field}: a VECTOR has 1 to ${MAX_VECTOR_DIMENSIONS} components, not ${vector.length}.`);
  }
  writer.u8(Tag.Vector).i32(vector.length);
  for (const component of vector) {
    if (!Number.isFinite(component)) {
      throw new RangeError(`${field}: a VECTOR component must be finite, not ${component}.`);
    }
    writer.f32(component);
  }
}

/** Writes a value's tag and bytes, refusing any value that has no encoding before a byte of it is written. */
export function writeParameterValue(writer: ByteWriter, value: ParameterValue, field: string): void {
  if (value === null) {
    writer.u8(Tag.Null);
    return;
  }
  switch (typeof value) {
    case 'string':
      writer.u8(Tag.String);
      writeLengthPrefixed(writer, encodeStrictUtf8(value, field));
      return;
    case 'boolean':
      writer.u8(Tag.Bool).u8(value ? 1 : 0);
      return;
    case 'number':
      writer.u8(Tag.Float64).f64(value);
      return;
    case 'bigint':
      if (value < INT64_MIN || value > INT64_MAX) {
        throw new RangeError(`${field}: ${value} is outside the INT64 range; bind it as a Decimal.`);
      }
      writer.u8(Tag.Int64).i64(value);
      return;
    default:
      break;
  }
  if (value instanceof TypedParameter) {
    writeTyped(writer, value);
  } else if (value instanceof Decimal) {
    writer.u8(Tag.Decimal);
    writeDecimal(writer, value, field);
  } else if (value instanceof DateTime) {
    writer.u8(Tag.DateTime);
    writeDateTime(writer, value);
  } else if (value instanceof Date) {
    writer.u8(Tag.DateTime);
    writeDateTime(writer, DateTime.fromDate(value));
  } else if (value instanceof DateOnly) {
    writer.u8(Tag.DateOnly).i32(value.dayNumber);
  } else if (value instanceof TimeOnly) {
    writer.u8(Tag.TimeOnly).i64(value.ticks);
  } else if (value instanceof Float32Array) {
    writeVector(writer, value, field);
  } else if (value instanceof Uint8Array) {
    writer.u8(Tag.Bytes);
    writeLengthPrefixed(writer, value);
  } else {
    throw new TypeError(describeUnbindable(value, field));
  }
}

function describeUnbindable(value: unknown, field: string): string {
  if (value === undefined) {
    return `${field} is undefined; bind null for NULL.`;
  }
  if (Array.isArray(value) || (typeof value === 'object' && value !== null && Object.getPrototypeOf(value) === Object.prototype)) {
    return `${field}: an OBJECT or ARRAY has no parameter tag; write it as a document literal whose scalars are parameters.`;
  }
  const kind = typeof value === 'object' ? Object.prototype.toString.call(value).slice(8, -1) : typeof value;
  return `${field}: a ${kind} has no parameter tag.`;
}

function writeTyped(writer: ByteWriter, value: TypedParameter): void {
  switch (value.type) {
    case 'INT8':
      writer.u8(Tag.Int8).i8(value.value as number);
      return;
    case 'INT16':
      writer.u8(Tag.Int16).i16(value.value as number);
      return;
    case 'INT32':
      writer.u8(Tag.Int32).i32(value.value as number);
      return;
    case 'INT64':
      writer.u8(Tag.Int64).i64(value.value as bigint);
      return;
    case 'FLOAT32':
    case 'FLOAT64':
      writer.u8(Tag.Float64).f64(value.value as number);
      return;
    case 'GUID':
      writer.u8(Tag.Guid).bytes(guidToBytes(value.value as string));
      return;
  }
}

/** Reads one value behind its tag, as a parameter or a change-notification key carries it. */
export function readTaggedValue(reader: ByteReader, field: string): TaggedValue {
  const tag = reader.u8(`${field} tag`);
  const type = TAG_TYPES[tag];
  if (type === undefined) {
    malformed(`${field} has the tag ${tag}, which names no type.`);
  }
  return { type, value: readTaggedBody(reader, tag, field) };
}

function readLength(reader: ByteReader, field: string): number {
  const length = reader.i32(`${field} length`);
  if (length < 0) {
    malformed(`${field} has the negative length ${length}.`);
  }
  return length;
}

function readTaggedBody(reader: ByteReader, tag: number, field: string): TaggedValue['value'] {
  switch (tag) {
    case Tag.Null:
      return null;
    case Tag.String:
      return decodeStrictUtf8(reader.view(readLength(reader, field), field), field);
    case Tag.Int32:
      return reader.i32(field);
    case Tag.Int64:
      return reader.i64(field);
    case Tag.Float64:
      return reader.f64(field);
    case Tag.Bool:
      return readBool(reader, field);
    case Tag.Guid:
      return guidFromBytes(reader.view(16, field));
    case Tag.DateTime:
      return readDateTime(reader, field);
    case Tag.Bytes:
      return reader.copy(readLength(reader, field), field);
    case Tag.DateOnly:
      return readDateOnly(reader, field);
    case Tag.TimeOnly:
      return readTimeOnly(reader, field);
    case Tag.Decimal:
      return readDecimal(reader, field);
    case Tag.Int8:
      return reader.i8(field);
    case Tag.Int16:
      return reader.i16(field);
    case Tag.Vector: {
      const dimensions = reader.i32(`${field} dimensions`);
      if (dimensions < 1 || dimensions > MAX_VECTOR_DIMENSIONS) {
        malformed(`${field} is a VECTOR of ${dimensions} dimensions, outside 1 to ${MAX_VECTOR_DIMENSIONS}.`);
      }
      return readVectorComponents(reader, dimensions, field);
    }
    default:
      return malformed(`${field} has the tag ${tag}, which names no type.`);
  }
}
