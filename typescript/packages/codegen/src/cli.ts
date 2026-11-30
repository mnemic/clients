#!/usr/bin/env node
// SPDX-License-Identifier: Apache-2.0
// mnemic-codegen: writes, or with --check verifies, the TypeScript of a database's catalog. Its options and exit codes are every
// client's generator's (conventions.md#code-generation): 0 written, current or its help printed, 1 stale, a server that could not
// be reached or refused or failed a request, or a namespace or collection the catalog does not hold, 2 an option missing, unknown or
// malformed, before anything connects, which an option given beside --help that the command refuses is too.
import { X509Certificate } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { mkdir, writeFile } from 'node:fs/promises';
import { dirname } from 'node:path';
import tls from 'node:tls';
import { parseArgs } from 'node:util';
import { isBlank, normalizeFingerprint, parseConnectionUrl, type ConnectOptions } from '@mnemic/client';
import { generateFromServer, isCurrent } from './index.ts';
import { parseName } from './names.ts';

const USAGE = `Usage: mnemic-codegen --url <tcps://user:password@host:port/database> --out <file.ts> [options]

Options:
  --url <url>             The server and database; MNEMIC_URL when left out.
  --out <file>            The file to write; a {database} in it is replaced by the database's name.
  --database <name>       A database to generate instead of the URL's; repeat for several, each needing {database} in --out.
  --namespace <name>      Generate the collections, enums and named types of a namespace; repeat for several.
  --collection <name>     Generate a collection, such as [Shop].[Orders]; repeat for several.
  --fingerprint <hex>     The fingerprint of the server's certificate; MNEMIC_TLS_FINGERPRINT when left out.
  --ca-file <file>        Certificate authorities, in PEM, to trust besides the platform's.
  --check                 Write nothing; exit 1 when a file is missing or differs from what the catalog generates.
  -h, --help              Show this help.

Without --namespace and --collection, every collection outside [Mnemic] is generated.`;

/** An option missing, unknown or malformed: the command exits with 2 before it connects. */
class UsageError extends Error {}

/** One file to generate: the URL of its database and the path it is written to. */
interface Target {
  readonly url: string;
  readonly path: string;
}

interface Plan {
  readonly targets: readonly Target[];
  readonly options: ConnectOptions;
  readonly selection: { readonly namespaces: readonly string[]; readonly collections: readonly string[] };
  readonly check: boolean;
}

/** Runs the command line and returns the exit code: 0 done or its help printed, 1 stale or failed, 2 a usage error. */
export async function main(argv: readonly string[], environment: Readonly<Record<string, string | undefined>>): Promise<number> {
  let plan: Plan;
  try {
    const values = parse(argv).values;
    const help = values.help === true;
    // Beside --help an option given that the command refuses still exits with 2, while the options it would need to generate may
    // be left out and the environment, which no option given names, is not read.
    const resolved = resolve(values, help ? {} : environment, help);
    if (resolved === null) {
      process.stdout.write(`${USAGE}\n`);
      return 0;
    }
    plan = resolved;
  } catch (error) {
    process.stderr.write(`mnemic-codegen: ${(error as Error).message}\n\n${USAGE}\n`);
    return 2;
  }
  let stale = 0;
  try {
    for (const target of plan.targets) {
      const generated = await generateFromServer(target.url, plan.selection, plan.options);
      if (plan.check) {
        if (!(await isCurrent(target.path, generated))) {
          process.stderr.write(`${target.path} is stale: the catalog generates other code. Run mnemic-codegen without --check.\n`);
          stale++;
        }
      } else {
        await mkdir(dirname(target.path), { recursive: true });
        await writeFile(target.path, generated, 'utf8');
        process.stdout.write(`Wrote ${target.path}.\n`);
      }
    }
  } catch (error) {
    process.stderr.write(`mnemic-codegen: ${(error as Error).message}\n`);
    return 1;
  }
  return stale === 0 ? 0 : 1;
}

/**
 * Checks every option before anything connects, and turns them into the files to generate and how to connect. For `--help` it
 * checks the options given alone, a `--url` and an `--out` left out included, and returns `null` once none is refused.
 */
