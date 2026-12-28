// SPDX-License-Identifier: Apache-2.0
// The servers a pool works with (server-groups.md#pools-and-watches): it carries out what the rules decide, in their order, with a
// watch for each server and one timer, and finds each call a server. The connections calls run on belong to the pool.
import { MnemicConnectionError, MnemicError, type ErrorClass } from '../errors.ts';
import type { CallAsk, CallFailure, GroupCall, GroupServer, KnownAddress, Refusal } from '../groups/group-server.ts';
import { GroupRules, type Decision, type GroupOptions, type Route, type ServerView as RulesView } from '../groups/rules.ts';
import { GROUP_TIMERS, type GroupTimers } from '../groups/timers.ts';
import { addressText } from '../protocol/address.ts';
import { Feature } from '../protocol/connect.ts';
import { trustedFingerprints } from '../transport/fingerprint.ts';
import type { TlsOptions, TransportFactory } from '../transport/transport.ts';
import { abortReason } from './abort.ts';
import { openConnection, unref, type Connection, type ConnectionSettings } from './connection.ts';

/** Where a call opens its connection; `through` when that server carries it on to the one that takes writes. */
export interface Given {
  readonly server: GroupServer;
  readonly address: KnownAddress;
  readonly through: boolean;
}

/** What the rules leave to the pool, which holds the connections calls run on. None of it may throw. */
export interface ServersHost {
  /** Sends a Ping on every connection to the server that awaits an answer. */
  probe(server: GroupServer): void;
  closeIdle(server: GroupServer): void;
  /** Closes the connections the server carries on to another once they are given back, the idle ones now. */
  closeCarrying(server: GroupServer): void;
  forget(server: GroupServer): void;
  /** A connection to the server turned out to be of no use any more. */
  retire(server: GroupServer, connection: Connection): void;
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
  /** The servers the work already failed on, which come last. */
  readonly failedOn?: Iterable<GroupServer>;
  /** The attempt before, when nothing of it was written, so that the two share one time to find a server. */
  readonly goesOnFrom?: GroupCall | null;
  /** Whether an earlier attempt may have reached a server, which the error then does not deny. */
  readonly sentBefore?: boolean;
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

