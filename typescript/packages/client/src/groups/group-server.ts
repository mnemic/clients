// SPDX-License-Identifier: Apache-2.0
// What a client keeps of one server of a group, and of one call that asks for a server: facts alone, which `rules.ts` decides by.
import { addressKey, addressText, type ServerAddress } from '../protocol/address.ts';
import type { GroupMember, ServerReport } from '../protocol/server-group.ts';
import type { Reads } from '../client/url.ts';

/** What a client may do with a server (server-groups.md#states): only an `Up` one gets new work. */
export type ServerState = 'New' | 'Up' | 'Suspect' | 'Down' | 'Refused';

/** An address a server was given or told at. */
export interface KnownAddress extends ServerAddress {
  readonly key: string;
  /** Whether the application gave it, rather than a list alone. */
  readonly given: boolean;
}

/** An address as the rules know it. */
export function knownAddress(address: ServerAddress, given: boolean): KnownAddress {
  return { host: address.host, port: address.port, key: addressKey(address), given };
}

/** Why a client cannot use a server that answered: it refused the user, its certificate is not trusted, or it is of another group. */
export type Refusal = 'credentials' | 'certificate' | 'group';

/** A server's last failure, with the time the client learned of it. */
export interface ServerFailure {
  readonly refusal: Refusal | null;
  /** The error the connection failed with, `null` for a server of another group. */
  readonly error: unknown;
  readonly at: number;
}

export class GroupServer {
  /** The order the client learned of its servers in. */
  readonly order: number;
  /** The name its own reports, or the list, give it; `null` while nobody named it. */
  id: string | null = null;
  /** The given addresses that led to it, in the order found, and after them the one the list names. Never empty. */
  addresses: KnownAddress[] = [];
  /** The address in use, the one that answered last. */
  address: KnownAddress;
  state: ServerState = 'New';
  /** Its newest report, and that report's place among all reports accepted. */
  report: ServerReport | null = null;
  reportedAs = 0;
  /** The place, among all reports accepted, of the one that began the claim to take writes it makes now. */
  claimedAs = 0;
  /**
   * The start its last report that named it was of, every start the client heard of that none replaced, in the order it heard of them,
   * and the last four another replaced.
   */
  start: string | null = null;
  starts: readonly string[] = [];
  replacedStarts: readonly string[] = [];
  /** Whether a server of the client's group ever answered as this one. */
  answered = false;
  /** The number of the check that runs, `null` while none does. */
  check: number | null = null;
  checkBegan: number = Number.NEGATIVE_INFINITY;
  /** Where that check, or the last one, asks it. */
  checkedAt: KnownAddress | null = null;
  checkDue: number | null = null;
  /** What the wait before the check after the next failure is, before the draw. */
  step = 0;
  /** When its watch sends its next Ping, `null` while it has no watch. */
  pingDue: number | null = null;
  roundTripMs: number | null = null;
  inUse = 0;
  failure: ServerFailure | null = null;
  /** When it last answered anything, by which a client without watches doubts what it knows. */
  heard: number = Number.NEGATIVE_INFINITY;
  /** Without watches: whether it kept a check or a call waiting for longer than the next check waits, and answered nothing since. */
  silent = false;
  /** Whether the pool may hold idle connections to it, and connections to it that carry calls on to another. */
  pooled = false;
  carries = false;
  /** The server this one turned out to be, once the client forgot it for that. */
  became: GroupServer | null = null;
  gone = false;

  constructor(order: number, address: KnownAddress) {
    this.order = order;
    this.addresses = [address];
    this.address = address;
  }

  /** Its name, or its address while nobody named it. */
  get name(): string {
    return this.id ?? addressText(this.address);
  }

  /** Whether it says itself, and is believed, that it takes writes in `epoch`. */
  claims(epoch: bigint): boolean {
    return this.state === 'Up' && this.report?.takesWrites === true && this.report.epoch === epoch;
  }

  /** It answered something at `now`. */
  answers(now: number): void {
    this.heard = now;
    this.silent = false;
  }

  at(key: string): KnownAddress | undefined {
    return this.addresses.find((address) => address.key === key);
  }
}

/** What a call asks for a server to do. */
export interface CallAsk {
  /** Where a declared read goes, `null` for everything that is none. */
  readonly reads: Exclude<Reads, 'writable'> | null;
  /** How old the data of a declared read may be, `null` for current data. */
  readonly stalenessMs: number | null;
  /** The position a declared read must have reached, as text. */
  readonly after: string | null;
  readonly database: string;
}

/**
 * Why the rules ended a call without a server, or the `cause` of an opening they ended it with. With `last` its time is over while a
 * server fits that its work failed on: it fails with what ended its last attempt.
 */
