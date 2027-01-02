// SPDX-License-Identifier: Apache-2.0
// Certificate fingerprints (conventions.md#certificate-fingerprints): the one grammar every fingerprint the client is given is read
// by, the walk of a certificate's DER to the subjectPublicKeyInfo bytes it hashes, and the rule that combines a URL's fingerprint
// with the options' before any socket opens.
import fc from 'fast-check';
import { describe, expect, it, vi } from 'vitest';
import { connect, createClient, MnemicNoServerError, normalizeFingerprint, type TransportTarget } from '../../src/index.ts';
import { fingerprintBytes, subjectPublicKeyInfoOf } from '../../src/transport/fingerprint.ts';
import { checkFingerprint } from '../../src/transport/node.ts';
import { FakeServer } from '../support/fake-server.ts';
import { readKit } from '../support/kit.ts';

const FINGERPRINT = '5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6';
const OTHER = 'EFEFED0596C51374D9D8D135D7ED6AD9B11B5769046EAAF75C90505F4E0A3B56';

/** The pairs of a fingerprint's digits. */
function pairs(fingerprint: string): string[] {
  return fingerprint.match(/../gu)!;
}

describe('the fingerprint grammar', () => {
  it.each([
    ['in upper case', FINGERPRINT],
    ['in lower case', FINGERPRINT.toLowerCase()],
    ['in mixed case', `${FINGERPRINT.slice(0, 32).toLowerCase()}${FINGERPRINT.slice(32)}`],
    ['with a colon between every two pairs', pairs(FINGERPRINT).join(':')],
    ['with colons between some of its pairs', `${FINGERPRINT.slice(0, 8)}:${FINGERPRINT.slice(8, 16)}:${FINGERPRINT.slice(16)}`],
  ])('reads a fingerprint %s as its 64 digits in upper case', (_, text) => {
    expect(normalizeFingerprint(text)).toBe(FINGERPRINT);
  });

  it.each([
    ['an empty one', ''],
    ['one of 63 digits', FINGERPRINT.slice(1)],
    ['one of 65 digits', `${FINGERPRINT}A`],
    ['one with a digit that is not hexadecimal', `G${FINGERPRINT.slice(1)}`],
    ['one with spaces between its pairs', pairs(FINGERPRINT).join(' ')],
    ['one with a space before it', ` ${FINGERPRINT}`],
    ['one with a colon before it', `:${FINGERPRINT}`],
    ['one ending in a colon', `${pairs(FINGERPRINT).join(':')}:`],
    ['one with two colons between pairs', `${FINGERPRINT.slice(0, 2)}::${FINGERPRINT.slice(2)}`],
    ['one with a colon inside a pair', `${FINGERPRINT.slice(0, 1)}:${FINGERPRINT.slice(1)}`],
    ['one with a dash between its pairs', pairs(FINGERPRINT).join('-')],
    ['the SHA-256 written in base64', 'XI/468D9qBducTBszXmBB4ADH114e86nTFtFSaubw7Y='],
  ])('refuses %s before a socket opens', (_, text) => {
    expect(() => normalizeFingerprint(text)).toThrow(TypeError);
  });
});

/** The DER of the kit's certificate `name`. */
function certificate(name: string): Uint8Array {
  const kit = readKit('fingerprints.json') as { certificates: { name: string; pem: string }[] };
  const pem = kit.certificates.find((entry) => entry.name === name)!.pem;
  const base64 = pem.replace(/-----(BEGIN|END) CERTIFICATE-----/gu, '').replace(/\s+/gu, '');
  return Uint8Array.from(atob(base64), (character) => character.charCodeAt(0));
}

