// SPDX-License-Identifier: Apache-2.0
// Plays the traces of group-rules.json to the rules for several servers (conformance.md#group-rulesjson): the same events at the same
// times, and after each step what the client decided and holds.
import { expect } from 'vitest';
import {
  knownAddress,
  type CallAnswer,
  type CallAsk,
  type GroupCall,
  type GroupServer,
  type KnownAddress,
} from '../../src/groups/group-server.ts';
import { GroupRules, serverAt, type Decision, type Route } from '../../src/groups/rules.ts';
import type { AnotherAttempt } from '../../src/groups/sent-again.ts';
import type { GroupTimers } from '../../src/groups/timers.ts';
import type { ServerAddress } from '../../src/protocol/address.ts';
import type { GroupMember, ServerReport } from '../../src/protocol/server-group.ts';

type Json = Record<string, unknown>;

export interface Trace {
  readonly name: string;
  readonly given: readonly string[];
  readonly servers?: readonly (string | { readonly server: string; readonly fingerprint: string })[];
  readonly options?: {
    readonly direct?: boolean;
    readonly group?: number;
    readonly ownWrites?: boolean;
    readonly trustsFingerprints?: boolean;
    readonly watches?: boolean;
  };
  readonly random?: number;
  readonly steps: readonly (Json & { readonly at: number; readonly then?: Json })[];
}

export function groupId(number: number): string {
  return `00000000-0000-4000-8000-${number.toString(16).padStart(12, '0')}`;
}

function addressOf(letter: string): ServerAddress {
  return { host: `${letter}.test`, port: 5150 };
}

const letterOf = ({ host }: ServerAddress): string => host.replace(/\.test$/u, '');

/** A server as the kit names it: its id, or its address until it has one, and with its address where that is not its own letter's. */
function label(server: GroupServer, address?: KnownAddress): string {
  const letter = letterOf(address ?? server.address);
  return address === undefined || server.id === null || server.id === letter ? (server.id ?? letter) : `${server.id}@${letter}`;
}

export class TracePlayer {
  readonly #trace: Trace;
  readonly #rules: GroupRules;
  readonly #calls = new Map<number, GroupCall>();
  readonly #checks = new Map<GroupServer, Route>();
  readonly #numbers = new Map<string, bigint>();
  #random: number;

