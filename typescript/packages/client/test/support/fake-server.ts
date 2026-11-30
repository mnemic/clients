// SPDX-License-Identifier: Apache-2.0
// An in-memory transport with a scripted server behind it, for testing the public connection without a socket.
import { Opcode } from '../../src/protocol/constants.ts';
import { FrameDecoder, type Frame } from '../../src/protocol/framer.ts';
import type { Transport } from '../../src/transport/transport.ts';
import { connectOk, frame } from './server-frames.ts';

export function requestIdOf(payload: Uint8Array): number {
  return new DataView(payload.buffer, payload.byteOffset, payload.byteLength).getUint32(0, true);
}

export class FakeServer implements Transport {
  /** The frames the client wrote, in order. */
  readonly received: Frame[] = [];
  /** How many times the client asked for bytes. */
  reads = 0;
  closed = false;
  readonly #decoder = new FrameDecoder();
  readonly #outbox: Uint8Array[] = [];
  #ended = false;
  #failure: Error | null = null;
  #wake: (() => void) | null = null;
  /** Answers each client frame; by default a Connect with Connect-Ok and a Ping with its Pong. */
  onFrame: (frame: Frame, server: FakeServer) => void = (f, server) => {
    if (f.opcode === Opcode.Connect) {
      server.send(Opcode.Ok, connectOk(requestIdOf(f.payload), 1, '1.0.0-test'));
    } else if (f.opcode === Opcode.Ping) {
      server.send(Opcode.Pong, f.payload.slice(0, 64));
    }
  };

  #notify(): void {
    const wake = this.#wake;
    this.#wake = null;
    wake?.();
  }

  /** Queues one server frame for the client to read. */
  send(opcode: number, payload: Uint8Array): void {
    this.sendBytes(frame(opcode, payload));
  }

  sendBytes(bytes: Uint8Array): void {
    this.#outbox.push(bytes);
    this.#notify();
  }

  /** Ends the server's stream. */
  end(): void {
    this.#ended = true;
    this.#notify();
  }

  /** Fails the socket. */
  fail(error: Error): void {
    this.#failure = error;
    this.#notify();
  }

  /** Server frames queued and not yet read by the client. */
  get unread(): number {
    return this.#outbox.length;
  }

  /** The client frames of one opcode. */
  framesOf(opcode: number): Frame[] {
    return this.received.filter((f) => f.opcode === opcode);
  }

  async read(): Promise<Uint8Array | null> {
    this.reads++;
    for (;;) {
      const next = this.#outbox.shift();
      if (next !== undefined) {
        return next;
      }
      if (this.#failure !== null) {
        throw this.#failure;
      }
      if (this.#ended || this.closed) {
        return null;
      }
      await new Promise<void>((resolve) => {
        this.#wake = resolve;
      });
    }
  }

  write(chunks: readonly Uint8Array[]): void {
    for (const chunk of chunks) {
      for (const f of this.#decoder.push(chunk)) {
        this.received.push(f);
        this.onFrame(f, this);
      }
    }
  }

  close(): Promise<void> {
    this.closed = true;
    this.#notify();
    return Promise.resolve();
  }
}
