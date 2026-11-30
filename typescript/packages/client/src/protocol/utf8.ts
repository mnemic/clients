// SPDX-License-Identifier: Apache-2.0
import { MnemicProtocolError } from '../errors.ts';

// `fatal` refuses invalid sequences, overlong forms, encoded surrogates and code points above U+10FFFF instead of substituting
// U+FFFD, and `ignoreBOM` keeps a leading U+FEFF as the ordinary character the protocol says it is.
const decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });
const encoder = new TextEncoder();

/** Decodes strict UTF-8; any byte sequence UTF-8 does not allow is a protocol fault. */
export function decodeStrictUtf8(bytes: Uint8Array, field: string): string {
  if (bytes.length === 0) {
    return '';
  }
  try {
    return decoder.decode(bytes);
  } catch (cause) {
    throw new MnemicProtocolError(`${field} is not strict UTF-8.`, { cause });
  }
}

/** Whether the bytes are strict UTF-8. */
export function isStrictUtf8(bytes: Uint8Array): boolean {
  try {
    decoder.decode(bytes);
    return true;
  } catch {
    return false;
  }
}

/**
 * Encodes text as strict UTF-8. Text that holds a lone UTF-16 surrogate has no UTF-8 form and is refused before anything is
 * written, rather than sent with U+FFFD in its place.
 */
export function encodeStrictUtf8(text: string, field: string): Uint8Array {
  if (!text.isWellFormed()) {
    throw new TypeError(`${field} holds a lone UTF-16 surrogate, which UTF-8 cannot carry.`);
  }
  return encoder.encode(text);
}
