// SPDX-License-Identifier: Apache-2.0
// The servers a pool works with (server-groups.md#pools-and-watches): it carries out what the rules decide, in their order, with a
// watch for each server and one timer, and finds each call a server. The connections calls run on belong to the pool.
import { MnemicConnectionError, MnemicError, MnemicProtocolError, MnemicSessionEndedError, type ErrorClass } from '../errors.ts';
import type { CallAsk, CallFailure, GroupCall, GroupServer, KnownAddress, OpeningFailure } from '../groups/group-server.ts';
import { GroupRules, type Decision, type GroupOptions, type Route, type ServerView as RulesView } from '../groups/rules.ts';
import { GROUP_TIMERS, type GroupTimers } from '../groups/timers.ts';
import { addressText } from '../protocol/address.ts';
import { Feature } from '../protocol/connect.ts';
import { trustedFingerprints } from '../transport/fingerprint.ts';
import type { TlsOptions, TransportFactory } from '../transport/transport.ts';
import { abortReason } from './abort.ts';
import { openConnection, unref, type Connection, type ConnectionSettings, type Silence } from './connection.ts';
import type { ServersTelemetry } from './telemetry.ts';
import { MnemicPoolExhaustedError, TIME_IS_OVER, within } from './server-pool.ts';

/** Where a call opens its connection; `through` when that server carries it on to the one that takes writes. */
export interface Given {
  readonly server: GroupServer;
  readonly address: KnownAddress;
  readonly through: boolean;
}

/** What the rules leave to the pool, which holds the connections calls run on. None of it may throw. */
export interface ServersHost {
  /** Sends a Ping on every connection to the server that awaits an answer, for which that has `withinMs` where it is given. */
  probe(server: GroupServer, withinMs?: number): void;
  closeIdle(server: GroupServer): void;
  /** Closes the connections the server carries on to another once they are given back, the idle ones now. */
  closeCarrying(server: GroupServer): void;
  forget(server: GroupServer): void;
  /** A connection to the server turned out to be of no use any more. */
  retire(server: GroupServer, connection: Connection): void;
  /** Takes in the connection of a check, for the call that waits: without watches a check opens one that calls run on. */
  keep(server: GroupServer, connection: Connection): void;
  /** Whether there is a connection on which a report of the server would be heard. */
  hears(server: GroupServer): boolean;
  /** What the application can see of the servers changed. */
  changed(): void;
}

/** What a client knows now of one server it was given or told of. */
export interface ServerView extends Omit<RulesView, 'lastFailure'> {
  /** What it last failed with and when, `null` while it never did. */
  readonly lastFailure: { readonly error: unknown; readonly at: Date } | null;
}

export interface FindOptions<T> {
  /** What is at hand at a server already, so that nothing has to be opened there. */
  readonly ready?: (given: Given) => T | null;
  /** The call of the attempt before, whose failed servers come last, and whose time and pause the next one goes on with. */
  readonly goesOnFrom?: GroupCall | null;
  /** Whether an earlier attempt may have reached a server, which the error then does not deny. */
  readonly sentBefore?: boolean;
  /** What the attempt before failed with, which is what the work fails with when its time is over, or the cause of that. */
  readonly last?: unknown;
  readonly signal?: AbortSignal | undefined;
}

export interface Found<T> {
  readonly value: T;
  readonly server: GroupServer;
  readonly call: GroupCall;
}

/** Another server than the one a call was given answered it, or one that is of no use: the call chooses again. */
class AnsweredElsewhere extends MnemicConnectionError {}

/** Why a call found no server, a stable code. */
export type NoServerCode = 'NO_WRITABLE_SERVER' | 'NO_READABLE_SERVER' | 'NO_SERVER_ANSWERED' | 'SERVERS_NOT_ONE_GROUP';

const HEADS: Readonly<Record<NoServerCode, string>> = {
  NO_WRITABLE_SERVER: 'No server takes writes',
  NO_READABLE_SERVER: 'No server fits the read',
  NO_SERVER_ANSWERED: 'No server answered',
  SERVERS_NOT_ONE_GROUP: 'The servers are not of one group',
};

