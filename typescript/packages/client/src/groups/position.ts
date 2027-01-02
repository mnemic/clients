// SPDX-License-Identifier: Apache-2.0
// Positions (server-groups.md#own-writes): their text, which an application passes on, and what a pool remembers of its own writes.
import { lowerAscii } from '../protocol/address.ts';

const MAX_POSITION = 9_223_372_036_854_775_807n;

/** What a moment is later than the one before it where the clock gives both the same time, in milliseconds. */
const NEXT_MOMENT_MS = 2 ** -10;

let lastMoment = 0;

/**
 * The time now, later than every moment given before. The clock of a Worker stands still while it computes, and a read sent right after the
 * loss of a write was known has to be told from one sent before it.
 */
export function moment(): number {
  lastMoment = Math.max(performance.now(), lastMoment + NEXT_MOMENT_MS);
  return lastMoment;
}

/** A position of one database of one group. */
export interface Position {
  /** The group's identity, a GUID in lower case. */
  readonly group: string;
  readonly value: bigint;
  readonly database: string;
}

/** Reads a position's text strictly, `null` for any other text. */
export function parsePosition(text: string): Position | null {
  const parts = /^([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}):(0|[1-9][0-9]{0,18}):(.+)$/su.exec(text);
  const [, group = '', digits = '0', database = ''] = parts ?? [];
  const value = BigInt(digits);
  return parts === null || !/[^0-]/u.test(group) || value > MAX_POSITION ? null : { group, value, database };
}

export function positionText({ group, value, database }: Position): string {
  return `${group}:${value}:${database}`;
}

/** Whether two names are one database's: they differ at most in the case of ASCII letters. */
export function sameDatabase(a: string, b: string): boolean {
  return lowerAscii(a) === lowerAscii(b);
}

interface Known {
  highest: bigint;
  /** When the client learned that the position of a write is unknown, `null` once a current answer covered it. */
  lostAt: number | null;
}

/** The highest position each database's answers reported, and whether a write of unknown position is above it. */
export class OwnWrites {
  readonly #databases = new Map<string, Known>();
  #forgotAt = Number.NEGATIVE_INFINITY;

  #of(database: string): Known {
    const key = lowerAscii(database);
    let known = this.#databases.get(key);
    if (known === undefined) {
      known = { highest: -1n, lostAt: null };
      this.#databases.set(key, known);
    }
    return known;
  }

  /** Takes the position of an answer to a statement sent at `sentAt`, unless the positions were forgotten since. */
  answered(database: string, value: bigint, current: boolean, sentAt: number): void {
    if (sentAt < this.#forgotAt) {
      return;
    }
    const known = this.#of(database);
    known.highest = value > known.highest ? value : known.highest;
    // An answer to a statement under way when the loss was learned may not cover the lost write.
    if (current && known.lostAt !== null && sentAt > known.lostAt) {
      known.lostAt = null;
    }
  }

  lost(database: string, now: number): void {
    this.#of(database).lostAt = now;
  }

  forget(now: number): void {
    this.#databases.clear();
    this.#forgotAt = now;
  }

  /** The highest position known, -1 for none, or `null` when a write of unknown position is above it. */
  highest(database: string): bigint | null {
    const known = this.#databases.get(lowerAscii(database));
    return known === undefined ? -1n : known.lostAt === null ? known.highest : null;
  }

  /** The highest position known whether or not a write is lost, `null` for none, as the application reads it. */
  position(database: string): bigint | null {
    const highest = this.#databases.get(lowerAscii(database))?.highest ?? -1n;
    return highest < 0n ? null : highest;
  }
}
