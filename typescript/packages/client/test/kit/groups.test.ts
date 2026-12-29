// SPDX-License-Identifier: Apache-2.0
// Every scenario of the kit's groups.json (conformance.md#groupsjson), played to the client's pool over scripted servers on loopback:
// what the application sees, what each server received, which shows that nothing was sent twice, and that nothing outlives the pool.
import { describe, expect, it } from 'vitest';
import {
  MnemicConnectionError,
  MnemicError,
  MnemicNoServerError,
  MnemicRollbackFailedError,
  MnemicTransactionOutcomeUnknownError,
  type Client,
  type RequestOptions,
} from '../../src/index.ts';
import { createClientWith } from '../../src/client/pool.ts';
import { GROUP_TIMERS, type GroupTimers } from '../../src/groups/timers.ts';
import { openNodeTransport } from '../../src/transport/node.ts';
import { readKit } from '../support/kit.ts';
import { ScriptedGroup, type GroupKit, type Scenario, type ScriptedServer, type Tells } from '../support/scripted-group.ts';

type Changes = Readonly<Record<string, Tells>>;

interface Step {
  readonly execute?: string;
  readonly query?: string;
  readonly transaction?: readonly string[];
  /** Statements the application gives the client as one batch. */
  readonly batch?: readonly string[];
  /** Statements on a connection the application takes and gives back. */
  readonly lease?: readonly string[];
  /** The application asks what became of the transaction the last step left unknown. */
  readonly transactionOutcome?: { readonly ageMs: number };
  readonly change?: Changes;
  /** Addresses that lead to another server from now on. */
  readonly leads?: Readonly<Record<string, string>>;
  readonly together?: readonly Step[];
  /** The size of a parameter that makes the request of an `execute` long. */
  readonly parameterBytes?: number;
  readonly read?: Pick<RequestOptions, 'reads' | 'stalenessMs' | 'after'>;
  readonly during?: { readonly afterMs: number; readonly change?: Changes; readonly standStillMs?: number };
  readonly cancelAfterMs?: number;
  /** How long the application waits after its first row before it takes another. */
  readonly pauseMs?: number;
  /** How many rows the application takes before it leaves the others. */
  readonly leaveAfterRows?: number;
  readonly atLeastMs?: number;
  readonly withinMs?: number;
  readonly then?: Readonly<Record<string, unknown>>;
}

interface PlayedScenario extends Scenario {
  readonly run: readonly Step[];
  readonly then?: {
    readonly received?: Readonly<Record<string, readonly string[]>>;
    /** The most statements a server received, where how many depends on the pauses. */
    readonly atMost?: Readonly<Record<string, number>>;
    readonly declared?: Readonly<Record<string, readonly unknown[]>>;
  };
}

const KIT = readKit('groups.json') as GroupKit & { readonly scenarios: readonly PlayedScenario[] };

/** What a step may say, so that one the player does not know fails rather than passes unplayed. */
const MEMBERS = new Set([
  'execute',
  'query',
  'transaction',
  'batch',
  'lease',
  'transactionOutcome',
  'change',
  'leads',
  'together',
  'parameterBytes',
  'read',
  'during',
  'cancelAfterMs',
  'pauseMs',
  'leaveAfterRows',
  'atLeastMs',
  'withinMs',
  'then',
]);

const pass = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

/** Holds the whole process, its timers and its reading too, as a laptop that sleeps or a debugger does. */
function standStill(ms: number): void {
  const end = performance.now() + ms;
  while (performance.now() < end) {
    // Nothing else of this process runs.
  }
}

/** A client that plays a scenario, and the transaction whose outcome its last step left unknown. */
interface Played {
  readonly client: Client;
  readonly group: ScriptedGroup;
  readonly watches: boolean;
  lost: string | null;
}

