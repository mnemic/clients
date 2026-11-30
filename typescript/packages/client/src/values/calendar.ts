// SPDX-License-Identifier: Apache-2.0
// Proleptic Gregorian conversions between a civil date and its day number, the days since 0001-01-01. They follow
// Howard Hinnant, "chrono-Compatible Low-Level Date Algorithms" (2013), days_from_civil and civil_from_days, shifted from the
// Unix epoch to 0001-01-01 (day 719,162 is 1970-01-01).

const UNIX_EPOCH_DAY = 719_162;

/** Ticks of 100 nanoseconds in one unit. */
export const TICKS_PER_MILLISECOND = 10_000n;
export const TICKS_PER_SECOND = 10_000_000n;
export const TICKS_PER_MINUTE = 600_000_000n;
export const TICKS_PER_DAY = 864_000_000_000n;

/** Whether a year is a leap year of the proleptic Gregorian calendar. */
export function isLeapYear(year: number): boolean {
  return (year % 4 === 0 && year % 100 !== 0) || year % 400 === 0;
}

/** The number of days of a month, 1 to 12. */
export function daysInMonth(year: number, month: number): number {
  if (month === 2) {
    return isLeapYear(year) ? 29 : 28;
  }
  return month === 4 || month === 6 || month === 9 || month === 11 ? 30 : 31;
}

/** Whether year, month and day name a date from 0001-01-01 to 9999-12-31. */
export function isValidDate(year: number, month: number, day: number): boolean {
  return (
    Number.isInteger(year) &&
    Number.isInteger(month) &&
    Number.isInteger(day) &&
    year >= 1 &&
    year <= 9999 &&
    month >= 1 &&
    month <= 12 &&
    day >= 1 &&
    day <= daysInMonth(year, month)
  );
}

/** The day number of a valid civil date. */
export function dayNumberFromCivil(year: number, month: number, day: number): number {
  const y = month <= 2 ? year - 1 : year;
  const era = Math.floor(y / 400);
  const yoe = y - era * 400;
  const doy = Math.floor((153 * (month > 2 ? month - 3 : month + 9) + 2) / 5) + day - 1;
  const doe = yoe * 365 + Math.floor(yoe / 4) - Math.floor(yoe / 100) + doy;
  return era * 146_097 + doe - 719_468 + UNIX_EPOCH_DAY;
}

/** The civil date of a day number. */
export function civilFromDayNumber(dayNumber: number): { year: number; month: number; day: number } {
  const z = dayNumber - UNIX_EPOCH_DAY + 719_468;
  const era = Math.floor(z / 146_097);
  const doe = z - era * 146_097;
  const yoe = Math.floor((doe - Math.floor(doe / 1460) + Math.floor(doe / 36_524) - Math.floor(doe / 146_096)) / 365);
  const doy = doe - (365 * yoe + Math.floor(yoe / 4) - Math.floor(yoe / 100));
  const mp = Math.floor((5 * doy + 2) / 153);
  const day = doy - Math.floor((153 * mp + 2) / 5) + 1;
  const month = mp < 10 ? mp + 3 : mp - 9;
  return { year: yoe + era * 400 + (month <= 2 ? 1 : 0), month, day };
}

/** The ways a conversion that would change a value may round it, as Temporal names them. */
export type RoundingMode = 'floor' | 'ceil' | 'trunc' | 'expand' | 'halfExpand' | 'halfEven' | 'halfTrunc' | 'halfFloor' | 'halfCeil';

const ROUNDING_MODES: ReadonlySet<string> = new Set([
  'floor',
  'ceil',
  'trunc',
  'expand',
  'halfExpand',
  'halfEven',
  'halfTrunc',
  'halfFloor',
  'halfCeil',
]);

/** Refuses a rounding mode that is not one of the defined names. */
export function checkRoundingMode(mode: unknown): RoundingMode {
  if (typeof mode !== 'string' || !ROUNDING_MODES.has(mode)) {
    throw new RangeError(`'${String(mode)}' is not a rounding mode.`);
  }
  return mode as RoundingMode;
}

/**
 * Divides `n` by the positive `d`. Without a mode the division must be exact, and a remainder throws a `RangeError` that names
 * `what`; with one the quotient rounds as the mode says.
 */
export function divide(n: bigint, d: bigint, mode: RoundingMode | undefined, what: string): bigint {
  const q = n / d;
  const r = n % d;
  if (r === 0n) {
    return q;
  }
  if (mode === undefined) {
    throw new RangeError(`${what}; pass a rounding mode to round it.`);
  }
  const negative = n < 0n;
  // q truncates toward zero; `away` is the neighbour one step further from zero.
  const away = negative ? q - 1n : q + 1n;
  const twice = (r < 0n ? -r : r) * 2n;
  switch (mode) {
    case 'trunc':
      return q;
    case 'expand':
      return away;
    case 'floor':
      return negative ? away : q;
    case 'ceil':
      return negative ? q : away;
    default: {
      if (twice > d) {
        return away;
      }
      if (twice < d) {
        return q;
      }
      switch (mode) {
        case 'halfExpand':
          return away;
        case 'halfTrunc':
          return q;
        case 'halfFloor':
          return negative ? away : q;
        case 'halfCeil':
          return negative ? q : away;
        case 'halfEven':
          return q % 2n === 0n ? q : away;
      }
    }
  }
}

/** Pads a non-negative integer with leading zeros. */
export function pad(value: number | bigint, width: number): string {
  return value.toString().padStart(width, '0');
}
