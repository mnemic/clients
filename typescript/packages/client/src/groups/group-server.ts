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
  /** The start its last report that named it was of, and the last four starts another replaced. */
  start: string | null = null;
  replacedStarts: readonly string[] = [];
  /** Whether a server of the client's group ever answered as this one. */
  answered = false;
  /** The number of the check that runs, `null` while none does. */
  check: number | null = null;
  checkBegan = Number.NEGATIVE_INFINITY;
  checkDue: number | null = null;
  /** What the wait before the check after the next failure is, before the draw. */
  step = 0;
  /** When its watch sends its next Ping, `null` while it has no watch. */
  pingDue: number | null = null;
  roundTripMs: number | null = null;
  inUse = 0;
  failure: ServerFailure | null = null;
  /** When it last answered anything, by which a client without watches doubts what it knows. */
  heard = Number.NEGATIVE_INFINITY;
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

/** Why the rules ended a call without a server, or the `cause` of an opening they ended it with. */
export type CallFailure =
  | { readonly code: 'NO_WRITABLE_SERVER' | 'NO_READABLE_SERVER' | 'NO_SERVER_ANSWERED' | 'SERVERS_NOT_ONE_GROUP' | 'after' | 'closed' }
  | { readonly code: 'opening' | 'credentials' | 'certificate'; readonly error: unknown };

/** What a call holds now: a server and the address to open there, `through` when that server is to carry it on, or a wait, or an end. */
export type CallAnswer =
  { readonly server: GroupServer; readonly address: KnownAddress; readonly through: boolean } | 'wait' | { readonly failure: CallFailure };

/** One call, or one attempt of it, from its question for a server until it has a connection. */
export class GroupCall {
  readonly ask: CallAsk;
  /** Two numbers from 0 up to 1, not included, by which it is given one of several servers that fit. */
  readonly draw: readonly [number, number];
  /** The servers its work already failed on, which count only when no other fits. */
  readonly failedOn: Set<GroupServer>;
  /** The servers that did not carry it on, each asked once. */
  readonly didNotCarry = new Set<GroupServer>();
  readonly began: number;
  deadline: number;
  answer: CallAnswer | null = null;
  /** Whether its server took writes when it was given, and whether losing that already started its time again. */
  givenAsWritable = false;
  startedAgain = false;
  /** The refusal of its user by a server that only reads, after which only the one that takes writes will do. */
  refusedUser: { readonly error: unknown } | null = null;
  /** The servers that only read and refused what its `Connect` asks, each asked once, and what the first of them said. */
  readonly declinedBy = new Set<GroupServer>();
  declined: { readonly error: unknown } | null = null;
  /** What its last opening failed with. */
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
    return this.ask.reads === null || this.refusedUser !== null;
  }

  /** Whether it may go to the server that takes writes at all. */
  get mayWrite(): boolean {
    return this.onlyWritable || this.declined !== null || this.ask.reads !== 'read-only';
  }
}

/** The entry of a list that names a server, `undefined` when it names it nowhere. */
export function memberOf(list: readonly GroupMember[], id: string | null): GroupMember | undefined {
  return id === null ? undefined : list.find((member) => member.id === id);
}