  constructor(trace: Trace, timers: GroupTimers) {
    this.#trace = trace;
    const { direct, group, ownWrites, trustsFingerprints, watches } = trace.options ?? {};
    // The rules draw a wait from half of a step to the whole; the kit gives the drawn part of the step itself.
    this.#random = ((trace.random ?? 1) - 0.5) * 2;
    this.#rules = new GroupRules({
      given: trace.given.map(addressOf),
      direct: direct ?? false,
      group: group === undefined ? null : groupId(group),
      ownWrites: ownWrites ?? true,
      trustsFingerprints: trustsFingerprints ?? false,
      watches: watches ?? true,
      timers,
      random: () => this.#random,
    });
  }

  play(): void {
    for (const [index, step] of this.#trace.steps.entries()) {
      this.#rules.advance(step.at);
      const before = this.#take();
      const pauseMs = this.#act(step);
      this.#compare(`${this.#trace.name}, step ${index} at ${step.at}`, step.then ?? {}, [...before, ...this.#take()], pauseMs);
    }
  }

  #take(): Decision[] {
    const decisions = this.#rules.take();
    for (const decision of decisions) {
      if (decision.do === 'check') {
        this.#checks.set(decision.server, { ...decision, through: false });
      }
    }
    return decisions;
  }

  /** The check that runs at an address, of the server named when one is, `null` when none does. */
  #checkAt(address: ServerAddress, of: GroupServer | null): Route | null {
    for (const [server, route] of this.#checks) {
      if (server.check === route.check && letterOf(route.address) === letterOf(address) && (of === null || of === server)) {
        return route;
      }
    }
    return null;
  }

  #reached(letter: string): GroupServer {
    const server = serverAt(this.#rules, addressOf(letter));
    if (server === undefined) {
      throw new Error(`${this.#trace.name}: no server is reached at ${letter}.`);
    }
    return server;
  }

  #named(name: string): GroupServer {
    return this.#rules.servers.find(({ id }) => id === name) ?? this.#reached(name);
  }

  /** Where a report was read: `openedFor` names the server of the connection where another has the address by now. */
  #route(letter: string, over: unknown, openedFor?: string): Route {
    const of = openedFor === undefined ? null : this.#named(openedFor);
    const check = this.#checkAt(addressOf(letter), of);
    if (check !== null && (over === undefined || over === 'check')) {
      return check;
    }
    const server = of ?? this.#reached(letter);
    const known = server.addresses.find((address) => letterOf(address) === letter);
    const address = known ?? knownAddress(addressOf(letter), this.#trace.given.includes(letter));
    return { server, address, check: null, through: over === 'through' };
  }

  #act(step: Json & { readonly at: number }): number | null {
    const now = step.at;
    const rules = this.#rules;
    if ('start' in step) {
      rules.start(now);
    } else if ('report' in step) {
      const report = step['report'] as Json;
      const route = this.#route(report['from'] as string, report['over'], report['openedFor'] as string | undefined);
      rules.report(now, route, this.#report(report));
    } else if ('noReport' in step) {
      const { from, over } = step['noReport'] as { from: string; over?: string };
      rules.report(now, this.#route(from, over), null);
    } else if ('failed' in step) {
      this.#fail(now, step['failed'] as { server: string; by: string; call?: number });
    } else if ('answer' in step) {
      rules.answer(now, this.#reached((step['answer'] as { from: string }).from));
    } else if ('pong' in step) {
      const { from, roundTripMs } = step['pong'] as { from: string; roundTripMs: number };
      rules.pong(now, this.#reached(from), roundTripMs);
    } else if ('inUse' in step) {
      for (const [name, connections] of Object.entries(step['inUse'] as Record<string, number>)) {
        rules.inUse(this.#named(name), connections);
      }
    } else if ('choose' in step) {
      const choose = step['choose'] as Json;
      const from = choose['goesOnFrom'] as number | undefined;
      const call = rules.choose(
        now,
        askOf(choose),
        (choose['draw'] ?? [0, 0]) as [number, number],
        ((choose['failedOn'] ?? []) as string[]).map((name) => this.#named(name)),
        from === undefined ? null : (this.#calls.get(from) ?? null),
      );
      this.#calls.set(choose['call'] as number, call);
    } else if ('left' in step) {
      rules.left(now, this.#call((step['left'] as { call: number }).call));
    } else if ('ended' in step) {
      const { call, next, unit, attempts } = step['ended'] as { call: number; next: AnotherAttempt; unit: number; attempts?: number };
      const drawn = this.#random;
      this.#random = unit;
      const pauseMs = rules.attemptEnded(now, this.#call(call), next, attempts);
      this.#random = drawn;
      return pauseMs;
    } else if ('position' in step) {
      const position = step['position'] as Json;
      const database = (position['database'] ?? 'shop') as string;
      if (position['lost'] === true) {
        rules.positionLost(now, database);
      } else {
        const sentAt = (position['sentAt'] ?? now) as number;
        rules.positioned(now, database, BigInt(position['value'] as string), position['current'] === true, sentAt);
      }
    } else if ('close' in step) {
      rules.close(now);
    } else if (!('wait' in step)) {
      throw new Error(`${this.#trace.name}: the step at ${now} holds no event the player knows.`);
    }
    return null;
  }

  #fail(now: number, { server: name, by, call: number }: { server: string; by: string; call?: number }): void {
    const server = this.#named(name);
    const call = number === undefined ? null : this.#call(number);
    const error = new Error(by);
    const given = call?.given ?? null;
    const check = this.#checks.get(server);
    const route: Route =
      given !== null
        ? { ...given, check: null }
        : check?.check === server.check
          ? check
          : { server, address: server.address, check: null, through: false };
    switch (by) {
      case 'opening':
        this.#rules.notOpened(now, route, error, call);
        return;
      case 'credentials':
      case 'certificate':
        this.#rules.refused(now, route, by, error, call);
        return;
      case 'connectRefused':
        this.#rules.declined(now, route, error, this.#call(number ?? Number.NaN));
        return;
      case 'connectBusy':
        this.#rules.busy(now, route, error, call);
        return;
      case 'ended':
        this.#rules.ended(now, server, error);
        return;
      case 'silent': {
        const goesOn = this.#rules.silent(now, route, error, call);
        if (goesOn !== null) {
          this.#checks.set(server, { server, address: route.address, check: goesOn, through: false });
        }
        return;
      }
      case 'ping':
      case 'watchEnded':
        this.#rules.watchEnded(now, server, by === 'ping', error);
        return;
      default:
        throw new Error(`${this.#trace.name}: the player knows no failure by ${by}.`);
    }
  }

  #call(number: number): GroupCall {
    const call = this.#calls.get(number);
    if (call === undefined) {
      throw new Error(`${this.#trace.name}: no call ${number}.`);
    }
    return call;
  }

  #report(given: Json): ServerReport {
    const from = given['from'] as string;
    const instance = (given['instance'] ?? 1) as number;
    const flags = given['flags'] as string[];
    const self = given['self'] === undefined ? from : (given['self'] as string | null);
    const numbered = `${self ?? from} ${instance}`;
    const number = given['number'] === undefined ? (this.#numbers.get(numbered) ?? 0n) + 1n : BigInt(given['number'] as number);
    this.#numbers.set(numbered, number);
    const servers = ((given['servers'] ?? this.#trace.servers ?? []) as readonly unknown[]).map((entry): GroupMember => {
      const { server, fingerprint } =
        typeof entry === 'string' ? { server: entry, fingerprint: null } : (entry as { server: string; fingerprint: string });
      const [id = '', letter = id] = server.split('@');
      return { id, ...addressOf(letter), fingerprint };
    });
    const member = (id: string | null): GroupMember | null => servers.find((server) => server.id === id) ?? null;
    const takesWrites = flags.includes('writes');
    return {
      groupId: groupId((given['group'] ?? 1) as number),
      // No two servers share an instance on the wire, so the server is part of it.
      instance: `${self ?? from}${instance}`,
      number,
      epoch: BigInt(given['epoch'] as number),
      revision: ((given['revision'] ?? 1) as number).toString(16).padStart(32, '0'),
      takesWrites,
      servesCurrentReads: flags.includes('reads'),
      servesStaleReads: flags.includes('staleReads'),
      answersOutcomes: flags.includes('outcomes'),
      stalenessMs: given['stalenessMs'] === undefined ? 0 : (given['stalenessMs'] as number | null),
      reason: (given['reason'] ?? '') as string,
      self: member(self),
      writable: member(given['writable'] === undefined ? (takesWrites ? self : null) : (given['writable'] as string | null)),
      servers,
    };
  }

  #compare(where: string, then: Json, decisions: readonly Decision[], pauseMs: number | null): void {
    const rules = this.#rules;
    const did = (what: Decision['do']): string[] =>
      decisions
        .flatMap((decision) =>
          decision.do !== what || !('server' in decision)
            ? []
            : [label(decision.server, 'address' in decision ? decision.address : undefined)],
        )
        .sort();
    const answers = new Map<GroupCall, CallAnswer>();
    for (const decision of decisions) {
      if (decision.do === 'answer') {
        answers.set(decision.call, decision.answer);
      }
    }
    // An address names a server only while it has no id.
    const unnamed = (letter: string): GroupServer | undefined => {
      const server = serverAt(rules, addressOf(letter));
      return server?.id === null ? server : undefined;
    };
    const each = <T>(member: string, of: (server: GroupServer | undefined) => T): Record<string, T> =>
      Object.fromEntries(
        Object.keys((then[member] ?? {}) as Json).map((name) => [name, of(rules.servers.find(({ id }) => id === name) ?? unnamed(name))]),
      );
    const chosen = Object.fromEntries(
      [...this.#calls].flatMap(([number, call]) => {
        const answer = answers.get(call);
        return answer === undefined ? [] : [[String(number), answered(answer)]];
      }),
    );
    const asked = [...answers].find(([, answer]) => typeof answer === 'object' && 'server' in answer)?.[0];
    const bounds = asked === undefined ? null : rules.bounds(asked);
    const holds: Json = {
      group: rules.state,
      states: each('states', (server) => server?.state ?? null),
      writable: rules.writable === null ? null : label(rules.writable),
      check: did('check'),
      closeCheck: did('closeCheck'),
      ping: did('ping'),
      probe: did('probe'),
      probeShort: did('probeShort'),
      close: did('closeIdle'),
      closeThrough: did('closeCarrying'),
      forget: did('forget'),
      chosen,
      bounds: bounds === null ? null : { maxStalenessMs: bounds.maxStalenessMs, minPosition: bounds.minPosition.toString() },
      trusts: each('trusts', (server) => (server === undefined ? null : rules.trusts(server))),
      roundTrips: each('roundTrips', (server) => server?.roundTripMs ?? null),
      changed: decisions.some((decision) => decision.do === 'changed'),
      pauseMs,
    };
    expect(Object.keys(then).filter((member) => !(member in holds))).toEqual([]);
    const expected = { ...then };
    if (typeof expected['bounds'] === 'object' && expected['bounds'] !== null) {
      const { maxStalenessMs, minPosition } = expected['bounds'] as Json;
      expected['bounds'] = { maxStalenessMs, minPosition: String(minPosition) };
    }
    expect(Object.fromEntries(Object.keys(then).map((member) => [member, holds[member]])), where).toEqual(expected);
  }
}

function answered(answer: CallAnswer): unknown {
  if (answer === 'wait') {
    return 'wait';
  }
  if ('failure' in answer) {
    return { error: answer.failure.code };
  }
  const name = label(answer.server, answer.address);
  return answer.through ? { through: name } : name;
}

function askOf(asked: Json): CallAsk {
  const reads = (asked['reads'] ?? 'writable') as CallAsk['reads'] | 'writable';
  return {
    reads: reads === 'writable' ? null : reads,
    stalenessMs: (asked['stalenessMs'] ?? null) as number | null,
    after: (asked['after'] ?? null) as string | null,
    database: (asked['database'] ?? 'shop') as string,
  };
}
