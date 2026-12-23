// SPDX-License-Identifier: Apache-2.0
// Connection URLs by the grammar every client reads them with (connection.md#urls):
//   url      = scheme "://" [ userinfo "@" ] host [ ":" port ] [ "/" [ database ] ] [ "?" query ]
//   userinfo = user [ ":" password ]
//   query    = param *( "&" param )
//   param    = "fingerprint=" fingerprint / "set." name "=" value
import { orderSessionParameters, type SessionParameter } from '../protocol/connect.ts';
import { canonicalFingerprint } from '../transport/fingerprint.ts';

/** A server address as a connection URL names it. */
export interface ConnectionUrl {
  /** `true` for `tcps://`, which connects over TLS; `false` for `tcp://`. */
  readonly secure: boolean;
  /** A host name, an IPv4 address, or an IPv6 address without its brackets, as the URL writes it. */
  readonly host: string;
  readonly port: number;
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
  /** The session parameters its `set.` parameters give, each required, in the order a Connect gives them. */
  readonly sessionParameters: readonly SessionParameter[];
}

/** The rule of the URL grammar a refused URL breaks, as the conformance kit's `urls.json` names them. */
export type UrlRule =
  | 'scheme'
  | 'query'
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

function isIPv4(text: string): boolean {
  return /^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/u.test(text);
}

/**
 * Whether text is an IPv6 address in a text form of RFC 4291 section 2.2: eight groups, groups compressed with `::`, or six
 * groups and an embedded IPv4 address, without a zone.
 */
export function isIPv6(text: string): boolean {
  const halves = text.split('::');
  if (halves.length > 2) {
    return false;
  }
  const groups = halves.flatMap((half) => (half === '' ? [] : half.split(':')));
  let width = 0;
  for (const [i, group] of groups.entries()) {
    if (i === groups.length - 1 && group.includes('.') && text.endsWith(group)) {
      if (!isIPv4(group)) {
        return false;
      }
      width += 2;
    } else if (/^[0-9A-Fa-f]{1,4}$/u.test(group)) {
      width += 1;
    } else {
      return false;
    }
  }
  return halves.length === 2 ? width < 8 : width === 8;
}

/**
 * What a URL's query, the text after its `?`, names: at most one `fingerprint` parameter, on a `tcps://` URL, whose percent-decoded
 * value is a fingerprint, given in its canonical text, and on either scheme the session parameters whose names follow `set.`; every
 * name as written in lower case.
 */
function queryOf(query: string, secure: boolean): Pick<ConnectionUrl, 'fingerprint' | 'sessionParameters'> {
  let value: string | null = null;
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
    if (name !== 'fingerprint') {
      refuse('query', 'its query holds a parameter that is neither fingerprint nor a set. parameter; percent-encode a ? in a name as %3F.');
    }
    if (value !== null) {
      refuse('duplicate', 'its query names the fingerprint more than once.');
    }
    value = equals < 0 ? '' : parameter.slice(equals + 1);
  }
  let sessionParameters: readonly SessionParameter[];
  try {
    sessionParameters = orderSessionParameters(given);
  } catch (error) {
    return refuse('set', `its session parameters are refused: ${error instanceof Error ? error.message : String(error)}`);
  }
  if (value === null) {
    return { fingerprint: null, sessionParameters };
  }
  if (!secure) {
    refuse('tls', 'it names a certificate fingerprint on a tcp:// URL, which has no TLS to check it.');
  }
  const fingerprint =
    canonicalFingerprint(decode(value, 'fingerprint')) ??
    refuse('fingerprint', "its fingerprint is not 64 hexadecimal digits with an optional ':' between two pairs.");
  return { fingerprint, sessionParameters };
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

  let host: string;
  let portText: string | null;
  if (hostPort.startsWith('[')) {
    const close = hostPort.indexOf(']');
    if (close < 0) {
      refuse('ipv6', 'its bracketed host has no closing ].');
    }
    host = hostPort.slice(1, close);
    if (!isIPv6(host)) {
      refuse('ipv6', `[${host}] is no IPv6 address without a zone.`);
    }
    const after = hostPort.slice(close + 1);
    if (after !== '' && !after.startsWith(':')) {
      refuse('host', 'its bracketed host is followed by something other than a port.');
    }
    portText = after === '' ? null : after.slice(1);
  } else {
    const colon = hostPort.indexOf(':');
    host = colon < 0 ? hostPort : hostPort.slice(0, colon);
    portText = colon < 0 ? null : hostPort.slice(colon + 1);
    if (/[[\]%]/u.test(host)) {
      refuse('host', `the host '${host}' holds a character a host does not; an IPv6 address goes in brackets.`);
    }
  }
  if (host === '') {
    refuse('host', 'it names no host.');
  }
  let port = DEFAULT_PORT;
  if (portText !== null) {
    if (!/^[0-9]{1,5}$/u.test(portText) || Number(portText) < 1 || Number(portText) > 65_535) {
      refuse('port', `the port '${portText}' is not 1 to 5 ASCII digits naming 1 to 65535.`);
    }
    port = Number(portText);
  }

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
  const named = query === null ? { fingerprint: null, sessionParameters: [] } : queryOf(query, secure);
  return { secure, host, port, database, user, password, ...named };
}
