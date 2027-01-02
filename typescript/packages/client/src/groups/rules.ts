// SPDX-License-Identifier: Apache-2.0
// What a client knows of the servers of a group, and what it does with that (server-groups.md#the-rules), without I/O, clock, timer
// or randomness of its own: an event goes in with its time, and `take()` hands out the decisions, in order. An event only changes
// facts; `#settle` then works out everything that follows from the facts as a whole, so no rule depends on which event came last.
import { addressKey, addressText, type ServerAddress } from '../protocol/address.ts';
import type { GroupMember, ServerReport } from '../protocol/server-group.ts';
import {
  GroupCall,
  GroupServer,
  knownAddress,
  memberOf,
  NONE_MADE,
  type CallAnswer,
  type CallAsk,
  type CallFailure,
  type KnownAddress,
  type OpeningFailure,
  type Refusal,
  type ServerState,
} from './group-server.ts';
import { OwnWrites, parsePosition, positionText, sameDatabase } from './position.ts';
import type { AnotherAttempt } from './sent-again.ts';
import { GROUP_TIMERS, type GroupTimers } from './timers.ts';

/** What the application set, and what the rules are given in place of what they must not have. */
export interface GroupOptions {
  readonly given: readonly ServerAddress[];
  /** Stays on the one address given, whatever its group. */
  readonly direct?: boolean;
  /** The only group accepted, a GUID in lower case. */
  readonly group?: string | null;
  readonly ownWrites?: boolean;
  /** Whether servers are trusted by fingerprint, and so by the one the list names for each too. */
  readonly trustsFingerprints?: boolean;
  /** Whether the client works in the background; `false` in a runtime where it runs only while a call does. */
  readonly watches?: boolean;
  readonly timers?: GroupTimers;
  /** Draws a number from 0 up to 1, not included. */
  readonly random: () => number;
}

/** Where a connection was opened: for which server, at which of its addresses, by which check, and whether to be carried on. */
export interface Route {
  readonly server: GroupServer;
  readonly address: KnownAddress;
  /** The number of the check that opened it, `null` for a connection of the pool. */
  readonly check: number | null;
  /** Whether its `Connect` did not ask for `ServedHere`, so that its server carries it on to another. */
  readonly through: boolean;
}

/** What the pool does, in the order the rules decided it. */
export type Decision =
  /** Opens the server's watch at the address, in place of any it has. */
  | { readonly do: 'check'; readonly server: GroupServer; readonly address: KnownAddress; readonly check: number }
  /** Gives up the server's check, which runs still and which no call needs any more. */
  | { readonly do: 'closeCheck'; readonly server: GroupServer }
  /** Sends a Ping on the server's watch. */
  | { readonly do: 'ping'; readonly server: GroupServer }
  /** Sends a Ping on every connection to the server that awaits an answer. */
  | { readonly do: 'probe'; readonly server: GroupServer }
  /** Does both, with the short time for a sign of life, since another server took over from this one. */
  | { readonly do: 'probeShort'; readonly server: GroupServer }
  | { readonly do: 'closeIdle'; readonly server: GroupServer }
  /** Closes the connections the server carries on to another once they are given back, the idle ones now. */
  | { readonly do: 'closeCarrying'; readonly server: GroupServer }
  /** Closes the server's watch and idle connections, which the client knows no more. */
  | { readonly do: 'forget'; readonly server: GroupServer }
  /** Tells the call its answer, or its next one, which takes the place of the one before. */
  | { readonly do: 'answer'; readonly call: GroupCall; readonly answer: CallAnswer }
  /** Tells the application that what it can see of the servers changed. */
  | { readonly do: 'changed' };

export type GroupState = 'Finding' | 'Single' | 'Following' | 'Split';

/** What a declared read is sent with, `null` for a statement sent without the Read flag. */
export type Bounds = { readonly maxStalenessMs: number; readonly minPosition: bigint } | null;

/** What the application can see of one server. */
export interface ServerView {
  /** The server's name in its group, `null` while none is known. */
  readonly id: string | null;
  readonly host: string;
  readonly port: number;
  readonly state: ServerState;
  /** Whether it is the server writes go to now. */
  readonly takesWrites: boolean;
  readonly epoch: bigint | null;
  /** How many milliseconds its data is behind at most, `null` when that is unknown. */
  readonly stalenessMs: number | null;
  /** Why it takes no writes, a stable code, or empty. */
  readonly reason: string;
  readonly roundTripMs: number | null;
  /** What it last failed with, `null` while it never did. */
  readonly lastFailure: { readonly error: unknown; readonly at: number } | null;
}

const MOST_REPLACED_STARTS = 4;

export class GroupRules {
  readonly #options: GroupOptions;
  readonly #timers: GroupTimers;
  readonly #watches: boolean;
  readonly #servers: GroupServer[] = [];
  readonly #calls = new Set<GroupCall>();
  /** The given addresses where a server of the client's group answered once, and those whose last answer told of another or of none. */
  readonly #ofTheGroup = new Set<string>();
  readonly #ofAnother = new Set<string>();
  readonly #ownWrites = new OwnWrites();
  readonly #decisions: Decision[] = [];
  #now = 0;
  /** The client's group, once a server told of it. */
  #group: string | null = null;
  #single = false;
  #epoch = -1n;
  #list: { readonly revision: string; readonly servers: readonly GroupMember[] } | null = null;
  /** Since when the group seems to have started again, and since when no server that is up has the list. */
  #anotherEpochSince: number | null = null;
  #listUnsaidSince: number | null = null;
  #writable: GroupServer | null = null;
  /** The server that took writes last and the epoch it did in, until another is known to have taken over. */
  #tookWrites: { readonly server: GroupServer; readonly epoch: bigint } | null = null;
  #learned = 0;
  #reports = 0;
  #checks = 0;
  #seen = '';
  #closed = false;

  constructor(options: GroupOptions) {
    this.#options = options;
    this.#timers = options.timers ?? GROUP_TIMERS;
    this.#watches = options.watches !== false;
    for (const address of options.given) {
      this.#learn(knownAddress(address, true));
    }
    this.#seen = this.#visible();
  }

  // ---- What the client knows now

  get state(): GroupState {
    if (this.#options.direct === true) {
      return 'Single';
    }
    if (this.#ofAnother.size > 0) {
      return 'Split';
    }
    return this.#group !== null ? 'Following' : this.#single ? 'Single' : 'Finding';
  }

  /** The identity of the client's group, `null` until a server told of it. */
  get group(): string | null {
    return this.#group;
  }

  /** The highest epoch of any report accepted, or the one the group started again from; -1 for none. */
  get epoch(): bigint {
    return this.#epoch;
  }

  get servers(): readonly GroupServer[] {
    return this.#servers;
  }

  /** The server a write goes to now, `null` when there is none. */
  get writable(): GroupServer | null {
    return this.#writable;
  }

  /** Whether the client works as with any single server: each call opens the one address itself, and nothing runs between calls. */
  get alone(): boolean {
    return this.#options.direct === true || (this.#options.given.length === 1 && this.#group === null && this.#ofAnother.size === 0);
  }

  /** The fingerprint of the list the client trusts for a server, `null` for none. */
  trusts(server: GroupServer): string | null {
    return this.#options.trustsFingerprints === true ? (this.#member(server)?.fingerprint ?? null) : null;
  }

