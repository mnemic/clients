// SPDX-License-Identifier: Apache-2.0
// Connection URLs by the grammar every client shares (connection.md#urls), the certificate fingerprint of a tcps:// URL included.
import { describe, expect, it } from 'vitest';
import { MnemicUrlError } from '../../src/index.ts';
import { parseConnectionUrl } from '../../src/client/url.ts';

describe('connection URLs', () => {
  it('read tcps and tcp with their parts percent-decoded', () => {
    expect(parseConnectionUrl('tcps://app:p%40ss%3Aword@db.example.com:5150/My%20Shop')).toMatchObject({
      secure: true,
      host: 'db.example.com',
      port: 5150,
      database: 'My Shop',
      user: 'app',
      password: 'p@ss:word',
      fingerprint: null,
      sessionParameters: [],
    });
    expect(parseConnectionUrl('tcp://sa:x@127.0.0.1:15250/').database).toBe('');
    expect(parseConnectionUrl('tcp://sa:x@127.0.0.1:15250').database).toBe('');
    expect(parseConnectionUrl('TCPS://sa:x@[::1]:5150/db').host).toBe('::1');
    expect(parseConnectionUrl('tcps://h:5150/caf%C3%A9').database).toBe('café');
    expect(parseConnectionUrl('tcps://h:5150/café').database).toBe('café');
  });

  it.each([
    [
      'tcps://app:s3cret@db.example.com/shop',
      {
        secure: true,
        host: 'db.example.com',
        port: 5150,
        database: 'shop',
        user: 'app',
        password: 's3cret',
        fingerprint: null,
        sessionParameters: [],
      },
    ],
    [
      'tcp://app:p%40ss@[::1]:6000/',
      { secure: false, host: '::1', port: 6000, database: '', user: 'app', password: 'p@ss', fingerprint: null, sessionParameters: [] },
    ],
    [
      'tcps://app@db.example.com:5150/my%20db',
      {
        secure: true,
        host: 'db.example.com',
        port: 5150,
        database: 'my db',
        user: 'app',
        password: null,
        fingerprint: null,
        sessionParameters: [],
      },
    ],
    [
      'tcp://a:b:c@h/db',
      { secure: false, host: 'h', port: 5150, database: 'db', user: 'a', password: 'b:c', fingerprint: null, sessionParameters: [] },
    ],
    [
      'tcp://[2001:db8::1]',
      {
        secure: false,
        host: '2001:db8::1',
        port: 5150,
        database: '',
        user: null,
        password: null,
        fingerprint: null,
        sessionParameters: [],
      },
    ],
    [
      'tcp://[::ffff:192.0.2.1]:1/',
      {
        secure: false,
        host: '::ffff:192.0.2.1',
        port: 1,
        database: '',
        user: null,
        password: null,
        fingerprint: null,
        sessionParameters: [],
      },
    ],
    [
      'tcp://h:65535/%2Fslash%25',
      { secure: false, host: 'h', port: 65535, database: '/slash%', user: null, password: null, fingerprint: null, sessionParameters: [] },
    ],
    [
      'tcp://Db.Example.COM:00080/x',
      {
        secure: false,
        host: 'Db.Example.COM',
        port: 80,
        database: 'x',
        user: null,
        password: null,
        fingerprint: null,
        sessionParameters: [],
      },
    ],
  ])('reads %s by the shared grammar', (url, expected) => {
    expect(parseConnectionUrl(url)).toMatchObject(expected);
  });

  it.each([
    ['another scheme', 'https://h:5150/db'],
    ['a query', 'tcps://h:5150/db?x=1'],
    ['a query in the user information', 'tcps://a:p?w@h:5150/db'],
    ['a fragment', 'tcps://h:5150/db#x'],
    ['two path segments', 'tcps://h:5150/a/b'],
    ['a trailing slash after the database', 'tcps://h:5150/shop/'],
    ['a second @', 'tcps://a@b@h:5150/db'],
    ['a % without two hexadecimal digits', 'tcps://h:5150/a%2'],
    ['a % before no hexadecimal digits', 'tcps://u%zz@h/db'],
    ['malformed percent-encoding', 'tcps://h:5150/%E0%A4'],
    ['an encoded lone surrogate', 'tcps://h:5150/%ED%A0%80'],
    ['an empty host', 'tcps:///db'],
    ['an empty host after user information', 'tcps://u:p@:5150/db'],
    ['a bracketed host that is no IPv6 address', 'tcps://[db.example.com]:5150/db'],
    ['an IPv6 address with a zone', 'tcps://[fe80::1%25eth0]:5150/db'],
    ['an IPv6 address without brackets', 'tcps://::1:5150/db'],
    ['a % in the host', 'tcps://d%62:5150/db'],
    ['an empty port', 'tcps://h:/db'],
    ['port 0', 'tcps://h:0/db'],
    ['a port above 65535', 'tcps://h:65536/db'],
    ['a port of six digits', 'tcps://h:000080/db'],
    ['a port that is no number', 'tcps://h:80a/db'],
    ['no URL at all', 'db.example.com:5150'],
  ])('refuse %s', (_, url) => {
    expect(() => parseConnectionUrl(url)).toThrow(TypeError);
  });
});