/** A DER element: its tag, its length in the shortest form, and its contents. */
function der(tag: number, ...contents: Uint8Array[]): Uint8Array {
  const body = new Uint8Array(contents.reduce((total, part) => total + part.length, 0));
  let at = 0;
  for (const part of contents) {
    body.set(part, at);
    at += part.length;
  }
  const length =
    body.length < 0x80 ? [body.length] : body.length < 0x100 ? [0x81, body.length] : [0x82, body.length >> 8, body.length & 0xff];
  return Uint8Array.from([tag, ...length, ...body]);
}

const SEQUENCE = 0x30;
const INTEGER = 0x02;
const VERSION = 0xa0;
const NAME = der(SEQUENCE, der(0x31, der(SEQUENCE, der(0x06, Uint8Array.of(0x55, 0x04, 0x03)), der(0x0c, Uint8Array.of(0x78)))));
const ALGORITHM = der(SEQUENCE, der(0x06, Uint8Array.of(0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02)));
const VALIDITY = der(SEQUENCE, der(0x17, new TextEncoder().encode('260101000000Z')), der(0x17, new TextEncoder().encode('270101000000Z')));
const KEY = der(SEQUENCE, der(SEQUENCE, der(0x06, Uint8Array.of(0x2b, 0x65, 0x70))), der(0x03, Uint8Array.of(0x00, 0x01, 0x02)));
const SIGNATURE = der(0x03, Uint8Array.of(0x00, 0x05));

/** A certificate of the shape RFC 5280 section 4.1 gives, from the parts of its tbsCertificate. */
function certificateOf(...tbs: Uint8Array[]): Uint8Array {
  return der(SEQUENCE, der(SEQUENCE, ...tbs), ALGORITHM, SIGNATURE);
}

const VERSION_3 = der(VERSION, der(INTEGER, Uint8Array.of(0x02)));
const SERIAL = der(INTEGER, Uint8Array.of(0x01));