/** No server of the group fitted a call within its time, or the addresses given are not those of one group. */
export class MnemicNoServerError extends Error {
  override readonly name: string = 'MnemicNoServerError';
  readonly code: NoServerCode;
  /** `Transient`, which a later call may not meet again, or `User` for addresses that are not of one group. */
  readonly errorClass: ErrorClass;
  /** Milliseconds the call waited. */
  readonly waited: number;
  /** Each server as the client knew it then: where it is, its state, and what it last failed with. */
  readonly servers: readonly Pick<ServerView, 'host' | 'port' | 'state' | 'lastFailure'>[];

  constructor(code: NoServerCode, waited: number, servers: readonly ServerView[], nothingSent: boolean, cause: unknown = null) {
    const each = servers.map((server) => `${addressText(server)} ${condition(server)}`).join(', ');
    super(
      `${HEADS[code]}: ${each}. Waited ${Math.round(waited / 1_000)} s.${nothingSent ? ' Nothing was sent.' : ''}`,
      cause === null ? undefined : { cause },
    );
    this.code = code;
    this.errorClass = code === 'SERVERS_NOT_ONE_GROUP' ? 'User' : 'Transient';
    this.waited = waited;
    this.servers = servers.map(({ host, port, state, lastFailure }) => ({ host, port, state, lastFailure }));
  }
}

function condition({ state, reason, takesWrites, lastFailure }: ServerView): string {
  switch (state) {
    case 'Up':
      return takesWrites ? 'takes writes' : reason === '' ? 'reads only' : `reads only (${reason})`;
    case 'New':
      return 'was not reached yet';
    case 'Refused':
      return lastFailure?.error instanceof Error ? `refused the client (${lastFailure.error.message})` : 'is of another group, or of none';
    default: {
      const error = lastFailure?.error;
      const ago = lastFailure === null ? '' : `, ${Math.round((Date.now() - lastFailure.at.getTime()) / 1_000)} s ago`;
      return `did not answer (${error instanceof Error ? error.message : 'the connection ended'}${ago})`;
    }
  }
}

/** The error codes of Node, Bun and Deno for a certificate they do not trust. */
const UNTRUSTED = /CERT|SELF_SIGNED|UNABLE_TO_|HOSTNAME_MISMATCH|INVALID_CA|INVALID_PURPOSE/u;

/** What an opening failed of: nobody it can use answered, or a server that refused the user, or the `Connect` for now or for good. */
function openingEnd(error: unknown): OpeningFailure['code'] {
  if (error instanceof MnemicError) {
    if (error.code === 'AUTHENTICATION_FAILED') {
      return 'credentials';
    }
    // The end of the session in place of an answer is no refusal.
    if (error instanceof MnemicSessionEndedError || error.code === 'SESSION_TERMINATED') {
      return 'opening';
    }
    return error.errorClass === 'Transient' || error.errorClass === 'ResourcePressure' ? 'connectBusy' : 'connectRefused';
  }
  if (!(error instanceof MnemicConnectionError)) {
    return 'opening';
  }
  if (error.reason === 'certificate-expired' || error.reason === 'certificate-fingerprint-mismatch') {
    return 'certificate';
  }
  const cause: unknown = error.reason === 'tls-failed' ? error.cause : null;
  return cause instanceof Error && 'code' in cause && UNTRUSTED.test(String(cause.code)) ? 'certificate' : 'opening';
}

/** The ends of a call that say only that it has no connection in its time. */
const NOBODY_IN_TIME: ReadonlySet<CallFailure['code']> = new Set<CallFailure['code']>([
  'opening',
  'NO_WRITABLE_SERVER',
  'NO_READABLE_SERVER',
  'NO_SERVER_ANSWERED',
]);

/** A server's own connection, or the check that opens it. */
interface Watch {
  server: GroupServer;
  readonly stop: AbortController;
  connection: Connection | null;
  /** The wait for the Pong of the Ping under way. */
  pong: Silence | null;
}

/** What wakes a call: a change of its answer gives up the connection it opens and ends its wait. */
interface Caller {
  moved: AbortController | null;
  wake: (() => void) | null;
}

export class Servers {
  readonly #settings: ConnectionSettings;
  readonly #host: ServersHost;
  readonly #timers: GroupTimers;
  readonly #watches: boolean;
  readonly #open = new Map<GroupServer, Watch>();
  readonly #callers = new Map<GroupCall, Caller>();
  /** What runs in the background, which closing waits for. */
  readonly #tasks = new Set<Promise<void>>();
  /** The timer the rules need next, when it is due, and whether a call waits for it, which then keeps the process alive. */
  #timer: { readonly handle: ReturnType<typeof setTimeout>; readonly due: number; readonly awaited: boolean } | null = null;
  #waiting = 0;
  /** The last server that took writes, as far as it was measured. */
  #tookWrites: GroupServer | null = null;
  #carryingOut = false;
  #started = false;
  #closed = false;
  readonly rules: GroupRules;

