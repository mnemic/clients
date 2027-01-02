// SPDX-License-Identifier: Apache-2.0
// How the application says which of several servers its work goes to (server-groups.md#options-in-each-language), in the URL, in the
// options and for one call.
import type { CallAsk } from '../groups/group-server.ts';
import { GROUP_TIMERS, type GroupTimers } from '../groups/timers.ts';
import { addressKey, type ServerAddress } from '../protocol/address.ts';
import { MAX_STALENESS_MS } from '../protocol/client-frames.ts';
import type { QueryOptions } from './results.ts';
import { groupOf, isReads, readAddresses, type ConnectionUrl, type Reads } from './url.ts';

/** Which of several servers that hold the same data a client works with; a URL gives each of them too, and one in both must agree. */
export interface ServerOptions {
  /**
   * The addresses of the servers, each `host` or `host:port` as a URL writes it. They are where the client begins: one that answers
   * tells it of the others.
   */
  readonly addresses?: readonly string[];
  /** Where a query goes, `writable` by default: every other value makes it a declared read, which a server that only reads can answer. */
  readonly reads?: Reads;
  /** How many milliseconds the data of a declared read may be behind, from 1 to 3,600,000; without it the data is current. */
  readonly stalenessMs?: number;
  /** Stays on the one address given, whatever its group; `false` by default. */
  readonly direct?: boolean;
  /** The only server group accepted, a GUID; without it the client keeps the first it finds. */
  readonly group?: string;
  /** The most milliseconds a call waits for a server that fits, opening its connection included; 15,000 by default. */
  readonly selectTimeoutMs?: number;
}

/** How one statement of a pool runs. */
export interface RequestOptions extends QueryOptions {
  /**
   * Where this call goes. For `query`, in place of the client's own setting; a statement run with `execute` is a declared read only when
   * its call says so here. The server refuses a declared read that writes.
   */
  readonly reads?: Reads;
  /** How many milliseconds the data of this declared read may be behind, in place of the client's own setting. */
  readonly stalenessMs?: number;
  /** A position another client gave, which this declared read's data has reached. */
  readonly after?: string;
}

/** The servers a client was given and what it was told of them, resolved. */
export interface ServerSettings {
  readonly addresses: readonly ServerAddress[];
  readonly reads: Reads;
  readonly stalenessMs: number | null;
  readonly direct: boolean;
  readonly group: string | null;
  readonly timers: GroupTimers;
  readonly watches: boolean;
}

/** What a URL and an option both give must be the same in both. */
function agreed<T>(name: string, named: T | null, own: T | undefined, same: (a: T, b: T) => boolean = Object.is): T | null {
  if (named !== null && own !== undefined && !same(named, own)) {
    throw new TypeError(`The connection URL and the options both give '${name}', and not the same; give it once, or the same in both.`);
  }
  return named ?? own ?? null;
}

/** Checks a `reads` of the options or of a call. */
function checkReads(reads: Reads | undefined): Reads | undefined {
  if (reads !== undefined && !isReads(reads)) {
    throw new TypeError("'reads' is one of 'writable', 'prefer-writable', 'read-only', 'prefer-read-only' and 'nearest'.");
  }
  return reads;
}

function checkStaleness(stalenessMs: number | undefined): number | undefined {
  if (stalenessMs !== undefined && (!Number.isInteger(stalenessMs) || stalenessMs < 1 || stalenessMs > MAX_STALENESS_MS)) {
    throw new RangeError(`stalenessMs must be an integer number of milliseconds from 1 to ${MAX_STALENESS_MS}.`);
  }
  return stalenessMs;
}

function sameAddresses(a: readonly ServerAddress[], b: readonly ServerAddress[]): boolean {
  const keys = new Set(a.map(addressKey));
  return a.length === b.length && b.every((address) => keys.has(addressKey(address)));
}

/** Joins what the URL and the options say of the servers; `timers` and `watches` are the runtime's. */
export function resolveServers(
  target: ConnectionUrl,
  options: ServerOptions,
  timers: GroupTimers = GROUP_TIMERS,
  watches = true,
): ServerSettings {
  const own = options.addresses === undefined ? undefined : readAddresses(options.addresses);
  const addresses = agreed<readonly ServerAddress[]>('addresses', target.addresses, own, sameAddresses) ?? target.addresses;
  const reads = agreed('reads', target.reads, checkReads(options.reads)) ?? 'writable';
  const stalenessMs = agreed('stalenessMs', target.stalenessMs, checkStaleness(options.stalenessMs));
  const direct = agreed('direct', target.direct, options.direct) ?? false;
  if (direct && addresses.length > 1) {
    throw new TypeError("'direct' stays on one address, and several were given.");
  }
  const only = options.group === undefined ? undefined : groupOf(options.group);
  if (only === null) {
    throw new TypeError("'group' is no GUID in the form xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx, or is all zero.");
  }
  const selectMs = options.selectTimeoutMs ?? timers.selectMs;
  return {
    addresses,
    reads,
    stalenessMs,
    direct,
    group: agreed('group', target.group, only),
    timers: selectMs === timers.selectMs ? timers : { ...timers, selectMs },
    watches,
  };
}

/** Whether a single connection opens at its one address as it always did, since nothing says how to choose a server. */
export function isPlain({ addresses, reads, direct, group }: ServerSettings): boolean {
  return addresses.length === 1 && reads === 'writable' && !direct && group === null;
}

/** What a call asks for a server to do: a declared read by its options, before the client's own, or `reads` for what is none. */
export function askOf(
  { reads, stalenessMs }: Pick<ServerSettings, 'reads' | 'stalenessMs'>,
  database: string,
  options: Pick<RequestOptions, 'reads' | 'stalenessMs' | 'after'> | undefined,
): CallAsk {
  const chosen = checkReads(options?.reads) ?? reads;
  const after: unknown = options?.after;
  if (after !== undefined && typeof after !== 'string') {
    throw new TypeError("'after' is the text of a position.");
  }
  return {
    reads: chosen === 'writable' ? null : chosen,
    stalenessMs: checkStaleness(options?.stalenessMs) ?? stalenessMs,
    after: after ?? null,
    database,
  };
}
