// SPDX-License-Identifier: Apache-2.0
// Connection URLs by the grammar every client reads them with (connection.md#urls):
//   url      = scheme "://" [ userinfo "@" ] address *( "," address ) [ "/" [ database ] ] [ "?" query ]
//   userinfo = user [ ":" password ]
//   address  = host [ ":" port ]
//   query    = param *( "&" param )
//   param    = "fingerprint=" fingerprint *( "," fingerprint ) / "set." name "=" value
//            / "reads=" reads / "staleness=" age / "direct=" ( "true" / "false" ) / "group=" guid
import { addressKey, isIPv6, type ServerAddress } from '../protocol/address.ts';
import { MAX_STALENESS_MS } from '../protocol/client-frames.ts';
import { orderSessionParameters, type SessionParameter } from '../protocol/connect.ts';
import { canonicalFingerprint } from '../transport/fingerprint.ts';

/**
 * Which server a query goes to (server-groups.md#choose-where-reads-go): the one that takes `writable`s, which declares nothing, or as a
 * declared read one that only reads, any of them, or one kind before the other.
 */
export type Reads = 'writable' | 'prefer-writable' | 'read-only' | 'prefer-read-only' | 'nearest';

const READS: readonly Reads[] = ['writable', 'prefer-writable', 'read-only', 'prefer-read-only', 'nearest'];

/** Whether text is one of the five values of `reads`, as a URL writes them. */
export function isReads(text: unknown): text is Reads {
  return (READS as readonly unknown[]).includes(text);
}

/** The most addresses, and the most fingerprints, a URL gives. */
export const MAX_ADDRESSES = 64;

/** The servers a connection URL names and how to reach them. */
export interface ConnectionUrl {
  /** `true` for `tcps://`, which connects over TLS; `false` for `tcp://`. */
  readonly secure: boolean;
  /** A host name, an IPv4 address, or an IPv6 address without its brackets, as the URL writes it. */
  readonly host: string;
  readonly port: number;
  /** Every address it gives of servers that hold the same data, in its order: `host` and `port` first, and alone in most URLs. */
  readonly addresses: readonly ServerAddress[];
  /** The database the connection binds; empty for a server-level connection. */
  readonly database: string;
  /** The user name, never empty, or `null` when the URL has no user information. */
  readonly user: string | null;
  /** The password, `''` when the user information ends with its `:`, or `null` when it has no `:`. */
  readonly password: string | null;
  /**
   * The fingerprint of the server's certificate that the `fingerprint` parameter of a `tcps://` URL names, as its 64 hexadecimal
   * digits in upper case, or `null` when it names none.
   */
  readonly fingerprint: string | null;
  /** Every fingerprint it names, up to 64 beside several addresses, one of which a server's certificate must have. */
  readonly fingerprints: readonly string[];
  /** Which server a declared read goes to, or `null` when it does not say. */
  readonly reads: Reads | null;
  /** How many milliseconds the data of a declared read may be behind, or `null` when it does not say. */
  readonly stalenessMs: number | null;
  /** Whether the client stays on the one address given, or `null` when it does not say. */
  readonly direct: boolean | null;
  /** The only server group the client accepts, a GUID in lower case, or `null` when it names none. */
  readonly group: string | null;
  /** The session parameters its `set.` parameters give, each required, in the order a Connect gives them. */
  readonly sessionParameters: readonly SessionParameter[];
}

/** The rule of the URL grammar a refused URL breaks, as the conformance kit's `urls.json` names them. */
export type UrlRule =
  | 'scheme'
  | 'query'
  | 'address'
  | 'reads'
  | 'staleness'
  | 'direct'
  | 'group'
  | 'fragment'
  | 'path'
  | 'at'
  | 'user'
  | 'percent'
  | 'utf8'
  | 'host'
  | 'ipv6'
  | 'port'
  | 'fingerprint'
  | 'duplicate'
  | 'tls'
  | 'set';

/** A connection URL refused before any connection opens, naming the rule of the grammar it breaks. */
export class MnemicUrlError extends TypeError {
  override readonly name: string = 'MnemicUrlError';
  /** The rule the URL breaks. */
  readonly rule: UrlRule;

