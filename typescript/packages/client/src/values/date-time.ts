// SPDX-License-Identifier: Apache-2.0
import { MAX_TICKS, UNIX_EPOCH_TICKS } from '../protocol/constants.ts';
import {
  checkRoundingMode,
  civilFromDayNumber,
  dayNumberFromCivil,
  divide,
  isValidDate,
  pad,
  TICKS_PER_DAY,
  TICKS_PER_MILLISECOND,
  TICKS_PER_MINUTE,
  type RoundingMode,
} from './calendar.ts';
import { DateOnly } from './date-only.ts';
import { temporal, type InstantLike, type TemporalInstant, type TemporalZonedDateTime, type ZonedDateTimeLike } from './temporal.ts';
import { TimeOnly } from './time-only.ts';

const DATETIME_TEXT = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,7}))?)?(Z|([+-])(\d{2}):(\d{2}))$/u;

/** The largest offset from UTC, in minutes: ±14:00. */
const MAX_OFFSET_MINUTES = 840;

function checkOffset(offsetMinutes: number): void {
  if (!Number.isInteger(offsetMinutes) || offsetMinutes < -MAX_OFFSET_MINUTES || offsetMinutes > MAX_OFFSET_MINUTES) {
    throw new RangeError(`${offsetMinutes} is not a UTC offset in whole minutes from -840 to 840.`);
  }
}

function formatOffset(offsetMinutes: number): string {
  const magnitude = Math.abs(offsetMinutes);
  return `${offsetMinutes < 0 ? '-' : '+'}${pad(Math.floor(magnitude / 60), 2)}:${pad(magnitude % 60, 2)}`;
}

/** Options of a conversion that may have to round. */
export interface RoundingOptions {
  /** How to round a value the target cannot hold exactly; without one such a value is refused. */
  readonly roundingMode?: RoundingMode;
}

/**
 * A `DATETIME`: an instant, held exactly as ticks of 100 nanoseconds since 0001-01-01T00:00:00Z, and the UTC offset of the wall
 * clock it was written in. Converting to a type that holds less, such as a `Date`, refuses a value it would change unless a
 * rounding mode is given.
 */
export class DateTime {
  /** The instant, in ticks since 0001-01-01T00:00:00Z: 0 to 3,155,378,975,999,999,999. */
  readonly utcTicks: bigint;
  /** The offset from UTC of the original wall clock, in whole minutes from -840 to 840. */
  readonly offsetMinutes: number;

  private constructor(utcTicks: bigint, offsetMinutes: number) {
    this.utcTicks = utcTicks;
    this.offsetMinutes = offsetMinutes;
  }

  /** The value of an instant in ticks and an offset, both of which, and the wall clock they give, must lie in range. */
  static fromTicks(utcTicks: bigint, offsetMinutes = 0): DateTime {
    checkOffset(offsetMinutes);
    if (utcTicks < 0n || utcTicks > MAX_TICKS) {
      throw new RangeError(`${utcTicks} is not a DATETIME instant, 0 to ${MAX_TICKS} ticks.`);
    }
    const local = utcTicks + BigInt(offsetMinutes) * TICKS_PER_MINUTE;
    if (local < 0n || local > MAX_TICKS) {
      throw new RangeError(`Offset ${formatOffset(offsetMinutes)} moves the wall clock of ${utcTicks} ticks outside 0001 to 9999.`);
    }
    return new DateTime(utcTicks, offsetMinutes);
  }

  /** The instant of a `Date`, which holds whole milliseconds, with the given offset (UTC by default); always exact. */
  static fromDate(date: Date, offsetMinutes = 0): DateTime {
    const milliseconds = date.getTime();
    if (Number.isNaN(milliseconds)) {
      throw new RangeError('The Date is invalid.');
    }
    return DateTime.fromTicks(BigInt(milliseconds) * TICKS_PER_MILLISECOND + UNIX_EPOCH_TICKS, offsetMinutes);
  }

  /**
   * Reads ISO 8601 text with an offset: `yyyy-MM-ddTHH:mm[:ss[.f]]` followed by `Z` or `±hh:mm`, with one to seven fraction
   * digits. The text names the wall clock in its offset.
   */
  static parse(text: string): DateTime {
    const match = DATETIME_TEXT.exec(text);
    if (match === null) {
      throw new SyntaxError(`'${text}' is not a DATETIME in the form yyyy-MM-ddTHH:mm:ss.fffffff±hh:mm.`);
    }
    const [, year, month, day, hour, minute, second, fraction, zone, sign, offsetHours, offsetMinutes] = match;
    if (!isValidDate(Number(year), Number(month), Number(day))) {
      throw new RangeError(`'${text}' names no date from 0001-01-01 to 9999-12-31.`);
    }
    const time = TimeOnly.from(Number(hour), Number(minute), Number(second ?? '0'), Number((fraction ?? '').padEnd(7, '0')));
    let offset = 0;
    if (zone !== 'Z') {
      const hours = Number(offsetHours);
      const minutes = Number(offsetMinutes);
      if (minutes > 59) {
        throw new RangeError(`'${text}' has an offset whose minutes exceed 59.`);
      }
      offset = (sign === '-' ? -1 : 1) * (hours * 60 + minutes);
    }
    checkOffset(offset);
    const local = BigInt(dayNumberFromCivil(Number(year), Number(month), Number(day))) * TICKS_PER_DAY + time.ticks;
    return DateTime.fromTicks(local - BigInt(offset) * TICKS_PER_MINUTE, offset);
  }

