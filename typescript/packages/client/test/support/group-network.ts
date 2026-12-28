// SPDX-License-Identifier: Apache-2.0
// Scripted servers of one group behind addresses, for a client that opens its connections through `transport`: each tells its report
// at Connect and pushes the next one, refuses a user, does not answer, or is gone.
import { MnemicConnectionError, type Transport, type TransportFactory, type TransportTarget } from '../../src/index.ts';
import { ByteReader, ByteWriter } from '../../src/protocol/bytes.ts';
import { Feature } from '../../src/protocol/connect.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { FakeEngine, type Answer } from './fake-engine.ts';
import { requestIdOf } from './fake-server.ts';
import { groupId } from './group-traces.ts';
import { connectOk, errorBody, frame as frameOf, reportBody, sessionEnded, sessionTerminated } from './server-frames.ts';

/** The features a `Connect` asks for. */
function featuresOf(payload: Uint8Array): number {
  const reader = new ByteReader(payload, 'Connect');
  reader.u32('requestId');
  reader.u16('version');
  for (const field of ['dbName', 'user', 'password']) {
    reader.text16(field);
  }
  return reader.remaining > 0 ? reader.u32('features') : 0;
}

export class Machine {
  readonly id: string;
  readonly engines: FakeEngine[] = [];
  readonly #network: GroupNetwork;
  /**
   * `gone` refuses the connection, `silent` answers nothing, `refusing` refuses the user, `without kit` has no database `kit`, `full` has
   * its places taken, `crowded` all but the one for a watch, `brief` ends each session of `kit` as it begins, and `terminating` and `ending` end the session in place of an answer.
   */
  mood: 'well' | 'gone' | 'silent' | 'refusing' | 'without kit' | 'full' | 'crowded' | 'brief' | 'terminating' | 'ending' = 'well';
  group = 1;
  /** Whether it belongs to no group, and tells of none. */
  alone = false;
  /** Whether it answers no Ping. */
  deaf = false;
  /** The features each `Connect` asked for. */
  readonly features: number[] = [];
  #number = 0n;

  constructor(network: GroupNetwork, id: string) {
    this.#network = network;
    this.id = id;
  }