function resolve(
  values: ReturnType<typeof parse>['values'],
  environment: Readonly<Record<string, string | undefined>>,
  help: boolean,
): Plan | null {
  // Every value given is refused first when it is not Unicode text, before anything reads it as what it names.
  for (const [option, value] of Object.entries(values)) {
    for (const text of typeof value === 'string' ? [value] : Array.isArray(value) ? value : []) {
      unicode(text, `--${option}`);
    }
  }
  const url = given(values.url, '--url', environment, 'MNEMIC_URL', 'no URL');
  if (url === undefined && !help) {
    throw new UsageError('--url is missing, and MNEMIC_URL is not set.');
  }
  if (url?.value === '') {
    throw new UsageError(
      url.source === '--url'
        ? '--url is empty, which is no URL.'
        : 'MNEMIC_URL is set but empty, which is no URL; give --url, or set it to one.',
    );
  }
  let parsed: ReturnType<typeof parseConnectionUrl> | undefined;
  try {
    parsed = url === undefined ? undefined : parseConnectionUrl(url.value);
  } catch (error) {
    throw new UsageError(`${url?.source ?? '--url'}: ${(error as Error).message}`);
  }
  // The URL, from --url or MNEMIC_URL, is refused for what it holds before a missing --out is.
  const out = values.out;
  if (out === undefined && !help) {
    throw new UsageError('--out is missing, which names the file to write.');
  }
  // An empty --out, as `--out=` gives, names no file.
  if (out === '') {
    throw new UsageError('--out is empty, which names no file.');
  }
  const databases = values.database ?? [];
  // Blank by the protocol's white space, which a Connect reads as no database: a server-level connection, which holds no catalog.
  if (databases.some(isBlank)) {
    throw new UsageError('--database names a database, which is not empty or white space alone.');
  }
  if (databases.length > 1 && out !== undefined && !out.includes('{database}')) {
    throw new UsageError('With several --database, --out must hold {database}.');
  }
  if (databases.length === 0 && url !== undefined && parsed !== undefined && isBlank(parsed.database)) {
    throw new UsageError(`${url.source} names no database; name one in it or with --database.`);
  }
  const namespaces = values.namespace ?? [];
  if (namespaces.some(isBlank)) {
    throw new UsageError('--namespace names a namespace, which is not empty or white space alone.');
  }
  const collections = values.collection ?? [];
  for (const name of collections) {
    // Every collection is named [Namespace].[Name], each part bracketed by the bracket rule, so a name of one part names none,
    // though a named type's or an enum's may be.
    let namespace: string;
    try {
      ({ namespace } = parseName(name));
    } catch {
      namespace = '';
    }
    if (namespace === '') {
      throw new UsageError(
        `--collection: '${name}' is not a collection's name in the form [Namespace].[Name], each part in brackets with each ] doubled.`,
      );
    }
  }
  let tlsOptions: { fingerprint?: string; ca?: string[] } | undefined;
  // No page calls a fingerprint blank: an empty one, or one of white space, is a fingerprint, which the grammar refuses.
  const fingerprint = given(values.fingerprint, '--fingerprint', environment, 'MNEMIC_TLS_FINGERPRINT', 'no fingerprint');
  if (fingerprint?.value === '') {
    throw new UsageError(
      fingerprint.source === '--fingerprint'
        ? '--fingerprint is empty, which names no fingerprint.'
        : 'MNEMIC_TLS_FINGERPRINT is set but empty, which names no fingerprint; unset it for none.',
    );
  }
  let canonical: string | undefined;
  if (fingerprint !== undefined) {
    try {
      canonical = normalizeFingerprint(fingerprint.value);
    } catch (error) {
      throw new UsageError(`${fingerprint.source}: ${(error as Error).message}`);
    }
  }
  const caFile = values['ca-file'];
  // An empty --ca-file, as `--ca-file=` gives, names no file.
  if (caFile === '') {
    throw new UsageError('--ca-file is empty, which names no file.');
  }
  // The variable stands for --fingerprint, so it is refused where --fingerprint would be.
  if (parsed?.secure === false && (fingerprint !== undefined || caFile !== undefined)) {
    throw new UsageError(`${fingerprint?.source ?? '--ca-file'} applies to a tcps:// URL, and the URL is tcp://.`);
  }
  const fromUrl = parsed?.fingerprint ?? null;
  if (fingerprint !== undefined && fromUrl !== null && canonical !== fromUrl) {
    throw new UsageError(
      `${fingerprint.source} names other bytes than the fingerprint of ${url?.source ?? '--url'}; give the fingerprint once, or the same one in both.`,
    );
  }
  const trusting = fingerprint?.source ?? (fromUrl === null ? undefined : `The fingerprint of ${url?.source ?? '--url'}`);
  if (trusting !== undefined && caFile !== undefined) {
    throw new UsageError(`${trusting} trusts the server by its key in place of every authority, so it takes no --ca-file.`);
  }
  if (canonical !== undefined) {
    tlsOptions = { fingerprint: canonical };
  }
  if (caFile !== undefined) {
    let ca: string;
    try {
      ca = readFileSync(caFile, 'utf8');
    } catch (error) {
      throw new UsageError(`--ca-file ${caFile} cannot be read: ${(error as Error).message}`);
    }
    try {
      // The first certificate the file holds, which is none for a file without one.
      new X509Certificate(ca);
    } catch {
      throw new UsageError(`--ca-file ${caFile} holds no certificate in PEM.`);
    }
    // Trusted besides the platform's own roots, which naming certificate authorities would otherwise replace.
    tlsOptions = { ...tlsOptions, ca: [...platformRoots(), ca] };
  }
  if (help || url === undefined || parsed === undefined || out === undefined) {
    // Only --help leaves a --url or an --out out without its refusal above.
    return null;
  }
  const names = databases.length === 0 ? [parsed.database] : databases;
  const targets = names.map((database) => ({
    url: databases.length === 0 ? url.value : withDatabase(url.value, database),
    path: out.replaceAll('{database}', database),
  }));
  return {
    targets,
    options: tlsOptions === undefined ? {} : { tls: tlsOptions },
    selection: { namespaces, collections },
    check: values.check === true,
  };
}

