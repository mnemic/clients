// SPDX-License-Identifier: Apache-2.0
// TLS against the live test server's own certificate, which the client trusts by its fingerprint, the SHA-256 of the
// certificate's subjectPublicKeyInfo bytes (conventions.md#certificate-fingerprints), given in the options or the URL's
// ?fingerprint=, and by nothing else: the SHA-256 of the whole certificate names the certificate rather than its key, so it is
// another certificate's fingerprint and refused. A refused certificate, by its fingerprint or its validity period, is refused
// before the client writes anything to the server, so its credentials never reach a server it does not trust.
import { createHash } from 'node:crypto';
import { connect as tlsConnect } from 'node:tls';
import { describe, expect, it, vi } from 'vitest';
import { connect, createClient, MnemicConnectionError } from '../../src/index.ts';
import { openNodeTransport } from '../../src/transport/node.ts';
import type { TransportFactory } from '../../src/transport/transport.ts';
import { required, withDatabase } from './support.ts';

/** The TLS test server's URL for a server-level connection, with the URL's own fingerprint when one is given. */
function serverUrl(fingerprint?: string): string {
  const url = withDatabase(required('MNEMIC_TEST_TLS_URL'), '');
  return fingerprint === undefined ? url : `${url}?fingerprint=${fingerprint}`;
}

/** The fingerprint the server logged, as the test's environment gives it. */
function fingerprint(): string {
  return required('MNEMIC_TEST_TLS_FINGERPRINT');
}

/** The SHA-256 of the whole DER certificate the TLS test server presents, which is no fingerprint. */
async function wholeCertificateHash(): Promise<string> {
  const url = new URL(required('MNEMIC_TEST_TLS_URL'));
  return new Promise((resolve, reject) => {
    const socket = tlsConnect({ host: url.hostname, port: Number(url.port), servername: url.hostname, rejectUnauthorized: false }, () => {
      const raw = socket.getPeerCertificate().raw;
      socket.end();
      resolve(createHash('sha256').update(raw).digest('hex').toUpperCase());
    });
    socket.on('error', reject);
  });
}

/** The Node.js transport, counting the bytes the connection writes to the server over each one it opens. */
function countingTransport(): { readonly transport: TransportFactory; readonly written: () => number } {
  let written = 0;
  const transport: TransportFactory = async (target) => {
    const opened = await openNodeTransport(target);
    return {
      read: () => opened.read(),
      write: (chunks) => {
        for (const chunk of chunks) {
          written += chunk.length;
        }
        opened.write(chunks);
      },
      close: () => opened.close(),
    };
  };
  return { transport, written: () => written };
}

describe('a server trusted by its fingerprint', () => {
  it('connects by the fingerprint in the options', async () => {
    const db = await connect(serverUrl(), { tls: { fingerprint: fingerprint() } });
    try {
      expect(await db.ping()).toBeGreaterThanOrEqual(0);
      expect((await db.execute('LIST DATABASE')).kind).toBe('rows');
    } finally {
      await db.close();
    }
  });

  it("connects by the URL's fingerprint", async () => {
    const db = await connect(serverUrl(fingerprint()));
    try {
      expect((await db.execute('LIST DATABASE')).kind).toBe('rows');
    } finally {
      await db.close();
    }
  });

  it('connects by the same fingerprint in both, spelled in lower case with a colon between every two pairs', async () => {
    const spelled = fingerprint().toLowerCase().match(/../gu)!.join(':');
    const db = await connect(serverUrl(fingerprint()), { tls: { fingerprint: spelled } });
    await db.close();
  });

  it("pools connections to the server by the URL's fingerprint", async () => {
    await using client = createClient(serverUrl(fingerprint()));
    expect((await client.execute('LIST DATABASE')).kind).toBe('rows');
  });

  it('refuses the SHA-256 of the whole certificate, which names the certificate rather than its key', async () => {
    const whole = await wholeCertificateHash();
    expect(whole).not.toBe(fingerprint().toUpperCase());
    const opening = connect(serverUrl(), { tls: { fingerprint: whole } });
    await expect(opening).rejects.toBeInstanceOf(MnemicConnectionError);
    await expect(opening).rejects.toMatchObject({ reason: 'certificate-fingerprint-mismatch' });
    await expect(opening).rejects.toThrow(fingerprint().toUpperCase());
  });

  it('refuses a fingerprint that names another key, before sending its credentials', async () => {
    // The connection writes its Connect, which carries the credentials, once the transport is open: with the right
    // fingerprint the count shows it, so a count of nothing with another fingerprint shows the credentials were never sent.
    const trusted = countingTransport();
    const db = await connect(serverUrl(fingerprint()), { transport: trusted.transport });
    await db.close();
    expect(trusted.written()).toBeGreaterThan(0);

    const other = countingTransport();
    const opening = connect(serverUrl('00'.repeat(32)), { transport: other.transport });
    await expect(opening).rejects.toBeInstanceOf(MnemicConnectionError);
    await expect(opening).rejects.toMatchObject({ reason: 'certificate-fingerprint-mismatch' });
    expect(other.written()).toBe(0);
  });

  it('refuses the certificate its fingerprint names before and after its validity period', async () => {
    // Only the client's clock moves: the server's certificate is valid for a year from when the server made it or last renewed
    // it, so 2000 and 2200 lie outside its validity whichever renewal it holds.
    vi.useFakeTimers({ toFake: ['Date'] });
    try {
      for (const instant of ['2000-01-01T00:00:00Z', '2200-01-01T00:00:00Z']) {
        vi.setSystemTime(new Date(instant));
        const counting = countingTransport();
        const opening = connect(serverUrl(fingerprint()), { transport: counting.transport });
        await expect(opening).rejects.toBeInstanceOf(MnemicConnectionError);
        await expect(opening).rejects.toMatchObject({ reason: 'certificate-expired' });
        expect(counting.written()).toBe(0);
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it('refuses a self-signed certificate it was given no fingerprint of', async () => {
    await expect(connect(serverUrl())).rejects.toMatchObject({ reason: 'tls-failed' });
  });
});