  constructor(settings: ConnectionSettings, host: ServersHost, options: Partial<GroupOptions> = {}) {
    const { addresses, direct, group, timers, watches } = settings.servers;
    const every: GroupOptions = {
      given: addresses,
      direct,
      group,
      timers,
      watches,
      trustsFingerprints: settings.tls?.fingerprint !== undefined,
      random: Math.random,
      ...options,
    };
    this.#settings = settings;
    this.#host = host;
    this.#timers = every.timers ?? GROUP_TIMERS;
    this.#watches = every.watches !== false;
    this.rules = new GroupRules(every);
  }

  /** The servers as the application sees them, a failure's time by the wall clock. */
  view(): readonly ServerView[] {
    const now = performance.now();
    const at = (time: number): Date => new Date(Date.now() - (now - time));
    return this.rules.view().map((server) => ({
      ...server,
      lastFailure: server.lastFailure === null ? null : { error: server.lastFailure.error, at: at(server.lastFailure.at) },
    }));
  }

  /** The settings of a connection to a server at one of its addresses. */
  settingsAt({ server, address: { host, port }, through }: Given): ConnectionSettings {
    const { target, tls, features } = this.#settings;
    return {
      ...this.#settings,
      target: { ...target, host, port },
      tls: tls === null ? null : this.#tlsAt(tls, server),
      features: through ? features : features | Feature.ServedHere,
    };
  }

