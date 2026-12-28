// SPDX-License-Identifier: Apache-2.0
// The contract between a connection and the runtime's sockets. A transport moves bytes and runs TLS; it knows nothing of
// frames, and the connection reads only when it wants more, which is how backpressure reaches the socket.

/** One open byte stream to a server, plain or inside TLS. */
export interface Transport {
  /** The next bytes the server sent, or `null` once its stream ended at the end of what it sent. Rejects on a socket failure. */
  read(): Promise<Uint8Array | null>;
  /** Queues bytes to send, in order. A write that fails makes the next `read()` reject. */
  write(chunks: readonly Uint8Array[]): void;
  /**
   * How many of the bytes given to `write` have left so far. By it a client of several servers tells a long statement on its way from a
   * server that answers nothing; a transport that leaves it out has the client close a connection that takes longer than that to send.
   */
  readonly sent?: number;
  /** Ends the client's side of the stream, after a TLS close_notify, and releases the socket. */
  close(): Promise<void>;
}

/**
 * The most bytes given to a socket at once. It tells only when all of them have left, so a long statement goes in pieces of this size.
 */
const PIECE = 1 << 16;

/** The bytes in order, in pieces small enough to tell how far they have come. */
export function* piecesOf(chunks: readonly Uint8Array[]): Generator<Uint8Array> {
  for (const chunk of chunks) {
    for (let at = 0; at < chunk.byteLength; at += PIECE) {
      yield chunk.subarray(at, at + PIECE);
    }
  }
}

/** A client certificate for mutual TLS: a PEM certificate chain and key, or a PKCS #12 archive. */
export type ClientCertificate =
  | { readonly cert: string | Uint8Array; readonly key: string | Uint8Array; readonly passphrase?: string }
  | { readonly pfx: Uint8Array; readonly passphrase?: string };

/** How a `tcps://` connection trusts the server and presents itself. */
export interface TlsOptions {
  /**
   * The fingerprint of the server's certificate, which the server logs at every start: the SHA-256 of the DER bytes of its
   * `subjectPublicKeyInfo` as the certificate encodes them, 64 hexadecimal digits in either case with an optional `:` between two
   * pairs. It takes the place of the certificate authorities and the host name: the client accepts a certificate whose
   * fingerprint it is, inside its validity period, and no other. A URL's `?fingerprint=` gives it too, and one in both must name
   * the same bytes; beside `ca` it is refused, since each would decide alone which certificate to trust. The server renews its
   * certificate over the same key, so the fingerprint stays until the operator rotates to a new key.
   */
  readonly fingerprint?: string;
  /**
   * The fingerprints of several servers, up to 64, for a client given several addresses: a server's certificate must have one of them.
   * `fingerprint` stands for the first, so beside them it is left out or says the same. A URL gives them separated by commas.
   */
  readonly fingerprints?: readonly string[];
  /** Certificate authorities to trust instead of the operating system's, as PEM text or DER bytes; never beside a fingerprint. */
  readonly ca?: string | Uint8Array | readonly (string | Uint8Array)[];
  /** The certificate the client presents when the server asks for one (mutual TLS). */
  readonly clientCertificate?: ClientCertificate;
  /**
   * The name the certificate must carry and the client sends as SNI, by default the host it connects to; beside a fingerprint, only the
   * name sent. It holds for every server of a group.
   */
  readonly serverName?: string;
}

/** What a transport factory opens. */
export interface TransportTarget {
  readonly host: string;
  readonly port: number;
  /**
   * TLS settings for `tcps://`, or `null` for plain TCP. Their `fingerprint` is the one the URL or the options gave, as its 64
   * digits in upper case; `fingerprints` stands beside it only when the server may have one of several, and then holds them all.
   */
  readonly tls: TlsOptions | null;
  /** The most milliseconds opening the TCP connection may take, resolving the host's name and trying each address included. */
  readonly connectTimeout: number;
  /** The most milliseconds the TLS handshake may take, once the TCP connection is open. */
  readonly tlsTimeout: number;
  /** Aborts opening. */
  readonly signal: AbortSignal;
}

/** Opens a transport; the connection's own deadline aborts the signal. */
export type TransportFactory = (target: TransportTarget) => Promise<Transport>;
