// SPDX-License-Identifier: Apache-2.0
// The addresses of servers, as a connection URL gives them and a server group's report tells them: a host and a port
// (connection.md#urls, server-groups.md#hosts-of-a-report).

/** Where a server listens: a host name, an IPv4 address or an IPv6 address without its brackets, and a port. */
export interface ServerAddress {
  readonly host: string;
  readonly port: number;
}

function isIPv4(text: string): boolean {
  return /^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/u.test(text);
}

/** The eight 16-bit groups of an IPv6 address in a text form of RFC 4291 section 2.2 without a zone, or `null` for any other text. */
function groupsOf(text: string): readonly number[] | null {
  const halves = text.split('::');
  if (halves.length > 2) {
    return null;
  }
  const read: number[][] = [];
  for (const [at, half] of halves.entries()) {
    const groups: number[] = [];
    const parts = half === '' ? [] : half.split(':');
    for (const [i, part] of parts.entries()) {
      if (part.includes('.') && at === halves.length - 1 && i === parts.length - 1) {
        if (!isIPv4(part)) {
          return null;
        }
        const [a = 0, b = 0, c = 0, d = 0] = part.split('.').map(Number);
        groups.push(a * 256 + b, c * 256 + d);
      } else if (/^[0-9A-Fa-f]{1,4}$/u.test(part)) {
        groups.push(Number.parseInt(part, 16));
      } else {
        return null;
      }
    }
    read.push(groups);
  }
  const [head = [], tail] = read;
  if (tail === undefined) {
    return head.length === 8 ? head : null;
  }
  const missing = 8 - head.length - tail.length;
  return missing < 1 ? null : [...head, ...Array.from({ length: missing }, () => 0), ...tail];
}

/**
 * Whether text is an IPv6 address in a text form of RFC 4291 section 2.2: eight groups, groups compressed with `::`, or six
 * groups and an embedded IPv4 address, without a zone.
 */
export function isIPv6(text: string): boolean {
  return groupsOf(text) !== null;
}

/**
 * The key two addresses compare equal by: one port, and hosts equal without regard to ASCII case or that are one IPv6 address,
 * however each is written.
 */
export function addressKey({ host, port }: ServerAddress): string {
  const groups = host.includes(':') ? groupsOf(host) : null;
  const name = groups === null ? lowerAscii(host) : `[${groups.map((group) => group.toString(16)).join(':')}]`;
  return `${name}:${port}`;
}

/** An address as a URL writes it, an IPv6 address in its brackets. */
export function addressText({ host, port }: ServerAddress): string {
  return host.includes(':') ? `[${host}]:${port}` : `${host}:${port}`;
}

/** Text with its ASCII capital letters in lower case, and every other character as it is, whatever the runtime's own case tables say. */
export function lowerAscii(text: string): string {
  return text.replace(/[A-Z]+/gu, (letters) => letters.toLowerCase());
}
