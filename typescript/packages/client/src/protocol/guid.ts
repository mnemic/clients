// SPDX-License-Identifier: Apache-2.0

const HEX: readonly string[] = Array.from({ length: 256 }, (_, i) => i.toString(16).padStart(2, '0'));

/** The canonical text of a GUID's 16 bytes in RFC 9562 network order: byte i is the i-th pair of hexadecimal digits. */
export function guidFromBytes(bytes: Uint8Array): string {
  let text = '';
  for (let i = 0; i < 16; i++) {
    if (i === 4 || i === 6 || i === 8 || i === 10) {
      text += '-';
    }
    text += HEX[bytes[i] ?? 0] ?? '00';
  }
  return text;
}

/** The 16 bytes of a GUID's canonical text, which the caller has validated. */
export function guidToBytes(text: string): Uint8Array {
  const hex = text.replaceAll('-', '');
  const bytes = new Uint8Array(16);
  for (let i = 0; i < 16; i++) {
    bytes[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return bytes;
}

/** Whether all 16 bytes are zero. */
export function isZeroGuid(bytes: Uint8Array): boolean {
  return bytes.every((b) => b === 0);
}
