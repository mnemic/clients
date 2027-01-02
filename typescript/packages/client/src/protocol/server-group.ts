// SPDX-License-Identifier: Apache-2.0
// The report a server gives of its server group, the servers that hold the same data (server-groups.md): its layout, which every rule
// of the page is checked on, and which of two reports is newer.
import { addressKey, isIPv6, type ServerAddress } from './address.ts';
import { ByteReader, malformed } from './bytes.ts';
import { holdsWhiteSpace } from './fold.ts';
import { guidFromBytes, isZeroGuid } from './guid.ts';

/** A server of a report's list. */
export interface GroupMember {
  /** The server's name in the group, compared as it is. */
  readonly id: string;
  readonly host: string;
  readonly port: number;
  /** The fingerprint of its certificate, 64 hexadecimal digits in upper case, or `null` when the report gives none. */
  readonly fingerprint: string | null;
}

/** What a server says of its group and of itself. */
export interface ServerReport {
  /** The group's identity, a GUID in lower case. */
  readonly groupId: string;
  /** Eight bytes in hexadecimal that the server drew when it started, only ever compared for equality. */
  readonly instance: string;
  /** The report's number within `instance`. */
  readonly number: bigint;
  /** Rises each time another server takes the writes. */
  readonly epoch: bigint;
  /** The version of the list: sixteen bytes in lower-case hexadecimal, whose order as text is the order of the bytes. */
  readonly revision: string;
  readonly takesWrites: boolean;
  readonly servesCurrentReads: boolean;
  readonly servesStaleReads: boolean;
  readonly answersOutcomes: boolean;
  /** How many milliseconds the server's data is behind at most, or `null` when it does not know. */
  readonly stalenessMs: number | null;
  /** Why it takes no writes, a stable code, or empty. */
  readonly reason: string;
  /** The server that wrote the report, `null` when it is not in the list. */
  readonly self: GroupMember | null;
  /** The server it believes takes writes, `null` when it knows none. */
  readonly writable: GroupMember | null;
  readonly servers: readonly GroupMember[];
}

/** The bits of a report's `flags`. */
export const ReportFlag = {
  TakesWrites: 0x01,
  CurrentReads: 0x02,
  StaleReads: 0x04,
  Outcomes: 0x08,
} as const;

const EVERY_FLAG = 0x0f;
const UNKNOWN_STALENESS = 0xffff_ffff;
const NO_SERVER = 255;
const MAX_SERVERS = 64;
const MAX_ID_BYTES = 64;
const REASON = /^[A-Z][A-Z0-9_]{0,63}$/u;
// A host name holds no control character on purpose, nor what ends a host in a URL.
// eslint-disable-next-line no-control-regex
const NOT_IN_A_HOST = /[\u0000-\u001f\u007f-\u009f,/?#@[\]%:]/u;

function hex(bytes: Uint8Array): string {
  let text = '';
  for (const byte of bytes) {
    text += byte.toString(16).padStart(2, '0');
  }
  return text;
}

/** Whether a host is one a URL can hold: a host name or an IPv4 address, or an IPv6 address without brackets and without a zone. */
function isHost(host: string): boolean {
  return host.includes(':') ? isIPv6(host) : host !== '' && !NOT_IN_A_HOST.test(host) && !holdsWhiteSpace(host);
}

function readMember(reader: ByteReader, what: string): GroupMember {
  const idLength = reader.u8('id length');
  if (idLength < 1 || idLength > MAX_ID_BYTES) {
    malformed(`${what}: a server's id is ${idLength} bytes long, not 1 to ${MAX_ID_BYTES}.`);
  }
  const id = reader.utf8(idLength, 'id');
  const host = reader.text8('host');
  if (!isHost(host)) {
    malformed(`${what}: a server's host is none a URL can hold.`);
  }
  const port = reader.u16('port');
  if (port === 0) {
    malformed(`${what}: a server's port is 0.`);
  }
  const fingerprint = reader.marker('trust') ? hex(reader.view(32, 'fingerprint')).toUpperCase() : null;
  return { id, host, port, fingerprint };
}

/** Reads the report that is the rest of a body, refusing one that breaks any rule of its layout. */
export function readServerReport(reader: ByteReader, what: string): ServerReport {
  const group = reader.view(16, 'groupId');
  if (isZeroGuid(group)) {
    malformed(`${what}: the group's id is all zero.`);
  }
  const instance = hex(reader.view(8, 'instance'));
  const number = reader.i64('number');
  const epoch = reader.i64('epoch');
  if (number < 1n || epoch < 0n) {
    malformed(`${what}: the report's number ${number} is below 1, or its epoch ${epoch} below 0.`);
  }
  const revision = hex(reader.view(16, 'revision'));
  const flags = reader.u8('flags');
  if ((flags & ~EVERY_FLAG) !== 0) {
    malformed(`${what}: the flags 0x${flags.toString(16)} hold a bit that is not defined.`);
  }
  const staleness = reader.u32('stalenessMs');
  const reason = reader.text8('reason');
  const takesWrites = (flags & ReportFlag.TakesWrites) !== 0;
  if (reason !== '' && (takesWrites || !REASON.test(reason))) {
    malformed(`${what}: the reason is not 1 to 64 of the letters A to Z, digits and _ behind a letter, or stands beside taking writes.`);
  }
  const self = reader.u8('self');
  const writable = reader.u8('writable');
  const count = reader.u8('count');
  if (count > MAX_SERVERS || (self !== NO_SERVER && self >= count) || (writable !== NO_SERVER && writable >= count)) {
    malformed(`${what}: the server ${self}, or ${writable}, is not among the ${count} listed, or they are more than ${MAX_SERVERS}.`);
  }
  if ((self === writable && self !== NO_SERVER) !== takesWrites) {
    malformed(`${what}: the server that takes writes and the flag that says so do not agree.`);
  }
  if (self === NO_SERVER && (flags & (ReportFlag.CurrentReads | ReportFlag.StaleReads)) !== 0) {
    malformed(`${what}: a server that is not in its own list serves reads.`);
  }
  const servers: GroupMember[] = [];
  const ids = new Set<string>();
  const addresses = new Set<string>();
  for (let i = 0; i < count; i++) {
    const member = readMember(reader, what);
    ids.add(member.id);
    addresses.add(addressKey(member));
    servers.push(member);
  }
  if (ids.size !== count || addresses.size !== count) {
    malformed(`${what}: the list names a server's id or address twice.`);
  }
  reader.end();
  return {
    groupId: guidFromBytes(group),
    instance,
    number,
    epoch,
    revision,
    takesWrites,
    servesCurrentReads: (flags & ReportFlag.CurrentReads) !== 0,
    servesStaleReads: (flags & ReportFlag.StaleReads) !== 0,
    answersOutcomes: (flags & ReportFlag.Outcomes) !== 0,
    stalenessMs: staleness === UNKNOWN_STALENESS ? null : staleness,
    reason,
    self: servers[self] ?? null,
    writable: servers[writable] ?? null,
    servers,
  };
}

/** A `ServerGroup` frame, whose whole body is one report. A server sends it only to a session that asked for it. */
export function parseServerGroup(payload: Uint8Array): ServerReport {
  return readServerReport(new ByteReader(payload, 'ServerGroup'), 'ServerGroup');
}

/** A report's address of a server, as a client connects to it. */
export function memberAddress({ host, port }: GroupMember): ServerAddress {
  return { host, port };
}
