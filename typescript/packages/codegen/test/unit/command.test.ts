// SPDX-License-Identifier: Apache-2.0
// The command's options and exit codes as every client's generator answers them (conventions.md#code-generation), and the
// catalog read again when the schema level changes while it is read. No server: every case here ends before a connection opens.
import { mkdtempSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import tls from 'node:tls';
import { fileURLToPath } from 'node:url';
import type { Connection } from '@mnemic/client';
import { afterAll, describe, expect, it, vi } from 'vitest';
import { readCatalog } from '../../src/catalog.ts';
import { main } from '../../src/cli.ts';
import { generateFromServer } from '../../src/index.ts';

/** A server address nothing listens on, the discard port of the loopback, plain and over TLS. */
const LOCAL = 'tcp://u:p@127.0.0.1:9';
const LOCAL_TLS = 'tcps://u:p@127.0.0.1:9';
const FINGERPRINT = '9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08';
/** A fingerprint that names other bytes than `FINGERPRINT`. */
const OTHER = 'EFEFED0596C51374D9D8D135D7ED6AD9B11B5769046EAAF75C90505F4E0A3B56';
/** `FINGERPRINT` spelled otherwise: in lower case, with a colon between every two pairs. */
const SPELLED = FINGERPRINT.toLowerCase().match(/../gu)!.join(':');
/** A file that can be read; the command refuses it before reading it as certificate authorities. */
const CA_FILE = fileURLToPath(new URL('../../package.json', import.meta.url));
/** A file that holds a certificate, which the command takes as certificate authorities. */
const certificates = mkdtempSync(join(tmpdir(), 'mnemic-codegen-ca-'));
const CERTIFICATE_FILE = join(certificates, 'ca.pem');
writeFileSync(CERTIFICATE_FILE, tls.rootCertificates[0] ?? '', 'utf8');
afterAll(() => rm(certificates, { recursive: true, force: true }));

/** The command's arguments for a server over TLS, and over plain TCP, that name no fingerprint and no certificate authorities. */
const TO_TLS = ['--url', `${LOCAL_TLS}/db`, '--out', 'a.ts'];
const TO_TCP = ['--url', `${LOCAL}/db`, '--out', 'a.ts'];
/** The command's arguments for a server over TLS whose URL names `FINGERPRINT`. */
const TO_TLS_BY_URL = ['--url', `${LOCAL_TLS}/db?fingerprint=${FINGERPRINT}`, '--out', 'a.ts'];

/** The variables that stand for an option left out, each unset when it is left out here. */
interface Variables {
  readonly MNEMIC_URL?: string;
  readonly MNEMIC_TLS_FINGERPRINT?: string;
}

/** Runs the command with its output swallowed, returning the exit code and what it wrote to stderr and stdout. */
async function run(
  argv: readonly string[],
  environment: Readonly<Record<string, string | undefined>> = {},
): Promise<{ code: number; stderr: string; stdout: string }> {
  let stderr = '';
  let stdout = '';
  const err = vi.spyOn(process.stderr, 'write').mockImplementation((chunk: string | Uint8Array) => {
    stderr += String(chunk);
    return true;
  });
  const out = vi.spyOn(process.stdout, 'write').mockImplementation((chunk: string | Uint8Array) => {
    stdout += String(chunk);
    return true;
  });
  try {
    return { code: await main(argv, environment), stderr, stdout };
  } finally {
    err.mockRestore();
    out.mockRestore();
  }
}

/**
 * Runs the command with the variables set as given and the others unset, in a record as a caller passes one or in the process's own
 * environment, which each runtime fills and the command reads when it runs as a program.
 */
async function runWith(
  argv: readonly string[],
  variables: Variables,
  where: 'a record' | 'process.env',
): Promise<{ code: number; stderr: string }> {
  const values = { MNEMIC_URL: variables.MNEMIC_URL, MNEMIC_TLS_FINGERPRINT: variables.MNEMIC_TLS_FINGERPRINT };
  if (where === 'a record') {
    return run(argv, Object.fromEntries(Object.entries(values).filter(([, value]) => value !== undefined)));
  }
  for (const [name, value] of Object.entries(values)) {
    vi.stubEnv(name, value);
  }
  try {
    return await run(argv, process.env);
  } finally {
    vi.unstubAllEnvs();
  }
}

/**
 * Options the command refuses with 2, and what the first line of its message says. Each but those `ABSENT` names is refused for a
 * value given, which `--help` beside it does not change.
 */
const REFUSED: [string, string[], string?][] = [
  ['no --out', ['--url', 'tcp://u:p@h/db'], '--out is missing'],
  // Each value is refused for what it holds before the command asks for one it lacks.
  ['nothing at all', [], '--url is missing, and MNEMIC_URL is not set'],
  ['an empty --url without --out', ['--url', ''], '--url is empty'],
  ['an empty --url= without --out', ['--url='], '--url is empty'],
  ['a malformed --url without --out', ['--url', 'tcp://u:p@h/db?x=1'], '--url: The connection URL is refused'],
  ['an unknown option', ['--url', 'tcp://u:p@h/db', '--out', 'a.ts', '--frobnicate']],
  ['a URL that does not parse', ['--url', 'tcp://u:p@h/db?x=1', '--out', 'a.ts']],
  ['a URL of another scheme', ['--url', 'https://h/db', '--out', 'a.ts']],
  ['a malformed fingerprint', ['--url', 'tcps://u:p@h/db', '--out', 'a.ts', '--fingerprint', 'abc']],
  [
    'a --fingerprint whose pairs spaces separate',
    [...TO_TLS, '--fingerprint', FINGERPRINT.match(/../gu)!.join(' ')],
    '--fingerprint: A certificate fingerprint is 64 hexadecimal digits',
  ],
  [
    "a --fingerprint that names other bytes than the URL's",
    [...TO_TLS_BY_URL, '--fingerprint', OTHER],
    '--fingerprint names other bytes than the fingerprint of --url',
  ],
  [
    'a malformed fingerprint in the URL',
    ['--url', `${LOCAL_TLS}/db?fingerprint=abc`, '--out', 'a.ts'],
    '--url: The connection URL is refused',
  ],
  [
    'a fingerprint in a tcp:// URL',
    ['--url', `${LOCAL}/db?fingerprint=${FINGERPRINT}`, '--out', 'a.ts'],
    '--url: The connection URL is refused',
  ],
  [
    "the URL's fingerprint beside a --ca-file",
    [...TO_TLS_BY_URL, '--ca-file', CERTIFICATE_FILE],
    'The fingerprint of --url trusts the server by its key in place of every authority',
  ],
  [
    'a CA file that cannot be read',
    ['--url', 'tcps://u:p@h/db', '--out', 'a.ts', '--ca-file', 'no/such/ca.pem'],
    '--ca-file no/such/ca.pem cannot be read',
  ],
  [
    'a malformed collection name',
    ['--url', 'tcp://u:p@h/db', '--out', 'a.ts', '--collection', 'Shop.Products'],
    "is not a collection's name in the form [Namespace].[Name]",
  ],
  ['several databases without {database}', ['--url', 'tcp://u:p@h/', '--out', 'a.ts', '--database', 'a', '--database', 'b']],
  ['a URL that names no database, without --database', ['--url', 'tcp://u:p@h/', '--out', 'a.ts']],
  // Each of these would reach a server, were it not refused first: nothing listens on the discard port of the loopback.
  ['an empty --out', ['--url', `${LOCAL}/db`, '--out', '']],
  ['an empty --out=', ['--url', `${LOCAL}/db`, '--out=']],
  ['an empty --out beside --check', ['--url', `${LOCAL}/db`, '--out=', '--check']],
  ['a URL whose database is white space alone, U+0085, without --database', ['--url', `${LOCAL}/%C2%85`, '--out', 'a.ts']],
  ['a blank --database', ['--url', `${LOCAL}/`, '--out', 'a.ts', '--database', ' \t']],
  ['a --database of white space alone, U+0085', ['--url', `${LOCAL}/`, '--out', 'a.ts', '--database', '\u0085']],
  ['a blank --namespace', ['--url', `${LOCAL}/db`, '--out', 'a.ts', '--namespace', '\u3000']],
  ['a --fingerprint for a tcp:// URL', ['--url', `${LOCAL}/db`, '--out', 'a.ts', '--fingerprint', FINGERPRINT]],
  ['a --ca-file for a tcp:// URL', ['--url', `${LOCAL}/db`, '--out', 'a.ts', '--ca-file', CA_FILE]],
  ['a --fingerprint beside a --ca-file', ['--url', `${LOCAL_TLS}/db`, '--out', 'a.ts', '--fingerprint', FINGERPRINT, '--ca-file', CA_FILE]],
  [
    'a --ca-file that holds no certificate',
    ['--url', `${LOCAL_TLS}/db`, '--out', 'a.ts', '--ca-file', CA_FILE],
    `--ca-file ${CA_FILE} holds no certificate in PEM`,
  ],
  ['an empty --ca-file', [...TO_TLS, '--ca-file', ''], '--ca-file is empty'],
  ['an empty --ca-file=', [...TO_TLS, '--ca-file='], '--ca-file is empty'],
  ['an empty --collection', [...TO_TCP, '--collection', ''], "is not a collection's name in the form [Namespace].[Name]"],
  ['a --collection of white space', [...TO_TCP, '--collection', ' '], "is not a collection's name in the form [Namespace].[Name]"],
  // Every collection is named [Namespace].[Name], each part by the bracket rule.
  [
    'a --collection of one name',
    ['--url', `${LOCAL}/db`, '--out', 'a.ts', '--collection', '[Orders]'],
    "is not a collection's name in the form [Namespace].[Name]",
  ],
  [
    'a --collection of three names',
    ['--url', `${LOCAL}/db`, '--out', 'a.ts', '--collection', '[Shop].[Orders].[Lines]'],
    "is not a collection's name in the form [Namespace].[Name]",
  ],
  ['a --collection whose name is white space alone', ['--url', `${LOCAL}/db`, '--out', 'a.ts', '--collection', '[Shop].[\u00a0]']],
  ['a --collection whose ] is not doubled', ['--url', `${LOCAL}/db`, '--out', 'a.ts', '--collection', '[Shop].[Or]ders]']],
  ['a --collection without brackets around its namespace', ['--url', `${LOCAL}/db`, '--out', 'a.ts', '--collection', 'Shop.[Orders]']],
  // No page calls a fingerprint blank: one of white space, or an empty one given as --fingerprint, is a fingerprint the grammar refuses.
  ['a --fingerprint of white space for a tcps:// URL', ['--url', `${LOCAL_TLS}/db`, '--out', 'a.ts', '--fingerprint', ' ']],
  ['an empty --fingerprint for a tcps:// URL', ['--url', `${LOCAL_TLS}/db`, '--out', 'a.ts', '--fingerprint', '']],
  ['a --fingerprint of white space for a tcp:// URL', ['--url', `${LOCAL}/db`, '--out', 'a.ts', '--fingerprint', ' ']],
  // Node.js, Bun and Deno read an argument that is not Unicode with U+FFFD in its place, which is all the command sees of it, so
  // a value holding U+FFFD is refused as one that is not Unicode, before it names another database, collection or file; a caller
  // of main may pass a lone surrogate itself.
  ['a --url holding U+FFFD', ['--url', `${LOCAL}/sh\ufffdop`, '--out', 'a.ts'], '--url holds U+FFFD'],
  ['a --url holding U+FFFD in its user information', ['--url', 'tcp://u\ufffd:p@127.0.0.1:9/db', '--out', 'a.ts'], '--url holds U+FFFD'],
  ['a --url holding a lone surrogate', ['--url', `${LOCAL}/sh\udc80op`, '--out', 'a.ts'], '--url holds a lone surrogate'],
  ['a --database holding U+FFFD', [...TO_TCP, '--database', 'sh\ufffdop'], '--database holds U+FFFD'],
  ['a --database holding a lone surrogate', [...TO_TCP, '--database', 'sh\udc80op'], '--database holds a lone surrogate'],
  ['a --database holding a lone high surrogate', [...TO_TCP, '--database', 'sh\ud800'], '--database holds a lone surrogate'],
  ['a --namespace holding U+FFFD', [...TO_TCP, '--namespace', 'Sh\ufffdop'], '--namespace holds U+FFFD'],
  ['a --namespace holding a lone surrogate', [...TO_TCP, '--namespace', 'Sh\udc80op'], '--namespace holds a lone surrogate'],
  ['a --collection holding U+FFFD', [...TO_TCP, '--collection', '[Shop].[Or\ufffders]'], '--collection holds U+FFFD'],
  ['a --collection holding a lone surrogate', [...TO_TCP, '--collection', '[Shop].[Or\udc80ders]'], '--collection holds a lone surrogate'],
  ['an --out holding U+FFFD', ['--url', `${LOCAL}/db`, '--out', 'a\ufffd.ts'], '--out holds U+FFFD'],
  ['an --out holding a lone surrogate', ['--url', `${LOCAL}/db`, '--out', 'a\udc80.ts'], '--out holds a lone surrogate'],
  ['a --ca-file holding U+FFFD', [...TO_TLS, '--ca-file', 'ca\ufffd.pem'], '--ca-file holds U+FFFD'],
  ['a --fingerprint holding U+FFFD', [...TO_TLS, '--fingerprint', `${FINGERPRINT.slice(1)}\ufffd`], '--fingerprint holds U+FFFD'],
  [
    'a --fingerprint holding a lone surrogate',
    [...TO_TLS, '--fingerprint', `${FINGERPRINT.slice(1)}\udc80`],
    '--fingerprint holds a lone surrogate',
  ],
  // What a value holds is refused before what is missing.
  ['a --namespace holding U+FFFD without --url', ['--namespace', 'Sh\ufffdop'], '--namespace holds U+FFFD'],
];

/** The rows of `REFUSED` refused for an option left out, which `--help` does not ask for. */
const ABSENT: ReadonlySet<string> = new Set(['no --out', 'nothing at all']);

describe('the command', () => {
  it.each(REFUSED)('exits with 2 for %s', async (_, argv, message) => {
    const { code, stderr } = await run(argv);
    expect(stderr).toContain('Usage:');
    expect(code).toBe(2);
    // The usage that follows names every option, so only the first line says why the command refused them.
    expect(stderr.slice(0, stderr.indexOf('\n'))).toContain(message ?? '');
  });

  // An option given that the command refuses wins over --help, as every client's generator decides (conventions.md#code-generation).
  it.each(REFUSED.filter(([name]) => !ABSENT.has(name)))('exits with 2 for %s beside --help', async (_, argv, message) => {
    const { code, stderr, stdout } = await run([...argv, '--help']);
    expect(code).toBe(2);
    expect(stdout).toBe('');
    expect(stderr.slice(0, stderr.indexOf('\n'))).toContain(message ?? '');
  });

  // --help reads only the options given, so the options it would need to generate may be left out and the environment is not read.
  it.each([
    ['--help alone', ['--help'], {}],
    ['-h alone', ['-h'], {}],
    ['--help without --url', ['--help', '--out', 'a.ts'], {}],
    ['--help without --out', ['--help', '--url', `${LOCAL}/db`], {}],
    [
      '--help beside options it takes',
      [...TO_TLS, '--fingerprint', FINGERPRINT, '--collection', '[Shop].[Orders]', '--check', '--help'],
      {},
    ],
    ['--help beside a malformed MNEMIC_URL', ['--help'], { MNEMIC_URL: 'tcp://:pw@h/db' }],
    ['--help beside a malformed MNEMIC_TLS_FINGERPRINT', ['--help', ...TO_TLS], { MNEMIC_TLS_FINGERPRINT: 'abc' }],
  ] as [string, string[], Readonly<Record<string, string>>][])('prints its usage and exits with 0 for %s', async (_, argv, variables) => {
    const { code, stderr, stdout } = await run(argv, variables);
    expect(code).toBe(0);
    expect(stderr).toBe('');
    expect(stdout).toContain('Usage: mnemic-codegen');
  });

  it('takes a --ca-file that holds a certificate and a --collection in brackets, and fails only to reach the server, with 1', async () => {
    const { code, stderr } = await run([...TO_TLS, '--ca-file', CERTIFICATE_FILE, '--collection', '[Shop].[Or]]ders]']);
    expect(stderr).not.toContain('Usage:');
    expect(code).toBe(1);
  });

  // A URL names a U+FFFD that a name holds percent-encoded, which leaves its text without one.
  it.each([
    ['a database', `${LOCAL}/sh%EF%BF%BDop`],
    ['the user information', 'tcp://u%EF%BF%BD:p@127.0.0.1:9/db'],
  ])('takes a --url that percent-encodes a U+FFFD in %s, and fails only to reach the server, with 1', async (_, url) => {
    const { code, stderr } = await run(['--url', url, '--out', 'a.ts']);
    expect(stderr).not.toContain('Usage:');
    expect(code).toBe(1);
  });
});

// An option given is used as given, and the variable that stands for it is read only when the option is left out, as it is set:
// only an unset variable is no value, so an empty or malformed option or variable exits with 2 and never falls back to the other or
// to none. An exit with 1 is the server nothing listens for: the command took the values and connected.
describe.each(['a record', 'process.env'] as const)('an option and the variable that stands for it, read from %s', (where) => {
  it.each([
    ['MNEMIC_URL unset, without --url,', 2, ['--out', 'a.ts'], {}, '--url is missing, and MNEMIC_URL is not set'],
    ['MNEMIC_URL set but empty', 2, ['--out', 'a.ts'], { MNEMIC_URL: '' }, 'MNEMIC_URL is set but empty'],
    // The variable's value is refused for what it holds before the command asks for an --out it lacks.
    ['MNEMIC_URL set but empty, without --out,', 2, [], { MNEMIC_URL: '' }, 'MNEMIC_URL is set but empty'],
    ['a malformed MNEMIC_URL, without --out,', 2, [], { MNEMIC_URL: 'tcp://:pw@h/db' }, 'MNEMIC_URL: The connection URL is refused'],
    ['a MNEMIC_URL, without --out,', 2, [], { MNEMIC_URL: `${LOCAL}/db` }, '--out is missing'],
    ['an empty --url beside a MNEMIC_URL, without --out,', 2, ['--url', ''], { MNEMIC_URL: `${LOCAL}/db` }, '--url is empty'],
    // A value that is not Unicode, which the runtime reads with U+FFFD in its place or a caller passes with a lone surrogate, as
    // process.env on Bun keeps one, is refused as the variable's, never read as unset.
    ['a MNEMIC_URL holding U+FFFD', 2, ['--out', 'a.ts'], { MNEMIC_URL: `${LOCAL}/sh\ufffdop` }, 'MNEMIC_URL holds U+FFFD'],
    ['a MNEMIC_URL that is not Unicode', 2, ['--out', 'a.ts'], { MNEMIC_URL: `${LOCAL}/sh\udc80op` }, 'MNEMIC_URL holds '],
    [
      'a MNEMIC_TLS_FINGERPRINT holding U+FFFD',
      2,
      TO_TLS,
      { MNEMIC_TLS_FINGERPRINT: `${FINGERPRINT.slice(1)}\ufffd` },
      'MNEMIC_TLS_FINGERPRINT holds U+FFFD',
    ],
    [
      'a MNEMIC_TLS_FINGERPRINT that is not Unicode',
      2,
      TO_TLS,
      { MNEMIC_TLS_FINGERPRINT: `${FINGERPRINT.slice(1)}\udc80` },
      'MNEMIC_TLS_FINGERPRINT holds ',
    ],
    ['a --url beside a MNEMIC_URL that is not Unicode', 1, TO_TCP, { MNEMIC_URL: `${LOCAL}/sh\udc80op` }, ''],
    [
      'a --fingerprint beside a MNEMIC_TLS_FINGERPRINT that is not Unicode',
      1,
      [...TO_TLS, '--fingerprint', FINGERPRINT],
      { MNEMIC_TLS_FINGERPRINT: 'ab\udc80' },
      '',
    ],
    ['MNEMIC_URL of white space', 2, ['--out', 'a.ts'], { MNEMIC_URL: ' \t' }, 'MNEMIC_URL: The connection URL is refused'],
    ['MNEMIC_URL of white space alone, U+3000,', 2, ['--out', 'a.ts'], { MNEMIC_URL: '\u3000' }, 'MNEMIC_URL: The connection URL'],
    ['a malformed MNEMIC_URL', 2, ['--out', 'a.ts'], { MNEMIC_URL: 'tcp://:pw@h/db' }, 'MNEMIC_URL: The connection URL is refused'],
    ['a MNEMIC_URL that names no database', 2, ['--out', 'a.ts'], { MNEMIC_URL: `${LOCAL}/` }, 'MNEMIC_URL names no database'],
    ['a MNEMIC_URL whose database is white space', 2, ['--out', 'a.ts'], { MNEMIC_URL: `${LOCAL}/%20` }, 'MNEMIC_URL names no database'],
    ['a MNEMIC_URL', 1, ['--out', 'a.ts'], { MNEMIC_URL: `${LOCAL}/db` }, ''],
    ['a MNEMIC_URL that names no database, with --database', 1, ['--out', 'a.ts', '--database', 'db'], { MNEMIC_URL: `${LOCAL}/` }, ''],
    ['MNEMIC_TLS_FINGERPRINT unset', 1, TO_TLS, {}, ''],
    ['MNEMIC_TLS_FINGERPRINT set but empty', 2, TO_TLS, { MNEMIC_TLS_FINGERPRINT: '' }, 'MNEMIC_TLS_FINGERPRINT is set but empty'],
    [
      'MNEMIC_TLS_FINGERPRINT of white space',
      2,
      TO_TLS,
      { MNEMIC_TLS_FINGERPRINT: ' ' },
      'MNEMIC_TLS_FINGERPRINT: A certificate fingerprint is 64 hexadecimal digits',
    ],
    [
      'a malformed MNEMIC_TLS_FINGERPRINT',
      2,
      TO_TLS,
      { MNEMIC_TLS_FINGERPRINT: 'abc' },
      'MNEMIC_TLS_FINGERPRINT: A certificate fingerprint is 64 hexadecimal digits',
    ],
    ['a MNEMIC_TLS_FINGERPRINT', 1, TO_TLS, { MNEMIC_TLS_FINGERPRINT: FINGERPRINT }, ''],
    // The variable counts as the option beside the URL's fingerprint: the same bytes in any spelling, or a refusal.
    [
      "the URL's fingerprint and the same MNEMIC_TLS_FINGERPRINT spelled otherwise",
      1,
      TO_TLS_BY_URL,
      { MNEMIC_TLS_FINGERPRINT: SPELLED },
      '',
    ],
    [
      "a MNEMIC_TLS_FINGERPRINT that names other bytes than the URL's",
      2,
      TO_TLS_BY_URL,
      { MNEMIC_TLS_FINGERPRINT: OTHER },
      'MNEMIC_TLS_FINGERPRINT names other bytes than the fingerprint of --url',
    ],
    ["the URL's fingerprint and the same --fingerprint spelled otherwise", 1, [...TO_TLS_BY_URL, '--fingerprint', SPELLED], {}, ''],
    [
      'a MNEMIC_URL fingerprint beside a --fingerprint that names other bytes',
      2,
      ['--out', 'a.ts', '--fingerprint', OTHER],
      { MNEMIC_URL: `${LOCAL_TLS}/db?fingerprint=${FINGERPRINT}` },
      '--fingerprint names other bytes than the fingerprint of MNEMIC_URL',
    ],
    // A fingerprint, from the variable as from --fingerprint, applies to a tcps:// URL alone and takes no --ca-file.
    ['MNEMIC_TLS_FINGERPRINT unset beside a tcp:// URL', 1, TO_TCP, {}, ''],
    [
      'MNEMIC_TLS_FINGERPRINT set but empty beside a tcp:// URL',
      2,
      TO_TCP,
      { MNEMIC_TLS_FINGERPRINT: '' },
      'MNEMIC_TLS_FINGERPRINT is set but empty',
    ],
    [
      'MNEMIC_TLS_FINGERPRINT of white space beside a tcp:// URL',
      2,
      TO_TCP,
      { MNEMIC_TLS_FINGERPRINT: ' ' },
      'MNEMIC_TLS_FINGERPRINT: A certificate fingerprint',
    ],
    [
      'a malformed MNEMIC_TLS_FINGERPRINT beside a tcp:// URL',
      2,
      TO_TCP,
      { MNEMIC_TLS_FINGERPRINT: 'abc' },
      'MNEMIC_TLS_FINGERPRINT: A certificate fingerprint',
    ],
    [
      'a MNEMIC_TLS_FINGERPRINT beside a tcp:// URL',
      2,
      TO_TCP,
      { MNEMIC_TLS_FINGERPRINT: FINGERPRINT },
      'MNEMIC_TLS_FINGERPRINT applies to a tcps:// URL',
    ],
    ['MNEMIC_TLS_FINGERPRINT unset beside a --ca-file', 1, [...TO_TLS, '--ca-file', CERTIFICATE_FILE], {}, ''],
    [
      'MNEMIC_TLS_FINGERPRINT set but empty beside a --ca-file',
      2,
      [...TO_TLS, '--ca-file', CERTIFICATE_FILE],
      { MNEMIC_TLS_FINGERPRINT: '' },
      'MNEMIC_TLS_FINGERPRINT is set but empty',
    ],
    [
      'a MNEMIC_TLS_FINGERPRINT beside a --ca-file',
      2,
      [...TO_TLS, '--ca-file', CERTIFICATE_FILE],
      { MNEMIC_TLS_FINGERPRINT: FINGERPRINT },
      'MNEMIC_TLS_FINGERPRINT trusts the server by its key in place of every authority',
    ],
    ['an empty --url beside a MNEMIC_URL', 2, ['--url', '', '--out', 'a.ts'], { MNEMIC_URL: `${LOCAL}/db` }, '--url is empty'],
    ['an empty --url= beside a MNEMIC_URL', 2, ['--url=', '--out', 'a.ts'], { MNEMIC_URL: `${LOCAL}/db` }, '--url is empty'],
    ['a --url of white space beside a MNEMIC_URL', 2, ['--url', ' ', '--out', 'a.ts'], { MNEMIC_URL: `${LOCAL}/db` }, '--url: The'],
    [
      'a --url that names no database beside a MNEMIC_URL',
      2,
      ['--url', `${LOCAL}/`, '--out', 'a.ts'],
      { MNEMIC_URL: `${LOCAL}/db` },
      '--url names',
    ],
    ['a --url beside MNEMIC_URL set but empty', 1, TO_TCP, { MNEMIC_URL: '' }, ''],
    ['a --url beside a malformed MNEMIC_URL', 1, TO_TCP, { MNEMIC_URL: 'tcp://:pw@h/db' }, ''],
    [
      'an empty --fingerprint beside a MNEMIC_TLS_FINGERPRINT',
      2,
      [...TO_TLS, '--fingerprint', ''],
      { MNEMIC_TLS_FINGERPRINT: FINGERPRINT },
      '--fingerprint is empty',
    ],
    [
      'a --fingerprint of white space beside a MNEMIC_TLS_FINGERPRINT',
      2,
      [...TO_TLS, '--fingerprint', ' '],
      { MNEMIC_TLS_FINGERPRINT: FINGERPRINT },
      '--fingerprint: A certificate fingerprint',
    ],
    [
      'a --fingerprint beside MNEMIC_TLS_FINGERPRINT set but empty',
      1,
      [...TO_TLS, '--fingerprint', FINGERPRINT],
      { MNEMIC_TLS_FINGERPRINT: '' },
      '',
    ],
    [
      'a --fingerprint beside a malformed MNEMIC_TLS_FINGERPRINT',
      1,
      [...TO_TLS, '--fingerprint', FINGERPRINT],
      { MNEMIC_TLS_FINGERPRINT: 'abc' },
      '',
    ],
  ] as [string, number, string[], Variables, string][])('%s exits with %i', async (_, expected, argv, variables, message) => {
    const { code, stderr } = await runWith(argv, variables, where);
    expect(code).toBe(expected);
    if (expected === 2) {
      // The usage that follows names every option and variable, so only the first line says which value was refused.
      expect(stderr.slice(0, stderr.indexOf('\n'))).toContain(message);
      expect(stderr).toContain('Usage:');
    } else {
      expect(stderr).not.toContain('Usage:');
    }
  });
});

// Deno's process.env reads a variable through Deno.env.get, which throws InvalidData for one set to text that is not Unicode, with
// the value in its message, and NotCapable without the permission to read it: the command refuses the variable by its name and never
// prints what the runtime's error says of its value, so a URL's password never reaches the output.
describe('a variable the environment cannot read', () => {
  /** An environment in which reading the variable `name` throws an error named `kind`, its message holding `value`. */
  function unreadable(name: string, kind: string, value: string): Readonly<Record<string, string | undefined>> {
    const refuse = (property: string | symbol): void => {
      if (property === name) {
        throw Object.assign(new Error(`environment variable was not valid unicode: ${JSON.stringify(value)}`), { name: kind });
      }
    };
    return new Proxy<Record<string, string | undefined>>(
      {},
      {
        getOwnPropertyDescriptor(target, property) {
          refuse(property);
          return Reflect.getOwnPropertyDescriptor(target, property);
        },
        has(target, property) {
          refuse(property);
          return Reflect.has(target, property);
        },
        get(target, property, receiver) {
          refuse(property);
          return Reflect.get(target, property, receiver) as unknown;
        },
      },
    );
  }

  const URL_SECRET = 'tcp://u:secret@127.0.0.1:9/sh\udc80op';
  it.each([
    ['MNEMIC_URL', 'InvalidData', ['--out', 'a.ts'], 'MNEMIC_URL is set to text that is not Unicode, which is no URL.'],
    [
      'MNEMIC_TLS_FINGERPRINT',
      'InvalidData',
      TO_TLS,
      'MNEMIC_TLS_FINGERPRINT is set to text that is not Unicode, which is no fingerprint.',
    ],
    [
      'MNEMIC_URL',
      'NotCapable',
      ['--out', 'a.ts'],
      'MNEMIC_URL cannot be read without the permission to read it; run Deno with --allow-env=MNEMIC_URL,MNEMIC_TLS_FINGERPRINT.',
    ],
    // The variable is read beside a tcp:// URL too, which it would make a usage error when set.
    [
      'MNEMIC_TLS_FINGERPRINT',
      'NotCapable',
      TO_TCP,
      'MNEMIC_TLS_FINGERPRINT cannot be read without the permission to read it; run Deno with --allow-env=MNEMIC_URL,MNEMIC_TLS_FINGERPRINT.',
    ],
    ['MNEMIC_URL', 'Error', ['--out', 'a.ts'], 'MNEMIC_URL cannot be read: the runtime fails with Error.'],
  ])('refuses %s whose read fails with %s with 2, by its name and without its value', async (name, kind, argv, message) => {
    const { code, stderr } = await run(argv, unreadable(name, kind, URL_SECRET));
    expect(code).toBe(2);
    expect(stderr.slice(0, stderr.indexOf('\n'))).toBe(`mnemic-codegen: ${message}`);
    expect(stderr).not.toContain('secret');
  });

  it.each([
    ['MNEMIC_URL', TO_TCP],
    ['MNEMIC_TLS_FINGERPRINT', [...TO_TLS, '--fingerprint', FINGERPRINT]],
  ])('never reads %s beside its option, and fails only to reach the server, with 1', async (name, argv) => {
    const { code, stderr } = await run(argv, unreadable(name, 'InvalidData', URL_SECRET));
    expect(stderr).not.toContain('Usage:');
    expect(code).toBe(1);
  });
});

describe('generateFromServer', () => {
  it.each(['', '%20%09', '%C2%85', '%E3%80%80'])('refuses a URL whose database %j is blank before it connects', async (database) => {
    await expect(generateFromServer(`${LOCAL}/${database}`)).rejects.toThrow(/names none/u);
  });
});

describe('reading the catalog', () => {
  it('reads it again when the schema level changes while it reads', async () => {
    let level = 1;
    let reads = 0;
    const connection = {
      serverVersion: '1.0.0',
      database: 'db',
      get schemaLevel(): number {
        return level;
      },
      query: (text: string) => ({
        all: () => {
          if (text.includes('[Mnemic].[Collections]')) {
            reads++;
            // A migration commits while the first read runs.
            if (reads === 1) {
              level = 2;
            }
          }
          return Promise.resolve([]);
        },
      }),
    } as unknown as Connection;
    const catalog = await readCatalog(connection);
    expect(reads).toBe(2);
    expect(catalog.schemaLevel).toBe(2);
  });

  it('lists each kind of entry in the code point order of its names, whatever order the server collates them in', async () => {
    // A server's ORDER BY [Name] collates STRING values without regard to case; the catalog's order is the names' code points.
    const served = ['[int32]', '[Kit].[Money]', '[String]', '[\u{1f600}]', '[\uff21]'];
    const connection = {
      serverVersion: '1.0.0',
      database: 'db',
      schemaLevel: 1,
      query: (text: string) => ({
        all: () =>
          Promise.resolve(
            text.includes('[Mnemic].[Types]')
              ? served.map((name) => ({ Name: name, Fields: [] }))
              : text.includes('[Mnemic].[Enums]')
                ? served.map((name) => ({ Name: name, UnderlyingType: 'INT32', Values: [] }))
                : [],
          ),
      }),
    } as unknown as Connection;
    const catalog = await readCatalog(connection);
    const ordered = ['[Kit].[Money]', '[String]', '[int32]', '[\uff21]', '[\u{1f600}]'];
    expect(catalog.types.map((entry) => entry.name)).toEqual(ordered);
    expect(catalog.enums.map((entry) => entry.name)).toEqual(ordered);
  });
});
