// SPDX-License-Identifier: Apache-2.0
// Scripted servers of one group behind addresses, for a client that opens its connections through `transport`: each tells its report
// at Connect and pushes the next one, refuses a user, does not answer, or is gone.
import { MnemicConnectionError, type Transport, type TransportFactory, type TransportTarget } from '../../src/index.ts';
import { ReportFlag } from '../../src/protocol/server-group.ts';
import { ByteWriter } from '../../src/protocol/bytes.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { guidToBytes } from '../../src/protocol/guid.ts';
import { FakeEngine } from './fake-engine.ts';
import { requestIdOf } from './fake-server.ts';
import { groupId } from './group-traces.ts';
import { connectOk, errorBody } from './server-frames.ts';

const text = new TextEncoder();

function text8(writer: ByteWriter, value: string): ByteWriter {
  const bytes = text.encode(value);
  return writer.u8(bytes.length).bytes(bytes);
}

export class Machine {
  readonly id: string;
  readonly engines: FakeEngine[] = [];
  readonly #network: GroupNetwork;
  /** `gone` refuses the connection, `silent` answers nothing, `refusing` refuses the user, and `without kit` has no database `kit`. */
  mood: 'well' | 'gone' | 'silent' | 'refusing' | 'without kit' = 'well';
  group = 1;
  #number = 0n;

  constructor(network: GroupNetwork, id: string) {
    this.#network = network;
    this.id = id;
  }

  /** Its report, one number after the last. */
  report(): Uint8Array {
    const ids = [...this.#network.machines.keys()];
    const { writer, epoch } = this.#network;
    const takesWrites = writer === this.id;
    const at = (id: string | null): number => (id === null || !ids.includes(id) ? 255 : ids.indexOf(id));
    const report = new ByteWriter()
      .bytes(guidToBytes(groupId(this.group)))
      .bytes(Uint8Array.of(...text.encode(this.id.padEnd(8, '-').slice(0, 8))))
      .i64(++this.#number)
      .i64(epoch)
      .bytes(new Uint8Array(16).fill(1))
      .u8(ReportFlag.CurrentReads | ReportFlag.StaleReads | ReportFlag.Outcomes | (takesWrites ? ReportFlag.TakesWrites : 0))
      .u32(0);
    text8(report, '').u8(at(this.id)).u8(at(writer)).u8(ids.length);
    for (const id of ids) {
      text8(text8(report, id), `${id}.test`).u16(5150).u8(0);
    }
    return report.finish();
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
    this.engines.push(engine);
    const answer = engine.server.onFrame;
    engine.server.onFrame = (frame, server) => {
      if (this.mood === 'silent') {
        return;
      }
      if (frame.opcode !== Opcode.Connect && frame.opcode !== Opcode.ConnectWithSessionParameters) {
        answer(frame, server);
      } else if (this.mood === 'refusing') {
        server.send(
          Opcode.Error,
          errorBody(requestIdOf(frame.payload), 0, 'The user or the password is wrong.', 'User', 'AUTHENTICATION_FAILED'),
        );
      } else if (this.mood === 'without kit' && new TextDecoder().decode(frame.payload).includes('kit')) {
        server.send(Opcode.Error, errorBody(requestIdOf(frame.payload), 0, 'There is no database kit.', 'User', 'DATABASE_NOT_FOUND'));
      } else {
        const body = connectOk(requestIdOf(frame.payload), 1);
        server.send(Opcode.Ok, new ByteWriter().bytes(body).bytes(this.report()).finish());
      }
    };
    return engine.server;
  }
}

/** The machines of a group, each at `<id>.test:5150`. */
export class GroupNetwork {
  readonly machines = new Map<string, Machine>();
  /** Every address a connection was opened to, in order. */
  readonly opened: string[] = [];
  writer: string;
  epoch = 1n;

  constructor(...ids: readonly [string, ...string[]]) {
    for (const id of ids) {
      this.machines.set(id, new Machine(this, id));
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

  /** Every connection that is open. */
  get open(): FakeEngine[] {
    return [...this.machines.values()].flatMap((machine) => machine.open);
  }

  readonly transport: TransportFactory = async ({ host, port }: TransportTarget): Promise<Transport> => {
    this.opened.push(`${host}:${port}`);
    const machine = this.machines.get(host.replace(/\.test$/u, ''));
    await Promise.resolve();
    if (machine === undefined || machine.mood === 'gone') {
      throw new MnemicConnectionError(`Connecting to ${host}:${port} failed: refused`, 'connect-failed');
    }
    return machine.accept();
  };
}
