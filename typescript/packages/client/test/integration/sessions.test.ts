// SPDX-License-Identifier: Apache-2.0
// The server scenarios of sessions.json without a gate, against the live plaintext server (conformance.md#how-a-client-passes):
// each send step's bytes written as they are, each frame the server sends compared with the next receive step of its connection,
// the values the server chooses bound where `varies` lists them, and the end of the stream expected where a close names the
// server. The setup's users and a fresh database come first, named for this run in place of the kit's `shop`
// (conformance.md#the-databases-name). A send step that names the database, and a Connect with the kit's administrator password,
// which is the server's own here, is built from its fields; every other byte goes out as the kit writes it.
import net from 'node:net';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { connect } from '../../src/index.ts';
import { buildConnect, buildExecuteMql } from '../../src/protocol/client-frames.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { FrameDecoder, type Frame } from '../../src/protocol/framer.ts';
import { serverFrameFields } from '../support/frames.ts';
import { parameterFromCanonical, toHex } from '../support/kit.ts';
import { connectFieldsOf, type Scenario, sessions, sortedJson, type Step, stepBytes } from '../support/sessions.ts';
import { onServer, required, uniqueName, withDatabase } from './support.ts';

const plain = new URL(required('MNEMIC_TEST_URL'));
const livePassword = decodeURIComponent(plain.password);
const { setup } = sessions;
const scenarios = sessions.scenarios.filter((scenario) => scenario.kind === 'server' && scenario.gate === undefined);
const RECEIVE_TIMEOUT_MS = 15_000;
/** The run's database in place of the kit's: letters, digits and `_`, which need no escaping in brackets. */
const database = uniqueName('sessions');

/** A raw socket that cuts the server's frames from its stream and hands them out in order. */
class RawConnection {
  readonly #socket: net.Socket;
  readonly #decoder = new FrameDecoder();
  readonly #frames: Frame[] = [];
  #ended = false;
  #failure: Error | null = null;
  #wake: (() => void) | null = null;

  private constructor(socket: net.Socket) {
    this.#socket = socket;
    socket.on('data', (chunk: Buffer) => {
      try {
        this.#frames.push(...this.#decoder.push(new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength)));
      } catch (error) {
        this.#failure = error instanceof Error ? error : new Error(String(error));
      }
      this.#notify();
    });
    socket.on('end', () => {
      this.#ended = true;
      this.#notify();
    });
    socket.on('close', () => {
      this.#ended = true;
      this.#notify();
    });
    socket.on('error', () => {
      this.#ended = true;
      this.#notify();
    });
  }

  static open(): Promise<RawConnection> {
    return new Promise((resolve, reject) => {
      const socket = net.connect({ host: plain.hostname, port: Number(plain.port), noDelay: true });
      socket.once('connect', () => {
        resolve(new RawConnection(socket));
      });
      socket.once('error', reject);
    });
  }

  #notify(): void {
    const wake = this.#wake;
    this.#wake = null;
    wake?.();
  }

  write(bytes: Uint8Array): void {
    this.#socket.write(bytes);
  }

  /** The next frame the server sent, or `'end'` once its stream ended with no frame left. */
  async next(what: string): Promise<Frame | 'end'> {
    const deadline = Date.now() + RECEIVE_TIMEOUT_MS;
    for (;;) {
      if (this.#failure !== null) {
        throw this.#failure;
      }
      const frame = this.#frames.shift();
      if (frame !== undefined) {
        return frame;
      }
      if (this.#ended) {
        return 'end';
      }
      const left = deadline - Date.now();
      if (left <= 0) {
        throw new Error(`Nothing arrived for ${what} within ${RECEIVE_TIMEOUT_MS} ms.`);
      }
      await new Promise<void>((resolve) => {
        const timer = setTimeout(resolve, left);
        this.#wake = () => {
          clearTimeout(timer);
          resolve();
        };
      });
    }
  }

  endClientSide(): void {
    this.#socket.end();
  }

  destroy(): void {
    this.#socket.destroy();
  }
}

const administrator = setup.users.find((user) => user.administrator)!;

/**
 * The bytes a send step writes: as the kit wrote them, but a step that names the kit's database is built with the run's, and a
 * Connect with the kit's administrator password with the server's own.
 */
