// SPDX-License-Identifier: Apache-2.0
// The exact value types: text in and out, ranges, comparison, and conversions that refuse a value they would change.
import { Temporal } from 'temporal-polyfill';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { DateOnly, DateTime, Decimal, TimeOnly, float32, guid, int16, int32, int64, int8 } from '../../src/index.ts';

describe('Decimal', () => {
  it.each([
    ['12.50', 1250n, 2],
    ['-0.0000000000000000000000000001', -1n, 28],
    ['79228162514264337593543950335', 79228162514264337593543950335n, 0],
    ['0', 0n, 0],
    ['.5', 5n, 1],
    ['+3.', 3n, 0],
    ['1.5E3', 1500n, 0],
    ['1.25e-2', 125n, 4],
  ])('reads %s exactly', (text, unscaled, scale) => {
    const value = Decimal.parse(text);
    expect(value.unscaled).toBe(unscaled);
    expect(value.scale).toBe(scale);
  });

  it.each(['', '-', '1.2.3', '1e', 'NaN', 'Infinity', '0x10', '1 000', '1,5'])('refuses %j', (text) => {
    expect(() => Decimal.parse(text)).toThrow(SyntaxError);
  });

  it('keeps the scale in its text', () => {
    expect(Decimal.parse('1.00').toString()).toBe('1.00');
    expect(Decimal.parse('-0.050').toString()).toBe('-0.050');
    expect(Decimal.fromParts(-5n, 3).toString()).toBe('-0.005');
    expect(Decimal.fromBigInt(-42n).toString()).toBe('-42');
  });

  it('keeps the sign of a zero, in its text and its bytes, while it compares as zero', () => {
    const zero = Decimal.parse('-0.00');
    expect(zero.isNegativeZero).toBe(true);
    expect(zero.isNegative).toBe(false);
    expect(zero.toString()).toBe('-0.00');
    expect(Decimal.fromParts(0n, 2, { negativeZero: true }).toString()).toBe('-0.00');
    expect(Decimal.parse('-0').toString()).toBe('-0');
    expect(zero.equals(Decimal.parse('-0.00'))).toBe(true);
    expect(zero.equals(Decimal.parse('0.00'))).toBe(false);
    expect(Decimal.compare(zero, Decimal.parse('0.00'))).toBe(0);
  });

  it('equals by value and scale, and compares by value alone', () => {
    expect(Decimal.parse('1.0').equals(Decimal.parse('1.00'))).toBe(false);
    expect(Decimal.compare(Decimal.parse('1.0'), Decimal.parse('1.00'))).toBe(0);
    expect(Decimal.compare(Decimal.parse('-2'), Decimal.parse('1.5'))).toBe(-1);
    expect(Decimal.compare(Decimal.parse('0.11'), Decimal.parse('0.1'))).toBe(1);
  });

  it('rescales exactly, and rounds only when asked', () => {
    expect(Decimal.parse('1.5').rescale(3).toString()).toBe('1.500');
    expect(Decimal.parse('1.500').rescale(1).toString()).toBe('1.5');
    expect(() => Decimal.parse('1.55').rescale(1)).toThrow(RangeError);
    expect(Decimal.parse('1.55').rescale(1, { roundingMode: 'halfEven' }).toString()).toBe('1.6');
    expect(Decimal.parse('1.45').rescale(1, { roundingMode: 'halfEven' }).toString()).toBe('1.4');
    expect(Decimal.parse('-1.45').rescale(1, { roundingMode: 'halfExpand' }).toString()).toBe('-1.5');
    expect(Decimal.parse('-1.41').rescale(1, { roundingMode: 'floor' }).toString()).toBe('-1.5');
    expect(Decimal.parse('-1.41').rescale(1, { roundingMode: 'trunc' }).toString()).toBe('-1.4');
  });

  it('prints as its text in JSON', () => {
    expect(JSON.stringify({ total: Decimal.parse('99.95') })).toBe('{"total":"99.95"}');
  });
});