  constructor(rule: UrlRule, message: string) {
    super(`The connection URL is refused: ${message}`);
    this.rule = rule;
  }
}

/** The port a server listens on unless its operator chose another, which a URL without a port names. */
export const DEFAULT_PORT = 5150;

function refuse(rule: UrlRule, message: string): never {
  throw new MnemicUrlError(rule, message);
}

/** Percent-decodes one part: `%` and two hexadecimal digits are one byte, every other character its own UTF-8. */
function decode(text: string, what: string): string {
  for (let i = text.indexOf('%'); i >= 0; i = text.indexOf('%', i + 1)) {
    if (!/^[0-9A-Fa-f]{2}$/u.test(text.slice(i + 1, i + 3))) {
      refuse('percent', `its ${what} holds a % that two hexadecimal digits do not follow; write a % as %25.`);
    }
  }
  let decoded: string;
  try {
    decoded = decodeURIComponent(text);
  } catch {
    return refuse('utf8', `its ${what} does not decode to strict UTF-8.`);
  }
  if (!decoded.isWellFormed()) {
    refuse('utf8', `its ${what} does not decode to strict UTF-8.`);
  }
  return decoded;
}

const STALENESS = /^([0-9]{1,9})(ms|s|m|h)$/u;
const STALENESS_UNITS: Readonly<Record<string, number>> = { ms: 1, s: 1_000, m: 60_000, h: 3_600_000 };

/** A `staleness` as its milliseconds: 1 to 9 ASCII digits and a unit, from `1ms` to `1h`. */
function stalenessOf(text: string): number {
  const [, digits = '', unit = ''] = STALENESS.exec(text) ?? [];
  const milliseconds = Number(digits) * (STALENESS_UNITS[unit] ?? 0);
  if (milliseconds < 1 || milliseconds > MAX_STALENESS_MS) {
    refuse('staleness', "its staleness is not 1 to 9 digits and ms, s, m or h, from 1ms to 1h, such as '5s'.");
  }
  return milliseconds;
}

/** The fingerprints a `fingerprint` parameter names, separated by commas after decoding: one, or up to 64 beside several addresses. */
function fingerprintsOf(value: string, addresses: number): readonly string[] {
  const texts = decode(value, 'fingerprint').split(',');
  if (texts.length > (addresses > 1 ? MAX_ADDRESSES : 1)) {
    refuse('fingerprint', `it names more than one fingerprint beside a single address, or more than ${MAX_ADDRESSES}.`);
  }
  const fingerprints = texts.map(
    (text) =>
      canonicalFingerprint(text) ??
      refuse('fingerprint', "its fingerprint is not 64 hexadecimal digits with an optional ':' between two pairs."),
  );
  if (new Set(fingerprints).size !== fingerprints.length) {
    refuse('fingerprint', 'it names a fingerprint twice.');
  }
  return fingerprints;
}

type Named = Pick<ConnectionUrl, 'fingerprint' | 'fingerprints' | 'sessionParameters' | 'reads' | 'stalenessMs' | 'direct' | 'group'>;

const NOTHING_NAMED: Named = {
  fingerprint: null,
  fingerprints: [],
  sessionParameters: [],
  reads: null,
  stalenessMs: null,
  direct: null,
  group: null,
};

/**
 * What a URL's query, the text after its `?`, names: at most one each of `fingerprint`, on a `tcps://` URL, and of `reads`,
 * `staleness`, `direct` and `group`, whose values are read as they are written, and the session parameters whose names follow
 * `set.`; every name as written in lower case.
 */
