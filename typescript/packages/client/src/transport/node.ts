// SPDX-License-Identifier: Apache-2.0
// The transport over node:net and node:tls, which Node.js runs and Bun and Deno provide.
import { createHash, timingSafeEqual, X509Certificate } from 'node:crypto';
import dns from 'node:dns';
import net from 'node:net';
import tls from 'node:tls';
import { MnemicConnectionError } from '../errors.ts';
import { fingerprintBytes, subjectPublicKeyInfoOf, trustedFingerprints } from './fingerprint.ts';
import { piecesOf, type TlsOptions, type Transport, type TransportTarget } from './transport.ts';

/** Bytes read and not yet taken above which the socket stops reading, so a slow consumer slows the server. */
const READ_HIGH_WATER = 1 << 20;

/** The most bytes the socket is given before those given before have left. */
const MOST_AT_ONCE = 1 << 16;

/** How long a closing client waits for the server to release the connection before it destroys the socket. */
const CLOSE_GRACE_MS = 2_000;

class NodeTransport implements Transport {
  readonly #socket: net.Socket;
  readonly #chunks: Uint8Array[] = [];
  #buffered = 0;
  #ended = false;
  #error: Error | null = null;
  #wake: (() => void) | null = null;
  /** What `write` was given and the socket was not yet, while it still has bytes to send. */
  #waiting: Uint8Array[] = [];
  #sending = false;
  #sent = 0;
  readonly #closed: Promise<void>;

  constructor(socket: net.Socket) {
    this.#socket = socket;
    this.#closed = new Promise((resolve) => {
      socket.once('close', () => {
        resolve();
      });
    });
    socket.on('data', (chunk: Buffer) => {
      this.#chunks.push(new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength));
      this.#buffered += chunk.byteLength;
      if (this.#buffered > READ_HIGH_WATER) {
        socket.pause();
      }
      this.#notify();
    });
    socket.on('end', () => {
      this.#ended = true;
      this.#notify();
    });
    socket.on('error', (error: Error) => {
      this.#error ??= new MnemicConnectionError(`The connection failed: ${error.message}`, 'io', { cause: error });
      this.#notify();
    });
    socket.on('close', () => {
      this.#ended = true;
      this.#notify();
    });
  }

  #notify(): void {
    const wake = this.#wake;
    this.#wake = null;
    wake?.();
  }

  async read(): Promise<Uint8Array | null> {
    for (;;) {
      const chunk = this.#chunks.shift();
      if (chunk !== undefined) {
        this.#buffered -= chunk.byteLength;
        if (this.#buffered <= READ_HIGH_WATER && this.#socket.isPaused()) {
          this.#socket.resume();
        }
        return chunk;
      }
      if (this.#error !== null) {
        throw this.#error;
      }
      if (this.#ended) {
        return null;
      }
      await new Promise<void>((resolve) => {
        this.#wake = resolve;
      });
    }
  }

  write(chunks: readonly Uint8Array[]): void {
    if (this.#socket.destroyed || this.#socket.writableEnded) {
      return;
    }
    this.#waiting.push(...piecesOf(chunks));
    if (!this.#sending) {
      this.#send();
    }
  }

  get sent(): number {
    return this.#sent;
  }

  /** Gives the socket what waits, one piece or as many small ones as make one, and goes on once they have left. */
  #send(): void {
    let bytes = 0;
    let count = 0;
    for (const { byteLength } of this.#waiting) {
      if (count > 0 && bytes + byteLength > MOST_AT_ONCE) {
        break;
      }
      bytes += byteLength;
      count++;
    }
    this.#sending = count > 0;
    this.#give(this.#waiting.splice(0, count), () => {
      this.#sent += bytes;
      if (!this.#socket.destroyed) {
        this.#send();
      }
    });
  }

  #give(chunks: readonly Uint8Array[], left?: () => void): void {
    if (chunks.length > 1) {
      this.#socket.cork();
    }
    for (const [at, chunk] of chunks.entries()) {
      this.#socket.write(chunk, at === chunks.length - 1 ? left : undefined);
    }
    if (chunks.length > 1) {
      this.#socket.uncork();
    }
  }

  async close(): Promise<void> {
    const socket = this.#socket;
    if (!socket.destroyed) {
      this.#give(this.#waiting.splice(0));
      socket.end();
      // The server reads and discards until the client's side ends, then releases the socket; give it a moment.
      const timer = setTimeout(() => socket.destroy(), CLOSE_GRACE_MS);
      timer.unref();
      socket.resume();
      await this.#closed;
      clearTimeout(timer);
    }
  }
}

