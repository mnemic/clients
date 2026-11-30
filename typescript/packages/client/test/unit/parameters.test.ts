// SPDX-License-Identifier: Apache-2.0
// How JavaScript values bind: the MQL type follows the value's JavaScript type, never its value, and a value without an
// encoding is refused before a byte of the frame exists.
import { describe, expect, it } from 'vitest';
import { DateTime, Decimal, float32, int64 } from '../../src/index.ts';
import { ByteWriter } from '../../src/protocol/bytes.ts';
import { buildExecuteMql } from '../../src/protocol/client-frames.ts';
import { Tag } from '../../src/protocol/constants.ts';
import { writeParameterValue } from '../../src/protocol/parameters.ts';
import type { ParameterValue } from '../../src/values/value.ts';
import { toHex } from '../support/kit.ts';

function encode(value: unknown): string {
  const writer = new ByteWriter();
  writeParameterValue(writer, value as ParameterValue, '@value');
  return toHex(writer.finish());
}

describe('the number rule', () => {
  it.each([0, 1, 7, -1, 2 ** 31, 2 ** 53 - 1, 2 ** 60, 0.5, 1e300, Number.MAX_SAFE_INTEGER + 2])(
    'binds the number %d as a FLOAT64',
    (value) => {
      const bytes = new Uint8Array(9);
      bytes[0] = Tag.Float64;
      new DataView(bytes.buffer).setFloat64(1, value, true);
      expect(encode(value)).toBe(toHex(bytes));
    },
  );

  it('keeps the sign of negative zero', () => {
    expect(encode(-0)).toBe('04' + '0000000000000080');
  });

  it('binds NaN and the infinities as FLOAT64', () => {
    expect(encode(Number.POSITIVE_INFINITY)).toBe('04000000000000f07f');
    expect(encode(Number.NEGATIVE_INFINITY)).toBe('04000000000000f0ff');
    expect(encode(Number.NaN).slice(0, 2)).toBe('04');
  });

  it('binds a bigint as an INT64, and refuses one outside its range', () => {
    expect(encode(7n)).toBe('03' + '0700000000000000');
    expect(encode(-(2n ** 63n))).toBe('03' + '0000000000000080');
    expect(() => encode(2n ** 63n)).toThrow(RangeError);
  });

  it('binds a typed parameter as the type it names', () => {
    expect(encode(int64(7))).toBe('03' + '0700000000000000');
    expect(encode(float32(1.5))).toBe('04' + '000000000000f83f');
  });
});

describe('other JavaScript values', () => {
  it('binds strings, booleans, bytes, vectors, dates and null', () => {
    expect(encode('hi')).toBe('01' + '02000000' + '6869');
    expect(encode(true)).toBe('0501');
    expect(encode(null)).toBe('00');
    expect(encode(Uint8Array.of(0, 255))).toBe('08' + '02000000' + '00ff');
    expect(encode(Float32Array.of(0.25, -1))).toBe('0e' + '02000000' + '0000803e' + '000080bf');
    expect(encode(new Date(Date.UTC(1970, 0, 1)))).toBe('07' + '0080b5f7f57f9f08' + '0000');
    expect(encode(DateTime.parse('2024-06-15T10:00:00+02:00'))).toBe('07' + '0080b627118ddc08' + '7800');
  });

  it('refuses what has no tag', () => {
    expect(() => encode(undefined)).toThrow(/undefined; bind null/u);
    expect(() => encode({ a: 1 })).toThrow(/document literal/u);
    expect(() => encode([1, 2])).toThrow(/document literal/u);
    expect(() => encode(new Map())).toThrow(/Map has no parameter tag/u);
    expect(() => encode(Symbol('x'))).toThrow(TypeError);
    expect(() => encode(new Int32Array(1))).toThrow(TypeError);
  });

  it('refuses text with a lone surrogate instead of sending U+FFFD', () => {
    expect(() => encode('a\uD800b')).toThrow(TypeError);
    expect(encode('😀')).toBe('01' + '04000000' + 'f09f9880');
  });

  it('refuses a vector that is empty, too long or not finite', () => {
    expect(() => encode(new Float32Array(0))).toThrow(RangeError);
    expect(() => encode(new Float32Array(32_769))).toThrow(RangeError);
    expect(() => encode(Float32Array.of(1, Number.NaN))).toThrow(RangeError);
    expect(encode(new Float32Array(32_768)).slice(0, 10)).toBe('0e00800000');
  });

  it('refuses a decimal without a DECIMAL encoding', () => {
    expect(() => encode(Decimal.fromParts(1n, 29))).toThrow(RangeError);
    expect(() => encode(Decimal.fromBigInt(2n ** 96n))).toThrow(RangeError);
    expect(encode(Decimal.fromBigInt(2n ** 96n - 1n))).toBe('0b' + 'ffffffffffffffffffffffff00000000');
    expect(encode(Decimal.parse('-0.00'))).toBe('0b' + '000000000000000000000000' + '00000280');
  });
});

describe('the ExecuteMql frame', () => {
  it('refuses a parameter bound twice, a name over 255 bytes and a page outside its domain', () => {
    expect(() =>
      buildExecuteMql({
        requestId: 1,
        mql: 'A',
        parameters: [
          ['x', 1],
          ['x', 2],
        ],
      }),
    ).toThrow(/bound twice/u);
    expect(() => buildExecuteMql({ requestId: 1, mql: 'A', parameters: { ['n'.repeat(256)]: 1 } })).toThrow(RangeError);
    expect(() => buildExecuteMql({ requestId: 1, mql: 'A', page: { offset: -1, limit: 1 } })).toThrow(RangeError);
    expect(() => buildExecuteMql({ requestId: 1, mql: 'A', page: { offset: 0, limit: 0 } })).toThrow(RangeError);
    expect(() => buildExecuteMql({ requestId: 0, mql: 'A' })).toThrow(RangeError);
  });

  it('takes parameters as an object, a map or entries, in the same bytes', () => {
    const fromObject = buildExecuteMql({ requestId: 1, mql: 'A', parameters: { a: 1, b: 'x' } });
    const fromMap = buildExecuteMql({
      requestId: 1,
      mql: 'A',
      parameters: new Map<string, ParameterValue>([
        ['a', 1],
        ['b', 'x'],
      ]),
    });
    expect(toHex(fromMap.bytes)).toBe(toHex(fromObject.bytes));
  });

  it('refuses statement text with a lone surrogate', () => {
    expect(() => buildExecuteMql({ requestId: 1, mql: 'FROM \uDC00' })).toThrow(TypeError);
  });
});