  constructor(code: NoServerCode, waited: number, servers: readonly ServerView[], nothingSent: boolean) {
    const each = servers.map((server) => `${addressText(server)} ${condition(server)}`).join(', ');
    super(`${HEADS[code]}: ${each}. Waited ${Math.round(waited / 1_000)} s.${nothingSent ? ' Nothing was sent.' : ''}`);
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

/** Why the server refused the client, `null` when the connection failed for another reason. */
export function refusalOf(error: unknown): Exclude<Refusal, 'group'> | null {
  if (error instanceof MnemicError) {
    return error.code === 'AUTHENTICATION_FAILED' || error.code === 'INSUFFICIENT_PRIVILEGE' ? 'credentials' : null;
  }
  if (!(error instanceof MnemicConnectionError)) {
    return null;
  }
  if (error.reason === 'certificate-expired' || error.reason === 'certificate-fingerprint-mismatch') {
    return 'certificate';
  }
  const cause: unknown = error.reason === 'tls-failed' ? error.cause : null;
  return cause instanceof Error && 'code' in cause && UNTRUSTED.test(String(cause.code)) ? 'certificate' : null;
}

/** A server's own connection, or the check that opens it. */
interface Watch {
  server: GroupServer;
  readonly stop: AbortController;
  connection: Connection | null;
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
  settingsAt({ server, address: { host, port, given }, through }: Given): ConnectionSettings {
    const { target, tls, features } = this.#settings;
    return {
      ...this.#settings,
      target: { ...target, host, port },
      tls: tls === null ? null : this.#tlsAt(tls, server, given),
      features: through ? features : features | Feature.ServedHere,
    };
  }

  /** The name of the options holds for the addresses given alone, and the fingerprint the list names for its server alone. */
  #tlsAt({ serverName, ...tls }: TlsOptions, server: GroupServer, given: boolean): TlsOptions {
    const told = this.rules.trusts(server);
    return {
      ...tls,
      ...(serverName === undefined || !given ? {} : { serverName }),
      ...(told === null ? {} : { fingerprints: [...trustedFingerprints(tls), told] }),
    };
  }

  /**
   * Opens a connection that calls run on, and takes what its server tells of the group. The connection belongs to the server returned,
   * which may be another than the one asked for.
   */
  async open(given: Given, signal: AbortSignal | undefined): Promise<{ readonly connection: Connection; readonly server: GroupServer }> {
    const connection = await openConnection(this.settingsAt(given), signal);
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
      connection.onServerReport = (report) => {
        if (this.rules.report(performance.now(), { ...route, server }, report) !== server) {
          this.#host.retire(server, connection);
        }
        this.carryOut();
      };
    }
    return { connection, server };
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
    { ready, failedOn = [], goesOnFrom = null, sentBefore = false, signal }: FindOptions<T> = {},
  ): Promise<Found<T>> {
    signal?.throwIfAborted();
    const began = performance.now();
    if (!this.#started) {
      this.#started = true;
      this.rules.start(began);
    }
    const call = this.rules.choose(began, ask, [Math.random(), Math.random()], failedOn, goesOnFrom);
    const caller: Caller = { moved: null, wake: null };
    this.#callers.set(call, caller);
    this.carryOut();
    try {
      for (;;) {
        const { answer } = call;
        if (answer === null || answer === 'wait') {
          this.#waiting++;
          this.#setTimer();
          try {
            await waitFor(caller, signal);
          } finally {
            this.#waiting--;
          }
          continue;
        }
        if ('failure' in answer) {
          throw this.#errorOf(answer.failure, performance.now() - began, sentBefore);
        }
        const atHand = ready?.(answer) ?? null;
        if (atHand !== null) {
          return { value: atHand, server: call.given?.server ?? answer.server, call };
        }
        const moved = new AbortController();
        caller.moved = moved;
        let value: T;
        try {
          value = await open(answer, signal === undefined ? moved.signal : AbortSignal.any([moved.signal, signal]));
        } catch (error) {
          caller.moved = null;
          signal?.throwIfAborted();
          if (moved.signal.aborted || (error instanceof AnsweredElsewhere && call.answer !== answer)) {
            continue;
          }
          const route: Route = { ...answer, check: null };
          if (error instanceof MnemicError && refusalOf(error) === null) {
            this.rules.declined(performance.now(), route, error, call);
            this.carryOut();
          } else if (error instanceof MnemicConnectionError || error instanceof MnemicError) {
            this.#failed(route, error, call);
          } else {
            // A pool that is full, or an error of the program, which another server would not mend.
            throw error;
          }
          continue;
        }
        caller.moved = null;
        if (moved.signal.aborted || signal?.aborted === true) {
          discard(value);
          signal?.throwIfAborted();
          continue;
        }
        return { value, server: call.given?.server ?? answer.server, call };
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
      for (let decisions = this.rules.take(); decisions.length > 0; decisions = this.rules.take()) {
        for (const decision of decisions) {
          this.#act(decision);
        }
      }
    } finally {
      this.#carryingOut = false;
    }
    this.#setTimer();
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
        const watch: Watch = { server, stop: new AbortController(), connection: null };
        this.#open.set(server, watch);
        this.#run(this.#check(watch, { server, address, check, through: false }));
        break;
      }
      case 'ping': {
        const watch = this.#open.get(decision.server);
        const connection = watch?.connection ?? null;
        if (watch !== undefined && connection !== null) {
          this.#run(this.#ping(watch, connection));
        }
        break;
      }
      case 'forget': {
        const watch = this.#open.get(decision.server);
        if (watch !== undefined) {
          this.#end(watch);
        }
        this.#host.forget(decision.server);
        break;
      }
      case 'answer': {
        const caller = this.#callers.get(decision.call);
        caller?.moved?.abort();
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

  #failed(route: Route, error: unknown, call: GroupCall | null): void {
    const refusal = refusalOf(error);
    const now = performance.now();
    if (refusal === null) {
      this.rules.notOpened(now, route, error, call);
    } else {
      this.rules.refused(now, route, refusal, error, call);
    }
    this.carryOut();
  }

  /** Opens a watch, tells the rules what came of it, and stays with it until it ends. */
  async #check(watch: Watch, route: Route): Promise<void> {
    let connection: Connection;
    try {
      connection = await openConnection(this.#watchSettings(route), watch.stop.signal);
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

  async #ping(watch: Watch, connection: Connection): Promise<void> {
    const late = new MnemicConnectionError(`The server answered no Ping within ${this.#timers.pongMs} ms.`, 'timeout');
    const { promise, reject } = Promise.withResolvers<never>();
    const timer = unref(setTimeout(reject, this.#timers.pongMs, late));
    try {
      const roundTripMs = await Promise.race([connection.ping(), promise]);
      if (this.#open.get(watch.server) === watch) {
        this.rules.pong(performance.now(), watch.server, roundTripMs);
        this.carryOut();
      }
    } catch (error) {
      // A connection that ended is told of where it is waited for.
      if (error === late && this.#open.get(watch.server) === watch) {
        const { server } = watch;
        this.#end(watch);
        this.rules.watchEnded(performance.now(), server, true, late);
        this.carryOut();
      }
    } finally {
      clearTimeout(timer);
    }
  }

  /** A server-level connection, whose `Connect` is written within the time of a check and then has the server's own to be answered. */
  #watchSettings(route: Route): ConnectionSettings {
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
      target: { ...settings.target, database: '' },
      sessionParameters: [],
      features: Feature.SessionEnded | Feature.ServerGroup | Feature.ServedHere,
      connectTimeout: checkMs,
      tlsTimeout: checkMs,
      authenticationTimeout: signInMs,
      heartbeatInterval: 0,
      onStatementAnswered: null,
      transport: within,
    };
  }

  #errorOf(failure: CallFailure, waited: number, sentBefore: boolean): unknown {
    switch (failure.code) {
      case 'opening':
      case 'credentials':
      case 'certificate':
        return failure.error;
      case 'closed':
        return new MnemicConnectionError('The client was closed.', 'pool-closed', { outcome: 'not-sent' });
      case 'after':
        return new TypeError("The position given as 'after' is of another server group or database, or is no position. Nothing was sent.");
      default:
        return new MnemicNoServerError(failure.code, waited, this.view(), !sentBefore);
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