function outcomeOf(error: unknown, signal: AbortSignal): string {
  if (error === null) {
    return 'success';
  }
  if (error instanceof MnemicTransactionOutcomeUnknownError) {
    return 'unknown';
  }
  if (error instanceof MnemicNoServerError) {
    return error.code;
  }
  // One whose ROLLBACK failed too answers as the attempt's failure does.
  if (error instanceof MnemicError || error instanceof MnemicRollbackFailedError) {
    return `${error.errorClass}/${error.code}`;
  }
  if (signal.aborted && error === signal.reason) {
    return 'cancelled';
  }
  return error instanceof MnemicConnectionError ? 'connection' : error instanceof TypeError ? 'refused' : 'another error';
}

async function play(played: Played, step: Step): Promise<void> {
  const { client, group, watches } = played;
  expect(Object.keys(step).filter((member) => !MEMBERS.has(member))).toEqual([]);
  await Promise.all((step.together ?? []).map((one) => play(played, one)));
  const began = performance.now();
  if (step.change !== undefined) {
    group.change(step.change);
  }
  for (const [address, server] of Object.entries(step.leads ?? {})) {
    group.lead(address, server);
  }
  const { during } = step;
  const changed =
    during === undefined
      ? null
      : pass(during.afterMs).then(() => {
          group.change(during.change ?? {});
          standStill(during.standStillMs ?? 0);
        });
  const caller = new AbortController();
  const cancel =
    step.cancelAfterMs === undefined
      ? undefined
      : setTimeout(() => {
          caller.abort(new Error('enough'));
        }, step.cancelAfterMs);
  const signal = caller.signal;
  let runs = 0;
  let rows = 0;
  let answer: string | null = null;
  let failure: unknown = null;
  try {
    if (step.execute !== undefined) {
      const parameters = step.parameterBytes === undefined ? undefined : { Big: new Uint8Array(step.parameterBytes) };
      await client.execute(step.execute, parameters, { signal });
    } else if (step.batch !== undefined) {
      await client.batch(step.batch, { signal });
    } else if (step.lease !== undefined) {
      await using lease = await client.acquire({ signal });
      for (const statement of step.lease) {
        await lease.execute(statement, undefined, { signal });
      }
    } else if (step.transactionOutcome !== undefined) {
      expect(played.lost, 'the transaction whose outcome is unknown').not.toBeNull();
      ({ state: answer } = await client.transactionOutcome(played.lost ?? '', step.transactionOutcome.ageMs, { signal }));
    } else if (step.query !== undefined) {
      for await (const row of client.query(step.query, undefined, { ...step.read, signal })) {
        if (typeof row !== 'object') {
          throw new TypeError('A row is an object.');
        }
        rows++;
        if (rows === 1 && step.pauseMs !== undefined) {
          await pass(step.pauseMs);
        }
        if (rows === step.leaveAfterRows) {
          break;
        }
      }
    } else if (step.transaction !== undefined) {
      const statements = step.transaction;
      await client.transaction(
        async (transaction) => {
          runs++;
          for (const statement of statements) {
            await transaction.execute(statement);
          }
        },
        { signal },
      );
    }
  } catch (error) {
    failure = error;
  }
  clearTimeout(cancel);
  if (failure instanceof MnemicTransactionOutcomeUnknownError) {
    played.lost = failure.txId;
  }
  const took = performance.now() - began;
  await changed;
  const { writable, ...expected } = step.then ?? {};
  // Any error, where clients report the same end in different ways.
  const outcome = expected['outcome'] === 'failed' && failure !== null ? 'failed' : outcomeOf(failure, signal);
  const actual: Record<string, unknown> = { outcome, runs, rows, answer, position: client.position };
  expect(Object.fromEntries(Object.keys(expected).map((member) => [member, actual[member]])), String(failure)).toEqual(expected);
  expect(took).toBeGreaterThanOrEqual(step.atLeastMs ?? 0);
  expect(took).toBeLessThanOrEqual(step.withinMs ?? Number.POSITIVE_INFINITY);
  if (writable !== undefined) {
    const believed = (): string | undefined =>
      [...group.servers.values()].find(({ port }) => port === client.servers.find((server) => server.takesWrites)?.port)?.name;
    // Without watches it hears only that the old one takes none any more, and finds the new one when the next call asks.
    const right = (): boolean => believed() === writable || (!watches && believed() === undefined);
    while (!right() && performance.now() - began < 1_000) {
      await pass(2);
    }
    expect(right(), `the client takes ${believed() ?? 'none'} for the server that takes writes`).toBe(true);
  }
}

