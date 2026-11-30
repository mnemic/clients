// SPDX-License-Identifier: Apache-2.0
import { MnemicProtocolError, type ProtocolFaultCategory } from '../errors.ts';
import { decodeStrictUtf8, encodeStrictUtf8 } from './utf8.ts';

/** Throws the protocol fault every decoder raises for bytes the pages do not allow; a body's rule unless another is named. */
export function malformed(message: string, category: ProtocolFaultCategory = 'body'): never {
  throw new MnemicProtocolError(message, { category });
}

/**
 * A bounds-checked little-endian reader over one body. Every read past the end is a protocol fault, never a `RangeError`, and
 * `end()` refuses bytes left over after the last field.
 */
export class ByteReader {
  readonly #bytes: Uint8Array;
  readonly #view: DataView;
  readonly #what: string;
  #offset: number;
  readonly #end: number;

  constructor(bytes: Uint8Array, what: string, start = 0, end: number = bytes.length) {
    this.#bytes = bytes;
    this.#view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    this.#what = what;
    this.#offset = start;
    this.#end = end;
  }

  /** The offset of the next byte, from the start of the underlying array. */
  get offset(): number {
    return this.#offset;
  }

  /** The bytes left before the end. */
  get remaining(): number {
    return this.#end - this.#offset;
  }

  /** The underlying array. */
  get bytes(): Uint8Array {
    return this.#bytes;
  }

  /** A view over the underlying array, for decoders that read at absolute offsets. */
  get dataView(): DataView {
    return this.#view;
  }

  /** Advances past the next `count` bytes and returns the absolute offset of the first. */
  skip(count: number, field: string): number {
    return this.#need(count, field);
  }

  #need(count: number, field: string): number {
    if (count > this.#end - this.#offset) {
      malformed(`${this.#what}: ${field} runs past the end of the body.`);
    }
    const at = this.#offset;
    this.#offset += count;
    return at;
  }

  u8(field: string): number {
    return this.#view.getUint8(this.#need(1, field));
  }

  i8(field: string): number {
    return this.#view.getInt8(this.#need(1, field));
  }

  u16(field: string): number {
    return this.#view.getUint16(this.#need(2, field), true);
  }

  i16(field: string): number {
    return this.#view.getInt16(this.#need(2, field), true);
  }

  u32(field: string): number {
    return this.#view.getUint32(this.#need(4, field), true);
  }

  i32(field: string): number {
    return this.#view.getInt32(this.#need(4, field), true);
  }

  i64(field: string): bigint {
    return this.#view.getBigInt64(this.#need(8, field), true);
  }

  f32(field: string): number {
    return this.#view.getFloat32(this.#need(4, field), true);
  }

  f64(field: string): number {
    return this.#view.getFloat64(this.#need(8, field), true);
  }

  /** A view of the next `count` bytes, without copying them. */
  view(count: number, field: string): Uint8Array {
    const at = this.#need(count, field);
    return this.#bytes.subarray(at, at + count);
  }

  /** A copy of the next `count` bytes. */
  copy(count: number, field: string): Uint8Array {
    const at = this.#need(count, field);
    return this.#bytes.slice(at, at + count);
  }

  /** A marker byte: exactly 0 or 1. */
  marker(field: string): boolean {
    const value = this.u8(field);
    if (value > 1) {
      malformed(`${this.#what}: ${field} is ${value}, not 0 or 1.`);
    }
    return value === 1;
  }

  /** Text behind an unsigned 16-bit length. */
  text16(field: string): string {
    const length = this.u16(`${field} length`);
    return this.utf8(length, field);
  }

  /** Text behind an unsigned 8-bit length. */
  text8(field: string): string {
    const length = this.u8(`${field} length`);
    return this.utf8(length, field);
  }

  /** Text behind a signed 16-bit length, which may not be negative. */
  shortText(field: string): string {
    const length = this.i16(`${field} length`);
    if (length < 0) {
      malformed(`${this.#what}: ${field} has the negative length ${length}.`);
    }
    return this.utf8(length, field);
  }

  /** Text behind a signed 32-bit length, which may not be negative. */
  text32(field: string): string {
    const length = this.i32(`${field} length`);
    if (length < 0) {
      malformed(`${this.#what}: ${field} has the negative length ${length}.`);
    }
    return this.utf8(length, field);
  }

  /** The next `length` bytes as strict UTF-8. */
  utf8(length: number, field: string): string {
    return decodeStrictUtf8(this.view(length, field), `${this.#what}: ${field}`);
  }

  /** Refuses bytes left over after the last field. */
  end(): void {
    if (this.#offset !== this.#end) {
      malformed(`${this.#what}: ${this.#end - this.#offset} byte(s) follow the last field.`);
    }
  }
}

/** A growable little-endian writer for the frames a client sends. */
export class ByteWriter {
  #bytes: Uint8Array;
  #view: DataView;
  #length = 0;

  constructor(capacity = 64) {
    this.#bytes = new Uint8Array(capacity);
    this.#view = new DataView(this.#bytes.buffer);
  }

  get length(): number {
    return this.#length;
  }

  #reserve(count: number): number {
    const at = this.#length;
    const needed = at + count;
    if (needed > this.#bytes.length) {
      let capacity = this.#bytes.length * 2;
      while (capacity < needed) {
        capacity *= 2;
      }
      const grown = new Uint8Array(capacity);
      grown.set(this.#bytes.subarray(0, at));
      this.#bytes = grown;
      this.#view = new DataView(grown.buffer);
    }
    this.#length = needed;
    return at;
  }

  u8(value: number): this {
    const at = this.#reserve(1);
    this.#view.setUint8(at, value);
    return this;
  }

  i8(value: number): this {
    const at = this.#reserve(1);
    this.#view.setInt8(at, value);
    return this;
  }

  u16(value: number): this {
    const at = this.#reserve(2);
    this.#view.setUint16(at, value, true);
    return this;
  }

  i16(value: number): this {
    const at = this.#reserve(2);
    this.#view.setInt16(at, value, true);
    return this;
  }

  u32(value: number): this {
    const at = this.#reserve(4);
    this.#view.setUint32(at, value, true);
    return this;
  }

  i32(value: number): this {
    const at = this.#reserve(4);
    this.#view.setInt32(at, value, true);
    return this;
  }

  i64(value: bigint): this {
    const at = this.#reserve(8);
    this.#view.setBigInt64(at, value, true);
    return this;
  }

  f32(value: number): this {
    const at = this.#reserve(4);
    this.#view.setFloat32(at, value, true);
    return this;
  }

  f64(value: number): this {
    const at = this.#reserve(8);
    this.#view.setFloat64(at, value, true);
    return this;
  }

  bytes(value: Uint8Array): this {
    const at = this.#reserve(value.length);
    this.#bytes.set(value, at);
    return this;
  }

  /** Overwrites four bytes already written, for a length known only after its field. */
  patchU32(at: number, value: number): void {
    this.#view.setUint32(at, value, true);
  }

  /** Text behind an unsigned 16-bit length; text longer than the prefix allows is refused. */
  text16(value: string, field: string): this {
    const encoded = encodeStrictUtf8(value, field);
    if (encoded.length > 0xffff) {
      throw new RangeError(`${field} is ${encoded.length} bytes of UTF-8; at most 65535 fit.`);
    }
    return this.u16(encoded.length).bytes(encoded);
  }

  /** The bytes written so far, as a copy of exactly their length. */
  finish(): Uint8Array {
    return this.#bytes.slice(0, this.#length);
  }
}
