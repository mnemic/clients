// SPDX-License-Identifier: Apache-2.0
// Properties over generated values: every value the client can bind decodes back to itself, and every exact type's text reads
// back to the same value.
import fc from 'fast-check';
import { describe, expect, it } from 'vitest';
import { DateOnly, DateTime, Decimal, TimeOnly, int16, int32, int8 } from '../../src/index.ts';
import { ByteReader, ByteWriter } from '../../src/protocol/bytes.ts';
import { MAX_DAY_NUMBER, MAX_TICKS, MAX_TIME_TICKS } from '../../src/protocol/constants.ts';
import { readTaggedValue, writeParameterValue } from '../../src/protocol/parameters.ts';
import type { ParameterValue } from '../../src/values/value.ts';
import { sameFloat } from '../support/kit.ts';

const dateTime = fc
  .record({ ticks: fc.bigInt({ min: 0n, max: MAX_TICKS }), offset: fc.integer({ min: -840, max: 840 }) })
  .filter(({ ticks, offset }) => {
    const local = ticks + BigInt(offset) * 600_000_000n;
    return local >= 0n && local <= MAX_TICKS;
  })
  .map(({ ticks, offset }) => DateTime.fromTicks(ticks, offset));

const decimal = fc
  .record({ unscaled: fc.bigInt({ min: -(2n ** 96n - 1n), max: 2n ** 96n - 1n }), scale: fc.integer({ min: 0, max: 28 }) })
  .map(({ unscaled, scale }) => Decimal.fromParts(unscaled, scale));

const finiteFloat32 = fc.float({ noNaN: true, noDefaultInfinity: true }).filter(Number.isFinite);

const bindable: fc.Arbitrary<ParameterValue> = fc.oneof(
  fc.constant(null),
  fc.string({ unit: 'grapheme' }),
  fc.boolean(),
  fc.double(),
  fc.bigInt({ min: -(2n ** 63n), max: 2n ** 63n - 1n }),
  fc.integer({ min: -128, max: 127 }).map(int8),
  fc.integer({ min: -32_768, max: 32_767 }).map(int16),
  fc.integer().map(int32),
  decimal,
  dateTime,
  fc.integer({ min: 0, max: MAX_DAY_NUMBER }).map((day) => DateOnly.fromDayNumber(day)),
  fc.bigInt({ min: 0n, max: MAX_TIME_TICKS }).map((ticks) => TimeOnly.fromTicks(ticks)),
  fc.uint8Array({ maxLength: 64 }),
  fc.array(finiteFloat32, { minLength: 1, maxLength: 16 }).map((v) => Float32Array.from(v)),
);

function same(decoded: unknown, original: ParameterValue): boolean {
  if (original === null || typeof original === 'string' || typeof original === 'boolean' || typeof original === 'bigint') {
    return decoded === original;
  }
  if (typeof original === 'number') {
    return sameFloat(decoded as number, original);
  }
  if (original instanceof Decimal) {
    return decoded instanceof Decimal && decoded.equals(original);
  }
  if (original instanceof DateTime || original instanceof DateOnly || original instanceof TimeOnly) {
    return String(decoded) === String(original);
  }
  if (original instanceof Uint8Array || original instanceof Float32Array) {
    const values = decoded as ArrayLike<number>;
    return values.length === original.length && Array.from(original).every((v, i) => Object.is(v, values[i]));
  }
  if ('type' in original) {
    return decoded === original.value;
  }
  return false;
}

describe('parameter values', () => {
  it('decode back to the value they encode', () => {
    fc.assert(
      fc.property(bindable, (value) => {
        const writer = new ByteWriter();
        writeParameterValue(writer, value, '@value');
        const reader = new ByteReader(writer.finish(), 'value');
        const decoded = readTaggedValue(reader, 'value');
        reader.end();
        return same(decoded.value, value);
      }),
      { numRuns: 5000 },
    );
  });
});

describe('exact text', () => {
  it('reads a Decimal back from its text, scale included', () => {
    fc.assert(
      fc.property(decimal, (value) => {
        expect(Decimal.parse(value.toString()).equals(value)).toBe(true);
      }),
      { numRuns: 3000 },
    );
  });

  it('reads a DateTime back from its text, offset included', () => {
    fc.assert(
      fc.property(dateTime, (value) => {
        expect(DateTime.parse(value.toString()).equals(value)).toBe(true);
      }),
      { numRuns: 3000 },
    );
  });

  it('reads a DateOnly and a TimeOnly back from their text', () => {
    fc.assert(
      fc.property(fc.integer({ min: 0, max: MAX_DAY_NUMBER }), fc.bigInt({ min: 0n, max: MAX_TIME_TICKS }), (day, ticks) => {
        expect(DateOnly.parse(DateOnly.fromDayNumber(day).toString()).dayNumber).toBe(day);
        expect(TimeOnly.parse(TimeOnly.fromTicks(ticks).toString()).ticks).toBe(ticks);
      }),
      { numRuns: 3000 },
    );
  });

  it('converts a whole-millisecond DateTime to a Date and back without loss', () => {
    fc.assert(
      fc.property(fc.integer({ min: -62_135_596_800_000, max: 253_402_300_799_999 }), (milliseconds) => {
        const value = DateTime.fromDate(new Date(milliseconds));
        expect(value.toDate().getTime()).toBe(milliseconds);
      }),
      { numRuns: 3000 },
    );
  });
});