  /**
   * The value of a `Temporal.Instant` (offset 0) or a `Temporal.ZonedDateTime` (its offset at that instant). Nanoseconds that are
   * not whole ticks, or an offset that is not whole minutes, are refused unless a rounding mode says how to round them.
   */
  static fromTemporal(value: InstantLike | ZonedDateTimeLike, options?: RoundingOptions): DateTime {
    const mode = options?.roundingMode === undefined ? undefined : checkRoundingMode(options.roundingMode);
    const ticks =
      divide(value.epochNanoseconds, 100n, mode, `${value.epochNanoseconds} ns since 1970 is not a whole tick of 100 ns`) +
      UNIX_EPOCH_TICKS;
    let offset = 0;
    if ('offsetNanoseconds' in value) {
      offset = Number(
        divide(BigInt(value.offsetNanoseconds), 60_000_000_000n, mode, `The offset of ${value.offsetNanoseconds} ns is not whole minutes`),
      );
    }
    return DateTime.fromTicks(ticks, offset);
  }

  /** The instant in nanoseconds since 1970-01-01T00:00:00Z, as Temporal counts it; always exact. */
  get epochNanoseconds(): bigint {
    return (this.utcTicks - UNIX_EPOCH_TICKS) * 100n;
  }

  /** The wall clock's ticks since 0001-01-01T00:00:00 in the value's own offset. */
  get localTicks(): bigint {
    return this.utcTicks + BigInt(this.offsetMinutes) * TICKS_PER_MINUTE;
  }

  /** The date of the wall clock in the value's own offset. */
  get localDate(): DateOnly {
    return DateOnly.fromDayNumber(Number(this.localTicks / TICKS_PER_DAY));
  }

  /** The time of day of the wall clock in the value's own offset. */
  get localTime(): TimeOnly {
    return TimeOnly.fromTicks(this.localTicks % TICKS_PER_DAY);
  }

  /**
   * The instant as a `Date`, which holds whole milliseconds and no offset. An instant with ticks below the millisecond is refused
   * unless a rounding mode says how to round it.
   */
  toDate(options?: RoundingOptions): Date {
    const mode = options?.roundingMode === undefined ? undefined : checkRoundingMode(options.roundingMode);
    const milliseconds = divide(
      this.utcTicks - UNIX_EPOCH_TICKS,
      TICKS_PER_MILLISECOND,
      mode,
      `${this.toString()} has ticks below the millisecond a Date holds`,
    );
    return new Date(Number(milliseconds));
  }

  /** The instant as a `Temporal.Instant`, where the runtime has Temporal; always exact, and without the offset. */
  toTemporalInstant(): TemporalInstant {
    // eslint-disable-next-line @typescript-eslint/no-unnecessary-type-assertion -- Temporal's own type where the program declares Temporal.
    return temporal().Instant.fromEpochNanoseconds(this.epochNanoseconds) as TemporalInstant;
  }

  /** The value as a `Temporal.ZonedDateTime` in its own fixed offset, where the runtime has Temporal; always exact. */
  toTemporalZonedDateTime(): TemporalZonedDateTime {
    // eslint-disable-next-line @typescript-eslint/no-unnecessary-type-assertion -- Temporal's own type where the program declares Temporal.
    return new (temporal().ZonedDateTime)(this.epochNanoseconds, formatOffset(this.offsetMinutes)) as TemporalZonedDateTime;
  }

  /** The wall clock in its offset, `yyyy-MM-ddTHH:mm:ss.fffffff±hh:mm`. */
  toString(): string {
    const local = this.localTicks;
    const { year, month, day } = civilFromDayNumber(Number(local / TICKS_PER_DAY));
    const time = TimeOnly.fromTicks(local % TICKS_PER_DAY);
    return `${pad(year, 4)}-${pad(month, 2)}-${pad(day, 2)}T${time.toString()}${formatOffset(this.offsetMinutes)}`;
  }

  toJSON(): string {
    return this.toString();
  }

  /** Whether the two values hold the same instant and the same offset, as the bytes on the wire would. */
  equals(other: DateTime): boolean {
    return this.utcTicks === other.utcTicks && this.offsetMinutes === other.offsetMinutes;
  }

  /** Whether the two values hold the same instant, whatever their offsets; MQL compares `DATETIME` values this way. */
  isSameInstant(other: DateTime): boolean {
    return this.utcTicks === other.utcTicks;
  }

  /** Orders two values by their instants, and values of the same instant by their offsets. */
  static compare(a: DateTime, b: DateTime): number {
    if (a.utcTicks !== b.utcTicks) {
      return a.utcTicks < b.utcTicks ? -1 : 1;
    }
    return Math.sign(a.offsetMinutes - b.offsetMinutes);
  }
}
