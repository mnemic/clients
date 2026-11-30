// SPDX-License-Identifier: Apache-2.0
// The byte forms of the scalar values, shared by parameters, rows and change-notification keys. The decoders read at an
// absolute offset of a view whose bounds the caller has checked.
import { DateOnly } from '../values/date-only.ts';
import { DateTime } from '../values/date-time.ts';
import { Decimal, MAX_DECIMAL_SCALE, MAX_DECIMAL_UNSCALED } from '../values/decimal.ts';
import { TimeOnly } from '../values/time-only.ts';
import { malformed, type ByteReader, type ByteWriter } from './bytes.ts';
import { MAX_DAY_NUMBER, MAX_TICKS, MAX_TIME_TICKS } from './constants.ts';

const MASK_32 = 0xffff_ffffn;

export function boolAt(view: DataView, at: number, field: string): boolean {
  const value = view.getUint8(at);
  if (value > 1) {
    malformed(`${field} is the BOOL byte ${value}, not 00 or 01.`);
  }
  return value === 1;
}

export function decimalAt(view: DataView, at: number, field: string): Decimal {
  const flags = view.getUint32(at + 12, true);
  if ((flags & 0x7f00_ffff) !== 0) {
    malformed(`${field} is a DECIMAL with a reserved flag bit set.`);
  }
  const scale = (flags >>> 16) & 0xff;
  if (scale > MAX_DECIMAL_SCALE) {
    malformed(`${field} is a DECIMAL of scale ${scale}, above 28.`);
  }
  const magnitude =
    (BigInt(view.getUint32(at + 8, true)) << 64n) | (BigInt(view.getUint32(at + 4, true)) << 32n) | BigInt(view.getUint32(at, true));
  const negative = flags >>> 31 === 1;
  return Decimal.fromParts(negative ? -magnitude : magnitude, scale, { negativeZero: negative });
}

export function dateTimeAt(view: DataView, at: number, field: string): DateTime {
  const utcTicks = view.getBigInt64(at, true);
  const offset = view.getInt16(at + 8, true);
  if (utcTicks < 0n || utcTicks > MAX_TICKS || offset < -840 || offset > 840) {
    malformed(`${field} is a DATETIME outside its range.`);
  }
  const local = utcTicks + BigInt(offset) * 600_000_000n;
  if (local < 0n || local > MAX_TICKS) {
    malformed(`${field} is a DATETIME whose wall clock lies outside its range.`);
  }
  return DateTime.fromTicks(utcTicks, offset);
}

export function dateOnlyAt(view: DataView, at: number, field: string): DateOnly {
  const day = view.getInt32(at, true);
  if (day < 0 || day > MAX_DAY_NUMBER) {
    malformed(`${field} is the DATEONLY day ${day}, outside 0 to ${MAX_DAY_NUMBER}.`);
  }
  return DateOnly.fromDayNumber(day);
}

export function timeOnlyAt(view: DataView, at: number, field: string): TimeOnly {
  const ticks = view.getBigInt64(at, true);
  if (ticks < 0n || ticks > MAX_TIME_TICKS) {
    malformed(`${field} is the TIMEONLY tick count ${ticks}, outside 0 to ${MAX_TIME_TICKS}.`);
  }
  return TimeOnly.fromTicks(ticks);
}

/** Reads `dimensions` finite binary32 components from `at`. */
export function vectorAt(view: DataView, at: number, dimensions: number, field: string): Float32Array {
  const vector = new Float32Array(dimensions);
  for (let i = 0; i < dimensions; i++) {
    const component = view.getFloat32(at + i * 4, true);
    if (!Number.isFinite(component)) {
      malformed(`${field} is a VECTOR with a component that is not finite.`);
    }
    vector[i] = component;
  }
  return vector;
}

export function readBool(reader: ByteReader, field: string): boolean {
  return boolAt(reader.dataView, reader.skip(1, field), field);
}

export function readDecimal(reader: ByteReader, field: string): Decimal {
  return decimalAt(reader.dataView, reader.skip(16, field), field);
}

export function readDateTime(reader: ByteReader, field: string): DateTime {
  return dateTimeAt(reader.dataView, reader.skip(10, field), field);
}

export function readDateOnly(reader: ByteReader, field: string): DateOnly {
  return dateOnlyAt(reader.dataView, reader.skip(4, field), field);
}

export function readTimeOnly(reader: ByteReader, field: string): TimeOnly {
  return timeOnlyAt(reader.dataView, reader.skip(8, field), field);
}

export function readVectorComponents(reader: ByteReader, dimensions: number, field: string): Float32Array {
  return vectorAt(reader.dataView, reader.skip(dimensions * 4, field), dimensions, field);
}

/** Writes a `DECIMAL`, refusing a value with no encoding: a scale above 28 or an unscaled integer of 2^96 or more. */
export function writeDecimal(writer: ByteWriter, value: Decimal, field: string): void {
  const negative = value.unscaled < 0n || value.isNegativeZero;
  const magnitude = value.unscaled < 0n ? -value.unscaled : value.unscaled;
  if (value.scale > MAX_DECIMAL_SCALE) {
    throw new RangeError(`${field}: ${value.toString()} has scale ${value.scale}; a DECIMAL holds at most 28. Rescale it first.`);
  }
  if (magnitude > MAX_DECIMAL_UNSCALED) {
    throw new RangeError(`${field}: ${value.toString()} needs more than the 96 bits of a DECIMAL's unscaled integer.`);
  }
  writer
    .u32(Number(magnitude & MASK_32))
    .u32(Number((magnitude >> 32n) & MASK_32))
    .u32(Number((magnitude >> 64n) & MASK_32))
    .u32(((value.scale << 16) | (negative ? 0x8000_0000 : 0)) >>> 0);
}

export function writeDateTime(writer: ByteWriter, value: DateTime): void {
  writer.i64(value.utcTicks).i16(value.offsetMinutes);
}