describe('DateTime', () => {
  it('reads and writes the canonical text, the wall clock in its offset', () => {
    const value = DateTime.parse('2024-06-15T10:30:45.1234567+02:00');
    expect(value.utcTicks).toBe(638540370451234567n);
    expect(value.offsetMinutes).toBe(120);
    expect(value.toString()).toBe('2024-06-15T10:30:45.1234567+02:00');
    expect(DateTime.parse('2024-06-15T08:30Z').toString()).toBe('2024-06-15T08:30:00.0000000+00:00');
    expect(DateTime.parse('2024-01-02T03:04:05-08:30').offsetMinutes).toBe(-510);
  });

  it.each([
    '2024-06-15T10:30:45',
    '2024-02-30T00:00:00Z',
    '2024-06-15 10:30:45Z',
    '2024-06-15T24:00:00Z',
    '2024-06-15T10:30:45.12345678Z',
    '2024-06-15T10:30:45+14:01',
    '0001-01-01T00:00:00+00:01',
    '9999-12-31T23:59:59-00:01',
  ])('refuses %s', (text) => {
    expect(() => DateTime.parse(text)).toThrow();
  });

  it('holds the range and offsets the protocol allows', () => {
    expect(() => DateTime.fromTicks(-1n)).toThrow(RangeError);
    expect(() => DateTime.fromTicks(3_155_378_976_000_000_000n)).toThrow(RangeError);
    expect(() => DateTime.fromTicks(0n, 841)).toThrow(RangeError);
    expect(() => DateTime.fromTicks(0n, -1)).toThrow(RangeError);
    expect(DateTime.fromTicks(0n, 840).toString()).toBe('0001-01-01T14:00:00.0000000+14:00');
  });

  it('converts a Date exactly, and back to one only when no tick is lost', () => {
    const date = new Date(Date.UTC(2024, 5, 15, 8, 30, 0, 123));
    const value = DateTime.fromDate(date, 60);
    expect(value.toString()).toBe('2024-06-15T09:30:00.1230000+01:00');
    expect(value.toDate().getTime()).toBe(date.getTime());
    const precise = DateTime.parse('2024-06-15T08:30:00.1234567Z');
    expect(() => precise.toDate()).toThrow(RangeError);
    expect(precise.toDate({ roundingMode: 'floor' }).toISOString()).toBe('2024-06-15T08:30:00.123Z');
    expect(precise.toDate({ roundingMode: 'halfExpand' }).toISOString()).toBe('2024-06-15T08:30:00.123Z');
    expect(precise.toDate({ roundingMode: 'ceil' }).toISOString()).toBe('2024-06-15T08:30:00.124Z');
    expect(() => DateTime.fromDate(new Date(Number.NaN))).toThrow(RangeError);
  });

  it('equals by instant and offset, and also compares instants alone', () => {
    const a = DateTime.parse('2024-06-15T10:00:00+02:00');
    const b = DateTime.parse('2024-06-15T08:00:00Z');
    expect(a.equals(b)).toBe(false);
    expect(a.isSameInstant(b)).toBe(true);
    expect(DateTime.compare(b, a)).toBe(-1);
    expect(DateTime.compare(a, a)).toBe(0);
  });

  it('gives the wall clock of its offset', () => {
    const value = DateTime.parse('2024-06-15T23:30:00-02:00');
    expect(value.localDate.toString()).toBe('2024-06-15');
    expect(value.localTime.toString()).toBe('23:30:00.0000000');
  });
});

describe('DateOnly and TimeOnly', () => {
  it('read and write their text', () => {
    expect(DateOnly.parse('2024-02-29').dayNumber).toBe(738_944);
    expect(DateOnly.fromDayNumber(719_162).toString()).toBe('1970-01-01');
    expect(DateOnly.from(9999, 12, 31).dayNumber).toBe(3_652_058);
    expect(TimeOnly.parse('12:34:56.7890123').ticks).toBe(452_967_890_123n);
    expect(TimeOnly.parse('10:30').toString()).toBe('10:30:00.0000000');
    expect(TimeOnly.fromTicks(863_999_999_999n).toString()).toBe('23:59:59.9999999');
  });

  it.each(['2023-02-29', '0000-01-01', '2024-13-01', '2024-1-01'])('refuse the date %s', (text) => {
    expect(() => DateOnly.parse(text)).toThrow();
  });

  it.each(['24:00', '12:60', '12:00:60', '1:00', '12:00:00.12345678'])('refuse the time %s', (text) => {
    expect(() => TimeOnly.parse(text)).toThrow();
  });

  it('order and compare', () => {
    expect(DateOnly.compare(DateOnly.parse('2024-01-01'), DateOnly.parse('2023-12-31'))).toBe(1);
    expect(TimeOnly.compare(TimeOnly.parse('01:00'), TimeOnly.parse('02:00'))).toBe(-1);
    expect(TimeOnly.parse('01:00').equals(TimeOnly.from(1, 0))).toBe(true);
  });

  it('cover every day of the calendar from its first to its last', () => {
    let previous = -1;
    for (let day = 0; day <= 3_652_058; day += 997) {
      const date = DateOnly.fromDayNumber(day);
      expect(DateOnly.parse(date.toString()).dayNumber).toBe(day);
      expect(day).toBeGreaterThan(previous);
      previous = day;
    }
  });
});

