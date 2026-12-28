// SPDX-License-Identifier: Apache-2.0
// Certificate fingerprints (conventions.md#certificate-fingerprints): the SHA-256 of the DER bytes of a certificate's
// tbsCertificate.subjectPublicKeyInfo, as the certificate encodes them, which is the SPKI fingerprint of C. Evans, C. Palmer and
// R. Sleevi, RFC 7469, 2015, section 2.4 (typescript-client.md, References). It names the key rather than one certificate, so a
// renewal that reissues the key keeps it. This module reads a fingerprint's text and walks a certificate's DER to the bytes it
// hashes, and imports nothing, so every transport and the URL grammar share it; the hash belongs to the transport that holds
// the certificate.

/** One fingerprint's text: 64 hexadecimal digits in either case, with an optional `:` between two pairs. */
const GRAMMAR = /^[0-9A-Fa-f]{2}(?::?[0-9A-Fa-f]{2}){31}$/u;

/**
 * The canonical text of the fingerprint `text` names, its 64 digits in upper case, or `null` when `text` is no fingerprint: an
 * empty text, a space, a leading, trailing or doubled `:` and a `:` inside a pair included.
 */
export function canonicalFingerprint(text: string): string | null {
  return GRAMMAR.test(text) ? text.replaceAll(':', '').toUpperCase() : null;
}

/**
 * Reads a certificate fingerprint by the grammar every client reads one with: 64 hexadecimal digits in either case, with an
 * optional `:` between two pairs, and nothing else. Returns its 64 digits in upper case, and throws a `TypeError` for any other
 * value, before a socket opens.
 */
export function normalizeFingerprint(fingerprint: string): string {
  // A caller without the type checker may pass anything, which is no fingerprint either.
  const canonical = typeof (fingerprint as unknown) === 'string' ? canonicalFingerprint(fingerprint) : null;
  if (canonical === null) {
    throw new TypeError("A certificate fingerprint is 64 hexadecimal digits, in either case, with an optional ':' between two pairs.");
  }
  return canonical;
}

/**
 * The fingerprints TLS options trust a server by, each once as its 64 digits in upper case; none when an authority decides. The one of
 * `fingerprint` stands for the first of `fingerprints`, so beside them it says the same, and any other is refused.
 */
export function trustedFingerprints(tls: { readonly fingerprint?: string; readonly fingerprints?: readonly string[] }): readonly string[] {
  const one = tls.fingerprint === undefined ? [] : [normalizeFingerprint(tls.fingerprint)];
  const several = [...new Set((tls.fingerprints ?? []).map(normalizeFingerprint))];
  if (one.length > 0 && several.length > 0 && one[0] !== several[0]) {
    throw new TypeError('tls.fingerprint is not the first of tls.fingerprints; leave it out beside them, or give the first one again.');
  }
  return several.length > 0 ? several : one;
}

/** The 32 bytes the canonical text of a fingerprint names. */
export function fingerprintBytes(canonical: string): Uint8Array {
  const bytes = new Uint8Array(32);
  for (let i = 0; i < bytes.length; i++) {
    bytes[i] = Number.parseInt(canonical.slice(i * 2, i * 2 + 2), 16);
  }
  return bytes;
}

/** One DER element: where its tag starts, where its contents start and where it ends. */
interface Element {
  readonly tag: number;
  readonly start: number;
  readonly contents: number;
  readonly end: number;
}

const SEQUENCE = 0x30;
const INTEGER = 0x02;
/** The `[0] EXPLICIT` version, constructed and context-specific, which a version 1 certificate leaves out. */
const VERSION = 0xa0;

/**
 * Reads the DER element at `at`, which must end by `limit`, or returns `null`: a tag of one byte, since every element the walk
 * reads has one, and a definite length in the shortest form DER allows, of at most four bytes.
 */
function element(bytes: Uint8Array, at: number, limit: number): Element | null {
  // Every limit lies within the bytes, so a read before it finds a byte.
  const byte = (index: number): number => bytes[index] ?? 0;
  if (at + 2 > limit) {
    return null;
  }
  const tag = byte(at);
  // A tag number of 31 continues in the bytes that follow, which no element of the walk's has.
  if ((tag & 0x1f) === 0x1f) {
    return null;
  }
  const first = byte(at + 1);
  let length: number;
  let contents: number;
  if (first < 0x80) {
    length = first;
    contents = at + 2;
  } else {
    const count = first & 0x7f;
    // 0x80 is the indefinite length, which DER has not; more than four bytes would name more than any certificate holds.
    if (count === 0 || count > 4 || at + 2 + count > limit) {
      return null;
    }
    length = 0;
    for (let i = 0; i < count; i++) {
      length = length * 256 + byte(at + 2 + i);
    }
    // DER writes a length in its shortest form: a long form only above 127, without a leading zero byte.
    if (length < 0x80 || byte(at + 2) === 0) {
      return null;
    }
    contents = at + 2 + count;
  }
  const end = contents + length;
  return end > limit ? null : { tag, start: at, contents, end };
}

/**
 * The DER bytes of the `subjectPublicKeyInfo` of the DER certificate `certificate`, as the certificate encodes them: the element of
 * `tbsCertificate` after its optional `[0]` version, its serial number, its signature algorithm, its issuer, its validity and its
 * subject (RFC 5280, section 4.1). Returns `null` for anything that is not one DER certificate of that shape, bytes after it
 * included, and never throws; the key is never encoded anew, so an RSA AlgorithmIdentifier without its NULL, or a curve given by
 * explicit parameters, is hashed as the certificate writes it.
 */
export function subjectPublicKeyInfoOf(certificate: Uint8Array): Uint8Array | null {
  const outer = element(certificate, 0, certificate.length);
  if (outer?.tag !== SEQUENCE || outer.end !== certificate.length) {
    return null;
  }
  const tbs = element(certificate, outer.contents, outer.end);
  if (tbs?.tag !== SEQUENCE) {
    return null;
  }
  let next = element(certificate, tbs.contents, tbs.end);
  if (next?.tag === VERSION) {
    next = element(certificate, next.end, tbs.end);
  }
  if (next?.tag !== INTEGER) {
    return null;
  }
  // The signature algorithm, the issuer, the validity and the subject, then the subjectPublicKeyInfo: five SEQUENCEs.
  for (let i = 0; i < 5; i++) {
    next = element(certificate, next.end, tbs.end);
    if (next?.tag !== SEQUENCE) {
      return null;
    }
  }
  return certificate.slice(next.start, next.end);
}
