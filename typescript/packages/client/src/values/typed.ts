// SPDX-License-Identifier: Apache-2.0

/** The MQL types a typed parameter names explicitly, beside the ones a JavaScript value's own type selects. */
export type TypedParameterType = 'INT8' | 'INT16' | 'INT32' | 'INT64' | 'FLOAT32' | 'FLOAT64' | 'GUID';

const GUID_TEXT = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/iu;

/**
 * A parameter value bound with an explicit MQL type, made by `int8`, `int16`, `int32`, `int64`, `float32`, `float64` or
 * `guid`. Each checks its value when it is made, so a typed parameter always has an encoding.
 */
export class TypedParameter {
  readonly type: TypedParameterType;
  /** A `number` for the integer widths up to 32 bits and the floats, a `bigint` for `INT64`, the canonical text for `GUID`. */
  readonly value: number | bigint | string;

  private constructor(type: TypedParameterType, value: number | bigint | string) {
    this.type = type;
    this.value = value;
  }

  /** @internal */
  static create(type: TypedParameterType, value: number | bigint | string): TypedParameter {
    return new TypedParameter(type, value);
  }
}

function integer(type: TypedParameterType, value: number, min: number, max: number): TypedParameter {
  if (!Number.isInteger(value) || value < min || value > max) {
    throw new RangeError(`${value} is not an ${type}, an integer from ${min} to ${max}.`);
  }
  // -0 is the integer zero.
  return TypedParameter.create(type, value === 0 ? 0 : value);
}

/** Binds an `INT8`, an integer from −128 to 127. */
export function int8(value: number): TypedParameter {
  return integer('INT8', value, -128, 127);
}

/** Binds an `INT16`, an integer from −32,768 to 32,767. */
export function int16(value: number): TypedParameter {
  return integer('INT16', value, -32_768, 32_767);
}

/** Binds an `INT32`, an integer from −2,147,483,648 to 2,147,483,647. */
export function int32(value: number): TypedParameter {
  return integer('INT32', value, -2_147_483_648, 2_147_483_647);
}

const INT64_MIN = -(1n << 63n);
const INT64_MAX = (1n << 63n) - 1n;

/** Binds an `INT64`: a `bigint` in the signed 64-bit range, or a `number` that is a safe integer. */
export function int64(value: bigint | number): TypedParameter {
  if (typeof value === 'number') {
    if (!Number.isSafeInteger(value)) {
      throw new RangeError(`${value} is not a safe integer; bind an INT64 beyond 2^53 as a bigint.`);
    }
    return TypedParameter.create('INT64', BigInt(value));
  }
  if (value < INT64_MIN || value > INT64_MAX) {
    throw new RangeError(`${value} is outside the INT64 range; bind it as a Decimal.`);
  }
  return TypedParameter.create('INT64', value);
}

/**
 * Binds a `FLOAT32`, which travels as the `FLOAT64` that holds the same value. A number that no `FLOAT32` holds exactly is
 * refused unless `round` asks for the nearest one.
 */
export function float32(value: number, options?: { readonly round?: boolean }): TypedParameter {
  const nearest = Math.fround(value);
  if (!Object.is(nearest, value) && !Number.isNaN(value) && options?.round !== true) {
    throw new RangeError(`No FLOAT32 holds ${value} exactly; pass { round: true } to bind the nearest one, ${nearest}.`);
  }
  return TypedParameter.create('FLOAT32', nearest);
}

/** Binds a `FLOAT64`, as a plain `number` binds. */
export function float64(value: number): TypedParameter {
  return TypedParameter.create('FLOAT64', value);
}

/** Binds a `GUID` from its 32 hexadecimal digits in groups of 8, 4, 4, 4 and 12, in either case. */
export function guid(text: string): TypedParameter {
  if (!GUID_TEXT.test(text)) {
    throw new SyntaxError(`'${text}' is not a GUID in the form xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx.`);
  }
  return TypedParameter.create('GUID', text.toLowerCase());
}