export type CallFailure =
  | {
      readonly code:
        'NO_WRITABLE_SERVER' | 'NO_READABLE_SERVER' | 'NO_SERVER_ANSWERED' | 'SERVERS_NOT_ONE_GROUP' | 'last' | 'after' | 'closed';
    }
  | OpeningFailure;

/** What an opening failed with: its server refused the user, or the `Connect` for good or for now, or could not be reached or trusted. */
export interface OpeningFailure {
  readonly code: 'opening' | 'credentials' | 'certificate' | 'connectRefused' | 'connectBusy';
  readonly error: unknown;
}

/** What a call holds now: a server and the address to open there, `through` when that server is to carry it on, or a wait, or an end. */
export type CallAnswer =
  { readonly server: GroupServer; readonly address: KnownAddress; readonly through: boolean } | 'wait' | { readonly failure: CallFailure };

/**
 * What the attempts of a call's work came to that ended before it (server-groups.md#how-often-it-is-sent-again): how many count, and the
 * time and the pause the next one goes on with.
 */
export interface AttemptsMade {
  /** How many ended in a conflict or for a lack of resources, the only ones whose number is bounded. */
  readonly counted: number;
  /** How many in a row ended since their server changed or went away, a row that one which counts ends. */
  readonly changed: number;
  /** When the time that row has is over, `null` outside of one. */
  readonly until: number | null;
  /** How many in a row, the last among them, wrote nothing. */
  readonly unwritten: number;
  /** The time to choose a server that the next one shares with one that wrote nothing, `null` when it has its own. */
  readonly shared: { readonly deadline: number; readonly startedAgain: boolean } | null;
  /** Until when none of the servers the work failed on is asked, `null` for no pause, or for one that holds for every server. */
  readonly pausedUntil: number | null;
}

export const NONE_MADE: AttemptsMade = { counted: 0, changed: 0, until: null, unwritten: 0, shared: null, pausedUntil: null };

/** One call, or one attempt of it, from its question for a server until it has a connection. */
export class GroupCall {
  readonly ask: CallAsk;
  /** Two numbers from 0 up to 1, not included, by which it is given one of several servers that fit. */
  readonly draw: readonly [number, number];
  /** The servers its work already failed on, which count only when no other fits. */
  readonly failedOn: Set<GroupServer>;
  /** The servers that did not carry it on, each asked once. */
  readonly didNotCarry: Set<GroupServer> = new Set<GroupServer>();
  readonly began: number;
  deadline: number;
  /** What the attempts before it came to, and once its own ended, what the next one goes on from. */
  attempts: AttemptsMade = NONE_MADE;
  /** Whether an attempt ended on the connection it got, on which another may have followed. */
  attempted = false;
  answer: CallAnswer | null = null;
  /** Whether its server took writes when it was given, and whether losing that already started its time again. */
  givenAsWritable = false;
  startedAgain = false;
  /** Whether a server that only reads refused its user, after which only the one that takes writes will do. */
  refusedUser = false;
  /** The servers that only read and refused what its `Connect` asks for good, each asked once. */
  readonly declinedBy: Set<GroupServer> = new Set<GroupServer>();
  /** What the first server that refused the user or the `Connect` for good said. */
  refusal: OpeningFailure | null = null;
  /**
   * Until when each server is left alone that its work failed on or that refused its `Connect` for now, the last step of the waits for
   * such a refusal, and what the last one said.
   */
  readonly pausedOn: Map<GroupServer, number> = new Map<GroupServer, number>();
  pauseStep = 0;
  busy: OpeningFailure | null = null;
  /** What its last opening failed with, a refusal for good left out. */
  opening: { readonly error: unknown } | null = null;

  constructor(ask: CallAsk, draw: readonly [number, number], failedOn: Iterable<GroupServer>, now: number, deadline: number) {
    this.ask = ask;
    this.draw = draw;
    this.failedOn = new Set(failedOn);
    this.began = now;
    this.deadline = deadline;
  }

  /** The server it was given, `null` while it waits. */
  get given(): Exclude<CallAnswer, string | { failure: CallFailure }> | null {
    return this.answer !== null && typeof this.answer === 'object' && 'server' in this.answer ? this.answer : null;
  }

  /** Whether it may go to the server that takes writes alone: it declares no read, or a server that only reads refused its user. */
  get onlyWritable(): boolean {
    return this.ask.reads === null || this.refusedUser;
  }
}

/** The entry of a list that names a server, `undefined` when it names it nowhere. */
export function memberOf(list: readonly GroupMember[], id: string | null): GroupMember | undefined {
  return id === null ? undefined : list.find((member) => member.id === id);
}