function asBuffers(value: string | Uint8Array | readonly (string | Uint8Array)[]): (string | Buffer)[] {
  const list = Array.isArray(value) ? (value as readonly (string | Uint8Array)[]) : [value as string | Uint8Array];
  return list.map((item) => (typeof item === 'string' ? item : Buffer.from(item.buffer, item.byteOffset, item.byteLength)));
}

/** The operating system's trusted roots where the runtime exposes them; otherwise the runtime's own default store. */
function systemRoots(): string[] | undefined {
  const getter = (tls as { getCACertificates?: (type: 'system') => string[] }).getCACertificates;
  if (typeof getter !== 'function') {
    return undefined;
  }
  try {
    const roots = getter('system');
    return roots.length > 0 ? roots : undefined;
  } catch {
    return undefined;
  }
}

function tlsConnectOptions(
  target: TransportTarget,
  address: string,
  options: TlsOptions,
  fingerprints: readonly Uint8Array[],
): tls.ConnectionOptions {
  // The certificate is checked for the URL's host, or the name the options give, whichever address the name resolved to.
  const serverName = options.serverName ?? target.host;
  const connectOptions: tls.ConnectionOptions = {
    host: address,
    port: target.port,
    minVersion: 'TLSv1.2',
    maxVersion: 'TLSv1.3',
    // A fingerprint replaces the authorities and the host name; the certificate is checked against it once the handshake completes.
    rejectUnauthorized: fingerprints.length === 0,
    ...(net.isIP(serverName) === 0 ? { servername: serverName } : {}),
  };
  if (fingerprints.length === 0) {
    const ca = options.ca === undefined ? systemRoots() : asBuffers(options.ca);
    if (ca !== undefined) {
      connectOptions.ca = ca;
    }
    if (options.serverName !== undefined) {
      const name = options.serverName;
      connectOptions.checkServerIdentity = (_host, cert) => tls.checkServerIdentity(name, cert);
    }
  }
  const client = options.clientCertificate;
  if (client !== undefined) {
    if ('pfx' in client) {
      connectOptions.pfx = Buffer.from(client.pfx);
    } else {
      connectOptions.cert = asBuffers(client.cert);
      connectOptions.key = asBuffers(client.key);
    }
    if (client.passphrase !== undefined) {
      connectOptions.passphrase = client.passphrase;
    }
  }
  return connectOptions;
}

/**
 * The fingerprint of the DER certificate `certificate`: the SHA-256 of the `subjectPublicKeyInfo` bytes it holds, or `null` for one
 * that is no DER certificate of that shape.
 */
export function certificateFingerprint(certificate: Uint8Array): Uint8Array | null {
  const key = subjectPublicKeyInfoOf(certificate);
  return key === null ? null : new Uint8Array(createHash('sha256').update(key).digest());
}

/**
 * Checks the DER certificate a server presented, trusted by its fingerprint: that it is one of those the client was given, and the
 * certificate's validity period.
 */
export function checkFingerprint(raw: Uint8Array | undefined, trusted: readonly Uint8Array[]): MnemicConnectionError | null {
  if (raw === undefined || raw.length === 0) {
    return new MnemicConnectionError('The server presented no certificate.', 'certificate-fingerprint-mismatch');
  }
  const fingerprint = certificateFingerprint(raw);
  if (fingerprint === null) {
    return new MnemicConnectionError(
      "The server's certificate is no DER certificate whose subjectPublicKeyInfo can be found, so it has no fingerprint.",
      'certificate-fingerprint-mismatch',
    );
  }
  if (!trusted.some((expected) => timingSafeEqual(fingerprint, expected))) {
    return new MnemicConnectionError(
      `The server's certificate has the fingerprint ${Buffer.from(fingerprint).toString('hex').toUpperCase()}, not ${trusted.length === 1 ? 'the one' : 'one of those'} the client was given.`,
      'certificate-fingerprint-mismatch',
    );
  }
  const x509 = new X509Certificate(raw);
  const now = Date.now();
  if (now < Date.parse(x509.validFrom) || now > Date.parse(x509.validTo)) {
    return new MnemicConnectionError(
      `The certificate the fingerprint names is valid only from ${x509.validFrom} to ${x509.validTo}.`,
      'certificate-expired',
    );
  }
  return null;
}