function sendBytes(step: Step): Uint8Array {
  const send = step.send!;
  const fields = send.fields;
  if (step.raw === true || fields === undefined) {
    return stepBytes(send);
  }
  if (send.opcode === Opcode.Connect || send.opcode === Opcode.ConnectWithSessionParameters) {
    const dbName = fields['dbName'] === setup.database ? database : (fields['dbName'] as string);
    const asAdministrator = fields['user'] === administrator.user && fields['password'] === administrator.password;
    if (dbName === fields['dbName'] && !asAdministrator) {
      return stepBytes(send);
    }
    const connect = connectFieldsOf(fields);
    const password = asAdministrator ? livePassword : connect.password;
    return buildConnect({ ...connect, requestId: fields['requestId'] as number, dbName, password }).bytes;
  }
  const named = `[${setup.database}]`;
  if (send.opcode === Opcode.ExecuteMql && (fields['mql'] as string).includes(named)) {
    const parameters = (fields['parameters'] as { name: string; type: string; value: unknown }[]).map(
      (p) => [p.name, parameterFromCanonical(p.type, p.value)] as const,
    );
    return buildExecuteMql({
      requestId: fields['requestId'] as number,
      mql: (fields['mql'] as string).replaceAll(named, `[${database}]`),
      parameters,
      includeTotalCount: fields['includeTotalCount'] as boolean,
      readSources: fields['readSources'] as boolean,
    }).bytes;
  }
  return stepBytes(send);
}

/** Compares a frame the server sent with a receive step, binding the values a server chooses where `varies` lists them. */
function compareFrame(scenario: Scenario, index: number, frame: Frame, bindings: Map<string, unknown>): void {
  const kit = scenario.steps[index]!.receive!;
  const where = `${scenario.name}, step ${index}`;
  expect(frame.opcode, `${where}: the opcode`).toBe(kit.opcode);
  if (kit.fields === undefined) {
    expect(toHex(frame.payload), `${where}: the body`).toBe(kit.payload);
    return;
  }
  const live = serverFrameFields(frame.opcode, frame.payload);
  expect(Object.keys(live).sort(), `${where}: the fields`).toEqual(Object.keys(kit.fields).sort());
  for (const [name, expected] of Object.entries(kit.fields)) {
    const actual = live[name];
    if (!(scenario.varies ?? []).includes(`/steps/${index}/receive/fields/${name}`)) {
      expect(actual, `${where}: ${name}`).toEqual(expected);
      continue;
    }
    const key = sortedJson(expected);
    if (bindings.has(key)) {
      expect(actual, `${where}: ${name}, bound before`).toEqual(bindings.get(key));
    } else {
      bindings.set(key, actual);
    }
  }
}

async function freshDatabase(): Promise<void> {
  await onServer(async (server) => {
    await server.execute(`DROP DATABASE [${database}]`).catch(() => undefined);
  });
  const db = await connect(withDatabase(plain.toString(), database));
  try {
    for (const statement of setup.statements) {
      await db.execute(statement);
    }
  } finally {
    await db.close();
  }
}

async function run(scenario: Scenario): Promise<void> {
  const connections = new Map<number, RawConnection>();
  const bindings = new Map<string, unknown>();
  try {
    for (const [index, step] of scenario.steps.entries()) {
      const number = step.connection ?? 1;
      if (step.expect !== undefined) {
        continue;
      }
      let connection = connections.get(number);
      if (connection === undefined) {
        connection = await RawConnection.open();
        connections.set(number, connection);
      }
      if (step.send !== undefined) {
        connection.write(sendBytes(step));
      } else if (step.receive !== undefined) {
        const frame = await connection.next(`${scenario.name}, step ${index}`);
        expect(frame, `${scenario.name}, step ${index}: a frame, not the end of the stream`).not.toBe('end');
        compareFrame(scenario, index, frame as Frame, bindings);
      } else if (step.close === 'server') {
        expect(await connection.next(`${scenario.name}, step ${index}`), `${scenario.name}, step ${index}`).toBe('end');
      } else if (step.close === 'client') {
        connection.endClientSide();
      }
    }
  } finally {
    for (const connection of connections.values()) {
      connection.destroy();
    }
  }
}

describe('sessions.json against a live server', () => {
  beforeAll(async () => {
    await onServer(async (server) => {
      for (const user of setup.users.filter((u) => !u.administrator)) {
        await server.execute(`DROP USER [${user.user}]`).catch(() => undefined);
      }
      for (const statement of setup.server) {
        await server.execute(statement);
      }
    });
  });

  afterAll(async () => {
    await onServer(async (server) => {
      await server.execute(`DROP DATABASE [${database}]`).catch(() => undefined);
      for (const user of setup.users.filter((u) => !u.administrator)) {
        await server.execute(`DROP USER [${user.user}]`).catch(() => undefined);
      }
    });
  });

  it('holds server scenarios without a gate', () => {
    expect(scenarios.length).toBeGreaterThan(0);
  });

  it.each(scenarios.map((scenario) => [scenario.name, scenario] as const))('%s', async (_, scenario) => {
    await freshDatabase();
    await run(scenario);
  });
});
