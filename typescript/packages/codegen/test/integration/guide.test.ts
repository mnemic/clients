// SPDX-License-Identifier: Apache-2.0
// The TypeScript guide, run as a reader runs it, against the live test servers. The guide is the pinned manual's
// Clients/TypeScript/, or the folder MNEMIC_GUIDE_DIR names; its pages are the README and the pages its `## Pages` list links, in
// that order, and a page of the folder the list does not link fails, as does a listed page the folder lacks.
//
// The README runs first, top to bottom, in an empty folder of a temporary directory and on a database that does not exist yet, and
// every page then runs in the order its list gives, in the same folder and on the same database, as a reader who follows the guide
// runs them. Shell blocks run their commands: `npm` makes the project, with the packed @mnemic/client and @mnemic/codegen of this
// workspace in place of the registry's and every other package at the version and the hash the workspace's package-lock.json
// holds, `node <file>` runs a program and `npx mnemic-codegen` the installed generator; any other
// command fails. A titled block is written into the folder, at the path its title names; an untitled TypeScript block is a
// program, run with Node.js; a generated-file block is compared with the file the last generator command wrote; a Worker runs
// inside workerd. A text block after a paragraph that ends "It prints:" is compared, by the grammar of the manual's
// .tooling/STYLE.md#what-an-output-matches, with what the program or command before it printed, in which the run's database is
// shown as `shop`, the name a reader's MNEMIC_URL names.
//
// Every program and command runs on the test's own Node.js, which must be Node.js 24, the release the README names as the one that
// runs its programs as written. Each gets MNEMIC_URL alone, naming the run's database on the TLS server with that server's
// fingerprint, and none of the test's own MNEMIC_URL, MNEMIC_TLS_FINGERPRINT or npm settings. Before anything runs, the guide is
// held to its rules:
// a fence's language is the first word of its info string, and a word the test cannot classify fails with the page and line; the
// README's `## Install` holds `npm install @mnemic/client` alone as its first block and a block that makes a project in an empty
// folder; no program connects with a literal URL; every program of the README, and every page's first program, is followed by
// what it prints; and a text block right after a program follows "It prints:", so no output goes uncompared. Once the README ran, the database's catalog must equal the one MqlReference/sample-database.md's script makes
// in a database of its own: the README's database lacks no collection, enum or index of the sample's, describes each as the
// sample's does and holds no other. The harness's own checks run it on the guides of guide-fixtures/, whose sample database is
// guide-fixtures/MqlReference/sample-database.md.
import { execFile } from 'node:child_process';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { delimiter, dirname, isAbsolute, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { connect, type Connection, type Row } from '@mnemic/client';
import { Miniflare } from 'miniflare';
import ts from 'typescript';
import { afterAll, describe, expect, it, vi } from 'vitest';

const run = promisify(execFile);
const packageRoot = fileURLToPath(new URL('../../', import.meta.url));
const workspace = join(packageRoot, '..');
const guide = process.env['MNEMIC_GUIDE_DIR'] ?? join(workspace, '..', '..', 'spec', 'Clients', 'TypeScript');
/** The manual the guide belongs to, two folders up, whose quickstart, sample database and output grammar the guide test reads. */
const manual = join(guide, '..', '..');
const fixtures = fileURLToPath(new URL('./guide-fixtures/', import.meta.url));

function required(name: string): string {
  const value = process.env[name];
  if (value === undefined || value === '') {
    throw new Error(`Set ${name} to run the guide's examples against a live Mnemic server.`);
  }
  return value;
}

const plain = new URL(required('MNEMIC_TEST_URL'));
const secure = new URL(required('MNEMIC_TEST_TLS_URL'));
const fingerprint = required('MNEMIC_TEST_TLS_FINGERPRINT').replaceAll(':', '').replaceAll(' ', '');

/** The fences whose commands run, and the fences shown and never run. */
const SHELLS: readonly string[] = ['shell', 'bash', 'sh', 'powershell', 'pwsh'];
const SHOWN: readonly string[] = ['text', 'sql', 'json', 'toml', 'xml', 'yaml'];
/** The commands of `## Install`'s block that makes a project in an empty folder, in the order they run. */
const PROJECT_COMMANDS: readonly string[] = ['npm init -y', 'npm pkg set type=module', 'npm install @mnemic/client'];
/** The install command, the first block of `## Install`, alone. */
const INSTALL_COMMAND = 'npm install @mnemic/client';
/** The Node.js release the README's "Before you start" names as the one that runs its programs as written. */
const READER_NODE = 24;

/** What an output block's placeholders stand for inside a line; a digit is an ASCII digit, as STYLE.md#what-an-output-matches says. */
const PLACEHOLDERS: Readonly<Record<string, string>> = {
  '<uuid>': '[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}',
  '<instant>': String.raw`[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{2}:[0-9]{2}(?::[0-9]{2}(?:[.,][0-9]+)?)?(?: ?(?:Z|UTC|[+-][0-9]{2}(?::?[0-9]{2})?))*(?:\[[^\]]+\])?`,
  '<n>': String.raw`-?[0-9]+(?:\.[0-9]+)?`,
  '<hex>': '[0-9A-Fa-f]+',
  '<fingerprint>': '[0-9A-Fa-f]{64}',
};

/** One fenced block of a page: its language, the words after it, the file its title names, its text and the line it opens on. */
interface Block {
  readonly language: string;
  /** The info string's words after the language and the title, such as `generated` or `no-run`. */
  readonly flags: readonly string[];
  readonly title: string;
  readonly code: string;
  readonly line: number;
  /** A text block after a paragraph that ends "It prints:". */
  readonly output: boolean;
}

/** A page of the guide: its file name, its text with `\n` line ends and its fenced blocks in order. */
interface Page {
  readonly name: string;
  readonly markdown: string;
  readonly blocks: readonly Block[];
}

/** A page's text as its harnesses read it: a carriage return before a line feed is dropped, and one inside a line stays. */
function readPage(path: string): string {
  return readFileSync(path, 'utf8').replaceAll('\r\n', '\n');
}

/** A page's fenced blocks in order; a first word the test cannot classify fails, and so does a title not written title="<file>". */
function blocks(page: string, markdown: string): Block[] {
  return [...markdown.matchAll(/^```(\w*)([^\n]*)\n([\s\S]*?)^```$/gmu)].map((match) => {
    const language = match[1] ?? '';
    const info = match[2] ?? '';
    const line = 1 + (markdown.slice(0, match.index).match(/\n/gu)?.length ?? 0);
    if (language !== 'ts' && !SHELLS.includes(language) && !SHOWN.includes(language)) {
      throw new Error(`${page}:${line}: the fence's first word, '${language}', names no language the guide test reads`);
    }
    const title = /(?:^|\s)title="([^"]+)"(?:\s|$)/u.exec(info);
    if (title === null && info.includes('title=')) {
      throw new Error(`${page}:${line}: the fence's title is not written title="<file>": ${info}`);
    }
    const flags = info
      .replace(/(?:^|\s)title="[^"]+"/u, ' ')
      .split(/\s+/u)
      .filter((word) => word !== '');
    if (language === 'ts' && flags.includes('no-run')) {
      throw new Error(`${page}:${line}: a TypeScript block is never no-run, since every example of the guide runs`);
    }
    const before = markdown.slice(0, match.index).trimEnd();
    const output = language === 'text' && before.slice(before.lastIndexOf('\n') + 1).endsWith('It prints:');
    return { language, flags, title: title?.[1] ?? '', code: match[3] ?? '', line, output };
  });
}

/** A page's `##` headings outside its fences, with the line each is on. */
function sections(markdown: string): { readonly heading: string; readonly line: number }[] {
  const found: { heading: string; line: number }[] = [];
  let fenced = false;
  for (const [index, text] of markdown.split('\n').entries()) {
    if (text.startsWith('```')) {
      fenced = !fenced;
    } else if (!fenced && text.startsWith('## ')) {
      found.push({ heading: text.slice(3).trim(), line: index + 1 });
    }
  }
  return found;
}

