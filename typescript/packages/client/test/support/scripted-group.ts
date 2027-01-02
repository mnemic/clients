// SPDX-License-Identifier: Apache-2.0
// The scripted servers of the kit's groups.json, on loopback (conformance.md#groupsjson): each tells what the scenario says of its
// group, answers a statement by its first word, and notes every statement it received.
import net from 'node:net';
import { ByteReader } from '../../src/protocol/bytes.ts';
import type { DeclaredRead } from '../../src/protocol/client-frames.ts';
import { Feature } from '../../src/protocol/connect.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { FrameDecoder, type Frame } from '../../src/protocol/framer.ts';
import { flagsOf, mqlOf } from './fake-engine.ts';
import { requestIdOf } from './fake-server.ts';
import { groupId } from './group-traces.ts';
import { fromHex } from './kit.ts';
import { connectOk, frame, reportBody, type ReportFlagName } from './server-frames.ts';

/** What a server tells of its group, in the members of group-rules.json. */
export interface Tells {
  readonly epoch: number;
  readonly flags: readonly ReportFlagName[];
  readonly writable?: string;
  readonly revision?: number;
  readonly stalenessMs?: number;
  readonly reason?: string;
  readonly group?: number;
  readonly servers?: readonly string[];
}

type Entry =
  | string
  | { readonly push: Tells }
  | { readonly change: Readonly<Record<string, Tells>> }
  | { readonly waitMs: number }
  | { readonly frame: string; readonly times: number };
type Answers = Readonly<Record<string, readonly Entry[] | readonly (readonly Entry[])[]>>;

interface Script {
  readonly tells?: Tells;
  readonly answers?: Answers;
  readonly dead?: boolean;
  readonly silent?: boolean;
  /** What answers a Connect without a database and one with, a list for one after another, `null` for a Connect-Ok. */
  readonly refuses?: { readonly watch?: string; readonly session?: string | readonly (string | null)[] };
  readonly leastAgeMs?: number;
  /** Whether a question about a transaction may leave out its `WAIT`, as an application's may. */
  readonly needsNoWait?: boolean;
  /** The most it reads from each connection in a second. */
  readonly readsBytesPerSecond?: number;
}

/** An address that is no server: a new connection there reaches the server it names, and stays with it. */
interface Leading {
  readonly leadsTo: string;
}

export interface Scenario {
  readonly name: string;
  readonly url: string;
  readonly ownWrites?: boolean;
  readonly countsAnswersAcross?: readonly string[];
  /** Its own times, in place of the file's. */
  readonly times?: Readonly<Record<string, number>>;
  readonly servers: Readonly<Record<string, Script | Leading>>;
}

export interface GroupKit {
  readonly times: Readonly<Record<string, number>>;
  readonly answers: Answers;
  readonly frames: Readonly<Record<string, string>>;
}

export interface ReceivedStatement {
  readonly word: string;
  readonly mql: string;
  readonly flags: number;
  readonly read: DeclaredRead | null;
}

const QUESTION = /^SHOW TRANSACTION OUTCOME '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13' OPTION\(AGE '(\d+)(ms|s)'(?:, WAIT '(\d+)(ms|s)')?\)$/u;

class Session {
  readonly socket: net.Socket;
  readonly frames = new FrameDecoder();
  follows = false;
  /** Whether it asked to be told of statements that a server ends as it stops. */
  drains = false;
  deaf = false;
  /** Whether its server fell silent and sends nothing any more. */
  mute = false;
  inTransaction = false;
  /** Whether the script closed it. */
  ended = false;
  /** The frames read and not yet answered, one after another. */
  work: Promise<void> = Promise.resolve();

  constructor(socket: net.Socket) {
    this.socket = socket;
  }

  end(): void {
    this.ended = true;
    this.socket.destroySoon();
  }

  write(opcode: number, payload: Uint8Array): void {
    this.writeBytes(frame(opcode, payload));
  }

  writeBytes(bytes: Uint8Array): void {
    if (!this.socket.destroyed && !this.mute) {
      this.socket.write(bytes);
    }
  }
}