  /** The pool's position of a database as text, `null` while it knows none. */
  position(database: string): string | null {
    const value = this.#ownWrites.position(database);
    return this.#group === null || value === null ? null : positionText({ group: this.#group, value, database });
  }

  /** The servers as the application sees them. */
  view(): readonly ServerView[] {
    return this.#servers.map((server) => ({
      id: server.id,
      host: server.address.host,
      port: server.address.port,
      state: server.state,
      takesWrites: server === this.#writable,
      epoch: server.report?.epoch ?? null,
      stalenessMs: server.report?.stalenessMs ?? null,
      reason: server.report?.reason ?? '',
      roundTripMs: server.roundTripMs,
      lastFailure: server.failure,
    }));
  }

  /** What a call would be sent with now: a server that told of no group is sent no declared read. */
  bounds(call: Pick<GroupCall, 'ask'>): Bounds {
    const { reads, stalenessMs, after, database } = call.ask;
    if (reads === null || this.#group === null) {
      return null;
    }
    const own = this.#options.ownWrites === false ? -1n : this.#ownWrites.highest(database);
    if (stalenessMs === null || own === null) {
      return { maxStalenessMs: 0, minPosition: -1n };
    }
    const least = after === null ? -1n : (parsePosition(after)?.value ?? -1n);
    return { maxStalenessMs: stalenessMs, minPosition: own > least ? own : least };
  }

  /** When the next timer is due, `null` while none runs. The caller then calls `advance`. */
  get due(): number | null {
    const times: (number | null)[] = [this.#anotherEpochDue(), this.#listDue()];
    for (const server of this.#servers) {
      times.push(server.pingDue);
    }
    const from = this.#mayCheckFrom();
    for (const { checkDue } of this.#toCheck()) {
      times.push(checkDue === null ? null : Math.max(checkDue, from));
    }
    if (!this.alone) {
      for (const call of this.#calls) {
        times.push(call.deadline, ...call.pausedOn.values());
      }
    }
    const least = Math.min(...times.filter((time) => time !== null));
    return least === Number.POSITIVE_INFINITY ? null : least;
  }

  /** The decisions since the last call, in order. */
  take(): Decision[] {
    return this.#decisions.splice(0);
  }

  // ---- Events

  /** Acts on every timer due by now, each at its own time. */
  advance(now: number): void {
    for (let due = this.due; due !== null && due <= now && !this.#closed; due = this.due) {
      this.#now = Math.max(this.#now, due);
      for (const server of this.#servers) {
        if (server.pingDue !== null && server.pingDue <= this.#now) {
          this.#ping(server);
        }
      }
      this.#settle();
    }
    this.#now = Math.max(this.#now, now);
  }

  /** The application makes its first call: several given addresses are checked at once. */
  start(now: number): void {
    this.advance(now);
    this.#settle();
  }

  /**
   * A call asks for a server. It holds its answer, which later decisions may replace until `left`. With `goesOnFrom` it is the next attempt
   * of the work of that call, whose end `attemptEnded` was told of.
   */
  choose(
    now: number,
    ask: CallAsk,
    draw: readonly [number, number],
    failedOn: Iterable<GroupServer> = [],
    goesOnFrom: GroupCall | null = null,
  ): GroupCall {
    this.advance(now);
    const attempts = goesOnFrom?.attempts ?? NONE_MADE;
    // A row of attempts has one time, which no move starts again.
    const time =
      attempts.until === null
        ? (attempts.shared ?? { deadline: now + this.#timers.selectMs, startedAgain: false })
        : { deadline: attempts.until, startedAgain: true };
    const call = new GroupCall(ask, draw, [...failedOn, ...(goesOnFrom?.failedOn ?? [])].map(isNow), now, time.deadline);
    call.startedAgain = time.startedAgain;
    call.attempts = attempts;
    if (attempts.pausedUntil !== null && attempts.pausedUntil > now) {
      for (const server of call.failedOn) {
        call.pausedOn.set(server, attempts.pausedUntil);
      }
    }
    if (this.#closed) {
      this.#end(call, { code: 'closed' });
      return call;
    }
    this.#doubt();
    this.#calls.add(call);
    this.#settle();
    return call;
  }

  /**
   * The client has no connection left to a server that is up, and without a watch it hears nothing of it: it is asked again. Tell it only
   * while a call waits.
   */
  unheard(now: number, server: GroupServer): void {
    this.advance(now);
    if (!this.#closed && !this.alone && !server.gone && server.state === 'Up' && server.check === null && server.checkDue === null) {
      this.#checkSoon(server);
    }
    this.#settle();
  }

  /** A call has its connection, or its caller gave up. */
  left(now: number, call: GroupCall): void {
    this.advance(now);
    this.#calls.delete(call);
    this.#settle();
  }

  /**
   * A server told a report, or in a Connect-Ok none, `null`. Returns the server the connection belongs to now, `null` when it is of no
   * use: it is no server of the client's, or a second watch.
   */
  report(now: number, route: Route, report: ServerReport | null): GroupServer | null {
    this.advance(now);
    const server = isNow(route.server);
    // Another server may have written what comes back over a connection that is carried on.
    if (this.#closed || server.gone || route.through) {
      return this.#closed || server.gone ? null : server;
    }
    const byCheck = route.check !== null;
    if (byCheck) {
      if (server.check !== route.check) {
        return null;
      }
      server.check = null;
    }
    server.silent = false;
    const answered = this.#answered(server, route.address, report, byCheck);
    this.#settle();
    return answered;
  }

  /** A statement was answered on a connection to the server. */
  answer(now: number, of: GroupServer): void {
    this.advance(now);
    isNow(of).answers(now);
  }

  /** A watch measured a round trip. */
  pong(now: number, of: GroupServer, roundTripMs: number): void {
    this.advance(now);
    const server = isNow(of);
    server.answers(now);
    server.roundTripMs = server.roundTripMs === null ? roundTripMs : server.roundTripMs * 0.8 + roundTripMs * 0.2;
    this.#settle();
  }

  inUse(of: GroupServer, connections: number): void {
    isNow(of).inUse = connections;
  }

  /** A connection could not be opened: a check's, or the one for `call`, which chooses again. */
  notOpened(now: number, route: Route, error: unknown, call: GroupCall | null = null): void {
    this.advance(now);
    const server = isNow(route.server);
    if (call !== null) {
      call.opening = { error };
      if (!this.#endedAlone(call, { code: 'opening', error }) && !this.#didNotCarry(call, route, server)) {
        this.#failedOn(call, server);
        this.#suspect(server, error);
      }
    } else if (this.#checked(server, route)) {
      this.#endUnanswered(server);
      this.#notReached(server, route.address, error);
    }
    this.#settle();
  }

  /** The server refused the user, or its certificate is not trusted, on a check's connection or the one for `call`. */
  refused(now: number, route: Route, refusal: 'credentials' | 'certificate', error: unknown, call: GroupCall | null = null): void {
    this.advance(now);
    const server = isNow(route.server);
    if (call !== null) {
      if (this.#endedAlone(call, { code: refusal, error }) || this.#didNotCarry(call, route, server)) {
        this.#settle();
        return;
      }
      this.#failedOn(call, server);
      if (refusal === 'credentials') {
        this.#refusedFor(call, server, { code: refusal, error });
        call.refusedUser = true;
      }
    }
    if (!this.alone && !server.gone && (route.check === null || this.#checked(server, route))) {
      this.#cannotUse(server, route.address, refusal, error, route.check !== null);
    }
    this.#settle();
  }

  /**
   * Without watches, a server kept a call waiting for as long as the next check waits: the connection opened for `call` is not open yet,
   * or, without a call, an idle one answered no Ping. The server may only be slow, so an opening goes on as the server's check, whose
   * number is returned, `null` when nobody needs the opening any more.
   */
  silent(now: number, route: Route, error: unknown, call: GroupCall | null = null): number | null {
    this.advance(now);
    const server = isNow(route.server);
    if (this.#watches || this.#closed || this.alone || server.gone || server.state !== 'Up') {
      return null;
    }
    server.silent = true;
    const goesOn = call !== null && server.check === null;
    if (goesOn) {
      server.check = ++this.#checks;
      server.checkBegan = this.#now - this.#timers.nextCheckMs;
      server.checkedAt = route.address;
      server.checkDue = null;
    }
    const { check } = server;
    this.#suspect(server, error);
    this.#settle();
    return goesOn ? check : null;
  }

  /**
   * The server refused what the `Connect` for `call` asks, such as a database it does not have, for good and not for its user. That says
   * nothing of the server. The one that takes writes has the last word, while one that only reads may not have yet what was made a moment
   * ago.
   */
  declined(now: number, route: Route, error: unknown, call: GroupCall): void {
    this.advance(now);
    const server = isNow(route.server);
    const failure: OpeningFailure = { code: 'connectRefused', error };
    if (!this.#endedAlone(call, failure) && !this.#didNotCarry(call, route, server)) {
      server.answers(this.#now);
      this.#failedOn(call, server);
      this.#refusedFor(call, server, failure);
      call.declinedBy.add(server);
    }
    this.#settle();
  }

  /**
   * The server refused a `Connect` for now, a check's or the one for `call`, as when its places are taken. That says nothing of the server:
   * the call asks another, or the same one again after a pause, and a server that is up stays so and has its watch later.
   */
  busy(now: number, route: Route, error: unknown, call: GroupCall | null = null): void {
    this.advance(now);
    const server = isNow(route.server);
    if (call !== null) {
      const failure: OpeningFailure = { code: 'connectBusy', error };
      if (!this.#endedAlone(call, failure) && !this.#didNotCarry(call, route, server)) {
        const { pauseFirstMs, pauseMostMs } = this.#timers;
        server.answers(this.#now);
        call.opening = { error };
        call.busy = failure;
        call.pauseStep = call.pauseStep === 0 ? pauseFirstMs : Math.min(call.pauseStep * 2, pauseMostMs);
        call.pausedOn.set(server, this.#now + this.#drawn(call.pauseStep));
        this.#failedOn(call, server);
      }
    } else if (this.#checked(server, route)) {
      server.answers(this.#now);
      if (server.state === 'Up') {
        server.check = null;
        this.#checkLater(server, server.step > 0);
      } else {
        this.#notReached(server, route.address, error);
      }
    }
    this.#settle();
  }

  /** A connection ended in use, or read that its session ended. */
  ended(now: number, of: GroupServer, error: unknown): void {
    this.advance(now);
    if (!this.alone) {
      this.#suspect(isNow(of), error);
    }
    this.#settle();
  }

  /** The server's watch is gone: it answered no Ping in time, `failed`, or it ended while idle, which is no failure. */
  watchEnded(now: number, of: GroupServer, failed: boolean, error: unknown = null): void {
    this.advance(now);
    const server = isNow(of);
    server.pingDue = null;
    if (failed) {
      this.#suspect(server, error);
    }
    this.#settle();
  }

  /** An answer from the database carried its position, to a statement sent at `sentAt`. */
  positioned(now: number, database: string, value: bigint, current: boolean, sentAt: number): void {
    this.advance(now);
    this.#ownWrites.answered(database, value, current, sentAt);
  }

  /** The client learned, at the moment `at`, that it does not know the position of a write. */
  positionLost(now: number, database: string, at: number = now): void {
    this.advance(now);
    this.#ownWrites.lost(database, at);
  }

  /**
   * An attempt ended of the work of a call that had its connection, and `next` follows. Returns the pause before the next one, or `null` when
   * nothing is sent again: after `most` attempts that ended in a conflict or for a lack of resources, or when the time is over that a row of
   * attempts has whose server changed or went away. With `most` 1 the work never runs again. After `again` the caller waits the pause out.
   * After any other it chooses at once, going on from this call, since the pause then holds for the servers the work failed on alone, and the
   * moment another one fits is not to be slept through.
   */
  attemptEnded(now: number, call: GroupCall, next: AnotherAttempt, most: number = this.#timers.attempts): number | null {
    this.advance(now);
    const before = call.attempts;
    // An attempt that stayed on the connection of the one before chose no server, so its call's time to choose is long over.
    const stayed = call.attempted;
    call.attempted = true;
    if (next !== 'again' && call.given !== null) {
      call.failedOn.add(isNow(call.given.server));
    }
    switch (next) {
      case 'again': {
        const counted = before.counted + 1;
        if (counted >= most) {
          return null;
        }
        call.attempts = { ...NONE_MADE, counted };
        return this.#pause(counted);
      }
      case 'changed': {
        const until = before.until ?? now + this.#timers.selectMs;
        if (most === 1 || until <= now) {
          return null;
        }
        const changed = before.changed + 1;
        const pauseMs = this.#pause(changed);
        call.attempts = { ...NONE_MADE, counted: before.counted, changed, until, pausedUntil: now + pauseMs };
        return pauseMs;
      }
      case 'uncounted': {
        // Its connection may only have been idle for too long. A server that ends each session as it begins is signed in to after pauses.
        const pauseMs = before.unwritten === 0 ? 0 : this.#pause(before.unwritten);
        const shared = stayed ? null : { deadline: call.deadline, startedAgain: call.startedAgain };
        call.attempts = { ...before, unwritten: before.unwritten + 1, shared, pausedUntil: now + pauseMs };
        return pauseMs;
      }
      case 'onWritable':
        call.attempts = { ...before, unwritten: 0, shared: null, pausedUntil: null };
        return 0;
    }
  }

  /** The pause after the `attempt`th of its kind, in whole milliseconds. */
  #pause(attempt: number): number {
    const { pauseFirstMs, pauseMostMs } = this.#timers;
    return Math.floor(this.#options.random() * Math.min(pauseMostMs, pauseFirstMs * 2 ** (attempt - 1)));
  }

  /** The application closes the pool, and nothing that comes later changes anything. */
  close(now: number): void {
    this.advance(now);
    if (this.#closed) {
      return;
    }
    this.#closed = true;
    for (const call of this.#calls) {
      this.#end(call, { code: 'closed' });
    }
    for (const server of this.#servers) {
      this.#closeIdle(server);
      server.gone = true;
      server.check = server.checkDue = server.pingDue = null;
      this.#decisions.push({ do: 'forget', server });
    }
  }

  // ---- What an event changes

  #learn(address: KnownAddress, id: string | null = null): GroupServer {
    const server = new GroupServer(this.#learned++, address);
    server.id = id;
    this.#servers.push(server);
    return server;
  }

  #member(server: GroupServer): GroupMember | undefined {
    return this.#list === null ? undefined : memberOf(this.#list.servers, server.id);
  }

  #named(id: string | null): GroupServer | undefined {
    return id === null ? undefined : this.#servers.find((server) => server.id === id);
  }

  /** Takes what a server told, or that it told of no group. */
  #answered(expected: GroupServer, address: KnownAddress, report: ServerReport | null, byCheck: boolean): GroupServer | null {
    const accepted = this.#group ?? this.#options.group ?? null;
    if (report === null && accepted === null && this.#options.given.length === 1) {
      this.#single = true;
      expected.state = 'Up';
      return expected;
    }
    if (report === null || (accepted !== null && report.groupId !== accepted)) {
      if (report !== null && !byCheck && !isNewer(expected, report)) {
        // What an earlier start still tells counts no more, whatever its group.
        return expected;
      }
      if (this.#options.direct === true) {
        if ((this.#options.group ?? null) === null) {
          expected.state = 'Up';
          return expected;
        }
        for (const call of this.#calls) {
          this.#end(call, { code: 'SERVERS_NOT_ONE_GROUP' });
        }
        return null;
      }
      // Though the list names the address too: which group the client follows depends on who answered first, and the outcome must not.
      if (address.given && !this.#ofTheGroup.has(address.key) && !expected.answered) {
        this.#ofAnother.add(address.key);
      }
      this.#cannotUse(expected, address, 'group', null, byCheck);
      return null;
    }
    this.#group = report.groupId;
    if (this.#options.direct === true) {
      if (isNewer(expected, report)) {
        this.#keep(expected, report);
        expected.id = report.self?.id ?? expected.id;
      }
      expected.state = 'Up';
      return expected;
    }
    const server = this.#identify(expected, address, report);
    if (server === null) {
      const error = new Error(`Another server than ${expected.name} answered at ${addressText(address)}.`);
      if (byCheck) {
        this.#notReached(expected, address, error);
      } else if (expected.at(address.key) !== undefined) {
        // One the server has left meanwhile may be anyone's, which says nothing of the server.
        this.#suspect(expected, error);
      }
      return null;
    }
    // A given address belongs to the server that answered there last, though this connection was opened for another.
    const holder = this.#servers.find((other) => other.at(address.key)?.given === true);
    if (holder !== undefined && holder !== server) {
      this.#moveAddress(holder, { ...address, given: true }, server);
    }
    server.answered = true;
    server.heard = this.#now;
    server.address = server.at(address.key) ?? server.address;
    if (holder !== undefined) {
      this.#ofTheGroup.add(address.key);
    }
    this.#reaches(server);
    const newer = isNewer(server, report);
    if (newer) {
      this.#keep(server, report);
    }
    if (byCheck || (newer && server.state !== 'Refused')) {
      server.state = 'Up';
      server.step = 0;
      server.pooled = true;
    }
    if (newer || byCheck) {
      this.#take(server, newer);
    }
    this.#askTheOneBefore(server);
    if (!byCheck) {
      return server;
    }
    // Another check of it that runs, at another address, is of no use now.
    server.check = server.checkDue = null;
    if (server.pingDue !== null) {
      return null;
    }
    if (this.#watches) {
      this.#ping(server);
    }
    return server;
  }

  /**
   * When a report names another server as taking writes, in a higher epoch than the one that took them before did, that one is asked
   * whether it still answers: it may have frozen or been cut off, and what is under way there would otherwise wait for the next Ping of
   * its watch. When `teller` is that one itself, it has just answered.
   */
  #askTheOneBefore(teller: GroupServer): void {
    if (this.#tookWrites === null || this.#epoch <= this.#tookWrites.epoch) {
      return;
    }
    const before = isNow(this.#tookWrites.server);
    const next = this.#namedWritable();
    if (next === null || next === before) {
      return;
    }
    this.#tookWrites = null;
    if (teller !== before && (before.state === 'Up' || before.state === 'Suspect')) {
      this.#decisions.push({ do: 'probeShort', server: before });
    }
  }

  /** The server that wrote a report read where `expected` was reached, `null` when a list alone gave the address and another answered. */
  #identify(expected: GroupServer, address: KnownAddress, report: ServerReport): GroupServer | null {
    const self = report.self?.id ?? null;
    if (self === expected.id) {
      return expected;
    }
    if (self === null) {
      const wouldNameItself = this.#member(expected) !== undefined || memberOf(report.servers, expected.id) !== undefined;
      if (!wouldNameItself || expected.start === report.instance) {
        return expected;
      }
    }
    const known = this.#named(self);
    if (expected.id === null && known === undefined) {
      expected.id = self;
      return expected;
    }
    if (!address.given) {
      return null;
    }
    const holder = this.#servers.find((server) => server.at(address.key)?.given === true);
    return known ?? (self === null && holder?.id === null ? holder : this.#learn(address, self));
  }

  /** A server that answers for the group is reached, so none of its addresses splits the group, whatever another one tells there. */
  #reaches(server: GroupServer): void {
    if (server.answered) {
      for (const { key } of server.addresses) {
        this.#ofAnother.delete(key);
      }
    }
  }

  /** The given address leads to `to` from now on, and no longer to `from`. */
  #moveAddress(from: GroupServer, address: KnownAddress, to: GroupServer): void {
    from.addresses = from.addresses.filter(({ key }) => key !== address.key);
    this.#give(to, address);
    const member = this.#member(from);
    if (from.addresses.length > 0) {
      from.address = from.addresses[0] ?? from.address;
    } else if (member === undefined) {
      this.#forget(from, to);
    } else {
      // The list names the same address for it: whoever answers there now, it is not this one, which nobody reaches until it does.
      from.addresses = [knownAddress(member, false)];
      from.address = from.addresses[0] ?? from.address;
      this.#suspect(from, new Error(`Another server than ${from.name} answered at ${addressText(address)}.`));
    }
  }

  /** Has a server reached by a given address too, which comes before the one the list tells. */
  #give(server: GroupServer, address: KnownAddress): void {
    const others = server.addresses.filter(({ key }) => key !== address.key);
    server.addresses = [...others.filter(({ given }) => given), address, ...others.filter(({ given }) => !given)];
    server.address = server.at(server.address.key) ?? address;
  }

  #forget(server: GroupServer, became: GroupServer | null): void {
    server.gone = true;
    server.became = became;
    server.check = server.checkDue = server.pingDue = null;
    this.#servers.splice(this.#servers.indexOf(server), 1);
    this.#decisions.push({ do: 'forget', server });
  }

  #keep(server: GroupServer, report: ServerReport): void {
    const last = server.report;
    this.#reports++;
    if (report.takesWrites && !(last?.takesWrites === true && last.epoch === report.epoch)) {
      server.claimedAs = this.#reports;
    }
    const starts = server.starts.includes(report.instance) ? server.starts : [...server.starts, report.instance];
    if (report.self === null) {
      // It may be another server's, so it replaces no start of this one.
      server.starts = starts.slice(-MOST_REPLACED_STARTS);
    } else {
      // One heard of after it may run already, though it named nobody yet.
      const place = starts.indexOf(report.instance);
      server.replacedStarts = [...server.replacedStarts, ...starts.slice(0, place)].slice(-MOST_REPLACED_STARTS);
      server.starts = starts.slice(place);
      server.start = report.instance;
    }
    server.report = report;
    server.reportedAs = this.#reports;
  }

  /** Takes a server's last report into the epoch and the list: one just told, or one a check brought back. */
  #take(server: GroupServer, newer: boolean): void {
    const { report } = server;
    if (report === null) {
      return;
    }
    this.#epoch = report.epoch > this.#epoch ? report.epoch : this.#epoch;
    if (this.#list === null || report.revision > this.#list.revision) {
      this.#follow(report);
    }
    const named = this.#named(report.writable?.id ?? null);
    if (newer && report.epoch === this.#epoch && named?.state === 'Down') {
      this.#checkAnew(named);
    }
  }

  /** Follows the server list of a report, in place of the one before. */
  #follow({ revision, servers }: ServerReport): void {
    const listed = this.#servers.filter((server) => this.#member(server) !== undefined);
    this.#list = { revision, servers };
    for (const member of servers) {
      const told = knownAddress(member, false);
      let server = this.#named(member.id);
      const unnamed = this.#servers.find(({ id, addresses }) => id === null && addresses.some(({ key }) => key === told.key));
      if (unnamed !== undefined && server === undefined) {
        unnamed.id = member.id;
        server = unnamed;
      } else if (unnamed !== undefined && server !== undefined) {
        for (const address of unnamed.addresses) {
          this.#give(server, address);
        }
        this.#forget(unnamed, server);
        if (server.state !== 'Up') {
          server.address = server.addresses[0] ?? server.address;
          this.#checkAnew(server);
        }
      }
      if (server === undefined) {
        this.#learn(told, member.id);
        continue;
      }
      this.#tell(server, told);
      this.#reaches(server);
      if (server.report?.self === null) {
        // Taken for it while no list named it, whoever answered last may be another server.
        this.#checkAnew(server);
      }
    }
    for (const server of listed) {
      if (this.#member(server) !== undefined || server.gone) {
        continue;
      }
      const given = server.addresses.filter((address) => address.given);
      if (given.length === 0) {
        this.#forget(server, null);
        continue;
      }
      server.addresses = given;
      server.address = server.at(server.address.key) ?? given[0] ?? server.address;
      this.#closeIdle(server);
    }
  }

  /** The list names an address for a server the client knows, in place of the one it named before. */
  #tell(server: GroupServer, told: KnownAddress): void {
    const known = server.at(told.key);
    const moved = known === undefined && server.addresses.some(({ given }) => !given);
    server.addresses = server.addresses.filter(({ given, key }) => given || key === told.key);
    if (known === undefined) {
      server.addresses.push(told);
    }
    const first = server.addresses[0] ?? told;
    if (moved && server.state !== 'Up') {
      server.address = first;
      this.#checkAnew(server);
    } else {
      server.address = server.at(server.address.key) ?? first;
    }
  }

  /** A server that worked failed: it gets no new work, and is checked at once. */
  #suspect(server: GroupServer, error: unknown): void {
    if (this.#closed || server.gone || server.state !== 'Up') {
      return;
    }
    server.failure = { refusal: null, error, at: this.#now };
    server.state = 'Suspect';
    server.pingDue = null;
    this.#decisions.push({ do: 'probe', server });
    this.#checkSoon(server);
  }

  /** A check could not reach the server. */
  #notReached(server: GroupServer, address: KnownAddress, error: unknown): void {
    server.check = null;
    this.#ofAnother.delete(address.key);
    this.#turnFrom(server, address);
    if (server.state === 'Up') {
      this.#suspect(server, error);
      return;
    }
    const again = server.state === 'Down' && server.step > 0;
    this.#leave(server, 'Down', { refusal: null, error, at: this.#now });
    this.#checkLater(server, again);
  }

  /** Has the server checked after a wait, twice as long as the last one when it is `again`. */
  #checkLater(server: GroupServer, again: boolean): void {
    const { downFirstMs, downMostMs } = this.#timers;
    server.step = again ? Math.min(server.step * 2, downMostMs) : downFirstMs;
    server.checkDue = this.#withGap(server, this.#now + this.#drawn(server.step));
  }

  /** From half of a step to the whole of it, so that clients spread apart. */
  #drawn(step: number): number {
    return step * (0.5 + this.#options.random() / 2);
  }

  /** A server answered and is none the client can use. */
  #cannotUse(server: GroupServer, address: KnownAddress, refusal: Refusal, error: unknown, byCheck: boolean): void {
    if (refusal !== 'group') {
      this.#ofAnother.delete(address.key);
    }
    this.#turnFrom(server, address);
    server.answers(this.#now);
    if (!byCheck && server.state === 'Refused' && server.failure?.refusal === refusal) {
      // Said again on another connection, it puts off no check.
      return;
    }
    server.check = null;
    server.step = 0;
    this.#leave(server, 'Refused', { refusal, error, at: this.#now });
    server.checkDue = this.#now + this.#timers.refusedMs;
  }

  #leave(server: GroupServer, state: ServerState, failure: GroupServer['failure']): void {
    server.state = state;
    server.failure = failure;
    server.pingDue = null;
    server.roundTripMs = null;
    this.#closeIdle(server);
    server.pooled = false;
  }

  #closeIdle(server: GroupServer): void {
    if (server.pooled) {
      this.#decisions.push({ do: 'closeIdle', server });
    }
  }

  /** Has the server asked at the address after the one that failed, unless it answered at another one since. */
  #turnFrom(server: GroupServer, failed: KnownAddress): void {
    if (server.address.key === failed.key) {
      const place = server.addresses.findIndex(({ key }) => key === failed.key);
      server.address = server.addresses[(place + 1) % server.addresses.length] ?? server.address;
    }
  }

  // ---- Checks

  #withGap(server: GroupServer, at: number): number {
    return Math.max(at, server.checkBegan + this.#timers.checkGapMs);
  }

  /** Has the server checked at once, which leaves the gap between two checks of it. */
  #checkSoon(server: GroupServer): void {
    if (server.check === null) {
      server.checkDue = Math.min(server.checkDue ?? Number.POSITIVE_INFINITY, this.#withGap(server, this.#now));
    }
  }

  #checkAnew(server: GroupServer): void {
    server.step = 0;
    this.#checkSoon(server);
  }

  #ping(server: GroupServer): void {
    this.#decisions.push({ do: 'ping', server });
    server.pingDue = this.#now + this.#timers.heartbeatMs;
  }

  /**
   * The servers whose check is to begin once its time has come: with watches all. Without, all while a call waits, and only the one
   * named as taking writes while another carries a call on, which could go there directly.
   */
  #toCheck(): GroupServer[] {
    const idle = this.#servers.filter(({ check, checkDue }) => check === null && checkDue !== null);
    if (this.#watches || this.#someoneWaits()) {
      return idle;
    }
    const carried = [...this.#calls].some(({ given }) => given?.through === true);
    const named = carried ? this.#namedWritable() : null;
    return idle.filter((server) => server === named);
  }

  /** From when on a check may begin: at any time with watches, and without once each check that runs has had its time alone. */
  #mayCheckFrom(): number {
    const running = this.#watches ? [] : this.#servers.filter(({ check }) => check !== null);
    return Math.max(Number.NEGATIVE_INFINITY, ...running.map(({ checkBegan }) => checkBegan + this.#timers.nextCheckMs));
  }

  /**
   * Begins every check that is due. Without watches it is one, the silent servers last and before them the one named first, and those
   * that run end with the last call that has no connection.
   */
  #check(): void {
    if (!this.#watches && this.#calls.size === 0) {
      this.#closeChecks();
      return;
    }
    if (this.#mayCheckFrom() > this.#now) {
      return;
    }
    const due = this.#toCheck().filter(({ checkDue }) => checkDue !== null && checkDue <= this.#now);
    if (!this.#watches) {
      const named = this.#namedWritable();
      const place = (server: GroupServer): number => (server.silent ? 2 : 0) + (server === named ? 0 : 1);
      due.sort((a, b) => place(a) - place(b) || a.order - b.order).splice(1);
    }
    for (const server of due) {
      this.#begin(server);
    }
  }

  /** Without watches: no call needs a server any more, so nothing runs on. A check closed here says nothing of its server. */
  #closeChecks(): void {
    for (const server of this.#servers) {
      if (server.check !== null) {
        this.#decisions.push({ do: 'closeCheck', server });
        this.#endUnanswered(server);
        server.check = null;
        if (server.state !== 'Up') {
          this.#checkSoon(server);
        }
      }
    }
  }

  /**
   * The check of a server ends without an answer. Without watches, one that had its time alone leaves the server silent, and the next
   * asks it at another of its addresses, where it has one.
   */
  #endUnanswered(server: GroupServer): void {
    if (!this.#watches && server.checkedAt !== null && this.#now - server.checkBegan >= this.#timers.nextCheckMs) {
      server.silent = true;
      this.#turnFrom(server, server.checkedAt);
    }
  }

  #begin(server: GroupServer): void {
    server.check = ++this.#checks;
    server.checkBegan = this.#now;
    server.checkedAt = server.address;
    server.checkDue = null;
    server.pingDue = null;
    this.#decisions.push({ do: 'check', server, address: server.address, check: server.check });
  }

  /** Without watches, what a server said counts for one heartbeat, a refusal too: the call that comes later has it checked. */
  #doubt(): void {
    if (this.#watches || this.alone) {
      return;
    }
    for (const server of this.#servers) {
      if ((server.state === 'Up' || server.state === 'Refused') && this.#now - server.heard >= this.#timers.heartbeatMs) {
        server.state = 'New';
        server.checkDue = null;
        for (const { key } of server.addresses) {
          this.#ofAnother.delete(key);
        }
      }
    }
  }

  // ---- What follows from the facts

  #settle(): void {
    if (this.#closed) {
      return;
    }
    if (!this.alone) {
      this.#startAgain();
      this.#believe();
      if (this.#watches && this.#writable !== null) {
        this.#tookWrites = { server: this.#writable, epoch: this.#epoch };
      }
      for (const server of this.#servers) {
        // A server that has neither a watch nor a check to come is checked too, whatever took its watch away.
        const watched = this.#watches ? server.pingDue !== null : server.state === 'Up';
        if (!watched && server.check === null && server.checkDue === null) {
          this.#checkSoon(server);
        }
      }
    } else if (this.#options.direct !== true) {
      // Nothing runs between calls, also when a group was split until its one address stopped answering.
      for (const server of this.#servers) {
        server.state = server.state === 'Up' ? 'Up' : 'New';
        server.checkDue = null;
      }
    }
    this.#answerCalls();
    if (!this.alone) {
      this.#check();
    }
    const visible = this.#visible();
    if (visible !== this.#seen) {
      this.#seen = visible;
      this.#decisions.push({ do: 'changed' });
    }
  }

  /** The reports of the servers that are up. */
  #speaking(): (GroupServer & { readonly report: ServerReport })[] {
    return this.#servers.filter((server): server is GroupServer & { readonly report: ServerReport } => {
      return server.state === 'Up' && server.report !== null;
    });
  }

  /**
   * The epoch the group seems to have started again from: a server that takes writes says it, below the highest one known, and none
   * that is up says a higher one. A server that only reads may be cut off from the others, so it shows nothing by itself.
   */
  #anotherEpoch(): bigint | null {
    let said = -1n;
    for (const { report } of this.#speaking()) {
      said = report.epoch > said ? report.epoch : said;
    }
    return said >= 0n && said < this.#epoch && this.#servers.some((server) => server.claims(said)) ? said : null;
  }

  #anotherEpochDue(): number | null {
    return this.#anotherEpochSince === null || this.#anotherEpoch() === null
      ? null
      : this.#anotherEpochSince + 2 * this.#timers.heartbeatMs;
  }

  #listDue(): number | null {
    return this.#listUnsaidSince === null || this.#speaking().length === 0 ? null : this.#listUnsaidSince + 2 * this.#timers.heartbeatMs;
  }

  /** Starts the epoch or the list again once they are said by nobody for two heartbeats, and notes since when that is so. */
  #startAgain(): void {
    const speaking = this.#speaking();
    if (speaking.length === 0) {
      // Without watches a server is up only shortly after a call, and what it said then still counts.
      if (this.#watches) {
        this.#anotherEpochSince = this.#listUnsaidSince = null;
      }
      return;
    }
    const epoch = this.#anotherEpoch();
    if (epoch !== null) {
      this.#anotherEpochSince ??= this.#now;
    } else if (this.#watches || speaking.some(({ report }) => report.epoch === this.#epoch)) {
      this.#anotherEpochSince = null;
    }
    const list = this.#list?.revision;
    this.#listUnsaidSince = speaking.some(({ report }) => report.revision === list) ? null : (this.#listUnsaidSince ?? this.#now);
    const epochDue = this.#anotherEpochDue();
    const listDue = this.#listDue();
    const newest = (servers: readonly { readonly report: ServerReport }[]): ServerReport | undefined =>
      servers.map(({ report }) => report).sort((a, b) => (a.revision < b.revision ? 1 : a.revision > b.revision ? -1 : 0))[0];
    let again: ServerReport | undefined;
    if (epoch !== null && epochDue !== null && epochDue <= this.#now) {
      this.#epoch = epoch;
      this.#ownWrites.forget(this.#now);
      again = newest(speaking.filter(({ report }) => report.epoch === epoch));
    } else if (listDue !== null && listDue <= this.#now) {
      again = newest(speaking);
    }
    if (again !== undefined) {
      this.#anotherEpochSince = this.#listUnsaidSince = null;
      this.#follow(again);
      this.#startAgain();
    }
  }

  /** Believes the server that says itself that it takes writes in the highest epoch: the one believed before, or the first to say so. */
  #believe(): void {
    const claiming = this.#servers.filter((server) => server.claims(this.#epoch)).sort((a, b) => a.claimedAs - b.claimedAs);
    this.#writable = claiming.find((server) => server === this.#writable) ?? claiming[0] ?? null;
    if (this.#writable !== null) {
      for (const server of this.#servers) {
        if (server.carries) {
          server.carries = false;
          this.#decisions.push({ do: 'closeCarrying', server });
        }
      }
    }
  }

  /** The server the newest report of the highest epoch names as the one that takes writes. */
  #namedWritable(): GroupServer | null {
    let newest: GroupServer | null = null;
    for (const server of this.#servers) {
      if (server.report?.epoch === this.#epoch && (newest === null || server.reportedAs > newest.reportedAs)) {
        newest = server;
      }
    }
    return this.#named(newest?.report?.writable?.id ?? null) ?? null;
  }

  /** What the application can see, as text: a round trip is no change of it. */
  #visible(): string {
    const servers = this.#servers.map((server) => {
      const { id, address, state, report } = server;
      const seen = [report?.epoch.toString(), report?.stalenessMs, report?.reason, server === this.#writable];
      return [id, address.key, state, ...seen];
    });
    return JSON.stringify([this.state, this.#group, servers]);
  }

  // ---- Calls

  #someoneWaits(): boolean {
    for (const call of this.#calls) {
      if (call.answer === 'wait') {
        return true;
      }
    }
    return false;
  }

  #tellCall(call: GroupCall, answer: CallAnswer): void {
    call.answer = answer;
    this.#decisions.push({ do: 'answer', call, answer });
  }

  #end(call: GroupCall, failure: CallFailure): void {
    this.#calls.delete(call);
    this.#tellCall(call, { failure });
  }

  /** The call chooses anew at the next `#settle`; it had a server, so a wait is told to it as something new. */
  #again(call: GroupCall): void {
    if (this.#calls.has(call)) {
      call.answer = null;
    }
  }

  /** Has a call choose anew that failed on a server, which it then goes to only when no other fits. */
  #failedOn(call: GroupCall, server: GroupServer): void {
    call.failedOn.add(server);
    this.#again(call);
  }

  /** With one address and no group, a failure to open it is the failure of its call alone; after closing it is nobody's. */
  #endedAlone(call: GroupCall, failure: OpeningFailure): boolean {
    if (this.alone && this.#calls.has(call)) {
      this.#end(call, failure);
    }
    return this.alone || this.#closed;
  }

  /** Whether a check that failed is the one that runs. */
  #checked(server: GroupServer, { check }: Route): boolean {
    return !this.#closed && !server.gone && check !== null && server.check === check;
  }

  /** Notes that a server refused a call for good. The word of the one that takes writes is the last, and for a write every one's is. */
  #refusedFor(call: GroupCall, server: GroupServer, failure: OpeningFailure): void {
    call.refusal ??= failure;
    if ((call.onlyWritable || server === this.#writable) && this.#calls.has(call)) {
      this.#end(call, failure);
    }
  }

  /** Notes that a server did not carry a call on, which says nothing of the server. */
  #didNotCarry(call: GroupCall, { through }: Route, server: GroupServer): boolean {
    if (through) {
      call.didNotCarry.add(server);
      this.#again(call);
    }
    return through;
  }

  #answerCalls(): void {
    for (const call of [...this.#calls]) {
      const { after, database } = call.ask;
      // The group a position is of is known only once a server told of it.
      const position = after === null ? null : parsePosition(after);
      const group = this.#group ?? this.#options.group ?? null;
      const known = group !== null || this.#single;
      if (after !== null && (position === null || !sameDatabase(position.database, database) || (known && position.group !== group))) {
        this.#end(call, { code: 'after' });
        continue;
      }
      if (this.alone) {
        const [server] = this.#servers;
        if (call.answer === null && server !== undefined) {
          this.#tellCall(call, { server, address: server.address, through: false });
        }
        continue;
      }
      this.#answerCall(call);
    }
  }

  #answerCall(call: GroupCall): void {
    const { given } = call;
    // What is over goes first, also of a call that has a server: it would stay due.
    for (const [server, until] of call.pausedOn) {
      if (until <= this.#now && this.#now < call.deadline) {
        call.pausedOn.delete(server);
      }
    }
    // Only a call that has its connection already runs on while the group is split.
    if (this.#ofAnother.size > 0) {
      this.#end(call, { code: 'SERVERS_NOT_ONE_GROUP' });
      return;
    }
    if (this.#servers.every(({ state }) => state === 'Refused')) {
      this.#end(call, call.refusal?.code === 'credentials' ? call.refusal : this.#latestRefusal());
      return;
    }
    if (given !== null) {
      const server = isNow(given.server);
      const address = server.at(given.address.key);
      if (!server.gone && address !== undefined && this.#stillFits(call, server, given.through)) {
        if (server === given.server || this.#now < call.deadline) {
          call.answer = { server, address, through: given.through };
        }
        this.#endInTime(call);
        return;
      }
      if (call.givenAsWritable && !call.startedAgain && this.#lostWrites(server)) {
        call.startedAgain = true;
        call.deadline = this.#now + this.#timers.selectMs;
      }
      call.answer = null;
    }
    if (this.#now >= call.deadline) {
      this.#endInTime(call);
      return;
    }
    const fitting = this.#fitting(call);
    const carriers = fitting.length > 0 ? [] : this.#carrying(call).filter((server) => !this.#isPaused(call, server));
    // Those the call already failed on go last, as any other server does.
    const fresh = carriers.filter((server) => !call.failedOn.has(server));
    const carrying = fresh.length > 0 ? fresh : carriers;
    if (fitting.length > 0 || carrying.length > 0) {
      const through = fitting.length === 0;
      const server = this.#draw(through ? carrying : fitting, call.draw);
      server.carries ||= through;
      call.givenAsWritable = server === this.#writable;
      this.#tellCall(call, { server, address: server.address, through });
      return;
    }
    if (call.answer !== 'wait') {
      const first = !this.#someoneWaits();
      this.#tellCall(call, 'wait');
      if (first) {
        for (const server of this.#servers.filter(({ state }) => state === 'Down')) {
          this.#checkAnew(server);
        }
      }
    }
  }

  /** Ends a call whose time to choose a server, its opening included, is over. */
  #endInTime(call: GroupCall): void {
    if (this.#now < call.deadline) {
      return;
    }
    if (call.given !== null) {
      this.#end(call, { code: 'opening', error: call.opening?.error ?? null });
    } else if (call.pausedOn.size > 0 && call.busy !== null) {
      this.#end(call, call.busy);
    } else if (this.#fitsAfterItsPause(call)) {
      this.#end(call, { code: 'last' });
    } else if (call.refusal !== null) {
      this.#end(call, call.refusal);
    } else if (this.#servers.some(({ state }) => state === 'Up')) {
      this.#end(call, { code: call.ask.reads === null ? 'NO_WRITABLE_SERVER' : 'NO_READABLE_SERVER' });
    } else {
      const refusal = this.#latestRefusal();
      this.#end(call, refusal.code === 'SERVERS_NOT_ONE_GROUP' ? { code: 'NO_SERVER_ANSWERED' } : refusal);
    }
  }

  /** Whether only the pause after its last attempt kept a call, whose time is over and that pause with it, from a server that fits. */
  #fitsAfterItsPause(call: GroupCall): boolean {
    if (call.pausedOn.size === 0) {
      return false;
    }
    call.pausedOn.clear();
    return this.#fitting(call).length > 0;
  }

  /** The latest refusal of the user or the certificate among the servers that are `Refused`, or that their groups are not one. */
  #latestRefusal(): CallFailure {
    let latest: { readonly code: 'credentials' | 'certificate'; readonly error: unknown; readonly at: number } | null = null;
    for (const { state, failure } of this.#servers) {
      if (
        state === 'Refused' &&
        failure !== null &&
        failure.refusal !== null &&
        failure.refusal !== 'group' &&
        (latest === null || failure.at >= latest.at)
      ) {
        latest = { code: failure.refusal, error: failure.error, at: failure.at };
      }
    }
    return latest === null ? { code: 'SERVERS_NOT_ONE_GROUP' } : { code: latest.code, error: latest.error };
  }

  /** Whether a server lost the right to take writes, which its own report or a higher epoch says, and not a failure. */
  #lostWrites({ report }: GroupServer): boolean {
    return report === null || !report.takesWrites || report.epoch < this.#epoch;
  }

  #serves(server: GroupServer, { ask }: GroupCall): boolean {
    const { report } = server;
    if (
      server.state !== 'Up' ||
      report === null ||
      report.takesWrites ||
      report.epoch !== this.#epoch ||
      this.#member(server) === undefined
    ) {
      return false;
    }
    if (ask.stalenessMs === null) {
      return report.servesCurrentReads;
    }
    const allowed = Math.max(ask.stalenessMs, this.#timers.staleFloorMs);
    return report.servesStaleReads && report.stalenessMs !== null && report.stalenessMs <= allowed;
  }

  #stillFits(call: GroupCall, server: GroupServer, through: boolean): boolean {
    if (through) {
      return this.#carrying(call).includes(server);
    }
    if (server === this.#writable) {
      return call.onlyWritable || call.ask.reads !== 'read-only' || call.declinedBy.size > 0;
    }
    return call.onlyWritable ? server.claims(this.#epoch) && this.#fitting(call).includes(server) : this.#serves(server, call);
  }

  /** The servers that only read and answer such a declared read, but for those that refused its `Connect` for good. */
  #readers(call: GroupCall): GroupServer[] {
    return this.#servers.filter((server) => this.#serves(server, call) && !call.declinedBy.has(server));
  }

  /** Whether a call may go to the server that takes writes: one that wants none of it only once each that only reads has refused it. */
  #mayWrite(call: GroupCall): boolean {
    return call.onlyWritable || call.ask.reads !== 'read-only' || (call.declinedBy.size > 0 && this.#readers(call).length === 0);
  }

  /** The servers a call may be given one of: those it did not fail on before the others, and none it is to leave alone for now. */
  #fitting(call: GroupCall): GroupServer[] {
    const failed = (server: GroupServer): boolean => call.failedOn.has(server);
    const ready = (server: GroupServer): boolean => !this.#isPaused(call, server);
    const writable = this.#writable;
    if (call.onlyWritable) {
      // Two that claim one epoch break the protocol: a call the one believed refused goes to the other.
      const others = this.#servers.filter((server) => server !== writable && server.claims(this.#epoch));
      const open = writable === null ? [] : [writable, ...others].filter(ready);
      return [open.find((server) => !failed(server)) ?? open[0]].filter((server) => server !== undefined);
    }
    const reads = call.ask.reads;
    const writer = writable !== null && ready(writable) && this.#mayWrite(call) ? [writable] : [];
    const readers = this.#readers(call).filter(ready);
    const fresh = readers.filter((server) => !failed(server));
    const freshWriter = writer.filter((server) => !failed(server));
    if (reads === 'prefer-writable') {
      return [freshWriter, fresh, writer, readers].find((servers) => servers.length > 0) ?? [];
    }
    // A read that failed on one server goes on to the one that takes writes, and to another that only reads only after it.
    const order =
      call.failedOn.size > 0
        ? [freshWriter, fresh, writer, readers]
        : reads === 'nearest'
          ? [[...fresh, ...freshWriter]]
          : [fresh, freshWriter];
    return order.find((servers) => servers.length > 0) ?? [];
  }

  /** Whether a call is to leave this server alone for now, on which its work failed or that refused its `Connect` for now. */
  #isPaused(call: GroupCall, server: GroupServer): boolean {
    return [...call.pausedOn.keys()].some((paused) => isNow(paused) === server);
  }

  /** The servers that may carry a call on to the one that takes writes, which is named and out of this client's reach. */
  #carrying(call: GroupCall): GroupServer[] {
    const named = this.#writable === null && this.#mayWrite(call) ? this.#namedWritable() : null;
    if (named === null || (named.state !== 'Down' && named.state !== 'Refused')) {
      return [];
    }
    return this.#servers.filter(
      (server) =>
        server.state === 'Up' &&
        server.report?.epoch === this.#epoch &&
        this.#member(server) !== undefined &&
        !call.didNotCarry.has(server),
    );
  }

  /** Draws two of the fastest servers and takes the less busy one. */
  #draw(servers: readonly GroupServer[], [x, y]: readonly [number, number]): GroupServer {
    const measured = servers.flatMap(({ roundTripMs }) => (roundTripMs === null ? [] : [roundTripMs]));
    const slowest = Math.min(...measured) + this.#timers.latencyWindowMs;
    const near = servers
      .filter(({ roundTripMs }) => roundTripMs === null || roundTripMs <= slowest)
      .sort((a, b) => compareText(a.name, b.name));
    const first = Math.floor(x * near.length);
    const second = Math.floor(y * (near.length - 1));
    const one = near[first];
    const other = near[second >= first ? second + 1 : second];
    if (one === undefined) {
      throw new RangeError(`The draw ${x} is not from 0 up to 1.`);
    }
    return other !== undefined && other.inUse < one.inUse ? other : one;
  }
}

