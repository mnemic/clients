// SPDX-License-Identifier: Apache-2.0

/** The repository's `scenarios/`, whose `server.json` says how to read them, played to a client and its pool. */

import { readdirSync, readFileSync } from 'node:fs';
import { createServer, type AddressInfo, type Server, type Socket } from 'node:net';
import { setTimeout as delay } from 'node:timers/promises';
import { expect, it } from 'vitest';
import {
  type Client,
  createClient,
  MnemicBatchError,
  MnemicConnectionError,
  MnemicError,
  MnemicProtocolError,
  MnemicRollbackFailedError,
  MnemicTransactionOutcomeUnknownError,
  type Transaction,
} from '../../src/index.ts';

type Actions = readonly string[] | readonly (readonly string[])[];

interface Step {
  readonly execute?: string;
  readonly query?: string;
  readonly call?: string;
  readonly timeout?: boolean;
  readonly leave?: boolean;
  readonly catch?: boolean;
  readonly pause?: boolean;
}

interface Scenario {
  readonly name: string;
  readonly url?: string;
  readonly options?: { readonly reportUnknownCommitOutcomes?: boolean };
  readonly connections?: readonly Readonly<Record<string, Actions>>[];
  readonly run: Step & { readonly transaction?: readonly Step[]; readonly batch?: readonly string[] };
  readonly then: {
    readonly outcome: string;
    readonly transaction?: string;
    readonly runs?: number;
    readonly received: readonly (readonly string[])[];
  };
}

const FOLDER = new URL('../../../../../scenarios/', import.meta.url);

function read(name: string): unknown {
  return JSON.parse(readFileSync(new URL(name, FOLDER), 'utf8'));
}

const SCRIPT = read('server.json') as { readonly frames: Record<string, string>; readonly server: Record<string, Actions> };
const SCENARIOS = readdirSync(FOLDER)
  .filter((name) => name !== 'server.json')
  .flatMap((name) => (read(name) as { scenarios: Scenario[] }).scenarios);
const TIMEOUT = 300;
/** How long nothing arrives before an answer that waits goes on. */
const QUIET = 100;

/** Plays one scenario's server on loopback. */
class ScriptedServer {
  readonly received: string[][] = [];
  readonly ended: Promise<void>;
  readonly #scenario: Scenario;
  readonly #server: Server;
  readonly #answered = new Map<string, number>();
  #end: () => void = () => undefined;

