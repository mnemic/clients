// SPDX-License-Identifier: Apache-2.0
import { MAX_TIME_TICKS } from '../protocol/constants.ts';
import { checkRoundingMode, divide, pad, TICKS_PER_MINUTE, TICKS_PER_SECOND, type RoundingMode } from './calendar.ts';
import { temporal, type PlainTimeLike, type TemporalPlainTime } from './temporal.ts';

const TIME_TEXT = /^(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,7}))?)?$/u;

/** A `TIMEONLY`: a time of day from 00:00 to 23:59:59.9999999, held exactly as ticks of 100 nanoseconds since midnight. */
export class TimeOnly {
  /** The ticks of 100 nanoseconds since midnight, 0 to 863,999,999,999. */
  readonly ticks: bigint;

  private constructor(ticks: bigint) {
    this.ticks = ticks;
  }

  /** The time of a tick count from 0 to 863,999,999,999. */
  static fromTicks(ticks: bigint): TimeOnly {
    if (ticks < 0n || ticks > MAX_TIME_TICKS) {
      throw new RangeError(`${ticks} is not a TIMEONLY tick count, 0 to ${MAX_TIME_TICKS}.`);
    }
    return new TimeOnly(ticks);
  }

  /** The time with this hour, minute, second and ticks of 100 nanoseconds within the second (0 to 9,999,999). */
  static from(hour: number, minute: number, second = 0, subsecondTicks = 0): TimeOnly {
    const valid =
      Number.isInteger(hour) &&
      Number.isInteger(minute) &&
      Number.isInteger(second) &&
      Number.isInteger(subsecondTicks) &&
      hour >= 0 &&
      hour <= 23 &&
      minute >= 0 &&
      minute <= 59 &&
      second >= 0 &&
      second <= 59 &&
      subsecondTicks >= 0 &&
      subsecondTicks <= 9_999_999;
    if (!valid) {
      throw new RangeError(`${hour}:${minute}:${second} and ${subsecondTicks} ticks is not a time of day.`);
    }
    return new TimeOnly(
      (BigInt(hour) * 60n + BigInt(minute)) * TICKS_PER_MINUTE + BigInt(second) * TICKS_PER_SECOND + BigInt(subsecondTicks),
    );
  }

  /** Reads `HH:mm`, `HH:mm:ss` or `HH:mm:ss.f` with one to seven fraction digits. */
  static parse(text: string): TimeOnly {
    const match = TIME_TEXT.exec(text);
    if (match === null) {
      throw new SyntaxError(`'${text}' is not a TIMEONLY in the form HH:mm:ss.fffffff.`);
    }
    return TimeOnly.from(Number(match[1]), Number(match[2]), Number(match[3] ?? '0'), Number((match[4] ?? '').padEnd(7, '0')));
  }

  /**
   * The time of a `Temporal.PlainTime`. A time with nanoseconds that are not whole ticks of 100 is refused unless a rounding
   * mode says how to round it.
   */
  static fromTemporal(value: PlainTimeLike, options?: { readonly roundingMode?: RoundingMode }): TimeOnly {
    const mode = options?.roundingMode === undefined ? undefined : checkRoundingMode(options.roundingMode);
    const nanoseconds =
      ((BigInt(value.hour) * 60n + BigInt(value.minute)) * 60n + BigInt(value.second)) * 1_000_000_000n +
      BigInt(value.millisecond) * 1_000_000n +
      BigInt(value.microsecond) * 1_000n +
      BigInt(value.nanosecond);
    return TimeOnly.fromTicks(divide(nanoseconds, 100n, mode, `${value.nanosecond} ns is not a whole tick of 100 ns`));
  }

  get hour(): number {
    return Number(this.ticks / (60n * TICKS_PER_MINUTE));
  }

  get minute(): number {
    return Number((this.ticks / TICKS_PER_MINUTE) % 60n);
  }

  get second(): number {
    return Number((this.ticks / TICKS_PER_SECOND) % 60n);
  }

  /** The ticks of 100 nanoseconds within the second, 0 to 9,999,999. */
  get subsecondTicks(): number {
    return Number(this.ticks % TICKS_PER_SECOND);
  }

  /** This time as a `Temporal.PlainTime`, where the runtime has Temporal; always exact. */
  toTemporal(): TemporalPlainTime {
    const nanoseconds = this.subsecondTicks * 100;
    // eslint-disable-next-line @typescript-eslint/no-unnecessary-type-assertion -- Temporal's own type where the program declares Temporal.
    return new (temporal().PlainTime)(
      this.hour,
      this.minute,
      this.second,
      Math.floor(nanoseconds / 1_000_000),
      Math.floor(nanoseconds / 1_000) % 1_000,
      nanoseconds % 1_000,
    ) as TemporalPlainTime;
  }

  /** `HH:mm:ss.fffffff`. */
  toString(): string {
    return `${pad(this.hour, 2)}:${pad(this.minute, 2)}:${pad(this.second, 2)}.${pad(this.subsecondTicks, 7)}`;
  }

  toJSON(): string {
    return this.toString();
  }

  equals(other: TimeOnly): boolean {
    return this.ticks === other.ticks;
  }

  /** Orders two times: negative when `a` is earlier, zero when they are equal, positive when `a` is later. */
  static compare(a: TimeOnly, b: TimeOnly): number {
    return a.ticks < b.ticks ? -1 : a.ticks > b.ticks ? 1 : 0;
  }
}
