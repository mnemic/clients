// SPDX-License-Identifier: Apache-2.0
import { checkRoundingMode, divide, type RoundingMode } from './calendar.ts';

const DECIMAL_TEXT = /^([+-])?(?:(\d+)(?:\.(\d*))?|\.(\d+))(?:[eE]([+-]?\d+))?$/u;

/** The largest scale a `DECIMAL` holds. */
export const MAX_DECIMAL_SCALE = 28;

/** The largest magnitude of a `DECIMAL`'s unscaled integer, 2^96 − 1. */
export const MAX_DECIMAL_UNSCALED: bigint = (1n << 96n) - 1n;

function pow10(exponent: number): bigint {
  return 10n ** BigInt(exponent);
}

/**
 * An exact decimal number: an unscaled integer and a scale, the value being `unscaled ÷ 10^scale`. The scale is part of the
 * value, so `1.0` and `1.00` are different values that compare equal, as in MQL. Text converts in and out exactly; no
 * conversion passes through a binary float.
 */
export class Decimal {
  /** The unscaled integer, with the value's sign. */
  readonly unscaled: bigint;
  /** The number of digits after the decimal point, 0 or more. */
  readonly scale: number;
  /** Whether the value is a zero written with a minus sign, which a `DECIMAL`'s sign bit can carry. */
  readonly isNegativeZero: boolean;

  private constructor(unscaled: bigint, scale: number, negativeZero: boolean) {
    this.unscaled = unscaled;
    this.scale = scale;
    this.isNegativeZero = negativeZero && unscaled === 0n;
  }

  /** The value `unscaled ÷ 10^scale`; a negative-zero flag keeps the sign of a zero. */
  static fromParts(unscaled: bigint, scale: number, options?: { readonly negativeZero?: boolean }): Decimal {
    if (!Number.isSafeInteger(scale) || scale < 0) {
      throw new RangeError(`${scale} is not a scale; a scale is an integer of 0 or more.`);
    }
    return new Decimal(unscaled, scale, options?.negativeZero === true);
  }

  /** The integer, at scale 0. */
  static fromBigInt(value: bigint): Decimal {
    return new Decimal(value, 0, false);
  }

  /**
   * Reads decimal text exactly: an optional sign, digits with an optional fraction, and an optional exponent, such as `12.50`,
   * `-0.001` or `1.5E3`. The fraction's digits, trailing zeros included, set the scale; an exponent moves it.
   */
  static parse(text: string): Decimal {
    const match = DECIMAL_TEXT.exec(text);
    if (match === null) {
      throw new SyntaxError(`'${text}' is not a decimal number.`);
    }
    const [, sign, whole, fraction, bareFraction, exponentText] = match;
    const fractionDigits = fraction ?? bareFraction ?? '';
    const digits = `${whole ?? ''}${fractionDigits}`;
    let unscaled = BigInt(digits === '' ? '0' : digits);
    let scale = fractionDigits.length;
    if (exponentText !== undefined) {
      const exponent = Number(exponentText);
      if (!Number.isSafeInteger(exponent) || Math.abs(exponent) > 10_000) {
        throw new RangeError(`'${text}' has an exponent outside -10000 to 10000.`);
      }
      scale -= exponent;
      if (scale < 0) {
        unscaled *= pow10(-scale);
        scale = 0;
      }
    }
    const negative = sign === '-';
    return new Decimal(negative ? -unscaled : unscaled, scale, negative);
  }

  /** The decimal of a decimal-text string, an integer, or the value itself. */
  static from(value: Decimal | bigint | string): Decimal {
    if (value instanceof Decimal) {
      return value;
    }
    return typeof value === 'bigint' ? Decimal.fromBigInt(value) : Decimal.parse(value);
  }

  /** Whether the value is negative; a negative zero is not. */
  get isNegative(): boolean {
    return this.unscaled < 0n;
  }

  /** Whether the value is zero, at any scale and with either sign. */
  get isZero(): boolean {
    return this.unscaled === 0n;
  }

  /**
   * The same value at another scale. Raising the scale is always exact; lowering it drops digits, and a value whose dropped
   * digits are not all zero is refused unless a rounding mode says how to round it.
   */
  rescale(scale: number, options?: { readonly roundingMode?: RoundingMode }): Decimal {
    if (!Number.isSafeInteger(scale) || scale < 0) {
      throw new RangeError(`${scale} is not a scale; a scale is an integer of 0 or more.`);
    }
    if (scale >= this.scale) {
      return new Decimal(this.unscaled * pow10(scale - this.scale), scale, this.isNegativeZero);
    }
    const mode = options?.roundingMode === undefined ? undefined : checkRoundingMode(options.roundingMode);
    const unscaled = divide(this.unscaled, pow10(this.scale - scale), mode, `${this.toString()} has digits beyond scale ${scale}`);
    return new Decimal(unscaled, scale, this.isNegativeZero || (this.unscaled < 0n && unscaled === 0n));
  }

  /** The value's text with its scale kept, such as `12.50`; a negative zero keeps its sign, as `-0.00`. */
  toString(): string {
    const negative = this.unscaled < 0n || this.isNegativeZero;
    const digits = (negative ? -this.unscaled : this.unscaled).toString();
    if (this.scale === 0) {
      return negative ? `-${digits}` : digits;
    }
    const padded = digits.padStart(this.scale + 1, '0');
    const point = padded.length - this.scale;
    return `${negative ? '-' : ''}${padded.slice(0, point)}.${padded.slice(point)}`;
  }

  toJSON(): string {
    return this.toString();
  }

  /**
   * Whether the two values have the same value, the same scale and, for a zero, the same sign, as their bytes on the wire would.
   * `compare` orders by value alone, as MQL compares: `-0.00` and `0.00` compare as 0.
   */
  equals(other: Decimal): boolean {
    return this.scale === other.scale && this.unscaled === other.unscaled && this.isNegativeZero === other.isNegativeZero;
  }

  /** Orders two decimals by value: `1.0` and `1.00` compare as 0, as MQL compares them. */
  static compare(a: Decimal, b: Decimal): number {
    const scale = Math.max(a.scale, b.scale);
    const left = a.unscaled * pow10(scale - a.scale);
    const right = b.unscaled * pow10(scale - b.scale);
    return left < right ? -1 : left > right ? 1 : 0;
  }
}