/** The blocks of a page under one `##` heading, up to the next one, or `null` when the page has no such heading. */
function blocksUnder(page: Page, heading: string): { readonly line: number; readonly blocks: readonly Block[] } | null {
  const all = sections(page.markdown);
  const index = all.findIndex((section) => section.heading === heading);
  const start = all[index];
  if (start === undefined) {
    return null;
  }
  const end = all[index + 1]?.line ?? Number.MAX_SAFE_INTEGER;
  return { line: start.line, blocks: page.blocks.filter((block) => block.line > start.line && block.line < end) };
}

/**
 * The guide's pages in the order they run: the README, then the pages its `## Pages` list links. A page the list links that the
 * folder lacks fails, and so does a page of the folder the list does not link.
 */
function pagesOf(folder: string): string[] {
  if (!existsSync(join(folder, 'README.md'))) {
    throw new Error(`The guide's pages are missing from ${folder}: check out the manual, or set MNEMIC_GUIDE_DIR.`);
  }
  const lines = readPage(join(folder, 'README.md')).split('\n');
  const start = lines.indexOf('## Pages');
  if (start < 0) {
    throw new Error('README.md: the guide has no "## Pages" list, which names the pages the guide test runs');
  }
  const pages = ['README.md'];
  for (let index = start + 1; index < lines.length && !(lines[index] ?? '').startsWith('#'); index++) {
    const listed = /^[-*] \[[^\]\n]+\]\(([^)\s/#]+\.md)\)/u.exec(lines[index] ?? '')?.[1];
    if (listed === undefined) {
      continue;
    }
    if (pages.includes(listed)) {
      throw new Error(`README.md:${index + 1}: the "## Pages" list links ${listed} twice`);
    }
    if (!existsSync(join(folder, listed))) {
      throw new Error(`README.md:${index + 1}: the "## Pages" list links ${listed}, which is missing from ${folder}`);
    }
    pages.push(listed);
  }
  for (const name of readdirSync(folder).filter((file) => file.endsWith('.md'))) {
    if (!pages.includes(name)) {
      throw new Error(`${name}:1: README.md's "## Pages" list does not link this page, so the guide test would not run it`);
    }
  }
  return pages;
}

/** One command of a shell block: a line with the lines a trailing `\` continues it onto, and the page line it starts on. */
interface Command {
  readonly text: string;
  readonly line: number;
}

/** A shell block's commands, without its blank lines and `#` comments. */
function commandsOf(block: Block): Command[] {
  const commands: Command[] = [];
  let pending: { text: string; line: number } | null = null;
  for (const [index, raw] of block.code.split('\n').entries()) {
    const text = raw.trim();
    if (pending === null && (text === '' || text.startsWith('#'))) {
      continue;
    }
    const continued = text.endsWith('\\');
    const part = continued ? text.slice(0, -1).trimEnd() : text;
    pending = pending === null ? { text: part, line: block.line + 1 + index } : { text: `${pending.text} ${part}`, line: pending.line };
    if (!continued) {
      commands.push(pending);
      pending = null;
    }
  }
  if (pending !== null) {
    commands.push(pending);
  }
  return commands;
}

/**
 * A command's words, as a POSIX shell splits them: single quotes keep their text as it is, double quotes and a backslash escape. A
 * character the shell would read as more than text outside quotes, a pipe, a redirection, a variable, a glob such as an unquoted `[`
 * or `*`, fails, since the guide test runs words, not a shell.
 */
function shellWords(command: Command, page: string): string[] {
  const words: string[] = [];
  let word = '';
  let open = false;
  let quote: string | null = null;
  const text = command.text;
  for (let index = 0; index < text.length; index++) {
    const char = text.charAt(index);
    if (quote !== null) {
      if (char === quote) {
        quote = null;
      } else if (quote === '"' && char === '\\' && '"\\$`'.includes(text.charAt(index + 1))) {
        word += text.charAt(++index);
      } else {
        word += char;
      }
    } else if (char === "'" || char === '"') {
      quote = char;
      open = true;
    } else if (char === '\\') {
      word += text.charAt(++index);
      open = true;
    } else if (char === ' ' || char === '\t') {
      if (open) {
        words.push(word);
        word = '';
        open = false;
      }
    } else if ('|&;<>()$`*?[]'.includes(char)) {
      throw new Error(`${page}:${command.line}: the command holds '${char}' outside quotes, which the guide test does not run: ${text}`);
    } else {
      word += char;
      open = true;
    }
  }
  if (quote !== null) {
    throw new Error(`${page}:${command.line}: the command leaves a ${quote} open: ${text}`);
  }
  if (open) {
    words.push(word);
  }
  return words;
}

/** What a block is to the guide test. */
type Kind = 'file' | 'output' | 'shown' | 'commands' | 'generated' | 'worker' | 'program';

function kindOf(block: Block): Kind {
  if (block.title !== '') {
    return 'file';
  }
  if (block.output) {
    return 'output';
  }
  if (SHELLS.includes(block.language)) {
    return block.flags.includes('no-run') ? 'shown' : 'commands';
  }
  if (block.language !== 'ts') {
    return 'shown';
  }
  if (block.flags.includes('generated') || block.code.startsWith('// Generated by @mnemic/codegen')) {
    return 'generated';
  }
  return block.code.includes('export default {') ? 'worker' : 'program';
}

/** Whether a command runs a program, whose output a page shows, as `node <file>` does. */
function runsProgram(command: Command): boolean {
  return /^node \S+$/u.test(command.text);
}

/**
 * The line, within a program, of a `connect` or `createClient` call whose URL is written in the program: a string or template, a sum
 * holding one, a `new URL` of one, or a constant holding any of these. A program reads its connection from MNEMIC_URL; a URL it
 * only parses, as `parseConnectionUrl` does, may be written.
 */
function literalConnection(code: string): number | null {
  const source = ts.createSourceFile('example.ts', code, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  const constants = new Map<string, ts.Expression>();
  const collect = (node: ts.Node): void => {
    if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.initializer !== undefined) {
      constants.set(node.name.text, node.initializer);
    }
    ts.forEachChild(node, collect);
  };
  collect(source);
  const written = (expression: ts.Expression, seen: ReadonlySet<string>): boolean => {
    if (ts.isParenthesizedExpression(expression) || ts.isAsExpression(expression) || ts.isNonNullExpression(expression)) {
      return written(expression.expression, seen);
    }
    if (ts.isStringLiteral(expression) || ts.isNoSubstitutionTemplateLiteral(expression) || ts.isTemplateExpression(expression)) {
      return true;
    }
    if (ts.isBinaryExpression(expression) && expression.operatorToken.kind === ts.SyntaxKind.PlusToken) {
      return written(expression.left, seen) || written(expression.right, seen);
    }
    if (ts.isNewExpression(expression) && ts.isIdentifier(expression.expression) && expression.expression.text === 'URL') {
      const first = expression.arguments?.[0];
      return first !== undefined && written(first, seen);
    }
    if (ts.isIdentifier(expression) && !seen.has(expression.text)) {
      const value = constants.get(expression.text);
      return value !== undefined && written(value, new Set([...seen, expression.text]));
    }
    return false;
  };
  let found: number | null = null;
  const visit = (node: ts.Node): void => {
    if (found === null && ts.isCallExpression(node)) {
      const callee = ts.isPropertyAccessExpression(node.expression) ? node.expression.name : node.expression;
      const first = node.arguments[0];
      if (ts.isIdentifier(callee) && (callee.text === 'connect' || callee.text === 'createClient') && first !== undefined) {
        if (written(first, new Set())) {
          found = source.getLineAndCharacterOfPosition(node.getStart(source)).line + 1;
        }
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(source);
  return found;
}

/** The README's `## Install`: the install command alone as its first block, and a block that makes a project in an empty folder. */
function checkInstall(readme: Page): void {
  const install = blocksUnder(readme, 'Install');
  if (install === null) {
    throw new Error('README.md: the guide has no "## Install" section, whose commands make the project the guide test runs in');
  }
  const [first, ...rest] = install.blocks;
  if (
    first?.language !== 'shell' ||
    commandsOf(first)
      .map((command) => command.text)
      .join('\n') !== INSTALL_COMMAND
  ) {
    throw new Error(`README.md:${first?.line ?? install.line}: the first block under "## Install" is not \`${INSTALL_COMMAND}\` alone`);
  }
  const project = rest.some((block) => {
    const commands = SHELLS.includes(block.language) ? commandsOf(block).map((command) => command.text) : [];
    const at = PROJECT_COMMANDS.map((command) => commands.indexOf(command));
    return at.every((position, index) => position >= 0 && (index === 0 || position > (at[index - 1] ?? 0)));
  });
  if (!project) {
    throw new Error(
      `README.md:${install.line}: "## Install" has no block that makes a project in an empty folder with ${PROJECT_COMMANDS.join(', then ')}`,
    );
  }
}

/**
 * A page's programs against the guide's rules: none connects with a literal URL, each of the README's programs, and a page's
 * first program, is followed by an output block before the next program or command runs, and a text block right after a program
 * or a command that prints follows "It prints:", the one phrase that makes it an output block the test compares.
 */
function checkProgramsOf(page: Page): void {
  let waiting: number | null = null;
  let first = true;
  /** The line of the program or printing command just before, whose output no block has shown yet. */
  let unread: number | null = null;
  const ran = (line: number, isProgram: boolean): void => {
    if (waiting !== null) {
      throw new Error(
        page.name === 'README.md'
          ? `README.md:${waiting}: the program has no "It prints:" block after it, as every program of the README has`
          : `${page.name}:${waiting}: the page's first program has no "It prints:" block after it, as a page's lead example has`,
      );
    }
    if (isProgram && (first || page.name === 'README.md')) {
      waiting = line;
    }
    if (isProgram) {
      first = false;
    }
  };
  for (const block of page.blocks) {
    switch (kindOf(block)) {
      case 'output':
        waiting = null;
        unread = null;
        break;
      case 'commands': {
        const commands = commandsOf(block);
        for (const command of commands) {
          ran(command.line, runsProgram(command));
        }
        unread = commands.some((command) => runsProgram(command) || command.text.startsWith('npx mnemic-codegen')) ? block.line : null;
        break;
      }
      case 'program': {
        const line = literalConnection(block.code);
        if (line !== null) {
          throw new Error(`${page.name}:${block.line + line}: the program connects with a URL written in it; read MNEMIC_URL instead`);
        }
        ran(block.line, true);
        unread = block.line;
        break;
      }
      case 'file':
        if (block.language === 'ts') {
          const line = literalConnection(block.code);
          if (line !== null) {
            throw new Error(`${page.name}:${block.line + line}: the program connects with a URL written in it; read MNEMIC_URL instead`);
          }
        }
        unread = null;
        break;
      case 'worker':
      case 'generated':
        ran(block.line, false);
        unread = null;
        break;
      case 'shown':
        if (block.language === 'text' && unread !== null) {
          throw new Error(
            `${page.name}:${block.line}: the text block after the program on line ${unread} does not follow "It prints:", so the guide test would not compare it with what the program printed`,
          );
        }
        unread = null;
        break;
    }
  }
  ran(0, false);
}

/** The guide's pages, read and held to its rules before anything of it runs. */
function readGuide(folder: string): Page[] {
  const pages = pagesOf(folder).map((name) => {
    const markdown = readPage(join(folder, name));
    return { name, markdown, blocks: blocks(name, markdown) };
  });
  const [readme] = pages;
  if (readme !== undefined) {
    checkInstall(readme);
  }
  for (const page of pages) {
    checkProgramsOf(page);
  }
  migratingPage(pages);
  return pages;
}

/**
 * The one page besides the README whose programs migrate the sample database, which the house style allows in the page's closing
 * section alone, the last that holds a program (STYLE.md rule 15), or `null` when none does. A migration in another section fails,
 * and so does a second page that migrates, so every other page reads the database as the README made it.
 */
function migratingPage(pages: readonly Page[]): string | null {
  let migrating: string | null = null;
  for (const page of pages.slice(1)) {
    const headings = sections(page.markdown);
    const sectionOf = (line: number): string => headings.filter((section) => section.line < line).at(-1)?.heading ?? '';
    const programs = page.blocks.filter((block) => block.language === 'ts');
    const closing = sectionOf(programs.at(-1)?.line ?? 0);
    for (const program of programs.filter((block) => /\bBEGIN MIGRATION\b/u.test(block.code))) {
      if (sectionOf(program.line) !== closing) {
        throw new Error(
          `${page.name}:${String(program.line)}: the program runs a migration outside the page's closing section: only the README and the closing section of one page migrate the sample database, so every other page reads it as the README made it`,
        );
      }
      if (migrating !== null && migrating !== page.name) {
        throw new Error(
          `${page.name}:${String(program.line)}: the program runs a migration, as ${migrating} does: only one page besides the README migrates the sample database`,
        );
      }
      migrating = page.name;
    }
  }
  return migrating;
}

/** An output's lines, cut at each line feed, a carriage return before one dropped, with the spaces and tabs that end a line and the empty lines that end the output removed. */
function outputLines(text: string): string[] {
  const lines = text
    .replaceAll('\r\n', '\n')
    .split('\n')
    .map((line) => line.replace(/[ \t]+$/u, ''));
  while (lines.length > 0 && lines.at(-1) === '') {
    lines.pop();
  }
  return lines;
}

/** Whether a program printed what an output block shows: line for line, `<uuid>`, `<instant>`, `<n>`, `<hex>` and `<fingerprint>` standing for such a value inside a line and a line of `...` for any number of lines. */
function printedAs(shown: string, printed: string): boolean {
  const want = outputLines(shown);
  const got = outputLines(printed);
  const patterns = want.map((line) =>
    line === '...'
      ? null
      : new RegExp(
          `^${line.replace(/[.*+?^${}()|[\]\\]/gu, String.raw`\$&`).replace(/<uuid>|<instant>|<n>|<hex>|<fingerprint>/gu, (name) => PLACEHOLDERS[name] ?? name)}$`,
          'u',
        ),
  );
  const tried = new Map<string, boolean>();
  const match = (w: number, g: number): boolean => {
    const key = `${w},${g}`;
    const known = tried.get(key);
    if (known !== undefined) {
      return known;
    }
    const pattern = patterns[w];
    let result: boolean;
    if (w === want.length) {
      result = g === got.length;
    } else if (pattern === null) {
      result = false;
      for (let next = g; next <= got.length && !result; next++) {
        result = match(w + 1, next);
      }
    } else {
      result = g < got.length && pattern !== undefined && pattern.test(got[g] ?? '') && match(w + 1, g + 1);
    }
    tried.set(key, result);
    return result;
  };
  return match(0, 0);
}

function url(base: URL, database: string): string {
  const target = new URL(base);
  target.pathname = `/${database}`;
  return target.toString();
}

/** The MNEMIC_URL every program gets: its database on the TLS server, with that server's fingerprint. */
function mnemicUrl(database: string): string {
  return `${url(secure, database)}?fingerprint=${fingerprint}`;
}

/**
 * The test's own environment as a reader's terminal holds it: without MNEMIC_URL and MNEMIC_TLS_FINGERPRINT, the reader's own
 * settings, and without the settings npm gives the scripts it runs, which an npm command of the guide would read as its own.
 */
function readerEnvironment(): NodeJS.ProcessEnv {
  return Object.fromEntries(
    Object.entries(process.env).filter(
      ([name]) => !['MNEMIC_URL', 'MNEMIC_TLS_FINGERPRINT', 'INIT_CWD'].includes(name.toUpperCase()) && !/^npm_/iu.test(name),
    ),
  );
}

/** How npm runs here: its own script under this Node.js, which npm names when it runs the test, or the one beside Node.js on Windows. */
function npm(): readonly string[] {
  const script = process.env['npm_execpath'];
  if (script?.endsWith('.js') === true) {
    return [process.execPath, script];
  }
  if (process.platform === 'win32') {
    return [process.execPath, join(dirname(process.execPath), 'node_modules', 'npm', 'bin', 'npm-cli.js')];
  }
  return ['npm'];
}

/** This workspace's @mnemic/client and @mnemic/codegen, packed once from their built dist/ into tarballs the projects install. */
let packed: Promise<Readonly<Record<string, string>>> | null = null;

function tarballs(root: string): Promise<Readonly<Record<string, string>>> {
  packed ??= (async () => {
    const destination = join(root, 'packages');
    await mkdir(destination, { recursive: true });
    const [command = 'npm', ...prefix] = npm();
    const result: Record<string, string> = {};
    for (const name of ['client', 'codegen']) {
      const folder = join(workspace, name);
      if (!existsSync(join(folder, 'dist'))) {
        throw new Error(`${folder} has no dist/: build the packages (npm run build) before the guide test packs them`);
      }
      const { stdout } = await run(command, [...prefix, 'pack', '--ignore-scripts', '--pack-destination', destination], {
        cwd: folder,
        env: readerEnvironment(),
        timeout: 120_000,
      });
      result[`@mnemic/${name}`] = join(destination, stdout.trim().split('\n').at(-1)?.trim() ?? '');
    }
    return result;
  })();
  return packed;
}

/** A package of a lock file, as npm records it. */
interface LockedPackage {
  readonly version?: string;
  readonly integrity?: string;
  readonly dependencies?: Readonly<Record<string, string>>;
  readonly peerDependencies?: Readonly<Record<string, string>>;
}

type Packages = Record<string, LockedPackage>;

/** The packages a folder's lock file records, by their paths; none where the folder has no lock file yet. */
async function lockedIn(folder: string): Promise<{ readonly packages: Packages }> {
  const path = join(folder, 'package-lock.json');
  return existsSync(path) ? (JSON.parse(await readFile(path, 'utf8')) as { packages: Packages }) : { packages: {} };
}

/** The path of the package `name` as Node.js finds it from `from`, a package's path or the root's. */
function installedPath(packages: Packages, name: string, from: string): string {
  for (let folder = from; ; folder = folder.slice(0, Math.max(0, folder.lastIndexOf('/node_modules/')))) {
    const path = folder === '' ? `node_modules/${name}` : `${folder}/node_modules/${name}`;
    if (packages[path] !== undefined) {
      return path;
    }
    if (folder === '') {
      throw new Error(`the page installs ${name}, which the workspace's package-lock.json does not pin: add it to its devDependencies`);
    }
  }
}

/**
 * The arguments of an `npm install` with each package of the registry at the version the workspace's lock file holds, once the
 * project's lock file holds that package and what it needs as the workspace's does: npm then keeps those versions, checks each
 * download against its hash and resolves no release this repository does not pin.
 */
async function pinnedInstall(args: readonly string[], project: string): Promise<string[]> {
  const from = (await lockedIn(join(workspace, '..'))).packages;
  const lock = await lockedIn(project);
  const take = (path: string): void => {
    const locked = from[path];
    if (locked === undefined || lock.packages[path] !== undefined) {
      return;
    }
    lock.packages[path] = Object.fromEntries(Object.entries(locked).filter(([field]) => field !== 'dev'));
    for (const name of Object.keys({ ...locked.dependencies, ...locked.peerDependencies })) {
      take(installedPath(from, name, path));
    }
  };
  const pinned = args.map((arg) => {
    if (arg.startsWith('-') || isAbsolute(arg) || arg === 'install') {
      return arg;
    }
    const path = installedPath(from, arg, '');
    take(path);
    return `${arg}@${from[path]?.version ?? ''}`;
  });
  if (pinned.some((arg, i) => arg !== args[i])) {
    await writeFile(join(project, 'package-lock.json'), JSON.stringify(lock, null, 2), 'utf8');
  }
  return pinned;
}

/** Fails when a project's lock file holds a package of the registry that the workspace's does not, by its name, version and hash. */
async function checkPinned(project: string): Promise<void> {
  const known = (packages: Packages): string[] =>
    Object.entries(packages).flatMap(([path, { version, integrity }]) => {
      const name = path.slice(path.lastIndexOf('node_modules/') + 'node_modules/'.length);
      return integrity === undefined || name.startsWith('@mnemic/') ? [] : [`${name}@${version ?? ''} ${integrity}`];
    });
  const pinned = new Set(known((await lockedIn(join(workspace, '..'))).packages));
  const strange = known((await lockedIn(project)).packages).filter((entry) => !pinned.has(entry));
  if (strange.length > 0) {
    throw new Error(`the page installed what the workspace's package-lock.json does not pin: ${strange.join(', ')}`);
  }
}

/** A key and self-signed certificate for the mutual-TLS example, which a server that asks for none never checks. */
async function clientCertificate(directory: string): Promise<void> {
  await run(
    'openssl',
    [
      'req',
      '-x509',
      '-newkey',
      'rsa:2048',
      '-nodes',
      '-keyout',
      'client-key.pem',
      '-out',
      'client.pem',
      '-days',
      '1',
      '-subj',
      '/CN=guide',
    ],
    { cwd: directory },
  );
}

/** Writes a titled block into the project, at the path its title names. */
async function writeTitled(directory: string, block: Block, page: string): Promise<void> {
  const path = normalize(block.title);
  if (isAbsolute(path) || path.startsWith('..')) {
    throw new Error(`${page}:${block.line}: the title ${block.title} names a file outside the project`);
  }
  await mkdir(dirname(join(directory, path)), { recursive: true });
  await writeFile(join(directory, path), block.code, 'utf8');
}

/** The statements of a page's `sql` blocks under a heading, each ended by a `;` at the end of its line, as the sample's script writes them. */
function statementsUnder(page: Page, heading: string): string[] {
  const under = blocksUnder(page, heading);
  if (under === null) {
    throw new Error(`${page.name}: the page has no "## ${heading}" section`);
  }
  return under.blocks
    .filter((block) => block.language === 'sql')
    .flatMap((block) => block.code.split(/;[ \t]*(?:\n|$)/u))
    .map((statement) => statement.trim())
    .filter((statement) => statement !== '');
}

/** The sample database's setup script and its data, from the MqlReference/sample-database.md of a manual's folder. */
function sampleStatements(folder: string): string[] {
  const name = 'sample-database.md';
  const markdown = readPage(join(folder, 'MqlReference', name));
  const page = { name, markdown, blocks: blocks(name, markdown) };
  return [...statementsUnder(page, 'The setup script'), ...statementsUnder(page, 'The data')];
}

/** A row's values as JSON compares them: integers and bytes as text. */
function comparable(value: unknown): unknown {
  return JSON.parse(
    JSON.stringify(value, (_key, item: unknown) =>
      typeof item === 'bigint' ? `${item}n` : item instanceof Uint8Array ? Buffer.from(item).toString('hex') : item,
    ),
  );
}

function without(row: Row | undefined, names: readonly string[]): Row {
  return Object.fromEntries(Object.entries(row ?? {}).filter(([name]) => !names.includes(name)));
}

/**
 * A database's catalog outside `[Mnemic]`, by what it names: each collection as DESCRIBE COLLECTION gives it, each enum and each
 * index, without their ids and counts, as JSON.
 */
async function catalogOf(db: Connection): Promise<ReadonlyMap<string, string>> {
  const catalog = new Map<string, string>();
  const names = (await db.query('FROM [Mnemic].[Collections] SELECT [Name]').all())
    .map((row) => row['Name'])
    .filter((name): name is string => typeof name === 'string')
    .filter((name) => !name.startsWith('[Mnemic].'));
  for (const name of names) {
    const [row] = (await db.execute(`DESCRIBE COLLECTION ${name}`)).rows;
    catalog.set(name, JSON.stringify(comparable(without(row, ['CollectionId', 'DocumentCount', 'NextAutoIncrementId']))));
  }
  // Both system collections name what they list by a STRING.
  for (const row of await db.query('FROM [Mnemic].[Enums] SELECT [Name], [UnderlyingType], [Values]').all()) {
    catalog.set(`the enum ${row['Name'] as string}`, JSON.stringify(comparable(row)));
  }
  for (const row of await db.query('FROM [Mnemic].[Indexes]').all()) {
    const collection = row['CollectionName'] as string;
    if (!collection.startsWith('[Mnemic].')) {
      const described = JSON.stringify(comparable(without(row, ['RootPageId'])));
      catalog.set(`the index ${row['IndexName'] as string} of ${collection}`, described);
    }
  }
  return catalog;
}

/**
 * What a program after the README leaves as it found it, as lines of text: the catalog (`catalogOf`) and each collection's rows
 * without their `Meta`, which every write that puts a row back changes. A temporal collection's rows are its versions valid now or
 * later, each with its `Meta`'s `ValidFrom` and `ValidTo`: its past is history no program can take back, while a version scheduled
 * for later is one it can cancel, and a program that cuts or extends a current version's validity changes them.
 */
async function stateOf(db: Connection): Promise<string[]> {
  const lines = [...(await catalogOf(db)).entries()].map(([name, described]) => `${name} ${described}`).sort();
  const names = (await db.query('FROM [Mnemic].[Collections] SELECT [Name]').all())
    .map((row) => row['Name'])
    .filter((name): name is string => typeof name === 'string')
    .filter((name) => !name.startsWith('[Mnemic].'))
    .sort();
  for (const name of names) {
    const [described] = (await db.execute(`DESCRIBE COLLECTION ${name}`)).rows;
    const read =
      described?.['IsTemporal'] === true
        ? `FROM ${name} IN BETWEEN NOW AND '9999-12-31T23:59:59.9999999Z' SELECT *, [Meta].[ValidFrom] AS [VersionValidFrom], [Meta].[ValidTo] AS [VersionValidTo]`
        : `FROM ${name}`;
    const rows = (await db.execute(read)).rows.map((row) => `${name} row ${JSON.stringify(comparable(without(row, ['Meta'])))}`);
    lines.push(...rows.sort());
  }
  return lines;
}

/** The lines two states hold a different number of times: `- ` and a line the README's state holds more often, `+ ` and one the later state does. */
function stateDifference(made: readonly string[], now: readonly string[]): string {
  const counts = new Map<string, number>();
  for (const line of made) {
    counts.set(line, (counts.get(line) ?? 0) + 1);
  }
  for (const line of now) {
    counts.set(line, (counts.get(line) ?? 0) - 1);
  }
  const marked: string[] = [];
  for (const [line, count] of [...counts.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))) {
    for (let index = 0; index < Math.abs(count); index++) {
      marked.push(`${count > 0 ? '- ' : '+ '}${line}`);
    }
  }
  return marked.join('\n');
}

/** Runs a sample's statements on a database of a server, which the connection creates. */
async function makeSample(target: string, statements: readonly string[]): Promise<void> {
  const db = await connect(target);
  try {
    for (const statement of statements) {
      await db.execute(statement);
    }
  } finally {
    await db.close();
  }
}

/** Fails unless the catalog the README made is the sample's: it lacks nothing the sample makes, describes each the same and holds no more. */
function checkCatalog(made: ReadonlyMap<string, string>, sample: ReadonlyMap<string, string>): void {
  for (const [name, described] of sample) {
    const own = made.get(name);
    if (own === undefined) {
      throw new Error(`README.md: the README's database lacks ${name}, which the sample database's script makes`);
    }
    if (own !== described) {
      throw new Error(
        `README.md: the README's database describes ${name} otherwise than the sample database's script does:\n--- README\n${own}\n--- sample\n${described}`,
      );
    }
  }
  for (const name of made.keys()) {
    if (!sample.has(name)) {
      throw new Error(`README.md: the README's database holds ${name}, which the sample database's script does not make`);
    }
  }
}

/** The databases the test made on each server, dropped when it ends. */
const databases: string[] = [];

/** What the last program or command printed, which an output block shows. */
interface Printed {
  readonly line: number;
  /** The output, or `null` for a command whose output the guide test does not read, such as npm's. */
  readonly text: string | null;
}

/**
 * One run of a guide: its pages read and checked, the project folder the README makes, the database its pages share and the
 * sample database, of the manual's folder, whose catalog the README must make.
 */
class GuideRun {
  readonly #folder: string;
  readonly #directory: string;
  readonly #database: string;
  readonly #sample: readonly string[];
  #pages: Page[] | null = null;
  #project: string | null = null;
  #plainSample: Promise<void> | null = null;
  /** What the README made, or the last migration since, which every other program leaves as it found it. */
  #made: string[] | null = null;

  constructor(folder: string, directory: string, name: string, manualFolder: string) {
    this.#folder = folder;
    this.#directory = directory;
    this.#database = `guide_ts_${name.replaceAll('-', '_')}_${Date.now().toString(36)}`;
    this.#sample = sampleStatements(manualFolder);
    databases.push(this.#database, `${this.#database}_sample`);
  }

  /**
   * Runs one page: the README makes the project and the database, and every other page needs them made. The programs run on the
   * Node.js the test runs on, which must be the one the README names: Node.js 24 runs a `.ts` file as it is and knows `await
   * using`, which Node.js 22, the client's own floor, does not.
   */
  async page(name: string): Promise<void> {
    const major = Number(process.versions.node.split('.')[0]);
    if (major < READER_NODE) {
      throw new Error(`${name}: the guide's programs are written for Node.js ${READER_NODE}, and this is Node.js ${process.versions.node}`);
    }
    this.#pages ??= readGuide(this.#folder);
    const page = this.#pages.find((candidate) => candidate.name === name);
    if (page === undefined) {
      throw new Error(`${name}: the guide has no such page`);
    }
    if (name === 'README.md') {
      this.#project = join(this.#directory, 'shop');
      await rm(this.#project, { recursive: true, force: true });
      await mkdir(this.#project, { recursive: true });
    }
    const project = this.#project;
    if (project === null) {
      throw new Error(`${name}: README.md did not run, so neither the project nor the database its pages run on exists`);
    }
    await this.#run(page, project);
    if (name === 'README.md') {
      await this.#checkSample();
      this.#made = await this.#state();
    }
  }

  async #state(): Promise<string[]> {
    const db = await connect(mnemicUrl(this.#database));
    try {
      return await stateOf(db);
    } finally {
      await db.close();
    }
  }

  /**
   * After a program of a page after the README, the database is what the README made, so a program that changes it puts back what it
   * changed (STYLE.md rule 18). A program that begins a migration, which only a page's closing section may run ({@link migratingPage}),
   * leaves the state the programs after it find.
   */
  async #checkRestored(page: string, line: number, code: string): Promise<void> {
    if (this.#made === null || page === 'README.md') {
      return;
    }
    const now = await this.#state();
    if (code.includes('BEGIN MIGRATION')) {
      this.#made = now;
    } else if (now.join('\n') !== this.#made.join('\n')) {
      throw new Error(
        `${page}:${line}: the program leaves the sample database other than the README made it, and a program puts back what it changed (STYLE.md rule 18):\n${stateDifference(this.#made, now)}`,
      );
    }
  }

  /** The catalog the README made against the one the sample database's script makes on a database of its own. */
  async #checkSample(): Promise<void> {
    await makeSample(mnemicUrl(`${this.#database}_sample`), this.#sample);
    const made = await connect(mnemicUrl(this.#database));
    const sample = await connect(mnemicUrl(`${this.#database}_sample`));
    try {
      checkCatalog(await catalogOf(made), await catalogOf(sample));
    } finally {
      await made.close();
      await sample.close();
    }
  }

  #environment(): NodeJS.ProcessEnv {
    return { ...readerEnvironment(), MNEMIC_URL: mnemicUrl(this.#database) };
  }

  /** Runs a program or command in the project; what it printed, with the run's database shown as `shop`. */
  async #execute(page: string, line: number, file: string, args: readonly string[], project: string): Promise<string> {
    try {
      const { stdout } = await run(file, args, { cwd: project, env: this.#environment(), timeout: 300_000 });
      return stdout.replaceAll(this.#database, 'shop');
    } catch (error: unknown) {
      throw new Error(`${page}:${line}: the example failed: ${String(error)}`, { cause: error });
    }
  }

  /** Runs one command of a shell block; what it printed, when the guide test reads its output. */
  async #command(page: string, command: Command, project: string): Promise<{ printed: Printed; wrote: string | null }> {
    const [first, ...args] = shellWords(command, page);
    if (first === 'npm') {
      const packages = await tarballs(this.#directory);
      const [file = 'npm', ...prefix] = npm();
      const local = args.map((arg) => packages[arg] ?? arg);
      const installs = local[0] === 'install' ? await pinnedInstall(local, project) : local;
      await this.#execute(page, command.line, file, [...prefix, ...installs], project);
      await checkPinned(project);
      return { printed: { line: command.line, text: null }, wrote: null };
    }
    if (first === 'npx' && args[0] === 'mnemic-codegen') {
      const manifest = JSON.parse(await readFile(join(project, 'node_modules', '@mnemic', 'codegen', 'package.json'), 'utf8')) as {
        bin: Record<string, string>;
      };
      const bin = join(project, 'node_modules', '@mnemic', 'codegen', manifest.bin['mnemic-codegen'] ?? '');
      const options = args.slice(1);
      const at = options.indexOf('--out');
      const out = at >= 0 ? options[at + 1] : options.find((option) => option.startsWith('--out='))?.slice('--out='.length);
      const text = await this.#execute(page, command.line, process.execPath, [bin, ...options], project);
      return { printed: { line: command.line, text }, wrote: out ?? null };
    }
    if (first === 'node' && args.length === 1) {
      const text = await this.#execute(page, command.line, process.execPath, args, project);
      if (text.trim() === '') {
        throw new Error(`${page}:${command.line}: the program printed nothing`);
      }
      return { printed: { line: command.line, text }, wrote: null };
    }
    throw new Error(
      `${page}:${command.line}: the command is none the guide test runs (npm, node <file>, npx mnemic-codegen): ${command.text}`,
    );
  }

  /** Runs a Worker inside workerd on the project's Workers build, with MNEMIC_URL bound to the plaintext server's copy of the database. */
  async #worker(code: string, project: string): Promise<void> {
    this.#plainSample ??= makeSample(url(plain, this.#database), this.#sample);
    await this.#plainSample;
    const file = join(project, 'worker.js');
    const javascript = ts.transpileModule(code, {
      compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
    }).outputText;
    await writeFile(file, javascript.replace("'@mnemic/client'", "'./node_modules/@mnemic/client/dist/workers.js'"), 'utf8');
    const worker = new Miniflare({
      modules: true,
      modulesRoot: project,
      scriptPath: file,
      modulesRules: [{ type: 'ESModule', include: ['**/*.js'] }],
      compatibilityDate: '2026-08-01',
      bindings: { MNEMIC_URL: url(plain, this.#database) },
    });
    try {
      const response = await worker.dispatchFetch('http://worker/');
      expect(response.status, await response.clone().text()).toBe(200);
      expect(Array.isArray(await response.json())).toBe(true);
    } finally {
      await worker.dispose();
    }
  }

  /** Runs one page's blocks in order. */
  async #run(page: Page, project: string): Promise<void> {
    const base = page.name.replace(/\.md$/u, '').toLowerCase();
    let printed: Printed | null = null;
    let wrote: string | null = null;
    let ran = 0;
    for (const [index, block] of page.blocks.entries()) {
      switch (kindOf(block)) {
        case 'file':
          await writeTitled(project, block, page.name);
          break;
        case 'output':
          if (printed === null) {
            throw new Error(`${page.name}:${block.line}: an output block before any program on the page`);
          }
          if (printed.text === null) {
            throw new Error(
              `${page.name}:${block.line}: an output block after the command on line ${printed.line}, whose output the guide test does not read`,
            );
          }
          if (!printedAs(block.code, printed.text)) {
            throw new Error(
              `${page.name}:${block.line}: the output block is not what the example on line ${printed.line} printed:\n--- the block\n${block.code}--- printed\n${printed.text}`,
            );
          }
          break;
        case 'commands': {
          // What the block printed is what its commands printed, one after another, as a reader's terminal shows it.
          let text: string | null = '';
          for (const command of commandsOf(block)) {
            const result = await this.#command(page.name, command, project);
            text = text === null || result.printed.text === null ? null : text + result.printed.text;
            wrote = result.wrote ?? wrote;
            ran++;
            const [first, ...args] = shellWords(command, page.name);
            if (first === 'node' && args[0] !== undefined) {
              await this.#checkRestored(page.name, command.line, await readFile(join(project, args[0]), 'utf8'));
            }
          }
          printed = { line: block.line, text };
          break;
        }
        case 'generated': {
          if (wrote === null) {
            throw new Error(`${page.name}:${block.line}: a generated file before any mnemic-codegen command on the page`);
          }
          const written = await readFile(join(project, wrote), 'utf8');
          expect(written.split('\n').slice(1).join('\n'), `${page.name}:${block.line}: the generated file`).toBe(
            block.code.split('\n').slice(1).join('\n'),
          );
          expect(written.split('\n')[0]).toMatch(
            /^\/\/ Generated by @mnemic\/codegen from Mnemic \S+: database '\w+', schema level \d+\.$/u,
          );
          printed = null;
          ran++;
          break;
        }
        case 'worker':
          await this.#worker(block.code, project);
          printed = null;
          ran++;
          break;
        case 'program': {
          if (block.code.includes('client.pem')) {
            await clientCertificate(project);
          }
          const file = `${base}-${index}.ts`;
          await writeFile(join(project, file), block.code, 'utf8');
          const text = await this.#execute(page.name, block.line, process.execPath, [file], project);
          if (block.code.includes('console.log')) {
            expect(text.trim(), `${page.name}:${block.line}: the example printed nothing`).not.toBe('');
          }
          printed = { line: block.line, text };
          ran++;
          await this.#checkRestored(page.name, block.line, block.code);
          break;
        }
        case 'shown':
          break;
      }
    }
    expect(ran, `${page.name} has examples`).toBeGreaterThan(0);
  }
}

/** Runs every page of a fixture guide in a folder of its own, on the fixtures' sample database; the pages it ran. */
async function runGuide(folder: string, directory: string, name: string): Promise<string[]> {
  const guideRun = new GuideRun(folder, directory, name, fixtures);
  const pages = pagesOf(folder);
  for (const page of pages) {
    await guideRun.page(page);
  }
  return pages;
}

/** The pages to run, read when the tests are collected: a guide whose list fails runs its README alone, which fails the same way in the test of the list. */
function collectedPages(): string[] {
  try {
    return pagesOf(guide);
  } catch {
    return ['README.md'];
  }
}

/**
 * The problems of the quickstart's MNEMIC_URL, which every program of the guide reads: a bash or PowerShell block must set it, and
 * every value it sets must be a `tcps://` URL of the database `shop` with the server's `?fingerprint=`. A value reads the variables
 * its block set before it, as the shell expands them. One the check does not evaluate stands as `<name>`: a command's output, a
 * parameter expansion with an operator such as `${line#prefix}`, an expression on a PowerShell variable such as `$line.Replace(…)`,
 * and a variable never set.
 */
function quickstartProblems(markdown: string): string[] {
  const problems: string[] = [];
  let found = 0;
  for (const match of markdown.matchAll(/^```(\w*)[^\n]*\n([\s\S]*?)^```$/gmu)) {
    const language = match[1] ?? '';
    const powershell = ['powershell', 'pwsh'].includes(language);
    if (!powershell && !['bash', 'sh', 'shell'].includes(language)) {
      continue;
    }
    const start = 1 + (markdown.slice(0, match.index).match(/\n/gu)?.length ?? 0);
    const variables = new Map<string, string>();
    const expand = (text: string): string =>
      text.replace(/\$\{(\w+)\}|\$(\w+)/gu, (_, braced: string | undefined, bare: string | undefined) => {
        const name = (braced ?? bare ?? '').toLowerCase();
        return variables.get(name) ?? `<${name}>`;
      });
    for (const [index, line] of (match[2] ?? '').split('\n').entries()) {
      const set = powershell ? /^\s*\$(env:)?(\w+)\s*=\s*(.*)$/iu.exec(line) : /^\s*(export\s+)?(\w+)=(.*)$/u.exec(line);
      if (set === null) {
        continue;
      }
      const name = (set[2] ?? '').toLowerCase();
      const raw = (set[3] ?? '').trim();
      const literal = /^'(.*)'$/u.exec(raw)?.[1];
      const computed = raw.startsWith('$(') || raw.startsWith('(') || /\$\{\w*[^\w}]/u.test(raw) || (powershell && /^\$\w+[.[]/u.test(raw));
      const value = literal ?? (computed ? `<${name}>` : expand(raw.replace(/^"(.*)"$/u, '$1')));
      variables.set(name, value);
      if (name !== 'mnemic_url' || (powershell && set[1] === undefined)) {
        continue;
      }
      found++;
      if (!/^tcps:\/\/[^/\s]+\/shop\?fingerprint=\S+$/u.test(value)) {
        problems.push(
          `quickstart.md:${start + 1 + index}: MNEMIC_URL is set to ${value}, not a tcps:// URL of the database shop with its ?fingerprint=`,
        );
      }
    }
  }
  if (found === 0) {
    problems.push('quickstart.md: no bash or PowerShell block sets MNEMIC_URL, which every program of the guide reads');
  }
  return problems;
}

/** Git Bash beside git on Windows, as the walkthrough finds it, never the WSL launcher; bash on the PATH elsewhere; MNEMIC_WALKTHROUGH_BASH first. */
function bash(): string {
  const named = process.env['MNEMIC_WALKTHROUGH_BASH'];
  if (named !== undefined && named !== '') {
    return named;
  }
  if (process.platform !== 'win32') {
    return 'bash';
  }
  for (const folder of (process.env['PATH'] ?? process.env['Path'] ?? '').split(delimiter)) {
    if (!existsSync(join(folder, 'git.exe'))) {
      continue;
    }
    let directory = folder;
    for (let depth = 0; depth < 4; depth++) {
      const candidate = join(directory, 'bin', 'bash.exe');
      if (existsSync(candidate)) {
        return candidate;
      }
      directory = dirname(directory);
    }
  }
  throw new Error('No Git Bash found beside git on the PATH; set MNEMIC_WALKTHROUGH_BASH to its bash.exe.');
}

/** What a bash block prints on standard output, run from a script file so its bytes reach bash as written. */
async function bashPrints(code: string, directory: string): Promise<string> {
  const script = join(directory, `block-${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}.sh`);
  await writeFile(script, code, 'utf8');
  const { stdout } = await run(bash(), [script], { cwd: directory, timeout: 60_000 });
  return stdout;
}

/** The sections of a page of the output grammar: each `##` heading's bash block and the output block after it. */
function grammarCases(page: Page): { readonly section: string; readonly code: string; readonly shown: string }[] {
  return sections(page.markdown).map(({ heading }) => {
    const under = blocksUnder(page, heading)?.blocks ?? [];
    const program = under.find((block) => block.language === 'bash');
    const shown = under.find((block) => block.output);
    if (program === undefined || shown === undefined) {
      throw new Error(`${page.name}: the section "${heading}" has no bash block and output block`);
    }
    return { section: heading, code: program.code, shown: shown.code };
  });
}

let scratch: string | null = null;

/** The test's temporary directory, outside the workspace, so no project the guide makes finds the workspace's packages. */
async function scratchDirectory(): Promise<string> {
  scratch ??= await mkdtemp(join(tmpdir(), 'mnemic-ts-guide-'));
  return scratch;
}

afterAll(async () => {
  for (const target of [url(plain, ''), mnemicUrl('')]) {
    const server = await connect(target);
    try {
      for (const database of databases) {
        await server.execute(`DROP DATABASE [${database}]`).catch(() => undefined);
      }
    } finally {
      await server.close();
    }
  }
  if (scratch !== null) {
    await rm(scratch, { recursive: true, force: true });
  }
});

describe("the TypeScript guide's examples", () => {
  let guideRun: GuideRun | null = null;

  it("links every page from the README's page list and holds each page to the guide's rules", () => {
    expect(readGuide(guide)[0]?.name).toBe('README.md');
  });

  it('runs on the MNEMIC_URL the quickstart sets', () => {
    expect(quickstartProblems(readPage(join(manual, 'quickstart.md')))).toEqual([]);
  });

  it.each(collectedPages())(
    '%s runs as written',
    async (page) => {
      guideRun ??= new GuideRun(guide, join(await scratchDirectory(), 'guide'), 'guide', manual);
      await guideRun.page(page);
    },
    600_000,
  );
});

describe("the guide test's own checks", () => {
  it('runs a guide that uses every mechanism', async () => {
    // A reader's own settings, which neither a program nor the generator gets: the URL names no server.
    vi.stubEnv('MNEMIC_URL', 'tcp://reader:reader-password@reader.invalid:5150/theirs');
    vi.stubEnv('MNEMIC_TLS_FINGERPRINT', fingerprint);
    try {
      const directory = join(await scratchDirectory(), 'fixtures', 'passes');
      expect(await runGuide(join(fixtures, 'passes'), directory, 'passes')).toEqual(['README.md', 'listed.md']);
    } finally {
      vi.unstubAllEnvs();
    }
  }, 600_000);

  it.each([
    ['unknown-fence', "README.md:11: the fence's first word, 'golang', names no language the guide test reads"],
    ['output-mismatch', 'README.md:26: the output block is not what the example on line 19 printed'],
    ['unlisted-page', 'stray.md:1: README.md\'s "## Pages" list does not link this page'],
    ['missing-page', 'README.md:7: the "## Pages" list links absent.md, which is missing from'],
    ['literal-url', 'README.md:23: the program connects with a URL written in it; read MNEMIC_URL instead'],
    ['missing-output', 'README.md:24: the program has no "It prints:" block after it, as every program of the README has'],
    ['no-project', 'README.md:3: "## Install" has no block that makes a project in an empty folder'],
    ['catalog-lacks', "README.md: the README's database lacks [Fixture].[Items], which the sample database's script makes"],
    [
      'catalog-describes-otherwise',
      "README.md: the README's database describes [Fixture].[Items] otherwise than the sample database's script does",
    ],
    ['catalog-differs', "README.md: the README's database holds [Fixture].[Extra], which the sample database's script does not make"],
    [
      'catalog-enum-otherwise',
      "README.md: the README's database describes the enum [Fixture].[Size] otherwise than the sample database's script does",
    ],
    [
      'catalog-index-lacks',
      "README.md: the README's database lacks the index secondary_Name of [Fixture].[Items], which the sample database's script makes",
    ],
    [
      'unread-output',
      'listed.md:23: the text block after the program on line 17 does not follow "It prints:", so the guide test would not compare it',
    ],
    ['leaves-change', 'changes.md:5: the program leaves the sample database other than the README made it'],
    ['migration-elsewhere', "migrates.md:7: the program runs a migration outside the page's closing section"],
    ['cuts-validity', 'cuts.md:5: the program leaves the sample database other than the README made it'],
  ])(
    'fails %s at its fault',
    async (fixture, failure) => {
      const directory = join(await scratchDirectory(), 'fixtures', fixture);
      const error = await runGuide(join(fixtures, fixture), directory, fixture).then(
        () => undefined,
        (caught: unknown) => caught,
      );
      expect(error).toBeInstanceOf(Error);
      const message = error instanceof Error ? error.message : '';
      expect(message).toContain(failure);
      process.stdout.write(`${fixture} fails as it should: ${message.split('\n')[0] ?? ''}\n`);
    },
    600_000,
  );

  it.each([
    ['a URL in a string', "await using db = await connect('tcps://app:pw@db.example.com/shop');", 1],
    ['a URL in a sum', "const shop = createClient(\n  'tcps://app:pw@db.example.com/shop' +\n    '?fingerprint=00');", 1],
    ['a URL in a constant', "const address = `tcps://${'app'}:pw@db.example.com/shop`;\nawait connect(new URL(address));", 2],
    ['MNEMIC_URL', "await using shop = createClient(process.env['MNEMIC_URL'] ?? '');", null],
    [
      'a URL made from MNEMIC_URL',
      "const target = new URL(process.env['MNEMIC_URL'] ?? '');\ntarget.pathname = '/';\nawait connect(target);",
      null,
    ],
    ['a URL only parsed', "parseConnectionUrl('tcps://app:pw@[::1]/shop');", null],
    ['a binding of a Worker', 'await using db = await connect(env.MNEMIC_URL);', null],
  ])('finds the connection with a written URL in %s', (_case, code, line) => {
    expect(literalConnection(code)).toBe(line);
  });

  it.each([
    [
      'bash and PowerShell',
      "```bash\nexport MNEMIC_URL='tcps://sa:pw@localhost:5150/shop?fingerprint=<fingerprint>'\n```\n\n```powershell\n$env:MNEMIC_URL = 'tcps://sa:pw@localhost:5150/shop?fingerprint=<fingerprint>'\n```\n",
      [],
    ],
    [
      'the variables of its block',
      '```bash\nfingerprint=$(docker logs mnemic 2>&1 | tail -n 1)\nurl="tcps://sa:pw@localhost:5150/shop"\nexport MNEMIC_URL="$url?fingerprint=$fingerprint"\n```\n\n```powershell\n$fingerprint = (docker logs mnemic 2>&1).Matches[-1].Value\n$url = "tcps://sa:pw@localhost:5150/shop"\n$env:MNEMIC_URL = "${url}?fingerprint=$fingerprint"\n```\n',
      [],
    ],
    [
      'a variable a parameter expansion or a method makes of another',
      '```bash\nline=$(docker logs mnemic 2>&1 | grep -o "certificate fingerprint [0-9A-F]\\{64\\}" | tail -n 1)\nfingerprint=${line#certificate fingerprint }\nurl="tcps://sa:pw@localhost:5150/shop"\nexport MNEMIC_URL="$url?fingerprint=$fingerprint"\n```\n\n```powershell\n$line = (docker logs mnemic 2>&1 |\n  Select-String -CaseSensitive "certificate fingerprint [0-9A-F]{64}").Matches[-1].Value\n$fingerprint = $line.Replace("certificate fingerprint ", "")\n$url = "tcps://sa:pw@localhost:5150/shop"\n$env:MNEMIC_URL = "${url}?fingerprint=$fingerprint"\n```\n',
      [],
    ],
    [
      'a variable of its block naming another database',
      '```bash\nurl="tcps://sa:pw@localhost:5150/quickstart"\nexport MNEMIC_URL="$url?fingerprint=$fingerprint"\n```\n',
      [
        'quickstart.md:3: MNEMIC_URL is set to tcps://sa:pw@localhost:5150/quickstart?fingerprint=<fingerprint>, not a tcps:// URL of the database shop with its ?fingerprint=',
      ],
    ],
    [
      'no MNEMIC_URL',
      '```bash\ndocker logs mnemic\n```\n',
      ['quickstart.md: no bash or PowerShell block sets MNEMIC_URL, which every program of the guide reads'],
    ],
    [
      'another database',
      "```bash\nexport MNEMIC_URL='tcps://sa:pw@localhost:5150/quickstart?fingerprint=<fingerprint>'\n```\n",
      [
        'quickstart.md:2: MNEMIC_URL is set to tcps://sa:pw@localhost:5150/quickstart?fingerprint=<fingerprint>, not a tcps:// URL of the database shop with its ?fingerprint=',
      ],
    ],
  ])('reads the quickstart that sets MNEMIC_URL in %s', (_case, markdown, problems) => {
    expect(quickstartProblems(markdown)).toEqual(problems);
  });
});

describe('the output grammar every harness shares (.tooling/STYLE.md#what-an-output-matches)', () => {
  // The walkthrough's fixture page of the grammar: its first section matches by every form the grammar names, and each later
  // section holds one line the grammar refuses.
  const name = 'placeholders.md';
  const markdown = readPage(join(manual, '.tooling', 'walkthrough', 'fixtures', 'pages', name));
  const cases = grammarCases({ name, markdown, blocks: blocks(name, markdown) });

  it.each(cases.map((grammar, index) => ({ ...grammar, matches: index === 0 })))(
    'placeholders.md, "$section": matches $matches',
    async ({ code, shown, matches }) => {
      const directory = join(await scratchDirectory(), 'grammar');
      await mkdir(directory, { recursive: true });
      expect(printedAs(shown, await bashPrints(code, directory))).toBe(matches);
    },
  );

  // A carriage return inside a line of the page stays part of the line, as it does in what a program prints. The test writes this
  // page itself, where an editor or git could turn the carriage return into a line break.
  it.each([
    {
      section: 'the same carriage return',
      code: "printf 'carriage before\\rcarriage after\\n'",
      line: 'carriage before\rcarriage after',
      matches: true,
    },
    {
      section: 'a line feed in its place',
      code: "printf 'line before\\nline after\\n'",
      line: 'line before\rline after',
      matches: false,
    },
  ])('a carriage return inside a line of the page, $section: matches $matches', async ({ section, code, line, matches }) => {
    const directory = join(await scratchDirectory(), 'grammar');
    await mkdir(directory, { recursive: true });
    const path = join(directory, 'carriage-return.md');
    await writeFile(
      path,
      `# A carriage return inside a line\n\n## ${section}\n\n\`\`\`bash\n${code}\n\`\`\`\n\nIt prints:\n\n\`\`\`text\n${line}\n\`\`\`\n`,
      'utf8',
    );
    const page = readPage(path);
    const [grammar] = grammarCases({ name: 'carriage-return.md', markdown: page, blocks: blocks('carriage-return.md', page) });
    expect(grammar?.shown).toBe(`${line}\n`);
    expect(printedAs(grammar?.shown ?? '', await bashPrints(grammar?.code ?? '', directory))).toBe(matches);
  });
});