/** What the servers a key such as `b` or `b or c` names received, as the kit writes it. */
function received<T>(group: ScriptedGroup, key: string, of: (statement: ScriptedServer['received'][number]) => T): T[] {
  return key.split(' or ').flatMap((name) => group.server(name).received.map(of));
}

/** How long the next check waits beside one that runs, for a client without background work (conformance.md#groupsjson). */
const NEXT_CHECK_MS = 100;

/** The client gives no function a connection without a transaction, whose statements commit one by one (server-groups.md). */
const NEEDS_FUNCTIONS = new Set(['a function whose failure comes from elsewhere', 'a function whose own write is refused']);

/** A client without background work sends no Ping to a server that another took over from (conformance.md#groupsjson). */
const NEEDS_WATCHES = new Set([
  'a transaction at a server that falls silent as another takes over',
  'a write at a server that falls silent as another takes over',
  'a read at a server that falls silent as another takes over',
  'a Ping that waits already as another server takes over',
]);

const PLAYS = [true, false].flatMap((watches) =>
  KIT.scenarios
    .filter(({ name }) => !NEEDS_FUNCTIONS.has(name) && (watches || !NEEDS_WATCHES.has(name)))
    .map((scenario) => [watches ? scenario.name : `${scenario.name}, without background work`, watches, scenario] as const),
);

describe('the kit of groups.json', () => {
  it.each(PLAYS)('%s', async (_, watches, scenario) => {
    const group = new ScriptedGroup(scenario, KIT, !watches);
    await group.listen();
    try {
      const client = createClientWith(
        group.addressed(scenario.url),
        { ownWrites: scenario.ownWrites ?? true },
        {
          transport: openNodeTransport,
          loadTelemetry: null,
          timers: { ...GROUP_TIMERS, nextCheckMs: NEXT_CHECK_MS, ...({ ...KIT.times, ...scenario.times } as Partial<GroupTimers>) },
          watches,
        },
      );
      try {
        const played: Played = { client, group, watches, lost: null };
        for (const step of scenario.run) {
          await play(played, step);
        }
        // A connection whose rows the application left is given back once the server has answered the cancel.
        for (const ended = performance.now(); client.stats.leased > 0 && performance.now() - ended < 1_000;) {
          await pass(5);
        }
        expect(client.stats.leased).toBe(0);
      } finally {
        await client.close();
      }
      for (const [key, words] of Object.entries(scenario.then?.received ?? {})) {
        expect(
          received(group, key, ({ word }) => word),
          key,
        ).toEqual(words);
      }
      for (const [key, most] of Object.entries(scenario.then?.atMost ?? {})) {
        expect(received(group, key, ({ word }) => word).length, key).toBeLessThanOrEqual(most);
      }
      for (const [key, reads] of Object.entries(scenario.then?.declared ?? {})) {
        const declared = received(group, key, ({ read }) =>
          read === null
            ? null
            : { maxStalenessMs: read.maxStalenessMs, minPosition: read.minPosition < 0n ? null : Number(read.minPosition) },
        );
        expect(declared, key).toEqual(reads);
      }
      const closed = performance.now();
      while (group.open > 0 && performance.now() - closed < 5_000) {
        await pass(5);
      }
      expect(group.open).toBe(0);
    } finally {
      await group.close();
    }
  });
});