/** The addresses a host name resolves to, IPv6 and IPv4 alike, in the order the resolver gives them; an address is itself. */
async function addressesOf(target: TransportTarget, deadline: number): Promise<string[]> {
  if (net.isIP(target.host) !== 0) {
    return [target.host];
  }
  const { promise: aborted, reject } = Promise.withResolvers<never>();
  const onAbort = (): void => {
    const reason: unknown = target.signal.reason;
    reject(reason instanceof Error ? reason : new MnemicConnectionError('Opening the connection was aborted.', 'timeout'));
  };
  target.signal.addEventListener('abort', onAbort, { once: true });
  const timer = setTimeout(
    () => {
      reject(new MnemicConnectionError(`Resolving ${target.host} took longer than ${target.connectTimeout} ms.`, 'timeout'));
    },
    Math.max(0, deadline - performance.now()),
  );
  try {
    const found = await Promise.race([dns.promises.lookup(target.host, { all: true, order: 'verbatim' }), aborted]);
    return found.map((entry) => entry.address);
  } catch (error) {
    if (target.signal.aborted || (error instanceof MnemicConnectionError && error.reason === 'timeout')) {
      throw error;
    }
    const message = error instanceof Error ? error.message : String(error);
    throw new MnemicConnectionError(`The host ${target.host} could not be resolved: ${message}`, 'connect-failed', { cause: error });
  } finally {
    clearTimeout(timer);
    target.signal.removeEventListener('abort', onAbort);
  }
}

/** How long an attempt that has neither connected nor failed holds the next one back (RFC 8305, section 5), in milliseconds. */
const ATTEMPT_DELAY = 250;

/**
 * Opens a TCP connection, inside TLS 1.2 or 1.3 for `tcps://`, with Nagle's algorithm off. A host name's addresses race, as
 * RFC 8305 (Happy Eyeballs v2) has it: the families interleaved, the next attempt started when the last fails or 250
 * milliseconds after it started, the first to accept the TCP connection kept and every other attempt aborted, a transport one of
 * them opens late closed. A TLS failure there is the connection's.
 */
export async function openNodeTransport(target: TransportTarget): Promise<Transport> {
  const fingerprints = target.tls === null ? [] : trustedFingerprints(target.tls).map(fingerprintBytes);
  // One bound covers resolving the name and trying every address it resolves to.
  const deadline = performance.now() + target.connectTimeout;
  const addresses = interleave(await addressesOf(target, deadline));
  const race = new AbortController();
  const attempts: TransportTarget = { ...target, signal: AbortSignal.any([target.signal, race.signal]) };
  const last: { refused: Error | null } = { refused: null };
  let opened: Transport | null;
  try {
    opened = await new Promise<Transport | null>((resolve, reject) => {
      let started = 0;
      let running = 0;
      let done = false;
      let next: ReturnType<typeof setTimeout> | null = null;
      const end = (settle: () => void): void => {
        done = true;
        if (next !== null) {
          clearTimeout(next);
        }
        settle();
      };
      const exhausted = (): void => {
        if (!done && running === 0 && started >= addresses.length) {
          end(() => {
            resolve(null);
          });
        }
      };
      const start = (): void => {
        if (next !== null) {
          clearTimeout(next);
          next = null;
        }
        if (done || started >= addresses.length) {
          exhausted();
          return;
        }
        const left = Math.ceil(deadline - performance.now());
        const address = addresses[started++];
        if (address === undefined || left <= 0) {
          exhausted();
          return;
        }
        running++;
        next = setTimeout(start, ATTEMPT_DELAY);
        openAddress(attempts, address, fingerprints, left).then(
          (transport) => {
            running--;
            if (done) {
              void transport.close();
              return;
            }
            end(() => {
              resolve(transport);
            });
          },
          (error: unknown) => {
            running--;
            if (done) {
              return;
            }
            // An address that refused or did not accept the TCP connection in time gives way to the next one at once.
            if (!(error instanceof AddressRefused) || target.signal.aborted) {
              end(() => {
                reject(error instanceof Error ? error : new MnemicConnectionError(String(error), 'connect-failed'));
              });
              return;
            }
            last.refused = error.error;
            start();
          },
        );
      };
      start();
    });
  } finally {
    // The attempts still running end; one that opens a transport anyway closes it, the race being decided.
    race.abort(new MnemicConnectionError('Another address of the host accepted the connection first.', 'connect-failed'));
  }
  if (opened !== null) {
    return opened;
  }
  const refused = last.refused;
  if (performance.now() >= deadline) {
    throw new MnemicConnectionError(
      `Connecting to ${target.host}:${target.port} took longer than ${target.connectTimeout} ms.`,
      'timeout',
      {
        cause: refused,
      },
    );
  }
  throw refused ?? new MnemicConnectionError(`The host ${target.host} resolves to no address.`, 'connect-failed');
}

