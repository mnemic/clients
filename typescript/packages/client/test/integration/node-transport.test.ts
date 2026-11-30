// SPDX-License-Identifier: Apache-2.0
// The node:net transport races the addresses a host name resolves to, as RFC 8305 has it, until one accepts the connection
// (connection.md#urls), and over node:tls checks the certificate for the name it is given and presents a client certificate. The
// resolver is stubbed; the sockets are real, on loopback, so the file runs with the integration tests, and the certificates are
// made with the openssl command, as the guide test makes its client certificate.
import { execFile } from 'node:child_process';
import dns from 'node:dns';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import tls from 'node:tls';
import { promisify } from 'node:util';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { MnemicConnectionError } from '../../src/index.ts';
import { interleave, openNodeTransport } from '../../src/transport/node.ts';
import type { TlsOptions } from '../../src/transport/transport.ts';

/** A loopback listener on 127.0.0.1 alone, and the addresses that connected to it. */
async function listener(): Promise<{ port: number; accepted: string[]; close: () => Promise<void> }> {
  const accepted: string[] = [];
  const server = net.createServer((socket) => {
    accepted.push(socket.localAddress ?? '');
    socket.destroy();
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const port = (server.address() as net.AddressInfo).port;
  return {
    port,
    accepted,
    close: () =>
      new Promise<void>((resolve) =>
        server.close(() => {
          resolve();
        }),
      ),
  };
}

function stubResolver(addresses: readonly string[]): void {
  vi.spyOn(dns.promises, 'lookup').mockResolvedValue(
    addresses.map((address) => ({ address, family: address.includes(':') ? 6 : 4 })) as never,
  );
}

describe('the node:net transport', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('connects to the next address when one refuses the connection', async () => {
    const server = await listener();
    try {
      // Nothing listens on [::1] at this port, so the first address refuses or cannot be reached; the second accepts.
      stubResolver(['::1', '127.0.0.1']);
      const transport = await openNodeTransport({
        host: 'db.test',
        port: server.port,
        tls: null,
        signal: AbortSignal.timeout(10_000),
        connectTimeout: 5_000,
        tlsTimeout: 10_000,
      });
      await transport.close();
      expect(dns.promises.lookup).toHaveBeenCalledWith('db.test', { all: true, order: 'verbatim' });
      expect(server.accepted).toEqual(['127.0.0.1']);
    } finally {
      await server.close();
    }
  });

  it('races the addresses, so one that never answers holds the next back for a moment only', async () => {
    const server = await listener();
    try {
      // TEST-NET-1 (RFC 5737) is routed and answered by no host, so a connect to it waits for its timeout.
      stubResolver(['192.0.2.1', '127.0.0.1']);
      const started = performance.now();
      const transport = await openNodeTransport({
        host: 'db.test',
        port: server.port,
        tls: null,
        signal: AbortSignal.timeout(10_000),
        connectTimeout: 5_000,
        tlsTimeout: 10_000,
      });
      const took = performance.now() - started;
      await transport.close();
      expect(took).toBeLessThan(2_000);
      expect(server.accepted).toEqual(['127.0.0.1']);
    } finally {
      await server.close();
    }
  });

  it("interleaves the families in the first family's order", () => {
    expect(interleave(['::1', 'fe80::1', '127.0.0.1', '127.0.0.2'])).toEqual(['::1', '127.0.0.1', 'fe80::1', '127.0.0.2']);
    expect(interleave(['127.0.0.1', '127.0.0.2', '::1'])).toEqual(['127.0.0.1', '::1', '127.0.0.2']);
  });

  it('fails with the last refusal when no address accepts', async () => {
    const server = await listener();
    const port = server.port;
    await server.close();
    stubResolver(['127.0.0.1', '127.0.0.1']);
    await expect(
      openNodeTransport({
        host: 'db.test',
        port,
        tls: null,
        signal: AbortSignal.timeout(10_000),
        connectTimeout: 5_000,
        tlsTimeout: 10_000,
      }),
    ).rejects.toMatchObject({
      name: 'MnemicConnectionError',
      reason: 'connect-failed',
    });
  });

  it('fails as a timeout when the TLS handshake does not complete within its bound', async () => {
    // A listener that accepts the TCP connection and never answers the ClientHello.
    const silent = net.createServer(() => undefined);
    await new Promise<void>((resolve) => silent.listen(0, '127.0.0.1', resolve));
    const port = (silent.address() as net.AddressInfo).port;
    const started = Date.now();
    try {
      await expect(
        openNodeTransport({
          host: '127.0.0.1',
          port,
          tls: { fingerprint: '0'.repeat(64) },
          signal: AbortSignal.timeout(10_000),
          connectTimeout: 5_000,
          tlsTimeout: 200,
        }),
      ).rejects.toMatchObject({ name: 'MnemicConnectionError', reason: 'timeout' });
      expect(Date.now() - started).toBeLessThan(5_000);
    } finally {
      silent.close();
    }
  });

  it('bounds opening the TCP connection in total, resolving the name included', async () => {
    vi.spyOn(dns.promises, 'lookup').mockImplementation(
      () =>
        new Promise((resolve) => {
          setTimeout(() => {
            resolve([{ address: '127.0.0.1', family: 4 }] as never);
          }, 2_000);
        }) as never,
    );
    const started = Date.now();
    await expect(
      openNodeTransport({
        host: 'db.test',
        port: 1,
        tls: null,
        signal: AbortSignal.timeout(10_000),
        connectTimeout: 100,
        tlsTimeout: 10_000,
      }),
    ).rejects.toMatchObject({ name: 'MnemicConnectionError', reason: 'timeout' });
    expect(Date.now() - started).toBeLessThan(1_500);
  });

  it('fails as connect-failed when the name resolves to nothing', async () => {
    vi.spyOn(dns.promises, 'lookup').mockRejectedValue(Object.assign(new Error('getaddrinfo ENOTFOUND db.test'), { code: 'ENOTFOUND' }));
    const failure = openNodeTransport({
      host: 'db.test',
      port: 1,
      tls: null,
      signal: AbortSignal.timeout(10_000),
      connectTimeout: 5_000,
      tlsTimeout: 10_000,
    });
    await expect(failure).rejects.toBeInstanceOf(MnemicConnectionError);
    await expect(failure).rejects.toMatchObject({ reason: 'connect-failed' });
  });
});

/** What a TLS listener saw of each client: the server name it sent and the subject of the certificate it presented. */
interface Handshake {
  readonly serverName: string | false | null;
  readonly clientSubject: string | undefined;
}

/** A TLS listener on 127.0.0.1 with a certificate for `db.test`, which asks each client for a certificate and accepts any. */
async function tlsListener(cert: string, key: string): Promise<{ port: number; handshakes: Handshake[]; close: () => Promise<void> }> {
  const handshakes: Handshake[] = [];
  const server = tls.createServer({ cert, key, requestCert: true, rejectUnauthorized: false }, (socket) => {
    const peer = socket.getPeerCertificate();
    handshakes.push({ serverName: socket.servername, clientSubject: (peer.subject as { CN?: string } | undefined)?.CN });
    socket.end();
  });
  server.on('tlsClientError', () => undefined);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  return {
    port: (server.address() as net.AddressInfo).port,
    handshakes,
    close: () =>
      new Promise<void>((resolve) =>
        server.close(() => {
          resolve();
        }),
      ),
  };
}

describe('the node:tls transport', () => {
  const run = promisify(execFile);
  let folder = '';
  let serverCert = '';
  let serverKey = '';
  let clientCert = '';
  let clientKey = '';
  let clientArchive = new Uint8Array();

  beforeAll(async () => {
    folder = await mkdtemp(join(tmpdir(), 'mnemic-tls-'));
    const certificate = (name: string, subject: string, extension: string[]): Promise<unknown> =>
      run(
        'openssl',
        [
          'req',
          '-x509',
          '-newkey',
          'rsa:2048',
          '-nodes',
          '-keyout',
          `${name}-key.pem`,
          '-out',
          `${name}.pem`,
          '-days',
          '1',
          '-subj',
          subject,
          ...extension,
        ],
        { cwd: folder },
      );
    await certificate('server', '/CN=db.test', ['-addext', 'subjectAltName=DNS:db.test']);
    await certificate('client', '/CN=client.test', []);
    await run(
      'openssl',
      ['pkcs12', '-export', '-inkey', 'client-key.pem', '-in', 'client.pem', '-out', 'client.p12', '-passout', 'pass:archive'],
      {
        cwd: folder,
      },
    );
    const text = (file: string): Promise<string> => readFile(join(folder, file), 'utf8');
    serverCert = await text('server.pem');
    serverKey = await text('server-key.pem');
    clientCert = await text('client.pem');
    clientKey = await text('client-key.pem');
    clientArchive = new Uint8Array(await readFile(join(folder, 'client.p12')));
  });

  afterAll(() => rm(folder, { recursive: true, force: true }));

  function open(port: number, options: TlsOptions): ReturnType<typeof openNodeTransport> {
    return openNodeTransport({
      host: '127.0.0.1',
      port,
      tls: options,
      signal: AbortSignal.timeout(10_000),
      connectTimeout: 5_000,
      tlsTimeout: 5_000,
    });
  }

  it('sends tls.serverName and checks the certificate for it, whatever address the host is', async () => {
    const server = await tlsListener(serverCert, serverKey);
    try {
      const transport = await open(server.port, { ca: serverCert, serverName: 'db.test' });
      await transport.close();
      expect(server.handshakes.map((handshake) => handshake.serverName)).toEqual(['db.test']);
    } finally {
      await server.close();
    }
  });

  it.each([
    ['a tls.serverName the certificate does not carry', { serverName: 'other.test' }],
    ['no tls.serverName, for an address the certificate does not name', {}],
  ])('refuses the certificate for %s, as tls-failed', async (_, name) => {
    const server = await tlsListener(serverCert, serverKey);
    try {
      await expect(open(server.port, { ca: serverCert, ...name })).rejects.toMatchObject({
        name: 'MnemicConnectionError',
        reason: 'tls-failed',
      });
    } finally {
      await server.close();
    }
  });

  it.each([
    ['a PEM certificate and key', (): TlsOptions => ({ clientCertificate: { cert: clientCert, key: clientKey } })],
    ['a PKCS #12 archive and its passphrase', (): TlsOptions => ({ clientCertificate: { pfx: clientArchive, passphrase: 'archive' } })],
  ])('presents %s as the client certificate', async (_, client) => {
    const server = await tlsListener(serverCert, serverKey);
    try {
      const transport = await open(server.port, { ca: serverCert, serverName: 'db.test', ...client() });
      await transport.close();
      expect(server.handshakes.map((handshake) => handshake.clientSubject)).toEqual(['client.test']);
    } finally {
      await server.close();
    }
  });
});
