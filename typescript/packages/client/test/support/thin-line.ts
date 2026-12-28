// SPDX-License-Identifier: Apache-2.0
import type { Transport } from '../../src/transport/transport.ts';

/** Bytes that leave slowly, so many each millisecond, and tell how many have, as on a thin line; none while it is `stuck`. */
export class ThinLine implements Transport {
  sent = 0;
  stuck = false;
  readonly #to: Transport;
  readonly #perMs: number;
  #waiting = new Uint8Array();
  #timer: ReturnType<typeof setInterval> | null = null;

  constructor(to: Transport, perMs: number) {
    this.#to = to;
    this.#perMs = perMs;
  }

  read(): Promise<Uint8Array | null> {
    return this.#to.read();
  }

  write(chunks: readonly Uint8Array[]): void {
    this.#waiting = new Uint8Array(Buffer.concat([this.#waiting, ...chunks]));
    this.#timer ??= setInterval(() => {
      const leaving = this.stuck ? new Uint8Array() : this.#waiting.slice(0, this.#perMs * 100);
      if (leaving.length > 0) {
        this.#waiting = this.#waiting.slice(leaving.length);
        this.sent += leaving.length;
        this.#to.write([leaving]);
      }
    }, 100);
  }

  close(): Promise<void> {
    if (this.#timer !== null) {
      clearInterval(this.#timer);
    }
    return this.#to.close();
  }
}