describe('the fingerprint of a tcps:// URL', () => {
  const FINGERPRINT = '9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08';

  it('is its one query parameter, read as 64 digits in upper case', () => {
    expect(parseConnectionUrl(`tcps://app:s3cret@db.example.com/shop?fingerprint=${FINGERPRINT.toLowerCase()}`)).toMatchObject({
      secure: true,
      host: 'db.example.com',
      port: 5150,
      database: 'shop',
      user: 'app',
      password: 's3cret',
      fingerprint: FINGERPRINT,
      sessionParameters: [],
    });
    expect(parseConnectionUrl(`tcps://h?fingerprint=${FINGERPRINT.match(/../gu)!.join('%3A')}`).fingerprint).toBe(FINGERPRINT);
  });

  it.each([
    ['a fingerprint beside another parameter', `tcps://h/db?fingerprint=${FINGERPRINT}&ssl=true`, 'query'],
    ['a fingerprint named in upper case', `tcps://h/db?Fingerprint=${FINGERPRINT}`, 'query'],
    ['a fingerprint given twice', `tcps://h/db?fingerprint=${FINGERPRINT}&fingerprint=${FINGERPRINT}`, 'duplicate'],
    ['a fingerprint of the wrong length', `tcps://h/db?fingerprint=${FINGERPRINT.slice(2)}`, 'fingerprint'],
    ['a fingerprint whose pairs spaces separate', `tcps://h/db?fingerprint=${FINGERPRINT.match(/../gu)!.join('%20')}`, 'fingerprint'],
    ['a fingerprint on a tcp:// URL', `tcp://h/db?fingerprint=${FINGERPRINT}`, 'tls'],
  ])('refuses %s by its rule', (_, url, rule) => {
    expect(() => parseConnectionUrl(url)).toThrow(MnemicUrlError);
    expect(() => parseConnectionUrl(url)).toThrow(expect.objectContaining({ rule }) as Error);
  });
});

describe('a refused URL', () => {
  it.each([
    ['a / in the password', 'tcp://app:hunter2/tail@db1,db2/shop'],
    ['a ? in the password', 'tcp://app:hunter2?tail@db1/shop'],
    ['a # in the password', 'tcp://app:hunter2#tail@db1/shop'],
    ['an @ in the password', 'tcp://app:hunter2@tail@db1/shop'],
    ['a % in the password', 'tcp://app:hunter2%tail@db1/shop'],
    ['a [ in the password', 'tcp://hunter2[/tail@db1/shop'],
    ['a password in brackets', 'tcp://[hunter2]/tail@db1/shop'],
  ])('says nothing of it, since it may be a password not encoded: %s', (_, url) => {
    expect(() => parseConnectionUrl(url)).toThrow(MnemicUrlError);
    expect(() => parseConnectionUrl(url)).not.toThrow(/hunter2|tail/u);
  });
});