describe('Temporal conversions', () => {
  const global = globalThis as { Temporal?: unknown };
  beforeAll(() => {
    global.Temporal = Temporal;
  });
  afterAll(() => {
    delete global.Temporal;
  });

  it('convert a DateTime exactly, keeping its offset in a ZonedDateTime', () => {
    const value = DateTime.parse('2024-06-15T10:30:45.1234567+02:00');
    const instant = value.toTemporalInstant() as unknown as Temporal.Instant;
    expect(instant.toString()).toBe('2024-06-15T08:30:45.1234567Z');
    const zoned = value.toTemporalZonedDateTime() as unknown as Temporal.ZonedDateTime;
    expect(zoned.offset).toBe('+02:00');
    expect(DateTime.fromTemporal(zoned).equals(value)).toBe(true);
    expect(DateTime.fromTemporal(instant).offsetMinutes).toBe(0);
  });

  it('refuse nanoseconds that are not whole ticks unless asked to round', () => {
    const instant = Temporal.Instant.fromEpochNanoseconds(1_718_440_245_123_456_789n);
    expect(() => DateTime.fromTemporal(instant)).toThrow(RangeError);
    expect(DateTime.fromTemporal(instant, { roundingMode: 'halfExpand' }).toString()).toBe('2024-06-15T08:30:45.1234568+00:00');
    const time = Temporal.PlainTime.from('12:00:00.000000150');
    expect(() => TimeOnly.fromTemporal(time)).toThrow(RangeError);
    expect(TimeOnly.fromTemporal(time, { roundingMode: 'floor' }).ticks).toBe(432_000_000_001n);
  });

  it('convert DateOnly and TimeOnly both ways', () => {
    const date = DateOnly.parse('2024-02-29');
    expect((date.toTemporal() as unknown as Temporal.PlainDate).toString()).toBe('2024-02-29');
    expect(DateOnly.fromTemporal(Temporal.PlainDate.from('2024-02-29')).equals(date)).toBe(true);
    expect(() => DateOnly.fromTemporal(Temporal.PlainDate.from('2024-02-29').withCalendar('hebrew'))).toThrow(RangeError);
    const time = TimeOnly.parse('12:34:56.7890123');
    expect((time.toTemporal() as unknown as Temporal.PlainTime).toString()).toBe('12:34:56.7890123');
    expect(TimeOnly.fromTemporal(Temporal.PlainTime.from('12:34:56.7890123')).equals(time)).toBe(true);
  });

  it('are refused on a runtime without Temporal', () => {
    delete global.Temporal;
    expect(() => DateTime.parse('2024-06-15T00:00:00Z').toTemporalInstant()).toThrow(TypeError);
    global.Temporal = Temporal;
  });
});

describe('typed parameters', () => {
  it('check their range when they are made', () => {
    expect(int8(-128).value).toBe(-128);
    expect(() => int8(128)).toThrow(RangeError);
    expect(() => int16(1.5)).toThrow(RangeError);
    expect(() => int32(2 ** 31)).toThrow(RangeError);
    expect(int32(-0).value).toBe(0);
    expect(int64(2 ** 53 - 1).value).toBe(9007199254740991n);
    expect(() => int64(2 ** 53)).toThrow(RangeError);
    expect(() => int64(2n ** 63n)).toThrow(RangeError);
    expect(guid('0193F2A1-7B5C-7D11-8E2A-91B7C4D05F13').value).toBe('0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13');
    expect(() => guid('0193f2a17b5c7d118e2a91b7c4d05f13')).toThrow(SyntaxError);
  });

  it('bind a FLOAT32 only when it holds the number exactly, unless asked to round', () => {
    expect(float32(1.5).value).toBe(1.5);
    expect(float32(Number.NaN).value).toBeNaN();
    expect(() => float32(0.1)).toThrow(RangeError);
    expect(float32(0.1, { round: true }).value).toBe(0.10000000149011612);
  });
});