/**
 * The addresses in the order they are tried (RFC 8305, section 4): the resolver's first address's family first, then the
 * families taking turns, each in the resolver's order.
 */
export function interleave(addresses: readonly string[]): string[] {
  const first = addresses[0];
  if (first === undefined) {
    return [];
  }
  const sameFamily = (address: string): boolean => address.includes(':') === first.includes(':');
  const one = addresses.filter(sameFamily)[Symbol.iterator]();
  const other = addresses.filter((address) => !sameFamily(address))[Symbol.iterator]();
  const ordered: string[] = [];
  for (;;) {
    const a = one.next();
    const b = other.next();
    if (a.done === true && b.done === true) {
      return ordered;
    }
    if (a.done !== true) {
      ordered.push(a.value);
    }
    if (b.done !== true) {
      ordered.push(b.value);
    }
  }
}

/** A failure to open the TCP connection to one address, after which the next address is tried. */
class AddressRefused extends Error {
  readonly error: MnemicConnectionError;

  constructor(error: MnemicConnectionError) {
    super(error.message, { cause: error });
    this.error = error;
  }
}

function openAddress(
  target: TransportTarget,
  address: string,
  fingerprints: readonly Uint8Array[],
  tcpTimeout: number,
): Promise<Transport> {
  const where = address === target.host ? `${target.host}:${target.port}` : `${target.host}:${target.port} (${address})`;
  return new Promise<Transport>((resolve, reject) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const secure = target.tls === null ? null : tls.connect(tlsConnectOptions(target, address, target.tls, fingerprints));
    const socket: net.Socket = secure ?? net.connect({ host: address, port: target.port, noDelay: true });
    socket.setNoDelay(true);
    socket.setKeepAlive(true, 60_000);
    const fail = (error: Error): void => {
      if (!settled) {
        settled = true;
        if (timer !== null) {
          clearTimeout(timer);
        }
        target.signal.removeEventListener('abort', onAbort);
        socket.destroy();
        reject(error);
      }
    };
    // Opening the TCP connection is bounded, and once it is open so is the TLS handshake.
    timer = setTimeout(() => {
      fail(
        new AddressRefused(new MnemicConnectionError(`Connecting to ${where} took longer than ${target.connectTimeout} ms.`, 'timeout')),
      );
    }, tcpTimeout);
    const onAbort = (): void => {
      const reason: unknown = target.signal.reason;
      fail(reason instanceof Error ? reason : new MnemicConnectionError('Opening the connection was aborted.', 'timeout'));
    };
    if (target.signal.aborted) {
      onAbort();
      return;
    }
    target.signal.addEventListener('abort', onAbort, { once: true });
    let tcpConnected = false;
    socket.once('connect', () => {
      tcpConnected = true;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      if (target.tls !== null && !settled) {
        timer = setTimeout(() => {
          fail(new MnemicConnectionError(`The TLS handshake with ${where} took longer than ${target.tlsTimeout} ms.`, 'timeout'));
        }, target.tlsTimeout);
      }
    });
    const onError = (error: Error): void => {
      if (target.tls !== null && tcpConnected) {
        fail(new MnemicConnectionError(`Connecting to ${where} failed: ${error.message}`, 'tls-failed', { cause: error }));
      } else {
        fail(
          new AddressRefused(
            new MnemicConnectionError(`Connecting to ${where} failed: ${error.message}`, 'connect-failed', { cause: error }),
          ),
        );
      }
    };
    const onClose = (): void => {
      if (tcpConnected) {
        fail(new MnemicConnectionError(`The connection to ${where} closed while it opened.`, 'tls-failed'));
      } else {
        fail(new AddressRefused(new MnemicConnectionError(`The connection to ${where} closed while it opened.`, 'connect-failed')));
      }
    };
    socket.on('error', onError);
    socket.once('close', onClose);
    const opened = (): void => {
      if (settled) {
        return;
      }
      if (fingerprints.length > 0 && secure !== null) {
        const refusal = checkFingerprint((secure.getPeerCertificate(false) as { raw?: Buffer }).raw, fingerprints);
        if (refusal !== null) {
          fail(refusal);
          return;
        }
      }
      settled = true;
      if (timer !== null) {
        clearTimeout(timer);
      }
      target.signal.removeEventListener('abort', onAbort);
      socket.removeListener('error', onError);
      socket.removeListener('close', onClose);
      resolve(new NodeTransport(socket));
    };
    socket.once(target.tls === null ? 'connect' : 'secureConnect', opened);
  });
}