/** The certificate authorities the platform trusts: the operating system's where the runtime exposes them, otherwise its own. */
function platformRoots(): readonly string[] {
  const getter = (tls as { getCACertificates?: (type: 'system') => string[] }).getCACertificates;
  try {
    const roots = getter?.('system') ?? [];
    return roots.length > 0 ? roots : tls.rootCertificates;
  } catch {
    return tls.rootCertificates;
  }
}

function parse(argv: readonly string[]): ReturnType<typeof parseArgs<{ options: typeof OPTIONS; allowPositionals: false }>> {
  return parseArgs({ args: [...argv], options: OPTIONS, allowPositionals: false, strict: true });
}

const OPTIONS = {
  url: { type: 'string' },
  out: { type: 'string' },
  database: { type: 'string', multiple: true },
  namespace: { type: 'string', multiple: true },
  collection: { type: 'string', multiple: true },
  fingerprint: { type: 'string' },
  'ca-file': { type: 'string' },
  check: { type: 'boolean' },
  help: { type: 'boolean', short: 'h' },
} as const;

/** A value of an option, and what gave it: the option itself, or the environment variable that stands for it. */
interface Given {
  readonly value: string;
  readonly source: string;
}

/**
 * The value of an option that an environment variable stands for: the option's as given when the command line holds it, and
 * otherwise the variable's as it is set, or `undefined` only when the variable is not set. Neither falls back to the other or to no
 * value when it is empty or malformed, so its value is checked as the option's, `what` naming what a variable that is not Unicode
 * is not; a variable whose value cannot be read is refused by its name alone, never as unset.
 */
function given(
  option: string | undefined,
  flag: string,
  environment: Readonly<Record<string, string | undefined>>,
  name: string,
  what: string,
): Given | undefined {
  if (option !== undefined) {
    return { value: option, source: flag };
  }
  let value: string | undefined;
  try {
    // An own property is a variable set, to nothing too: Node.js, Bun and Deno keep an empty variable in process.env and leave an
    // unset one out of it, by any case of its name on Windows.
    value = Object.hasOwn(environment, name) ? environment[name] : undefined;
  } catch (error) {
    // Deno reads process.env through Deno.env.get, which throws InvalidData for a variable set to text that is not Unicode, its
    // message holding the value, a URL's password included, and NotCapable without the permission to read the environment. No
    // error's message is printed, since it may hold the value.
    const kind = (error as Error | undefined)?.name;
    throw new UsageError(
      kind === 'InvalidData'
        ? `${name} is set to text that is not Unicode, which is ${what}.`
        : kind === 'NotCapable'
          ? `${name} cannot be read without the permission to read it; run Deno with --allow-env=MNEMIC_URL,MNEMIC_TLS_FINGERPRINT.`
          : `${name} cannot be read: the runtime fails with ${String(kind)}.`,
    );
  }
  if (value === undefined) {
    return undefined;
  }
  unicode(value, name);
  return { value, source: name };
}

/**
 * Refuses a value that is not Unicode text, from `source`, an option or a variable. Node.js, Bun and Deno read an argument or a
 * variable set to text that is not Unicode, a lone surrogate on Windows or bytes that are not UTF-8 elsewhere, with U+FFFD in its
 * place, the one trace they leave of it, so a value holding U+FFFD is refused as one that is not Unicode, as every client's
 * generator refuses those: taken as it reads, it would name another database, collection or file than the one set, and an
 * administrator's connection creates the database it names. A URL names a U+FFFD percent-encoded, as `%EF%BF%BD`, which leaves its
 * text without one. A lone surrogate, which a caller of `main` may pass and Bun keeps in a variable set in process.env, is refused
 * too.
 */
function unicode(value: string, source: string): void {
  if (!value.isWellFormed()) {
    throw new UsageError(`${source} holds a lone surrogate, which is not Unicode text.`);
  }
  if (value.includes('\uFFFD')) {
    // A database whose name holds U+FFFD is named in the URL, which percent-encodes it, and a URL's user information the same way.
    const named = source === '--url' || source === 'MNEMIC_URL' || source === '--database';
    throw new UsageError(
      `${source} holds U+FFFD, which the runtime reads in place of text that is not Unicode, so it is refused as that text is` +
        (named ? '; a URL names a U+FFFD percent-encoded, as %EF%BF%BD.' : '.'),
    );
  }
}

/**
 * The URL with its database replaced: everything up to the end of its authority, then the database percent-encoded, then the
 * URL's query, which names the fingerprint the connection trusts the server by.
 */
function withDatabase(url: string, database: string): string {
  const question = url.indexOf('?');
  const head = question < 0 ? url : url.slice(0, question);
  const authority = head.indexOf('/', head.indexOf('://') + 3);
  const query = question < 0 ? '' : url.slice(question);
  return `${authority < 0 ? head : head.slice(0, authority)}/${encodeURIComponent(database)}${query}`;
}

if (import.meta.main || process.argv[1]?.endsWith('cli.js') === true) {
  process.exitCode = await main(process.argv.slice(2), process.env);
}