  /** The TLS options, which hold for every server, with the fingerprint the list names for this one alone. */
  #tlsAt(tls: TlsOptions, server: GroupServer): TlsOptions {
    const told = this.rules.trusts(server);
    return told === null ? tls : { ...tls, fingerprints: [...trustedFingerprints(tls), told] };
  }

  /**
   * Opens a connection that calls run on, and takes what its server tells of the group. The connection belongs to the server returned,
   * which may be another than the one asked for.
   */
  async open(given: Given, signal: AbortSignal | undefined): Promise<{ readonly connection: Connection; readonly server: GroupServer }> {
    const connection = await this.#openForCall(given, signal);
    // From here on nothing waits, so no report is lost between the one of the Connect-Ok and the next.
    const route = { ...given, check: null };
    const server = this.rules.report(performance.now(), route, connection.serverReport);
    this.carryOut();
    if (server === null) {
      const closing = connection.close();
      this.#run(closing);
      throw new AnsweredElsewhere(`Another server than ${given.server.name} answered at ${addressText(given.address)}.`, 'connect-failed');
    }
    if (!given.through) {
      this.#listen(connection, { ...route, server });
    }
    return { connection, server };
  }

  /**
   * Opens a connection for a call. Without watches nothing else finds out that its server is silent, so an opening that has run for as
   * long as the next check waits goes on as the server's check, and the call looks elsewhere beside it.
   */
  async #openForCall(given: Given, signal: AbortSignal | undefined): Promise<Connection> {
    const settings = this.settingsAt(given);
    if (given.through || this.silentAfter === Number.POSITIVE_INFINITY) {
      return openConnection(settings, signal);
    }
    signal?.throwIfAborted();
    const watch: Watch = { server: given.server, stop: new AbortController(), connection: null, pong: null };
    const giveUp = (): void => {
      watch.stop.abort(signal?.reason);
    };
    signal?.addEventListener('abort', giveUp, { once: true });
    try {
      const opening = openConnection(settings, watch.stop.signal);
      const opened = await within(opening, this.silentAfter);
      if (opened !== 'timeout') {
        return opened;
      }
      const late = this.#notInTime(given.address);
      const call = [...this.#callers.keys()].find(({ answer }) => answer === given);
      const check = call === undefined ? null : this.rules.silent(performance.now(), { ...given, check: null }, late, call);
      if (check === null) {
        // The call may have moved, which ends the opening.
        this.carryOut();
        return await opening;
      }
      // From here on the opening is the check's, and the call that moves does not end it.
      signal?.removeEventListener('abort', giveUp);
      this.#open.set(given.server, watch);
      this.#run(this.#check(watch, { ...given, check }, opening));
      this.carryOut();
      throw late;
    } finally {
      signal?.removeEventListener('abort', giveUp);
    }
  }

  /**
   * How long a server may leave a call without an answer until it counts as silent: without end where its watch finds that out, and
   * for a server alone, beside which there is none to ask.
   */
  get silentAfter(): number {
    return this.#watches || this.rules.alone ? Number.POSITIVE_INFINITY : this.#timers.nextCheckMs;
  }

  /** A connection to the server that is open answered nothing for that long. */
  silent(server: GroupServer): void {
    const { address } = server;
    this.rules.silent(performance.now(), { server, address, check: null, through: false }, this.#notInTime(address));
    this.carryOut();
  }

  #notInTime(address: KnownAddress): MnemicConnectionError {
    return new MnemicConnectionError(`${addressText(address)} answered nothing within ${this.#timers.nextCheckMs} ms.`, 'timeout');
  }

  /** Tells the rules every report that a connection calls run on brings from now on. */
  #listen(connection: Connection, route: Route): void {
    connection.onServerReport = (report) => {
      if (this.rules.report(performance.now(), route, report) !== route.server) {
        this.#host.retire(route.server, connection);
      }
      this.carryOut();
    };
  }

  /** Has the call choose again whose connection turned out to be to `server`, which keeps it. */
  static elsewhere(server: GroupServer): Error {
    return new AnsweredElsewhere(`${server.name} answered instead.`, 'connect-failed');
  }

  /**
   * Finds the server for one attempt and opens its connection there with `open`, whose signal is aborted when the call moves to
   * another server. One that opened all the same is handed to `discard`.
   */
  async find<T>(
    ask: CallAsk,
    open: (given: Given, signal: AbortSignal) => Promise<T>,
    discard: (value: T) => void,
    { ready, goesOnFrom = null, sentBefore = false, last: failure = null, signal }: FindOptions<T> = {},
  ): Promise<Found<T>> {
    signal?.throwIfAborted();
    const began = performance.now();
    if (!this.#started) {
      this.#started = true;
      this.rules.start(began);
    }
    const call = this.rules.choose(began, ask, [Math.random(), Math.random()], [], goesOnFrom);
    const reads = ask.reads !== null;
    const found = (value: T, server: GroupServer, chosen: number): Found<T> => {
      const before = goesOnFrom?.given?.server ?? null;
      this.measure((measures) => {
        measures.chose(chosen - began, reads, true);
        if (before !== null && before !== server) {
          measures.moved();
        }
      });
      return { value, server, call };
    };
    const caller: Caller = { moved: null, wake: null };
    this.#callers.set(call, caller);
    this.carryOut();
    let last: KnownAddress | null = null;
    let exhausted: MnemicPoolExhaustedError | null = null;
    try {
      for (;;) {
        const { answer } = call;
        if (answer === null || answer === 'wait') {
          this.#waiting++;
          try {
            this.carryOut();
            // What that decided may be an answer already.
            if (call.answer === answer) {
              await waitFor(caller, signal);
            }
          } finally {
            this.#waiting--;
          }
          continue;
        }
        if ('failure' in answer) {
          const waited = performance.now() - began;
          if (exhausted !== null) {
            throw exhausted;
          }
          const refused = this.#errorOf(answer.failure, waited, sentBefore, last, failure);
          if (refused instanceof MnemicNoServerError) {
            this.measure((measures) => {
              measures.chose(waited, reads, false);
            });
          }
          throw refused;
        }
        last = answer.address;
        const chosen = performance.now();
        const atHand = ready?.(answer) ?? null;
        if (atHand !== null) {
          return found(atHand, call.given?.server ?? answer.server, chosen);
        }
        const moved = new AbortController();
        caller.moved = moved;
        let value: T;
        try {
          value = await open(answer, signal === undefined ? moved.signal : AbortSignal.any([moved.signal, signal]));
        } catch (error) {
          caller.moved = null;
          signal?.throwIfAborted();
          exhausted = moved.signal.reason === TIME_IS_OVER && error instanceof MnemicPoolExhaustedError ? error : null;
          if (moved.signal.aborted || (error instanceof AnsweredElsewhere && call.answer !== answer)) {
            continue;
          }
          if (!(error instanceof MnemicConnectionError || error instanceof MnemicError || error instanceof MnemicProtocolError)) {
            // A pool that is full, or an error of the program, which another server would not mend.
            throw error;
          }
          this.#failed({ ...answer, check: null }, error, call);
          continue;
        }
        caller.moved = null;
        if (moved.signal.aborted || signal?.aborted === true) {
          discard(value);
          signal?.throwIfAborted();
          continue;
        }
        return found(value, call.given?.server ?? answer.server, chosen);
      }
    } catch (error) {
      throw signal?.aborted === true ? abortReason(signal) : error;
    } finally {
      this.#callers.delete(call);
      this.rules.left(performance.now(), call);
      this.carryOut();
    }
  }

  /** Carries out what the rules decided since, in order, and sets the timer they need next. Call it after each event. */
  carryOut(): void {
    // What a decision sets off may be an event too: its decisions come after those already made.
    if (this.#carryingOut) {
      return;
    }
    this.#carryingOut = true;
    try {
      for (let decisions = this.#decisions(); decisions.length > 0; decisions = this.#decisions()) {
        for (const decision of decisions) {
          this.#act(decision);
        }
      }
    } finally {
      this.#carryingOut = false;
    }
    const { writable } = this.rules;
    if (writable !== null && writable !== this.#tookWrites) {
      if (this.#tookWrites !== null) {
        this.measure((measures) => {
          measures.changedWritable();
        });
      }
      this.#tookWrites = writable;
    }
    this.#setTimer();
  }

  /** Measures what a call or the group did, when telemetry is on and there is a group. */
  measure(what: (measures: ServersTelemetry) => void): void {
    if (this.rules.state === 'Following') {
      void this.#settings.telemetry.then((telemetry) => {
        if (telemetry !== null) {
          what(telemetry.servers);
        }
      });
    }
  }

  /** What the rules decided. Without watches, a server that nothing would be heard of is asked again while a call waits. */
  #decisions(): Decision[] {
    if (!this.#watches && this.#waiting > 0) {
      for (const server of [...this.rules.servers]) {
        if (server.state === 'Up' && !this.#host.hears(server)) {
          this.rules.unheard(performance.now(), server);
        }
      }
    }
    return this.rules.take();
  }

  #setTimer(): void {
    const due = this.#closed || !this.#started ? null : this.rules.due;
    const awaited = this.#waiting > 0;
    if (this.#timer !== null) {
      if (this.#timer.due === due && this.#timer.awaited === awaited) {
        return;
      }
      clearTimeout(this.#timer.handle);
      this.#timer = null;
    }
    if (due === null) {
      return;
    }
    const handle = setTimeout(
      () => {
        this.#timer = null;
        this.rules.advance(performance.now());
        this.carryOut();
      },
      Math.max(0, Math.ceil(due - performance.now())),
    );
    this.#timer = { handle: awaited ? handle : unref(handle), due, awaited };
  }

  /** Closes every watch and ends every call that waits; settles once nothing runs any more. */
  async close(): Promise<void> {
    if (!this.#closed) {
      this.rules.close(performance.now());
      this.#closed = true;
      this.carryOut();
      for (const watch of [...this.#open.values()]) {
        this.#end(watch);
      }
    }
    while (this.#tasks.size > 0) {
      await Promise.all(this.#tasks);
    }
  }

  #act(decision: Decision): void {
    switch (decision.do) {
      case 'check': {
        const { server, address, check } = decision;
        const before = this.#open.get(server);
        if (before !== undefined) {
          this.#end(before);
        }
        const watch: Watch = { server, stop: new AbortController(), connection: null, pong: null };
        this.#open.set(server, watch);
        this.#run(this.#check(watch, { server, address, check, through: false }));
        break;
      }
      case 'closeCheck': {
        const watch = this.#open.get(decision.server);
        if (watch !== undefined) {
          this.#end(watch);
        }
        break;
      }
      case 'ping':
        this.#ask(decision.server, this.#timers.pongMs);
        break;
      case 'probeShort':
        this.#ask(decision.server, this.#timers.shortPongMs);
        this.#host.probe(decision.server, this.#timers.shortPongMs);
        break;
      case 'forget': {
        const watch = this.#open.get(decision.server);
        if (watch !== undefined) {
          this.#end(watch);
        }
        this.#host.forget(decision.server);
        break;
      }
      case 'answer': {
        const { answer, call } = decision;
        const caller = this.#callers.get(call);
        const late = typeof answer === 'object' && 'failure' in answer && NOBODY_IN_TIME.has(answer.failure.code);
        caller?.moved?.abort(late ? TIME_IS_OVER : undefined);
        caller?.wake?.();
        break;
      }
      case 'probe':
      case 'closeIdle':
      case 'closeCarrying':
        this.#host[decision.do](decision.server);
        break;
      case 'changed':
        this.#host.changed();
        break;
    }
  }

  #run(task: Promise<void>): void {
    const tracked = task.finally(() => this.#tasks.delete(tracked));
    this.#tasks.add(tracked);
  }

  /** Gives a watch up without a word to the rules. */
  #end(watch: Watch): void {
    if (this.#open.get(watch.server) === watch) {
      this.#open.delete(watch.server);
    }
    watch.stop.abort();
    if (watch.connection !== null) {
      this.#run(watch.connection.close());
    }
  }

  /** Tells the rules why a connection did not open, the one for `call` or that of a check. */
  #failed(route: Route, error: unknown, call: GroupCall | null): void {
    const { rules } = this;
    const now = performance.now();
    const end = openingEnd(error);
    if (end === 'credentials' || end === 'certificate') {
      rules.refused(now, route, end, error, call);
    } else if (end === 'connectBusy') {
      rules.busy(now, route, error, call);
    } else if (end === 'connectRefused' && call !== null) {
      rules.declined(now, route, error, call);
    } else {
      rules.notOpened(now, route, error, call);
    }
    this.carryOut();
  }

  /**
   * Opens the connection of a check: the watch, or where there are none one of the kind the calls run on, which then serves the call that
   * waits, so that it signs in once. `begun` is one that a call began and that goes on as the check.
   */
  async #openCheck(
    route: Route,
    signal: AbortSignal,
    begun: Promise<Connection> | undefined,
  ): Promise<{ readonly connection: Connection; readonly serves: boolean }> {
    if (!this.#watches) {
      try {
        return { connection: await (begun ?? openConnection(this.#checkSettings(route), signal)), serves: true };
      } catch (error) {
        // A server that refuses what the calls ask, for now or for good, is there, and a connection that asks nothing of the kind shows it.
        const end = openingEnd(error);
        if (end !== 'connectRefused' && end !== 'connectBusy') {
          throw error;
        }
      }
    }
    return { connection: await openConnection(this.#watchSettings(route), signal), serves: false };
  }

  /** Runs a check, tells the rules what came of it, and stays with the watch it opened until that ends. */
  async #check(watch: Watch, route: Route, begun?: Promise<Connection>): Promise<void> {
    let connection: Connection;
    let serves: boolean;
    try {
      ({ connection, serves } = await this.#openCheck(route, watch.stop.signal, begun));
    } catch (error) {
      if (!watch.stop.signal.aborted) {
        this.#open.delete(watch.server);
        this.#failed(route, error, null);
      }
      return;
    }
    if (watch.stop.signal.aborted) {
      await connection.close();
      return;
    }
    watch.connection = connection;
    // From here to the end of the handler nothing waits, so no report is lost between the one of the Connect-Ok and the next.
    connection.onServerReport = (report) => {
      const { server } = watch;
      const answered = this.rules.report(performance.now(), { ...route, server, check: null }, report);
      if (answered !== server) {
        this.#end(watch);
        this.rules.watchEnded(performance.now(), server, false);
      }
      this.carryOut();
    };
    const server = this.rules.report(performance.now(), route, connection.serverReport);
    if (server !== null && serves) {
      this.#open.delete(watch.server);
      // One that runs at another address of the same server is of no use now.
      const other = this.#open.get(server);
      if (other !== undefined) {
        this.#end(other);
      }
      this.#listen(connection, { ...route, server, check: null });
      this.#host.keep(server, connection);
      this.carryOut();
      return;
    }
    if (server === null || !this.#watches) {
      this.#end(watch);
      this.carryOut();
      return;
    }
    if (server !== watch.server) {
      this.#open.delete(watch.server);
      const other = this.#open.get(server);
      if (other !== undefined) {
        this.#end(other);
      }
      watch.server = server;
      this.#open.set(server, watch);
    }
    this.carryOut();
    await connection.ended;
    if (this.#open.get(watch.server) === watch) {
      this.#open.delete(watch.server);
      // An idle limit may have ended it, which is no failure; a server that said it ends the session has one.
      const { failure } = connection;
      this.rules.watchEnded(performance.now(), watch.server, failure instanceof MnemicError, failure);
      this.carryOut();
    }
  }

  /** Sends a Ping on the server's watch. One that waits for its Pong already is enough, and has no more than `withinMs` from now on. */
  #ask(server: GroupServer, withinMs: number): void {
    const watch = this.#open.get(server);
    const connection = watch?.connection ?? null;
    if (watch === undefined || connection === null) {
      return;
    }
    if (watch.pong === null) {
      this.#run(this.#ping(watch, connection, withinMs));
    } else {
      watch.pong.within(withinMs);
    }
  }

  async #ping(watch: Watch, connection: Connection, withinMs: number): Promise<void> {
    const { promise: silence, resolve } = Promise.withResolvers<MnemicConnectionError>();
    const answer = connection.ping();
    const pong = connection.onSilence(withinMs, (ms) => {
      resolve(new MnemicConnectionError(`The server answered no Ping within ${ms} ms.`, 'timeout'));
    });
    watch.pong = pong;
    try {
      const result = await Promise.race([answer, silence]);
      const { server } = watch;
      if (this.#open.get(server) !== watch) {
        return;
      }
      if (typeof result === 'number') {
        this.rules.pong(performance.now(), server, result);
      } else {
        this.#end(watch);
        this.rules.watchEnded(performance.now(), server, true, result);
      }
      this.carryOut();
    } catch {
      // A connection that ended is told of where it is waited for.
    } finally {
      pong.stop();
      watch.pong = null;
    }
  }

  /** A server-level connection, opened as a check is. */
  #watchSettings(route: Route): ConnectionSettings {
    const settings = this.#checkSettings(route);
    return {
      ...settings,
      target: { ...settings.target, database: '' },
      sessionParameters: [],
      features: Feature.StatementDrained | Feature.SessionEnded | Feature.ServerGroup | Feature.ServedHere,
      heartbeatInterval: 0,
      onStatementAnswered: null,
    };
  }

  /** A connection whose `Connect` is written within the time of a check and then has the server's own to be answered. */
  #checkSettings(route: Route): ConnectionSettings {
    const { checkMs, signInMs } = this.#timers;
    const { transport } = this.#settings;
    const { host, port } = route.address;
    const settings = this.settingsAt(route);
    const within: TransportFactory = async (target) => {
      const late = new AbortController();
      const reason = new MnemicConnectionError(`${host}:${port} did not open a connection within ${checkMs} ms.`, 'timeout');
      const timer = unref(
        setTimeout(() => {
          late.abort(reason);
        }, checkMs),
      );
      try {
        return await transport({ ...target, signal: AbortSignal.any([target.signal, late.signal]) });
      } finally {
        clearTimeout(timer);
      }
    };
    return {
      ...settings,
      connectTimeout: checkMs,
      tlsTimeout: checkMs,
      authenticationTimeout: signInMs,
      transport: within,
    };
  }

  /** The error a call ends with, whose connection to `last` may still be on its way. */
  #errorOf(failure: CallFailure, waited: number, sentBefore: boolean, last: KnownAddress | null, cause: unknown): unknown {
    switch (failure.code) {
      case 'opening': {
        // The time was over before an opening began, so the last attempt is what failed last.
        if (failure.error === null && last === null && cause !== null) {
          return cause;
        }
        const where = last === null ? 'No server' : addressText(last);
        return (
          failure.error ??
          new MnemicConnectionError(
            `${where} did not open a connection within the ${this.#timers.selectMs} ms to find a server.`,
            'timeout',
            cause === null ? undefined : { cause },
          )
        );
      }
      case 'credentials':
      case 'certificate':
      case 'connectRefused':
      case 'connectBusy':
        return failure.error;
      case 'closed':
        return new MnemicConnectionError('The client was closed.', 'pool-closed', { outcome: 'not-sent' });
      case 'after':
        return new TypeError("The position given as 'after' is of another server group or database, or is no position. Nothing was sent.");
      case 'last':
        return cause;
      default:
        return new MnemicNoServerError(failure.code, waited, this.view(), !sentBefore, cause);
    }
  }
}

/** Waits until the call's answer changes or its caller gives up. */
async function waitFor(caller: Caller, signal: AbortSignal | undefined): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<undefined>();
  const wake = (): void => {
    resolve(undefined);
  };
  caller.wake = wake;
  signal?.addEventListener('abort', wake, { once: true });
  try {
    signal?.throwIfAborted();
    await promise;
    signal?.throwIfAborted();
  } finally {
    caller.wake = null;
    signal?.removeEventListener('abort', wake);
  }
}
