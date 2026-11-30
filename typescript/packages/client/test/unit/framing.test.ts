// SPDX-License-Identifier: Apache-2.0
// Frames cut from a byte stream however its reads split them, the byte primitives, and strict UTF-8.
import { describe, expect, it } from 'vitest';
import { MnemicProtocolError } from '../../src/index.ts';
import { ByteReader, ByteWriter } from '../../src/protocol/bytes.ts';
import { FrameDecoder } from '../../src/protocol/framer.ts';
import { decodeStrictUtf8 } from '../../src/protocol/utf8.ts';
import { fromHex, toHex } from '../support/kit.ts';

const PING = '09000000700102030405060708';
const CANCEL = '050000006207000000';

describe('FrameDecoder', () => {
  it('cuts frames from one byte at a time', () => {
    const decoder = new FrameDecoder();
    const bytes = fromHex(PING + CANCEL);
    const frames = [...bytes].flatMap((b) => decoder.push(Uint8Array.of(b)));
    expect(frames.map((f) => [f.opcode, toHex(f.payload)])).toEqual([
      [0x70, '0102030405060708'],
      [0x62, '07000000'],
    ]);
    expect(decoder.buffered).toBe(0);
    decoder.end();
  });

  it('cuts several frames from one read', () => {
    expect(new FrameDecoder().push(fromHex(PING + CANCEL + PING))).toHaveLength(3);
  });

  it('refuses a length below 1 or above 16 MiB before the body arrives', () => {
    expect(() => new FrameDecoder().push(fromHex('00000000'))).toThrow(MnemicProtocolError);
    expect(() => new FrameDecoder().push(fromHex('ffffffff'))).toThrow(MnemicProtocolError);
    expect(() => new FrameDecoder().push(fromHex('01000001'))).toThrow(MnemicProtocolError);
    expect(new FrameDecoder().push(fromHex('00000001'))).toEqual([]);
  });

  it('refuses a stream that ends inside a frame', () => {
    const decoder = new FrameDecoder();
    decoder.push(fromHex(PING).subarray(0, 6));
    expect(() => {
      decoder.end();
    }).toThrow(MnemicProtocolError);
    const partial = new FrameDecoder();
    partial.push(fromHex('0900'));
    expect(() => {
      partial.end();
    }).toThrow(MnemicProtocolError);
  });
});

describe('ByteWriter and ByteReader', () => {
  it('grow past their first capacity without losing a byte', () => {
    const writer = new ByteWriter(1);
    for (let i = 0; i < 1000; i++) {
      writer.u32(i).u8(i & 0xff);
    }
    const reader = new ByteReader(writer.finish(), 'test');
    for (let i = 0; i < 1000; i++) {
      expect(reader.u32('n')).toBe(i);
      expect(reader.u8('b')).toBe(i & 0xff);
    }
    reader.end();
  });

  it('refuse a read past the end and bytes left over as protocol faults', () => {
    expect(() => new ByteReader(Uint8Array.of(1, 2), 'test').u32('n')).toThrow(MnemicProtocolError);
    expect(() => {
      new ByteReader(Uint8Array.of(1), 'test').end();
    }).toThrow(MnemicProtocolError);
    expect(() => new ByteReader(Uint8Array.of(2), 'test').marker('m')).toThrow(MnemicProtocolError);
    expect(() => new ByteReader(Uint8Array.of(0xff, 0xff), 'test').shortText('t')).toThrow(MnemicProtocolError);
  });
});

describe('strict UTF-8', () => {
  it.each([
    ['an invalid byte', 'ff'],
    ['an overlong encoding', 'c0af'],
    ['an encoded surrogate', 'eda080'],
    ['a code point above U+10FFFF', 'f4908080'],
    ['a sequence cut short', 'e697'],
  ])('refuses %s', (_, hex) => {
    expect(() => decodeStrictUtf8(fromHex(hex), 'text')).toThrow(MnemicProtocolError);
  });

  it('keeps a leading U+FEFF as a character', () => {
    expect(decodeStrictUtf8(fromHex('efbbbf61'), 'text')).toBe('﻿a');
  });
});
