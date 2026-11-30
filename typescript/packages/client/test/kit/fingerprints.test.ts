// SPDX-License-Identifier: Apache-2.0
// Every certificate of fingerprints.json: its fingerprint, the SHA-256 of the subjectPublicKeyInfo bytes the certificate holds,
// computed from its DER as the node:tls transport computes the fingerprint of the certificate a server presents
// (conformance.md#fingerprintsjson).
import { createHash } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import { certificateFingerprint } from '../../src/transport/node.ts';
import { readKit, toHex } from '../support/kit.ts';

interface KitCertificate {
  readonly name: string;
  readonly pem: string;
  readonly fingerprint: string;
  readonly note: string;
}

const kit = readKit('fingerprints.json') as { certificates: KitCertificate[] };

/** A certificate's DER, the base64 between its PEM lines. */
function derOf(pem: string): Uint8Array {
  const base64 = pem.replace(/-----(BEGIN|END) CERTIFICATE-----/gu, '').replace(/\s+/gu, '');
  return Uint8Array.from(atob(base64), (character) => character.charCodeAt(0));
}

describe('fingerprints.json', () => {
  it('holds certificates', () => {
    expect(kit.certificates.length).toBeGreaterThan(0);
  });

  it.each(kit.certificates)('takes the fingerprint of $name', (vector) => {
    const fingerprint = certificateFingerprint(derOf(vector.pem));
    expect(fingerprint).not.toBeNull();
    expect(toHex(fingerprint!).toUpperCase()).toBe(vector.fingerprint);
  });

  it.each(kit.certificates)('takes no hash of the whole certificate for $name', (vector) => {
    const der = derOf(vector.pem);
    expect(toHex(certificateFingerprint(der)!)).not.toBe(createHash('sha256').update(der).digest('hex'));
  });

  it('keeps one fingerprint for one key through a renewal', () => {
    const renewed = kit.certificates.filter((vector) => vector.name.startsWith('renewed-'));
    expect(renewed.map((vector) => vector.name)).toEqual(['renewed-first', 'renewed-second']);
    const [first, second] = renewed.map((vector) => toHex(certificateFingerprint(derOf(vector.pem))!));
    expect(first).toBe(second);
  });
});