  /** Its report, one number after the last. */
  report(): Uint8Array {
    const { writer, epoch } = this.#network;
    return reportBody({
      group: groupId(this.group),
      instance: this.id,
      number: ++this.#number,
      epoch: Number(epoch),
      revision: this.#network.revision,
      flags: [...(writer === this.id ? (['writes'] as const) : []), 'reads', 'staleReads', 'outcomes'],
      self: this.id,
      writable: writer,
      servers: [...this.#network.hosts].map(([id, host]) => ({ id, host, port: 5150 })),
    });
  }

  /** The connections to it that are open. */
  get open(): FakeEngine[] {
    return this.engines.filter(({ server }) => !server.closed);
  }

  /** Pushes its next report on every connection. */
  push(): void {
    const report = this.report();
    for (const { server } of this.open) {
      server.send(Opcode.ServerGroup, report);
    }
  }

  /** Ends every connection, as a server that dies, and answers no more. */
  die(): void {
    this.mood = 'gone';
    for (const { server } of this.open) {
      server.end();
    }
  }

  accept(): Transport {
    const engine = new FakeEngine();
    engine.script = (mql) => this.#network.script(mql, engine, engine.statements.at(-1)?.requestId ?? 0);
    engine.onCancel = (requestId) => {
      if (engine.held.has(requestId)) {
        engine.release(requestId, { kind: 'error', errorClass: 'Cancellation', code: 'CANCELLED', outcome: 0 });
      }
    };
    this.engines.push(engine);
    const answer = engine.server.onFrame;
    engine.server.onFrame = (frame, server) => {
      if (this.mood === 'silent' || (this.deaf && frame.opcode === Opcode.Ping)) {
        return;
      }
      if (frame.opcode !== Opcode.Connect && frame.opcode !== Opcode.ConnectWithSessionParameters) {
        answer(frame, server);
        return;
      }
      this.features.push(featuresOf(frame.payload));
      if (this.mood === 'refusing') {
        server.send(
          Opcode.Error,
          errorBody(requestIdOf(frame.payload), 0, 'The user or the password is wrong.', 'User', 'AUTHENTICATION_FAILED'),
        );
      } else if (this.mood === 'without kit' && new TextDecoder().decode(frame.payload).includes('kit')) {
        server.send(Opcode.Error, errorBody(requestIdOf(frame.payload), 0, 'There is no database kit.', 'User', 'DATABASE_NOT_FOUND'));
      } else if (this.mood === 'full' || (this.mood === 'crowded' && new TextDecoder().decode(frame.payload).includes('kit'))) {
        server.send(
          Opcode.Error,
          errorBody(requestIdOf(frame.payload), 0, `Every place of ${this.id} is taken.`, 'ResourcePressure', 'TOO_MANY_SESSIONS'),
        );
      } else if (this.mood === 'terminating' || this.mood === 'ending') {
        const terminates = this.mood === 'terminating';
        server.send(terminates ? Opcode.SessionTerminated : Opcode.SessionEnded, terminates ? sessionTerminated() : sessionEnded());
        server.end();
      } else {
        const body = connectOk(requestIdOf(frame.payload), 1);
        // A session that need not be served here is carried on to the server that takes writes, which writes the report.
        const carried = ((this.features.at(-1) ?? 0) & Feature.ServedHere) === 0;
        const report = (carried ? this.#network.machines.get(this.#network.writer) : undefined) ?? this;
        const whole = this.alone ? body : new ByteWriter().bytes(body).bytes(report.report()).finish();
        if (this.mood === 'brief' && new TextDecoder().decode(frame.payload).includes('kit')) {
          // In one piece, so the session is over before the client can send anything on it.
          server.sendBytes(new ByteWriter().bytes(frameOf(Opcode.Ok, whole)).bytes(frameOf(Opcode.SessionEnded, sessionEnded())).finish());
          server.end();
        } else {
          server.send(Opcode.Ok, whole);
        }
      }
    };
    return engine.server;
  }
}

/** The machines of a group, each at `<id>.test:5150` until two swap. */
export class GroupNetwork {
  readonly machines = new Map<string, Machine>();
  /** Where each server of the list is. */
  readonly hosts = new Map<string, string>();
  /** What every machine answers a statement; one without an answer is answered as an engine does by itself. */
  script: (mql: string, engine: FakeEngine, requestId: number) => Answer | undefined = () => undefined;
  revision = 1;
  /** The most connections that were being opened to one server at once. */
  mostOpening = 0;
  readonly #opening = new Map<string, number>();
  /** Every address a connection was opened to, in order. */
  readonly opened: string[] = [];
  writer: string;
  epoch = 1n;

  constructor(...ids: readonly [string, ...string[]]) {
    for (const id of ids) {
      this.machines.set(id, new Machine(this, id));
      this.hosts.set(id, `${id}.test`);
    }
    this.writer = ids[0];
  }

  machine(id: string): Machine {
    const machine = this.machines.get(id);
    if (machine === undefined) {
      throw new Error(`No machine ${id}.`);
    }
    return machine;
  }

  /** Another server takes the writes, and those that are well tell it. */
  takeOver(id: string): void {
    this.writer = id;
    this.epoch++;
    for (const machine of this.machines.values()) {
      if (machine.mood === 'well') {
        machine.push();
      }
    }
  }

  /** The server is in the list no more, which the others tell. */
  leave(id: string): void {
    this.hosts.delete(id);
    this.revision++;
    for (const machine of this.machines.values()) {
      if (machine.mood === 'well' && machine.id !== id) {
        machine.push();
      }
    }
  }

  /** Two servers take each other's address, which nobody tells until something else is to be told. */
  swap(one: string, other: string): void {
    const [a, b] = [this.hosts.get(one) ?? '', this.hosts.get(other) ?? ''];
    this.hosts.set(one, b).set(other, a);
    this.revision++;
  }

  /** Every connection that is open. */
  get open(): FakeEngine[] {
    return [...this.machines.values()].flatMap((machine) => machine.open);
  }

  /** Which server an address leads to where the list does not say it, as behind a balancer. */
  leads: ((host: string) => string) | null = null;

  readonly transport: TransportFactory = async ({ host, port }: TransportTarget): Promise<Transport> => {
    this.opened.push(`${host}:${port}`);
    const [id = ''] =
      this.leads === null ? ([...this.hosts].find(([, at]) => at === host) ?? [host.replace(/\.test$/u, '')]) : [this.leads(host)];
    const machine = this.machines.get(id);
    const opening = (this.#opening.get(id) ?? 0) + 1;
    this.#opening.set(id, opening);
    this.mostOpening = Math.max(this.mostOpening, opening);
    await Promise.resolve();
    this.#opening.set(id, (this.#opening.get(id) ?? 0) - 1);
    if (machine === undefined || machine.mood === 'gone') {
      throw new MnemicConnectionError(`Connecting to ${host}:${port} failed: refused`, 'connect-failed');
    }
    return machine.accept();
  };
}