export class ScriptedServer {
  readonly name: string;
  readonly received: ReceivedStatement[] = [];
  /** What each Connect asked for, and for which database. */
  readonly connects: { readonly features: number; readonly database: string }[] = [];
  readonly sessions = new Set<Session>();
  port = 0;
  readonly #script: Script;
  readonly #kit: GroupKit;
  readonly #group: ScriptedGroup;
  readonly #listener: net.Server;
  #tells: Tells | null;
  #number = 1n;
  #sessionConnects = 0;
  /** Whether it answers nothing any more, on any connection, though it still accepts them. */
  #silent = false;

  constructor(name: string, script: Script, kit: GroupKit, group: ScriptedGroup) {
    this.name = name;
    this.#script = script;
    this.#kit = kit;
    this.#group = group;
    this.#tells = script.tells ?? null;
    this.#listener = net.createServer({ noDelay: true }, (socket) => {
      this.accept(socket);
    });
  }

  async listen(): Promise<void> {
    await new Promise<void>((resolve) => {
      this.#listener.listen(0, '127.0.0.1', resolve);
    });
    this.port = (this.#listener.address() as net.AddressInfo).port;
    if (this.#script.dead === true) {
      await this.#stopListening();
    }
  }

  #stopListening(): Promise<void> {
    return new Promise((resolve) => {
      this.#listener.close(() => {
        resolve();
      });
    });
  }

  async close(): Promise<void> {
    for (const { socket } of this.sessions) {
      socket.destroy();
    }
    if (this.#script.dead !== true) {
      await this.#stopListening();
    }
  }

  /** Takes a report as its own, and pushes it on every connection that asked. */
  change(tells: Tells): void {
    this.#tells = tells;
    this.#number++;
    const body = this.#body(tells);
    for (const session of this.sessions) {
      if (session.follows) {
        session.write(Opcode.ServerGroup, body);
      }
    }
  }

  /** Knows from now on that another server takes the writes since `epoch`, which it tells whoever asks. */
  learn(writable: string, epoch: number): void {
    if (this.#tells !== null && this.#tells.epoch < epoch) {
      this.#tells = { ...this.#tells, epoch, writable, flags: this.#tells.flags.filter((flag) => flag !== 'writes') };
      this.#number++;
    }
  }

  #body(tells: Tells): Uint8Array {
    return reportBody({
      ...tells,
      group: groupId(tells.group ?? 1),
      instance: this.name,
      number: this.#number,
      self: this.name,
      writable: tells.writable ?? (tells.flags.includes('writes') ? this.name : null),
      servers: (tells.servers ?? [...this.#group.servers.keys()]).map((id) => ({
        id,
        host: '127.0.0.1',
        port: this.#group.server(id).port,
      })),
    });
  }

  /** Serves a connection, which may have come by an address that leads here. */
  accept(socket: net.Socket): void {
    const session = new Session(socket);
    session.mute = this.#silent;
    this.sessions.add(session);
    socket.on('error', () => undefined);
    socket.on('close', () => {
      this.sessions.delete(session);
    });
    const perSecond = this.#script.readsBytesPerSecond;
    socket.on('data', (chunk: Buffer) => {
      if (perSecond !== undefined) {
        // Node.js cannot give its socket the small receive buffer the kit counts on, so the system holds megabytes of the client's bytes.
        socket.pause();
        setTimeout(
          () => {
            socket.resume();
          },
          (chunk.length / perSecond) * 1_000,
        );
      }
      for (const received of session.frames.push(new Uint8Array(chunk))) {
        if (received.opcode === Opcode.Ping) {
          if (!session.deaf && this.#script.silent !== true) {
            session.write(Opcode.Pong, received.payload);
          }
        } else if (this.#script.silent !== true) {
          session.work = session.work.then(() => this.#answer(session, received));
        }
      }
    });
  }

  async #answer(session: Session, { opcode, payload }: Frame): Promise<void> {
    if (session.ended) {
      // What the client sent behind the statement it was closed at is neither answered nor counted.
      return;
    }
    switch (opcode) {
      case Opcode.Connect:
      case Opcode.ConnectWithSessionParameters:
        this.#connect(session, payload);
        return;
      case Opcode.ResetSession:
        this.#send(session, 'reset', requestIdOf(payload));
        return;
      case Opcode.CancelRequest:
        return;
      case Opcode.ExecuteMql:
        break;
      default:
        throw new Error(`The scripted server knows no opcode 0x${opcode.toString(16)}.`);
    }
    const mql = mqlOf(payload);
    const { flags, read } = flagsOf(payload);
    const word = mql.split(' ', 1)[0] ?? '';
    const requestId = requestIdOf(payload);
    if (word === 'ROLLBACK') {
      session.inTransaction = false;
      // It is no statement of the script's, unless that says how it is answered.
      const [entry = 'done, no transaction'] = this.#answerTo(word);
      if (entry === '(close)') {
        session.end();
      } else if (typeof entry === 'string') {
        this.#send(session, entry, requestId);
      } else {
        throw new Error('The scripted server answers a ROLLBACK with one frame or none.');
      }
      return;
    }
    this.received.push({ word, mql, flags, read });
    const answer = word !== 'SHOW' || this.#asksAsItShould(mql) ? this.#answerTo(word) : ['User/INVALID_STATEMENT, nothing in doubt'];
    session.inTransaction = word === 'BEGIN' || (word !== 'COMMIT' && session.inTransaction);
    for (const entry of answer) {
      if (typeof entry !== 'string') {
        if ('push' in entry) {
          this.change(entry.push);
        } else if ('change' in entry) {
          this.#group.change(entry.change);
        } else if ('frame' in entry) {
          this.#send(session, entry.frame, requestId, entry.times);
        } else {
          await new Promise((resolve) => setTimeout(resolve, entry.waitMs));
        }
      } else if (entry === '(close)') {
        session.end();
        return;
      } else if (entry === '(deaf)') {
        session.deaf = true;
      } else if (entry === '(silent)') {
        this.#silent = true;
        for (const one of this.sessions) {
          one.mute = true;
        }
        return;
      } else if (session.drains || !entry.includes('STATEMENT_DRAINED')) {
        this.#send(session, entry === 'done' ? `done, ${session.inTransaction ? 'in the' : 'no'} transaction` : entry, requestId);
      }
    }
  }

  /** The next answer to a statement by its first word: the kit's, unless the server has its own. */
  #answerTo(word: string): readonly Entry[] {
    const answer = this.#script.answers?.[word] ?? this.#kit.answers[word] ?? [];
    if (!Array.isArray(answer[0])) {
      return answer as readonly Entry[];
    }
    const each = answer as readonly (readonly Entry[])[];
    return each[Math.min(this.#group.arrived(this.name, word), each.length - 1)] ?? [];
  }

  /** Whether a question names the transaction `BEGIN` told, an age that is long enough and a wait within the settling time. */
  #asksAsItShould(mql: string): boolean {
    const [, age, ageUnit, wait, waitUnit] = QUESTION.exec(mql) ?? [];
    const ms = (digits: string | undefined, unit: string | undefined): number => Number(digits) * (unit === 'ms' ? 1 : 1_000);
    if (wait === undefined && this.#script.needsNoWait === true) {
      return ms(age, ageUnit) >= (this.#script.leastAgeMs ?? 1);
    }
    const waited = ms(wait, waitUnit);
    return ms(age, ageUnit) >= (this.#script.leastAgeMs ?? 1) && waited > 0 && waited <= Math.min(5_000, this.#kit.times['settleMs'] ?? 0);
  }

  #connect(session: Session, payload: Uint8Array): void {
    const reader = new ByteReader(payload, 'Connect');
    const requestId = reader.u32('requestId');
    reader.u16('version');
    const database = reader.text16('dbName');
    reader.text16('user');
    reader.text16('password');
    const features = reader.remaining > 0 ? reader.u32('features') : 0;
    this.connects.push({ features, database });
    const { watch, session: sessions } = this.#script.refuses ?? {};
    const each = Array.isArray(sessions) ? (sessions as readonly (string | null)[]) : [sessions as string | undefined];
    const refusal = database === '' ? watch : each[Math.min(this.#sessionConnects++, each.length - 1)];
    if (refusal !== undefined && refusal !== null) {
      this.#send(session, refusal, requestId);
      return;
    }
    session.drains = (features & Feature.StatementDrained) !== 0;
    session.follows = (features & Feature.ServerGroup) !== 0 && this.#tells !== null;
    const report = session.follows && this.#tells !== null ? this.#body(this.#tells) : new Uint8Array();
    session.write(Opcode.Ok, Uint8Array.of(...connectOk(requestId, 1, '1.1.0'), ...report));
  }

  #send(session: Session, name: string, requestId: number, times = 1): void {
    const bytes = fromHex(this.#kit.frames[name] ?? `the kit has no frame ${name}`);
    if ((bytes[4] ?? 0) >= 0x80) {
      new DataView(bytes.buffer, bytes.byteOffset).setUint32(5, requestId, true);
    }
    const all = new Uint8Array(bytes.length * times);
    for (let at = 0; at < all.length; at += bytes.length) {
      all.set(bytes, at);
    }
    session.writeBytes(all);
  }
}

/** The servers of one scenario. */
export class ScriptedGroup {
  readonly servers = new Map<string, ScriptedServer>();
  /** The addresses that are no server, with the one each leads to now. */
  readonly #leads = new Map<string, { readonly listener: net.Server; to: string }>();
  readonly #across: ReadonlySet<string>;
  readonly #arrivals = new Map<string, number>();
  readonly #replacedKnow: boolean;

  /**
   * With `replacedKnow`, the others know of one that takes writes in a higher epoch once they are asked again. Some scenarios tell it of
   * the new server alone, which a client without watches hears nothing of while the old one still says that it takes writes.
   */
  constructor(scenario: Scenario, kit: GroupKit, replacedKnow = false) {
    this.#replacedKnow = replacedKnow;
    this.#across = new Set(scenario.countsAnswersAcross ?? []);
    for (const [name, script] of Object.entries(scenario.servers)) {
      if ('leadsTo' in script) {
        const lead = {
          listener: net.createServer({ noDelay: true }, (socket) => {
            this.server(lead.to).accept(socket);
          }),
          to: script.leadsTo,
        };
        this.#leads.set(name, lead);
      } else {
        this.servers.set(name, new ScriptedServer(name, script, kit, this));
      }
    }
  }

  async listen(): Promise<void> {
    await Promise.all([...this.servers.values()].map((server) => server.listen()));
    for (const { listener } of this.#leads.values()) {
      await new Promise<void>((resolve) => {
        listener.listen(0, '127.0.0.1', resolve);
      });
    }
  }

  async close(): Promise<void> {
    await Promise.all([...this.servers.values()].map((server) => server.close()));
    for (const { listener } of this.#leads.values()) {
      await new Promise((resolve) => listener.close(resolve));
    }
  }

  /** Has an address lead new connections to another server from now on. */
  lead(address: string, server: string): void {
    const lead = this.#leads.get(address);
    if (lead === undefined) {
      throw new Error(`No address ${address} that leads to a server.`);
    }
    lead.to = this.server(server).name;
  }

  server(name: string): ScriptedServer {
    const server = this.servers.get(name);
    if (server === undefined) {
      throw new Error(`No server ${name}.`);
    }
    return server;
  }

  /** Text with `{a}` in place of the address `a`, a server's or one that leads to a server. */
  addressed(text: string): string {
    return text.replace(/\{(\w+)\}/gu, (_, name: string) => {
      const lead = this.#leads.get(name);
      return `127.0.0.1:${lead === undefined ? this.server(name).port : (lead.listener.address() as net.AddressInfo).port}`;
    });
  }

  change(changes: Readonly<Record<string, Tells>>): void {
    for (const [name, tells] of Object.entries(changes)) {
      this.server(name).change(tells);
      if (this.#replacedKnow && tells.flags.includes('writes')) {
        for (const other of this.servers.values()) {
          if (changes[other.name] === undefined) {
            other.learn(name, tells.epoch);
          }
        }
      }
    }
  }

  /** How often a statement had arrived before, over the servers the scenario counts together. */
  arrived(server: string, word: string): number {
    const key = this.#across.has(server) ? word : `${server} ${word}`;
    const before = this.#arrivals.get(key) ?? 0;
    this.#arrivals.set(key, before + 1);
    return before;
  }

  /** How many connections are open to them all. */
  get open(): number {
    return [...this.servers.values()].reduce((sum, { sessions }) => sum + sessions.size, 0);
  }
}