  constructor(scenario: Scenario) {
    this.#scenario = scenario;
    this.ended = new Promise((resolve) => {
      this.#end = resolve;
    });
    this.#server = createServer((socket) => {
      this.#serve(socket);
    });
  }

  async listen(): Promise<number> {
    await new Promise<void>((resolve) => this.#server.listen(0, '127.0.0.1', resolve));
    return (this.#server.address() as AddressInfo).port;
  }

  close(): void {
    this.#server.close();
  }

  #serve(socket: Socket): void {
    const received: string[] = [];
    const answers = { ...SCRIPT.server, ...this.#scenario.connections?.[this.received.length] };
    this.received.push(received);
    const connects = this.#scenario.then.received[0]?.[0]?.startsWith('Connect') === true;
    const unanswered = new Map<number, string>();
    // The requests read and not answered yet: more than one only while an answer waits.
    const requests: { readonly id: number; readonly key: string }[] = [];
    let buffer = Buffer.alloc(0);
    let closed = false;
    let waiting: { readonly quiet: () => void; timer: NodeJS.Timeout } | null = null;
    const send = (id: number, actions: readonly string[]): void => {
      for (const action of actions) {
        if (action === '(close)') {
          closed = true;
          socket.end();
          this.#end();
          return;
        }
        const frame = Buffer.from(SCRIPT.frames[action] ?? '', 'hex');
        if (frame.readUInt8(4) >= 0x80) {
          frame.writeUInt32LE(id, 5);
        }
        socket.write(frame);
      }
    };
    const answer = (): void => {
      while (!closed && waiting === null) {
        const request = requests.shift();
        if (request === undefined) {
          return;
        }
        const { id } = request;
        let { key } = request;
        if (key === '(cancel)') {
          key = `(cancel) ${unanswered.get(id) ?? ''}`;
          unanswered.delete(id);
        }
        const actions = this.#actions(key, answers[key] ?? []);
        if (actions.length === 0 || actions.at(-1) === 'row') {
          unanswered.set(id, key);
        }
        if (actions[0] !== '(wait)') {
          send(id, actions);
          continue;
        }
        const quiet = (): void => {
          waiting = null;
          received.push('(answer)');
          send(id, actions.slice(1));
          answer();
        };
        waiting = { quiet, timer: setTimeout(quiet, QUIET) };
      }
    };
    socket.on('error', () => undefined);
    socket.on('data', (data: Buffer) => {
      buffer = Buffer.concat([buffer, data]);
      while (!closed && buffer.length >= 4 && buffer.length >= 4 + buffer.readUInt32LE(0) && !socket.destroyed) {
        const length = buffer.readUInt32LE(0);
        const opcode = buffer.readUInt8(4);
        const body = buffer.subarray(5, 4 + length);
        buffer = buffer.subarray(4 + length);
        if (opcode === 0x70) {
          const pong = Buffer.concat([Buffer.alloc(5), body]);
          pong.writeUInt32LE(length, 0);
          pong.writeUInt8(0x71, 4);
          socket.write(pong);
          continue;
        }
        let key: string;
        if (opcode === 0x60 || opcode === 0x63) {
          key = opcode === 0x60 ? 'Connect' : 'ConnectWithSessionParameters';
          if (connects) {
            received.push(key);
          }
        } else if (opcode === 0x61) {
          key = 'ResetSession';
        } else if (opcode === 0x62) {
          key = '(cancel)';
          received.push(key);
        } else {
          const flags = body.readUInt8(4);
          const at = 5 + ((flags & 0x04) === 0 ? 0 : 8) + ((flags & 0x10) === 0 ? 0 : 16);
          const text = body.toString('utf8', at + 4, at + 4 + body.readInt32LE(at));
          key = text in answers ? text : (text.split(' ')[0] ?? text);
          received.push(key);
        }
        requests.push({ id: body.readUInt32LE(0), key });
        answer();
      }
      if (waiting !== null) {
        clearTimeout(waiting.timer);
        waiting.timer = setTimeout(waiting.quiet, QUIET);
      }
    });
  }

  #actions(key: string, actions: Actions): readonly string[] {
    if (actions.length === 0 || typeof actions[0] === 'string') {
      return actions as readonly string[];
    }
    const time = (this.#answered.get(key) ?? 0) + 1;
    this.#answered.set(key, time);
    return actions[Math.min(time, actions.length) - 1] as readonly string[];
  }
}

/** The outcome an error stands for, in the script's words. */
function outcomeOf(error: unknown): string {
  if (error === null) {
    return 'success';
  }
  if (error instanceof MnemicRollbackFailedError) {
    return outcomeOf(error.failure);
  }
  if (error instanceof MnemicTransactionOutcomeUnknownError) {
    return 'unknown';
  }
  if (error instanceof MnemicError) {
    return error.errorClass === 'Cancellation' ? 'cancellation' : `${error.errorClass}/${error.code}`;
  }
  if (error instanceof DOMException) {
    return 'cancellation';
  }
  if (error instanceof MnemicBatchError && error.cause instanceof MnemicError) {
    return outcomeOf(error.cause);
  }
  if (error instanceof MnemicConnectionError || error instanceof MnemicProtocolError) {
    const doubtful = error.message.includes('outcome of the commit is unknown') && error.message.includes('apply it twice');
    return `${error instanceof MnemicProtocolError ? 'fault' : 'connection'}${doubtful ? ', may have committed' : ''}`;
  }
  return error instanceof Error ? `${error.name}: ${error.message}` : typeof error;
}

/** The outcome a scenario wants an error held against: a batch's error is told from the failure it holds only where it asks. */
function playedOutcome(error: unknown, wanted: string): string {
  if (wanted === 'any failure' && error !== null) {
    return wanted;
  }
  return wanted.startsWith('stopped at ') && error instanceof MnemicBatchError
    ? `stopped at ${String(error.index)}, ${outcomeOf(error.cause)}`
    : outcomeOf(error);
}

/** The transaction an unknown outcome names, the one a batch's error holds included. */
function transactionOf(error: unknown): string | null {
  const failure = error instanceof MnemicBatchError ? error.cause : error;
  return failure instanceof MnemicTransactionOutcomeUnknownError ? failure.txId : null;
}

async function step(target: Transaction | Client, given: Step, server: ScriptedServer): Promise<void> {
  const options = given.timeout === true ? { signal: AbortSignal.timeout(TIMEOUT) } : {};
  if (given.pause === true) {
    await server.ended;
    await delay(100);
  } else if (given.query !== undefined) {
    for await (const row of target.query<{ Id: number }>(given.query, undefined, options)) {
      expect(row.Id).toBe(7);
      if (given.leave === true) {
        break;
      }
    }
  } else {
    const executed = target.execute(given.execute ?? '', undefined, options);
    await (given.catch === true ? executed.catch(() => undefined) : executed);
  }
}

for (const scenario of SCENARIOS) {
  // A handle of this client has no commit or rollback of its own.
  if (scenario.run.transaction?.some((given) => given.call !== undefined) === true) {
    continue;
  }
  it(
    scenario.name,
    async () => {
      const server = new ScriptedServer(scenario);
      const query = scenario.url === undefined ? '' : `?${scenario.url}`;
      const client = createClient(`tcp://app:secret@127.0.0.1:${await server.listen()}/Shop${query}`, {
        cancellationGrace: 1000,
        heartbeatInterval: 0,
        reportUnknownCommitOutcomes: scenario.options?.reportUnknownCommitOutcomes ?? false,
      });
      const { transaction, batch } = scenario.run;
      let runs = 0;
      let error: unknown = null;
      try {
        if (transaction !== undefined) {
          const work = async (handle: Transaction): Promise<void> => {
            runs++;
            for (const given of transaction) {
              await step(handle, given, server);
            }
          };
          await client.transaction(work, { retry: { maxAttempts: 3, initialDelay: 0 } });
        } else if (batch !== undefined) {
          await client.batch(batch, scenario.run.timeout === true ? { signal: AbortSignal.timeout(TIMEOUT) } : {});
        } else {
          await step(client, scenario.run, server);
        }
      } catch (thrown) {
        error = thrown;
      } finally {
        await client.close();
        server.close();
      }
      const played = {
        outcome: playedOutcome(error, scenario.then.outcome),
        received: server.received,
        ...(scenario.then.transaction === undefined ? {} : { transaction: transactionOf(error) }),
        ...(scenario.then.runs === undefined ? {} : { runs }),
      };
      expect(played, outcomeOf(error)).toEqual(scenario.then);
    },
    20_000,
  );
}