function queryOf(query: string, secure: boolean, addresses: number): Named {
  const values = new Map<string, string>();
  const given: SessionParameter[] = [];
  for (const parameter of query.split('&')) {
    const equals = parameter.indexOf('=');
    const name = equals < 0 ? parameter : parameter.slice(0, equals);
    if (name.startsWith('set.')) {
      if (equals < 0) {
        refuse('set', 'its query holds a set. parameter without a value; write it as set.<name>=<value>.');
      }
      given.push({
        name: decode(name.slice('set.'.length), "session parameter's name"),
        value: decode(parameter.slice(equals + 1), "session parameter's value"),
      });
      continue;
    }
    if (!['fingerprint', 'reads', 'staleness', 'direct', 'group'].includes(name)) {
      refuse(
        'query',
        'its query holds a parameter that is none of fingerprint, reads, staleness, direct and group and no set. parameter; percent-encode a ? in a name as %3F.',
      );
    }
    if (values.has(name)) {
      refuse('duplicate', `its query names ${name} more than once.`);
    }
    values.set(name, equals < 0 ? '' : parameter.slice(equals + 1));
  }
  let sessionParameters: readonly SessionParameter[];
  try {
    sessionParameters = orderSessionParameters(given);
  } catch (error) {
    return refuse('set', `its session parameters are refused: ${error instanceof Error ? error.message : String(error)}`);
  }
  const fingerprint = values.get('fingerprint');
  if (fingerprint !== undefined && !secure) {
    refuse('tls', 'it names a certificate fingerprint on a tcp:// URL, which has no TLS to check it.');
  }
  const fingerprints = fingerprint === undefined ? [] : fingerprintsOf(fingerprint, addresses);
  const reads = values.get('reads') ?? null;
  if (reads !== null && !isReads(reads)) {
    refuse('reads', `its reads is none of ${READS.join(', ')}.`);
  }
  const staleness = values.get('staleness');
  const direct = values.get('direct');
  if (direct !== undefined && direct !== 'false' && (direct !== 'true' || addresses > 1)) {
    refuse('direct', 'its direct is neither true nor false, or true beside several addresses.');
  }
  const group = values.get('group');
  return {
    fingerprint: fingerprints[0] ?? null,
    fingerprints,
    sessionParameters,
    reads,
    stalenessMs: staleness === undefined ? null : stalenessOf(staleness),
    direct: direct === undefined ? null : direct === 'true',
    group:
      group === undefined
        ? null
        : (groupOf(group) ?? refuse('group', 'its group is no GUID in the form xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx, or all zero.')),
  };
}

/** The identity of a server group in lower case, or `null` for text that is no GUID written `8-4-4-4-12` or one of zeros alone. */
export function groupOf(text: string): string | null {
  return /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu.test(text) && /[^0-]/u.test(text) ? text.toLowerCase() : null;
}

/** Reads one address of a URL: a host, or an IPv6 address in brackets, and a port, 5150 when it is left out. */
function addressOf(text: string): ServerAddress {
  let host: string;
  let portText: string | null;
  if (text.startsWith('[')) {
    const close = text.indexOf(']');
    if (close < 0) {
      refuse('ipv6', 'its bracketed host has no closing ].');
    }
    host = text.slice(1, close);
    if (!isIPv6(host)) {
      refuse('ipv6', 'its bracketed host is no IPv6 address without a zone.');
    }
    const after = text.slice(close + 1);
    if (after !== '' && !after.startsWith(':')) {
      refuse('host', 'its bracketed host is followed by something other than a port.');
    }
    portText = after === '' ? null : after.slice(1);
  } else {
    const colon = text.indexOf(':');
    host = colon < 0 ? text : text.slice(0, colon);
    portText = colon < 0 ? null : text.slice(colon + 1);
    if (/[[\]%]/u.test(host)) {
      refuse('host', 'its host holds a character a host does not; an IPv6 address goes in brackets.');
    }
  }
  if (host === '') {
    refuse('host', 'it names no host, or an empty one among several addresses.');
  }
  if (portText === null) {
    return { host, port: DEFAULT_PORT };
  }
  if (!/^[0-9]{1,5}$/u.test(portText) || Number(portText) < 1 || Number(portText) > 65_535) {
    // A / or ? the password holds unencoded ends the authority there, and what stands in the port's place is the password's beginning.
    refuse('port', 'its port is not 1 to 5 ASCII digits naming 1 to 65535; percent-encode a / or ? in the user information.');
  }
  return { host, port: Number(portText) };
}