describe("the walk of a certificate's DER to its subjectPublicKeyInfo", () => {
  it('finds the element after the version, the serial number, the algorithm, the issuer, the validity and the subject', () => {
    expect(subjectPublicKeyInfoOf(certificateOf(VERSION_3, SERIAL, ALGORITHM, NAME, VALIDITY, NAME, KEY))).toEqual(KEY);
  });

  it('finds it in a version 1 certificate, whose tbsCertificate opens with its serial number', () => {
    expect(subjectPublicKeyInfoOf(certificateOf(SERIAL, ALGORITHM, NAME, VALIDITY, NAME, KEY))).toEqual(KEY);
  });

  it('takes the bytes a certificate holds, never the key encoded anew', () => {
    const found = subjectPublicKeyInfoOf(certificate('rsa-2048-without-null'))!;
    // rsaEncryption's AlgorithmIdentifier as this certificate writes it, the OID alone, without the NULL an encoder adds.
    expect(Array.from(found.subarray(0, 17))).toEqual([
      0x30, 0x82, 0x01, 0x20, 0x30, 0x0b, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01,
    ]);
  });

  const valid = certificateOf(VERSION_3, SERIAL, ALGORITHM, NAME, VALIDITY, NAME, KEY);
  it.each([
    ['no bytes', new Uint8Array(0)],
    ['a tag without a length', Uint8Array.of(SEQUENCE)],
    ['a length that runs past the end', Uint8Array.of(SEQUENCE, 0x05, 0x30, 0x00)],
    ['a long length that runs past the end', Uint8Array.of(SEQUENCE, 0x82, 0x01)],
    ['an indefinite length, which DER has not', Uint8Array.of(SEQUENCE, 0x80, ...valid.subarray(2), 0x00, 0x00)],
    ['a length in a longer form than it needs', Uint8Array.of(SEQUENCE, 0x81, valid[1]!, ...valid.subarray(2))],
    ['a length of five bytes', Uint8Array.of(SEQUENCE, 0x85, 0x00, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00)],
    ['bytes after the certificate', Uint8Array.of(...valid, 0x00)],
    ['a certificate that is no SEQUENCE', Uint8Array.of(0x31, ...valid.subarray(1))],
    ['a tbsCertificate that is no SEQUENCE', der(SEQUENCE, der(0x31, SERIAL, ALGORITHM, NAME, VALIDITY, NAME, KEY), ALGORITHM, SIGNATURE)],
    ['a tbsCertificate without its subjectPublicKeyInfo', certificateOf(VERSION_3, SERIAL, ALGORITHM, NAME, VALIDITY, NAME)],
    ['a tbsCertificate without its serial number', certificateOf(VERSION_3, ALGORITHM, NAME, VALIDITY, NAME, KEY)],
    ['a serial number that is no INTEGER', certificateOf(VERSION_3, der(0x04, Uint8Array.of(0x01)), ALGORITHM, NAME, VALIDITY, NAME, KEY)],
    [
      'a subjectPublicKeyInfo that is no SEQUENCE',
      certificateOf(VERSION_3, SERIAL, ALGORITHM, NAME, VALIDITY, NAME, der(0x03, Uint8Array.of(0))),
    ],
    ['an element that runs past its tbsCertificate', der(SEQUENCE, Uint8Array.of(SEQUENCE, 0x03, ...SERIAL), ALGORITHM, NAME)],
    ['an empty tbsCertificate', certificateOf()],
  ])('refuses %s, returning no bytes', (_, bytes) => {
    expect(subjectPublicKeyInfoOf(bytes)).toBeNull();
  });

  it('refuses every truncation of a real certificate without a crash', () => {
    const real = certificate('ecdsa-p256');
    for (let length = 0; length < real.length; length++) {
      expect(subjectPublicKeyInfoOf(real.subarray(0, length)), `the first ${length} bytes`).toBeNull();
    }
  });

  it('returns bytes or nothing for any bytes, and throws for none', () => {
    const real = certificate('rsa-pss-3072');
    fc.assert(
      fc.property(fc.uint8Array({ maxLength: 512 }), (bytes) => {
        const found = subjectPublicKeyInfoOf(bytes);
        return found === null || found instanceof Uint8Array;
      }),
      { numRuns: 3000 },
    );
    fc.assert(
      fc.property(fc.nat(real.length - 1), fc.integer({ min: 0, max: 255 }), (at, value) => {
        const mutated = Uint8Array.from(real);
        mutated[at] = value;
        const found = subjectPublicKeyInfoOf(mutated);
        return found === null || found instanceof Uint8Array;
      }),
      { numRuns: 3000 },
    );
  });
});

/** A transport factory that records what it was asked to open, and opens the in-memory server. */
function recording(): { open: (target: TransportTarget) => Promise<FakeServer>; targets: TransportTarget[] } {
  const targets: TransportTarget[] = [];
  return {
    targets,
    open: (target) => {
      targets.push(target);
      return Promise.resolve(new FakeServer());
    },
  };
}

describe('the certificate a server presents', () => {
  const kit = readKit('fingerprints.json') as { certificates: { name: string; fingerprint: string }[] };
  const presented = certificate('ecdsa-p256');
  const own = fingerprintBytes(kit.certificates.find(({ name }) => name === 'ecdsa-p256')!.fingerprint);
  const other = fingerprintBytes(OTHER);

  it('is trusted by any one of the fingerprints given, and by no other', () => {
    expect(checkFingerprint(presented, [own])?.reason ?? 'trusted').not.toBe('certificate-fingerprint-mismatch');
    expect(checkFingerprint(presented, [other, own])?.reason ?? 'trusted').not.toBe('certificate-fingerprint-mismatch');
    expect(checkFingerprint(presented, [other])).toMatchObject({ reason: 'certificate-fingerprint-mismatch' });
    expect(checkFingerprint(presented, [other, other])?.message).toMatch(/not one of those the client was given/u);
    expect(checkFingerprint(undefined, [own])).toMatchObject({ reason: 'certificate-fingerprint-mismatch' });
  });
});

