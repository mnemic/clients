// SPDX-License-Identifier: Apache-2.0
// The transport over the Workers runtime's `cloudflare:sockets`. The runtime runs TLS itself and validates the server's
// certificate against the public authorities for the host it was asked for: it exposes no certificate, so it cannot check one's
// fingerprint, trust another authority or present a client certificate, and the transport refuses those options, a URL's
// fingerprint among them, rather than ignore them.
import { connect, type Socket } from 'cloudflare:sockets';
import { MnemicConnectionError } from '../errors.ts';
import { trustedFingerprints } from './fingerprint.ts';
import { piecesOf, type Transport, type TransportTarget } from './transport.ts';

class WorkersTransport implements Transport {
  readonly #socket: Socket;
  readonly #reader: ReadableStreamDefaultReader<Uint8Array>;
  readonly #writer: WritableStreamDefaultWriter<Uint8Array>;
  #writing: Promise<void> = Promise.resolve();
  #sent = 0;
  #error: Error | null = null;
  #closed = false;

  constructor(socket: Socket) {
    this.#socket = socket;
    this.#reader = socket.readable.getReader();
    this.#writer = socket.writable.getWriter();
  }

  /** A write that failed, which fails the reads after it. */
  #failure(): Error | null {
    return this.#error;
  }

  async read(): Promise<Uint8Array | null> {
    if (this.#error !== null) {
      throw this.#error;
    }
    try {
      const { value, done } = await this.#reader.read();
      return done ? null : value;
    } catch (cause) {
      if (this.#closed) {
        return null;
      }
      throw this.#failure() ?? new MnemicConnectionError(`The connection failed: ${String(cause)}`, 'io', { cause });
    }
  }

  write(chunks: readonly Uint8Array[]): void {
    if (this.#closed) {
      return;
    }
    // Writes are chained, so frames leave in order; a failed write fails the next read.
    for (const piece of piecesOf(chunks)) {
      this.#writing = this.#writing.then(
        async () => {
          await this.#writer.write(piece);
          this.#sent += piece.byteLength;
        },
        () => undefined,
      );
    }
    this.#writing.catch((cause: unknown) => {
      this.#error ??= new MnemicConnectionError(`Writing to the connection failed: ${String(cause)}`, 'io', { cause });
    });
  }

  get sent(): number {
    return this.#sent;
  }

  async close(): Promise<void> {
    if (this.#closed) {
      return;
    }
    this.#closed = true;
    try {
      await this.#writing;
      await this.#writer.close();
    } catch {
      // The socket closes below whether or not its writable side could finish.
    }
    try {
      await this.#socket.close();
    } catch {
      // Already closed by the server.
    }
  }
}

/** Opens a TCP connection through `cloudflare:sockets`, inside TLS for `tcps://`. */
export async function openWorkersTransport(target: TransportTarget): Promise<Transport> {
  const tls = target.tls;
  if (tls !== null && (trustedFingerprints(tls).length > 0 || tls.ca !== undefined || tls.clientCertificate !== undefined)) {
    throw new TypeError(
      'Cloudflare Workers validates a server certificate only against the public authorities: it cannot check a fingerprint, from the options or the URL, trust another authority or present a client certificate.',
    );
  }
  if (tls?.serverName !== undefined && tls.serverName !== target.host) {
    throw new TypeError('Cloudflare Workers validates the certificate for the host it connects to; it takes no other server name.');
  }
  target.signal.throwIfAborted();
  let socket: Socket;
  try {
    socket = connect({ hostname: target.host, port: target.port }, { secureTransport: tls === null ? 'off' : 'on', allowHalfOpen: false });
  } catch (cause) {
    throw new MnemicConnectionError(`Connecting to ${target.host}:${target.port} failed: ${String(cause)}`, 'connect-failed', { cause });
  }
  const onAbort = (): void => {
    void socket.close();
  };
  target.signal.addEventListener('abort', onAbort, { once: true });
  // Workers opens the TCP connection and runs TLS in one step, which both bounds together bound.
  const bound = target.connectTimeout + (tls === null ? 0 : target.tlsTimeout);
  // Set from the timer, which the type checker's flow analysis does not follow.
  const deadline = { passed: false };
  const timer = setTimeout(() => {
    deadline.passed = true;
    void socket.close();
  }, bound);
  try {
    await socket.opened;
  } catch (cause) {
    if (deadline.passed) {
      throw new MnemicConnectionError(`Connecting to ${target.host}:${target.port} took longer than ${bound} ms.`, 'timeout', { cause });
    }
    if (target.signal.aborted) {
      throw target.signal.reason instanceof Error
        ? target.signal.reason
        : new MnemicConnectionError('Opening the connection was aborted.', 'timeout');
    }
    throw new MnemicConnectionError(
      `Connecting to ${target.host}:${target.port} failed: ${String(cause)}`,
      tls === null ? 'connect-failed' : 'tls-failed',
      {
        cause,
      },
    );
  } finally {
    clearTimeout(timer);
    target.signal.removeEventListener('abort', onAbort);
  }
  return new WorkersTransport(socket);
}