/** Reads the addresses of a URL, 1 to 64 of them separated by commas, none given twice. */
function addressesOf(text: string): readonly [ServerAddress, ...ServerAddress[]] {
  const [first = '', ...others] = text.split(',');
  if (others.length >= MAX_ADDRESSES) {
    refuse('address', `it has more than ${MAX_ADDRESSES} addresses.`);
  }
  const addresses = [addressOf(first), ...others.map(addressOf)] as const;
  if (new Set(addresses.map(addressKey)).size !== addresses.length) {
    refuse('address', 'it gives an address twice.');
  }
  return addresses;
}

/** Reads the addresses of the options, each as a URL writes one, by the same rules. */
export function readAddresses(texts: readonly string[]): readonly ServerAddress[] {
  const given: unknown = texts;
  if (!Array.isArray(given) || given.some((text) => typeof text !== 'string' || /[,/?#@]/u.test(text))) {
    throw new TypeError("'addresses' is a list of servers, each written as 'host' or 'host:port'.");
  }
  try {
    return addressesOf(texts.join(','));
  } catch (error) {
    throw error instanceof MnemicUrlError
      ? new TypeError(`'addresses' is refused by the rule '${error.rule}' of a URL's addresses.`)
      : error;
  }
}

/**
 * Reads `tcps://user:password@host:port/database?fingerprint=…` or `tcp://…` by the grammar every client shares. The port may be
 * left out, which names 5150; the host may be an IPv6 address in brackets; the user information, the database and the query's values
 * are percent-decoded; an empty path or a lone `/` opens a server-level connection; the query holds, on a `tcps://` URL alone, one
 * `fingerprint` parameter, the certificate fingerprint the client trusts the server by, and on either scheme `set.` parameters, such
 * as `set.slow_query_threshold=250ms`, each a session parameter the session starts with. A URL that breaks the grammar is refused
 * with a `MnemicUrlError` naming the rule, before any connection opens.
 */
export function parseConnectionUrl(input: string | URL): ConnectionUrl {
  const text = typeof input === 'string' ? input : input.href;
  if (!text.isWellFormed()) {
    refuse('utf8', 'it holds text that is not strict UTF-8.');
  }
  const schemeEnd = text.indexOf('://');
  const scheme = schemeEnd < 0 ? '' : text.slice(0, schemeEnd).toLowerCase();
  if (scheme !== 'tcp' && scheme !== 'tcps') {
    refuse('scheme', 'it is no URL such as tcps://user:password@host:5150/database, whose scheme is tcps or tcp.');
  }
  const whole = text.slice(schemeEnd + 3);
  if (whole.includes('#')) {
    refuse('fragment', 'it has a fragment, which names nothing; percent-encode a # in a name as %23.');
  }
  const question = whole.indexOf('?');
  const rest = question < 0 ? whole : whole.slice(0, question);
  const query = question < 0 ? null : whole.slice(question + 1);
  const pathStart = rest.indexOf('/');
  const authority = pathStart < 0 ? rest : rest.slice(0, pathStart);
  const path = pathStart < 0 ? '' : rest.slice(pathStart + 1);
  if (path.includes('/')) {
    refuse('path', 'it has more than one path segment; percent-encode a / in a database name as %2F.');
  }

  const at = authority.indexOf('@');
  if (at >= 0 && authority.includes('@', at + 1)) {
    refuse('at', 'it has a second @; percent-encode an @ in the user information as %40.');
  }
  const userinfo = at < 0 ? null : authority.slice(0, at);
  const hostPort = at < 0 ? authority : authority.slice(at + 1);

  const addresses = addressesOf(hostPort);

  let user: string | null = null;
  let password: string | null = null;
  if (userinfo !== null) {
    const colon = userinfo.indexOf(':');
    const userText = colon < 0 ? userinfo : userinfo.slice(0, colon);
    if (userText === '') {
      refuse('user', 'its user information names no user.');
    }
    user = decode(userText, 'user name');
    password = colon < 0 ? null : decode(userinfo.slice(colon + 1), 'password');
  }
  const database = decode(path, 'database');
  const secure = scheme === 'tcps';
  const named = query === null ? NOTHING_NAMED : queryOf(query, secure, addresses.length);
  return { secure, ...addresses[0], addresses, database, user, password, ...named };
}
