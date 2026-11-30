// SPDX-License-Identifier: Apache-2.0
// Result schemas in the shapes the kit has no vector of: an array of arrays of pins, which COLLECT_ARRAY over a pinned array
// gives, with the pinned flag on its inner ARRAY (result-schema.md#field-flags), and the shapes around it a decoder refuses.
import { describe, expect, it } from 'vitest';
import { MnemicProtocolError, PinnedReference } from '../../src/index.ts';
import { compileRowPlan, decodeRow } from '../../src/protocol/rows.ts';
import { decodeResultSchema } from '../../src/protocol/schema.ts';
import { fromHex } from '../support/kit.ts';

/**
 * `FROM [x].[Lists] GROUP BY [G] SELECT [G], COLLECT_ARRAY([L]) AS [All]` over `[L] ARRAY INT64 PINNED REFERENCES [x].[Pins]`, as the
 * server answered it: `All` an ARRAY whose element, an ARRAY, sets the pinned and reference flags, over an INT64 element.
 */
const ARRAY_OF_PINNED_ARRAYS =
  'ff0101000000000002000101000100470f01000300416c6c0f08020700456c656d656e740200000700456c656d656e74050000000000';

/** The group of the two rows `[L]: [PIN(7, 1)]` and `[L]: [PIN(7, 1), PIN(7, 1)]`. */
const ARRAY_OF_PINNED_ARRAYS_ROW =
  '0009000000010000000200000014000000010000000700000000000000010000000000000024000000020000000700000000000000010000000000000007000000000000000100000000000000';

/** The schema with its field flags at `at` replaced by `flags`, little-endian. */
function withFlags(hex: string, at: number, flags: number): string {
  const bytes = fromHex(hex);
  new DataView(bytes.buffer).setUint16(at, flags, true);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

// The offsets of the flags of All and of its element field in ARRAY_OF_PINNED_ARRAYS.
const ALL_FLAGS = 17;
const INNER_FLAGS = 25;

describe('an array of arrays of pins', () => {
  it('carries the pinned flag on its inner ARRAY, whose elements are the pins', () => {
    const schema = decodeResultSchema(fromHex(ARRAY_OF_PINNED_ARRAYS));
    const all = schema.fields[1]!;
    expect(all.pinned).toBe(false);
    expect(all.element?.type).toBe('ARRAY');
    expect(all.element?.pinned).toBe(true);
    expect(all.element?.element?.pinned).toBe(false);
  });

  it('decodes each inner array as its pins', () => {
    const plan = compileRowPlan(decodeResultSchema(fromHex(ARRAY_OF_PINNED_ARRAYS)));
    const row = decodeRow(plan, fromHex(ARRAY_OF_PINNED_ARRAYS_ROW));
    expect(row['G']).toBe(1);
    expect(row['All']).toEqual([[new PinnedReference(7n, 1n)], [new PinnedReference(7n, 1n), new PinnedReference(7n, 1n)]]);
  });

  it('is malformed with the pinned flag on its outer ARRAY too, whose elements are arrays rather than keys', () => {
    expect(() => decodeResultSchema(fromHex(withFlags(ARRAY_OF_PINNED_ARRAYS, ALL_FLAGS, 0x0201)))).toThrow(MnemicProtocolError);
  });

  it('is malformed with the pinned flag on the inner ARRAY’s own element, which is no ARRAY', () => {
    const hex = ARRAY_OF_PINNED_ARRAYS.replace('0200000700456c656d656e7405', '0200020700456c656d656e7405');
    expect(hex).not.toBe(ARRAY_OF_PINNED_ARRAYS);
    expect(() => decodeResultSchema(fromHex(hex))).toThrow(MnemicProtocolError);
  });

  it('is malformed with the nullable flag on its inner ARRAY, an element, which is never NULL', () => {
    expect(() => decodeResultSchema(fromHex(withFlags(ARRAY_OF_PINNED_ARRAYS, INNER_FLAGS, 0x0209)))).toThrow(MnemicProtocolError);
  });

  it('reads the inner flags where the test reads them', () => {
    expect(fromHex(ARRAY_OF_PINNED_ARRAYS)[INNER_FLAGS]).toBe(0x08);
    expect(fromHex(ARRAY_OF_PINNED_ARRAYS)[ALL_FLAGS]).toBe(0x01);
  });
});