describe("a URL's fingerprint and the options'", () => {
  it.each([
    ['in the URL alone', `tcps://sa:x@fake/kit?fingerprint=${pairs(FINGERPRINT).join(':')}`, {}],
    ['in the options alone', 'tcps://sa:x@fake/kit', { fingerprint: FINGERPRINT.toLowerCase() }],
    [
      'the same in both, spelled otherwise',
      `tcps://sa:x@fake/kit?fingerprint=${FINGERPRINT}`,
      { fingerprint: pairs(FINGERPRINT).join(':') },
    ],
  ])('trust the server by the fingerprint given %s', async (_, url, tls) => {
    const transport = recording();
    const db = await connect(url, { transport: transport.open, tls });
    await db.close();
    expect(transport.targets.map((target) => target.tls?.fingerprint)).toEqual([FINGERPRINT]);
  });

  it.each([
    ['alone', { fingerprints: [FINGERPRINT, OTHER] }],
    ['beside the first of them', { fingerprint: pairs(FINGERPRINT).join(':').toLowerCase(), fingerprints: [FINGERPRINT, OTHER] }],
  ])('take several fingerprints %s', async (_, tls) => {
    const transport = recording();
    // The scripted servers tell of no group, which two addresses need, but by then they were reached.
    await expect(connect('tcps://sa:x@fake,other/kit', { transport: transport.open, tls })).rejects.toThrow(MnemicNoServerError);
    expect(transport.targets[0]?.tls).toEqual({ fingerprint: FINGERPRINT, fingerprints: [FINGERPRINT, OTHER] });
  });

  it('keep the other TLS options beside the URL’s fingerprint', async () => {
    const transport = recording();
    const db = await connect(`tcps://sa:x@fake/kit?fingerprint=${FINGERPRINT}`, { transport: transport.open, tls: { serverName: 'db' } });
    await db.close();
    expect(transport.targets[0]?.tls).toEqual({ serverName: 'db', fingerprint: FINGERPRINT });
  });

  it.each([
    ['that name different bytes', `tcps://sa:x@fake/kit?fingerprint=${FINGERPRINT}`, { fingerprint: OTHER }, /name different keys/u],
    ['in the URL beside tls.ca', `tcps://sa:x@fake/kit?fingerprint=${FINGERPRINT}`, { ca: 'PEM' }, /tls\.ca/u],
    ['in the options beside tls.ca', 'tcps://sa:x@fake/kit', { fingerprint: FINGERPRINT, ca: 'PEM' }, /tls\.ca/u],
    ['in the options, malformed', 'tcps://sa:x@fake/kit', { fingerprint: pairs(FINGERPRINT).join(' ') }, /fingerprint/u],
    ['in the options, of a type no fingerprint has', 'tcps://sa:x@fake/kit', { fingerprint: 7 as unknown as string }, /fingerprint/u],
    ['in the options of a tcp:// URL', 'tcp://sa:x@fake/kit', { fingerprint: FINGERPRINT }, /tcp:\/\//u],
    ['of two servers beside one address', 'tcps://sa:x@fake/kit', { fingerprints: [FINGERPRINT, OTHER] }, /single address/u],
    [
      'of which the one is not the first of the several',
      'tcps://sa:x@fake,other/kit',
      { fingerprint: OTHER, fingerprints: [FINGERPRINT, OTHER] },
      /first of tls\.fingerprints/u,
    ],
  ])('refuse fingerprints %s before a socket opens', async (_, url, tls, message) => {
    const transport = vi.fn<(target: TransportTarget) => Promise<FakeServer>>();
    await expect(connect(url, { transport, tls })).rejects.toThrow(TypeError);
    await expect(connect(url, { transport, tls })).rejects.toThrow(message);
    expect(() => createClient(url, { transport, tls })).toThrow(message);
    expect(transport).not.toHaveBeenCalled();
  });
});
