// SPDX-License-Identifier: Apache-2.0
// Every scenario of the kit's groups.json (conformance.md#groupsjson), played to the client's pool over scripted servers on loopback:
// what the application sees, what each server received, which shows that nothing was sent twice, and that nothing outlives the pool.
import { describe, expect, it } from 'vitest';
import {
  MnemicConnectionError,
  MnemicError,
  MnemicNoServerError,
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
  readonly change?: Changes;
  readonly read?: Pick<RequestOptions, 'reads' | 'stalenessMs' | 'after'>;
  readonly during?: { readonly afterMs: number; readonly change: Changes };
  readonly cancelAfterMs?: number;
  /** How long the application waits after its first row before it takes another. */
  readonly pauseMs?: number;
  readonly withinMs?: number;
  readonly then?: Readonly<Record<string, unknown>>;
}

interface PlayedScenario extends Scenario {
  readonly run: readonly Step[];
  readonly then?: {
    readonly received?: Readonly<Record<string, readonly string[]>>;
    readonly declared?: Readonly<Record<string, readonly unknown[]>>;
  };
}

const KIT = readKit('groups.json') as GroupKit & { readonly scenarios: readonly PlayedScenario[] };

/** What a step may say, so that one the player does not know fails rather than passes unplayed. */
const MEMBERS = new Set(['execute', 'query', 'transaction', 'change', 'read', 'during', 'cancelAfterMs', 'pauseMs', 'withinMs', 'then']);

const pass = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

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
  if (error instanceof MnemicError) {
    return `${error.errorClass}/${error.code}`;
  }
  if (signal.aborted && error === signal.reason) {
    return 'cancelled';
  }
  return error instanceof MnemicConnectionError ? 'connection' : error instanceof TypeError ? 'refused' : 'another error';
}

async function play(client: Client, group: ScriptedGroup, step: Step, watches: boolean): Promise<void> {
  expect(Object.keys(step).filter((member) => !MEMBERS.has(member))).toEqual([]);
  const began = performance.now();
  if (step.change !== undefined) {
    group.change(step.change);
  }
  const { during } = step;
  const changed =
    during === undefined
      ? null
      : pass(during.afterMs).then(() => {
          group.change(during.change);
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
  let failure: unknown = null;
  try {
    if (step.execute !== undefined) {
      await client.execute(step.execute, undefined, { signal });
    } else if (step.query !== undefined) {
      for await (const row of client.query(step.query, undefined, { ...step.read, signal })) {
        if (typeof row !== 'object') {
          throw new TypeError('A row is an object.');
        }
        rows++;
        if (rows === 1 && step.pauseMs !== undefined) {
          await pass(step.pauseMs);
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
  const took = performance.now() - began;
  await changed;
  const { writable, ...expected } = step.then ?? {};
  const actual: Record<string, unknown> = { outcome: outcomeOf(failure, signal), runs, rows, position: client.position };
  expect(Object.fromEntries(Object.keys(expected).map((member) => [member, actual[member]])), String(failure)).toEqual(expected);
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

/** What a client that checks one server at a time leaves out (conformance.md#groupsjson). */
const NEEDS_WATCHES = 'a dead and a silent address delay nothing';

const PLAYS = [true, false].flatMap((watches) =>
  KIT.scenarios
    .filter(({ name }) => watches || name !== NEEDS_WATCHES)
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
        { transport: openNodeTransport, loadTelemetry: null, timers: { ...GROUP_TIMERS, ...(KIT.times as Partial<GroupTimers>) }, watches },
      );
      try {
        for (const step of scenario.run) {
          await play(client, group, step, watches);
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
