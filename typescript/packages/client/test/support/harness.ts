// SPDX-License-Identifier: Apache-2.0
// Scenario replay over the sans-I/O core: feed the server's bytes, collect the bytes the client wrote and the events it
// reported. A scenario of the kit's sessions.json is a list of such steps.
import { FEATURES_READ } from '../../src/protocol/connect.ts';
import { ProtocolConnection, type ProtocolConnectionOptions, type ProtocolEvent } from '../../src/protocol/connection.ts';
import { FrameDecoder, type Frame } from '../../src/protocol/framer.ts';
import { connectOk, frame, Opcode } from './server-frames.ts';
import { fromHex } from './kit.ts';

export class ScenarioHarness {
  readonly connection: ProtocolConnection;
  #written: Uint8Array[] = [];
  #events: ProtocolEvent[] = [];

  constructor(options?: ProtocolConnectionOptions) {
    this.connection = new ProtocolConnection(options);
  }

  #drain(): void {
    this.#written.push(...this.connection.takeOutgoing());
    this.#events.push(...this.connection.pollEvents());
  }

  /** Feeds bytes the server sent, as one read or as hex. */
  feed(bytes: Uint8Array | string): this {
    this.#drain();
    this.connection.receive(typeof bytes === 'string' ? fromHex(bytes) : bytes);
    this.#drain();
    return this;
  }

  /** Feeds one whole server frame. */
  serverSends(opcode: number, payload: Uint8Array): this {
    return this.feed(frame(opcode, payload));
  }

  /** The end of the server's stream. */
  end(): this {
    this.#drain();
    this.connection.receiveEnd();
    this.#drain();
    return this;
  }

  /** The bytes the client wrote since the last `clear()`, as one array. */
  written(): Uint8Array {
    this.#drain();
    const total = this.#written.reduce((n, b) => n + b.length, 0);
    const out = new Uint8Array(total);
    let at = 0;
    for (const chunk of this.#written) {
      out.set(chunk, at);
      at += chunk.length;
    }
    return out;
  }

  /** The frames the client wrote since the last `clear()`. */
  writtenFrames(): Frame[] {
    return new FrameDecoder().push(this.written());
  }

  /** The events the client reported since the last `clear()`. */
  events(): ProtocolEvent[] {
    this.#drain();
    return [...this.#events];
  }

  /** Forgets what was written and reported so far. */
  clear(): this {
    this.#drain();
    this.#written = [];
    this.#events = [];
    return this;
  }
}

/** A harness whose connection has sent a `Connect` to the database `kit`, asking for every feature read, and read its Connect-Ok. */
export function connectedSession(
  options?: ProtocolConnectionOptions & { readonly schemaLevel?: number; readonly features?: number },
): ScenarioHarness {
  const harness = new ScenarioHarness(options);
  const id = harness.connection.connect({ dbName: 'kit', user: 'sa', password: 'secret', features: options?.features ?? FEATURES_READ });
  harness.serverSends(Opcode.Ok, connectOk(id, options?.schemaLevel ?? 0));
  return harness.clear();
}
