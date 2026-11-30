// SPDX-License-Identifier: Apache-2.0
// The members of the Workers runtime's `cloudflare:sockets` module the transport uses, so the package builds without the
// Workers type package.
declare module 'cloudflare:sockets' {
  interface SocketAddress {
    readonly hostname: string;
    readonly port: number;
  }

  interface SocketOptions {
    readonly secureTransport?: 'off' | 'on' | 'starttls';
    readonly allowHalfOpen?: boolean;
  }

  interface Socket {
    readonly readable: ReadableStream<Uint8Array>;
    readonly writable: WritableStream<Uint8Array>;
    readonly opened: Promise<unknown>;
    readonly closed: Promise<void>;
    close(): Promise<void>;
  }

  function connect(address: SocketAddress, options?: SocketOptions): Socket;
}
