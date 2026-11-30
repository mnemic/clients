// SPDX-License-Identifier: Apache-2.0
// Every vector of parameters.json: encoding the value gives exactly the tag and bytes, and decoding them gives the value.
import { describe, expect, it } from 'vitest';
import { ByteReader, ByteWriter } from '../../src/protocol/bytes.ts';
import { readTaggedValue, writeParameterValue } from '../../src/protocol/parameters.ts';
import { expectCanonical, fromHex, parameterFromCanonical, readKit, toHex } from '../support/kit.ts';

interface ParameterVector {
  readonly name: string;
  readonly type: string;
  readonly value: unknown;
  readonly tag: number;
  readonly bytes: string;
  readonly encodeExact?: boolean;
}

const { parameters } = readKit('parameters.json') as { parameters: ParameterVector[] };

describe('parameters.json', () => {
  it('holds vectors', () => {
    expect(parameters.length).toBeGreaterThan(0);
  });

  describe.each(parameters)('$name', (vector) => {
    it('encodes to its tag and bytes', () => {
      const writer = new ByteWriter();
      writeParameterValue(writer, parameterFromCanonical(vector.type, vector.value), vector.name);
      const encoded = writer.finish();
      expect(encoded[0]).toBe(vector.tag);
      if (vector.encodeExact !== false) {
        expect(toHex(encoded.subarray(1))).toBe(vector.bytes);
      }
    });

    it('decodes from its tag and bytes', () => {
      const bytes = fromHex(vector.tag.toString(16).padStart(2, '0') + vector.bytes);
      const reader = new ByteReader(bytes, vector.name);
      const decoded = readTaggedValue(reader, vector.name);
      reader.end();
      expect(decoded.type).toBe(vector.type);
      expectCanonical(decoded.value, vector.value, vector.type);
    });
  });
});