/** The server a server is now, since one the client knew by an address alone may have turned out to be another it knew. */
export function isNow(server: GroupServer): GroupServer {
  let now = server;
  while (now.became !== null) {
    now = now.became;
  }
  return now;
}

/** Whether a report is newer than the last one accepted of its server (server-groups.md#when-reports-arrive). */
function isNewer({ report: last, replacedStarts }: GroupServer, report: ServerReport): boolean {
  if (last === null) {
    return true;
  }
  return !replacedStarts.includes(report.instance) && (last.instance !== report.instance || report.number > last.number);
}

/** Orders text by its code points, which is the order of its UTF-8 bytes, where the language's own order is that of UTF-16. */
function compareText(a: string, b: string): number {
  const other = b[Symbol.iterator]();
  for (const char of a) {
    const next = other.next();
    if (next.done === true) {
      return 1;
    }
    const difference = (char.codePointAt(0) ?? 0) - (next.value.codePointAt(0) ?? 0);
    if (difference !== 0) {
      return difference;
    }
  }
  return other.next().done === true ? 0 : -1;
}

/** The key of an address, for those who find a server by where it listens. */
export function serverAt(rules: GroupRules, address: ServerAddress): GroupServer | undefined {
  const key = addressKey(address);
  return rules.servers.find((server) => server.at(key)?.given === true) ?? rules.servers.find((server) => server.at(key) !== undefined);
}
