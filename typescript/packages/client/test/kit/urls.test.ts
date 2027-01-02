// SPDX-License-Identifier: Apache-2.0
// Every URL of urls.json: each accepted one read to its parts, its certificate fingerprint among them, each refused one refused
// before any connection opens, naming the rule of the grammar it breaks (conformance.md#urlsjson).
import { describe, expect, it } from 'vitest';
import { MnemicUrlError } from '../../src/index.ts';
import { parseConnectionUrl } from '../../src/client/url.ts';
import { isBlank } from '../../src/protocol/fold.ts';
import { readKit } from '../support/kit.ts';

interface AcceptedUrl {
  readonly name: string;
  readonly url: string;
  readonly scheme: 'tcp' | 'tcps';
  readonly user: string | null;
  readonly password: string | null;
  readonly host: string;
  readonly port: number;
  readonly database: string;
  readonly serverLevel: boolean;
  readonly fingerprint: string | null;
  readonly addresses?: readonly { readonly host: string; readonly port: number }[];
  readonly fingerprints?: readonly string[];
  readonly reads?: string;
  readonly stalenessMs?: number;
  readonly direct?: boolean;
  readonly group?: string;
  readonly sessionParameters?: readonly { readonly name: string; readonly value: string }[];
}

interface RefusedUrl {
  readonly name: string;
  readonly url: string;
  readonly rule: string;
}

const kit = readKit('urls.json') as { accepted: AcceptedUrl[]; refused: RefusedUrl[] };

describe('urls.json', () => {
  it('holds accepted and refused URLs, fingerprints among both', () => {
    expect(kit.accepted.length).toBeGreaterThan(0);
    expect(kit.refused.length).toBeGreaterThan(0);
    expect(kit.accepted.some((vector) => vector.fingerprint !== null)).toBe(true);
    expect(new Set(kit.refused.map((vector) => vector.rule))).toEqual(
      new Set([
        'scheme',
        'query',
        'address',
        'reads',
        'staleness',
        'direct',
        'group',
        'fragment',
        'path',
        'at',
        'user',
        'percent',
        'utf8',
        'host',
        'ipv6',
        'port',
        'fingerprint',
        'duplicate',
        'tls',
        ...(kit.accepted.some((vector) => vector.sessionParameters !== undefined) ? ['set'] : []),
      ]),
    );
  });

  it.each(kit.accepted)('reads $name', (vector) => {
    const url = parseConnectionUrl(vector.url);
    expect({
      scheme: url.secure ? 'tcps' : 'tcp',
      user: url.user,
      password: url.password,
      host: url.host,
      port: url.port,
      database: url.database,
      serverLevel: isBlank(url.database),
      fingerprint: url.fingerprint,
      addresses: url.addresses,
      fingerprints: url.fingerprints,
      reads: url.reads,
      stalenessMs: url.stalenessMs,
      direct: url.direct,
      group: url.group,
      sessionParameters: url.sessionParameters,
    }).toEqual({
      scheme: vector.scheme,
      user: vector.user,
      password: vector.password,
      host: vector.host,
      port: vector.port,
      database: vector.database,
      serverLevel: vector.serverLevel,
      fingerprint: vector.fingerprint,
      addresses: vector.addresses ?? [{ host: vector.host, port: vector.port }],
      fingerprints: vector.fingerprints ?? (vector.fingerprint === null ? [] : [vector.fingerprint]),
      reads: vector.reads ?? null,
      stalenessMs: vector.stalenessMs ?? null,
      direct: vector.direct ?? null,
      group: vector.group ?? null,
      sessionParameters: (vector.sessionParameters ?? []).map((parameter) => ({ ...parameter, optional: false })),
    });
  });

  it.each(kit.refused)('refuses $name by the rule $rule', (vector) => {
    let refusal: unknown = null;
    try {
      parseConnectionUrl(vector.url);
    } catch (error) {
      refusal = error;
    }
    expect(refusal).toBeInstanceOf(MnemicUrlError);
    expect(refusal).toBeInstanceOf(TypeError);
    expect((refusal as MnemicUrlError).rule).toBe(vector.rule);
  });
});
