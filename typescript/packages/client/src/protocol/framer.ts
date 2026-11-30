// SPDX-License-Identifier: Apache-2.0
// Cuts frames from the server's stream (framing.md): a reader buffers until it has four length bytes, checks the length at
// once, and waits for exactly that many more bytes. The stream may end only between frames.
import { malformed } from './bytes.ts';
import { MAX_FRAME_LENGTH } from './constants.ts';

/** One frame cut from the stream: its opcode and its body. */
export interface Frame {
  readonly opcode: number;
  readonly payload: Uint8Array;
}

export class FrameDecoder {
  readonly #chunks: Uint8Array[] = [];
  /** Offset of the first unread byte in the first chunk. */
  #head = 0;
  #buffered = 0;
  /** The current frame's `length`, once its four bytes arrived; -1 before. */
  #length = -1;

  /** The bytes received and not yet cut into frames. */
  get buffered(): number {
    return this.#buffered;
  }

  /** Takes bytes from the stream and returns every frame they complete, in order. A length out of range is a protocol fault. */
  push(chunk: Uint8Array): Frame[] {
    if (chunk.length > 0) {
      this.#chunks.push(chunk);
      this.#buffered += chunk.length;
    }
    const frames: Frame[] = [];
    for (;;) {
      if (this.#length < 0) {
        if (this.#buffered < 4) {
          break;
        }
        const header = this.#take(4);
        const length = new DataView(header.buffer, header.byteOffset, 4).getInt32(0, true);
        if (length < 1 || length > MAX_FRAME_LENGTH) {
          malformed(`A frame of length ${length}, outside 1 to ${MAX_FRAME_LENGTH}.`, 'framing');
        }
        this.#length = length;
      }
      if (this.#buffered < this.#length) {
        break;
      }
      const frame = this.#take(this.#length);
      this.#length = -1;
      frames.push({ opcode: frame[0] ?? 0, payload: frame.subarray(1) });
    }
    return frames;
  }

  /** The end of the stream: a protocol fault unless it falls between frames. */
  end(): void {
    if (this.#buffered > 0 || this.#length >= 0) {
      malformed('The stream ended inside a frame.', 'framing');
    }
  }

  #take(count: number): Uint8Array {
    const first = this.#chunks[0];
    if (first !== undefined && first.length - this.#head >= count) {
      const view = first.subarray(this.#head, this.#head + count);
      this.#advance(count);
      return view;
    }
    const out = new Uint8Array(count);
    let filled = 0;
    while (filled < count) {
      const chunk = this.#chunks[0];
      if (chunk === undefined) {
        break;
      }
      const available = Math.min(chunk.length - this.#head, count - filled);
      out.set(chunk.subarray(this.#head, this.#head + available), filled);
      filled += available;
      this.#advance(available);
    }
    return out;
  }

  #advance(count: number): void {
    this.#head += count;
    this.#buffered -= count;
    const first = this.#chunks[0];
    if (first !== undefined && this.#head >= first.length) {
      this.#chunks.shift();
      this.#head = 0;
    }
  }
}
