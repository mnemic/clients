// SPDX-License-Identifier: Apache-2.0
import { MAX_DAY_NUMBER } from '../protocol/constants.ts';
import { civilFromDayNumber, dayNumberFromCivil, isValidDate, pad } from './calendar.ts';
import { temporal, type PlainDateLike, type TemporalPlainDate } from './temporal.ts';

const DATE_TEXT = /^(\d{4})-(\d{2})-(\d{2})$/u;

/** A `DATEONLY`: a calendar date from 0001-01-01 to 9999-12-31, held exactly as its day number. */
export class DateOnly {
  /** The days since 0001-01-01, which is day 0. */
  readonly dayNumber: number;

  private constructor(dayNumber: number) {
    this.dayNumber = dayNumber;
  }

  /** The date of a day number from 0 (0001-01-01) to 3,652,058 (9999-12-31). */
  static fromDayNumber(dayNumber: number): DateOnly {
    if (!Number.isInteger(dayNumber) || dayNumber < 0 || dayNumber > MAX_DAY_NUMBER) {
      throw new RangeError(`${dayNumber} is not a DATEONLY day number, 0 to ${MAX_DAY_NUMBER}.`);
    }
    return new DateOnly(dayNumber);
  }

  /** The date with this year, month (1 to 12) and day. */
  static from(year: number, month: number, day: number): DateOnly {
    if (!isValidDate(year, month, day)) {
      throw new RangeError(`${year}-${month}-${day} is not a date from 0001-01-01 to 9999-12-31.`);
    }
    return new DateOnly(dayNumberFromCivil(year, month, day));
  }

  /** Reads `yyyy-MM-dd`. */
  static parse(text: string): DateOnly {
    const match = DATE_TEXT.exec(text);
    if (match === null) {
      throw new SyntaxError(`'${text}' is not a DATEONLY in the form yyyy-MM-dd.`);
    }
    return DateOnly.from(Number(match[1]), Number(match[2]), Number(match[3]));
  }

  /** The date of a `Temporal.PlainDate` in the ISO 8601 calendar. */
  static fromTemporal(value: PlainDateLike): DateOnly {
    if (value.calendarId !== 'iso8601') {
      throw new RangeError(`A ${value.calendarId} date converts only through withCalendar('iso8601').`);
    }
    return DateOnly.from(value.year, value.month, value.day);
  }

  get year(): number {
    return civilFromDayNumber(this.dayNumber).year;
  }

  /** The month, 1 to 12. */
  get month(): number {
    return civilFromDayNumber(this.dayNumber).month;
  }

  get day(): number {
    return civilFromDayNumber(this.dayNumber).day;
  }

  /** This date as a `Temporal.PlainDate`, where the runtime has Temporal. */
  toTemporal(): TemporalPlainDate {
    const { year, month, day } = civilFromDayNumber(this.dayNumber);
    // eslint-disable-next-line @typescript-eslint/no-unnecessary-type-assertion -- Temporal's own type where the program declares Temporal.
    return new (temporal().PlainDate)(year, month, day) as TemporalPlainDate;
  }

  /** `yyyy-MM-dd`. */
  toString(): string {
    const { year, month, day } = civilFromDayNumber(this.dayNumber);
    return `${pad(year, 4)}-${pad(month, 2)}-${pad(day, 2)}`;
  }

  toJSON(): string {
    return this.toString();
  }

  equals(other: DateOnly): boolean {
    return this.dayNumber === other.dayNumber;
  }

  /** Orders two dates: negative when `a` is earlier, zero when they are the same date, positive when `a` is later. */
  static compare(a: DateOnly, b: DateOnly): number {
    return Math.sign(a.dayNumber - b.dayNumber);
  }
}
