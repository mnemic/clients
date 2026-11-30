// SPDX-License-Identifier: Apache-2.0
// The client converts to and from Temporal where the runtime has it, without requiring Temporal's types: a program whose
// TypeScript declares Temporal sees its own types in the signatures, and any other program sees the few members the client
// reads.

/** The members of a `Temporal.Instant` the client reads. */
export interface InstantLike {
  readonly epochNanoseconds: bigint;
}

/** The members of a `Temporal.ZonedDateTime` the client reads. */
export interface ZonedDateTimeLike {
  readonly epochNanoseconds: bigint;
  readonly offsetNanoseconds: number;
}

/** The members of a `Temporal.PlainDate` the client reads; only the ISO 8601 calendar converts. */
export interface PlainDateLike {
  readonly year: number;
  readonly month: number;
  readonly day: number;
  readonly calendarId: string;
}

/** The members of a `Temporal.PlainTime` the client reads. */
export interface PlainTimeLike {
  readonly hour: number;
  readonly minute: number;
  readonly second: number;
  readonly millisecond: number;
  readonly microsecond: number;
  readonly nanosecond: number;
}

type Global = typeof globalThis;

/** `Temporal.Instant` where the program declares Temporal's types, otherwise the members the client reads. */
export type TemporalInstant = Global extends { Temporal: { Instant: { prototype: infer T } } } ? T : InstantLike;

/** `Temporal.ZonedDateTime` where the program declares Temporal's types, otherwise the members the client reads. */
export type TemporalZonedDateTime = Global extends { Temporal: { ZonedDateTime: { prototype: infer T } } } ? T : ZonedDateTimeLike;

/** `Temporal.PlainDate` where the program declares Temporal's types, otherwise the members the client reads. */
export type TemporalPlainDate = Global extends { Temporal: { PlainDate: { prototype: infer T } } } ? T : PlainDateLike;

/** `Temporal.PlainTime` where the program declares Temporal's types, otherwise the members the client reads. */
export type TemporalPlainTime = Global extends { Temporal: { PlainTime: { prototype: infer T } } } ? T : PlainTimeLike;

/** The members of the `Temporal` namespace the client calls. */
interface TemporalApi {
  readonly Instant: { fromEpochNanoseconds(epochNanoseconds: bigint): InstantLike };
  readonly ZonedDateTime: new (epochNanoseconds: bigint, timeZone: string) => ZonedDateTimeLike;
  readonly PlainDate: new (isoYear: number, isoMonth: number, isoDay: number) => PlainDateLike;
  readonly PlainTime: new (
    hour: number,
    minute: number,
    second: number,
    millisecond: number,
    microsecond: number,
    nanosecond: number,
  ) => PlainTimeLike;
}

/** The runtime's `globalThis.Temporal`, or a `TypeError` on a runtime that has none. */
export function temporal(): TemporalApi {
  const namespace = (globalThis as { Temporal?: TemporalApi }).Temporal;
  if (namespace === undefined) {
    throw new TypeError('This runtime has no Temporal: install one as globalThis.Temporal, or use the exact tick accessors.');
  }
  return namespace;
}
