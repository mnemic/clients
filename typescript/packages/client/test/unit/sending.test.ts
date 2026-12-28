// SPDX-License-Identifier: Apache-2.0
// How far the bytes given to a transport have come, over a loopback socket and over the Workers runtime's streams: a client of several
// servers tells a long statement on its way from a server that answers nothing by it.
import net from 'node:net';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { TransportTarget } from '../../src/index.ts';
import { openNodeTransport } from '../../src/transport/node.ts';
import { openWorkersTransport } from '../../src/transport/workers.ts';

const streams = vi.hoisted(() => ({ writable: null as WritableStream<Uint8Array> | null }));
vi.mock('cloudflare:sockets', () => ({
  connect: () => ({
    readable: new ReadableStream<Uint8Array>(),
    writable: streams.writable,
    opened: Promise.resolve({}),
    closed: new Promise(() => undefined),
    close: () => Promise.resolve(),
  }),
}));

const target = (port: number): TransportTarget => ({
  host: '127.0.0.1',
  port,
  tls: null,
  connectTimeout: 5_000,
  tlsTimeout: 5_000,
  signal: new AbortController().signal,
});

/** Bytes that tell a piece lost or out of its place. */
function numbered(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  for (let at = 0; at < length; at++) {
    bytes[at] = (at * 31 + (at >> 8)) & 0xff;
  }
  return bytes;
}

async function until(true_: () => boolean, what: string): Promise<void> {
  const began = performance.now();
  while (!true_()) {
    if (performance.now() - began > 10_000) {
      throw new Error(`Waited too long: ${what}.`);
    }
    await new Promise((resolve) => setTimeout(resolve, 1));
  }
}

let ends: (() => void)[] = [];
afterEach(() => {
  ends.splice(0).forEach((end) => {
    end();
  });
  ends = [];
});

/** A server on the loopback that reads only what it is told to. */
async function reader(): Promise<{ readonly port: number; readonly socket: Promise<net.Socket>; readonly received: Buffer[] }> {
  const received: Buffer[] = [];
  const { promise, resolve } = Promise.withResolvers<net.Socket>();
  const listener = net.createServer((socket) => {
    socket.pause();
    socket.on('data', (chunk: Buffer) => received.push(chunk));
    socket.on('error', () => undefined);
    ends.push(() => socket.destroy());
    resolve(socket);
  });
  await new Promise<void>((listening) => {
    listener.listen(0, '127.0.0.1', listening);
  });
  ends.push(() => listener.close());
  return { port: (listener.address() as net.AddressInfo).port, socket: promise, received };
}

const lengthOf = (chunks: readonly Uint8Array[]): number => chunks.reduce((sum, { byteLength }) => sum + byteLength, 0);

describe('a transport tells how many bytes have left', () => {
  it('over a socket, while the server reads none and then all, in order', async () => {
    const server = await reader();
    const transport = await openNodeTransport(target(server.port));
    const socket = await server.socket;
    const large = numbered(24 << 20);
    const small = [Uint8Array.of(1, 2, 3), new Uint8Array(), Uint8Array.of(4)];
    transport.write([large]);
    transport.write(small);
    // The system takes some for a server that reads nothing, and then no more.
    let before = -1;
    await until(() => {
      const still = transport.sent === before && before > 0;
      before = transport.sent ?? 0;
      return still;
    }, 'the socket to be full');
    expect(before).toBeLessThan(large.length);
    socket.resume();
    await until(() => transport.sent === large.length + 4, 'all of it to leave');
    await until(() => lengthOf(server.received) === large.length + 4, 'all of it to arrive');
    expect(Buffer.concat(server.received).equals(Buffer.concat([large, ...small]))).toBe(true);
    transport.write([Uint8Array.of(5)]);
    await until(() => transport.sent === large.length + 5, 'the last');
    await transport.close();
  });

  it('over a socket that closes, which still sends what it was given', async () => {
    const server = await reader();
    const transport = await openNodeTransport(target(server.port));
    const socket = await server.socket;
    const bytes = numbered(3 << 20);
    transport.write([bytes]);
    const closed = transport.close();
    transport.write([Uint8Array.of(9)]);
    socket.resume();
    await closed;
    await until(() => lengthOf(server.received) === bytes.length, 'all of it to arrive');
    expect(Buffer.concat(server.received).equals(bytes)).toBe(true);
  });

  it('over the streams of the Workers runtime', async () => {
    const received: Uint8Array[] = [];
    let go = (): void => undefined;
    streams.writable = new WritableStream<Uint8Array>({
      write: async (chunk) => {
        await new Promise<void>((resolve) => {
          go = resolve;
        });
        received.push(chunk);
      },
    });
    const transport = await openWorkersTransport(target(5150));
    const bytes = numbered(150_000);
    transport.write([bytes, Uint8Array.of(7)]);
    expect(transport.sent).toBe(0);
    const steps = new Set<number>();
    await until(() => {
      steps.add(transport.sent ?? -1);
      go();
      return transport.sent === bytes.length + 1;
    }, 'all of it to leave');
    expect(steps.size).toBeGreaterThan(3);
    expect(Buffer.concat(received).equals(Buffer.concat([bytes, Uint8Array.of(7)]))).toBe(true);
    await transport.close();
  });
});
