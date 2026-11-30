<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\Natural;

/**
 * An exact `DECIMAL`: an unscaled magnitude below 2^96, a scale from 0 to 28 and a sign, kept as the wire holds them,
 * so `1.0` and `1.00` stay apart, and so do `0.00` and `-0.00`.
 *
 * Text goes in and out exactly; no conversion passes through a binary float. `equals` compares as the bytes do,
 * `compareTo` by value, as MQL compares. Needs neither bcmath nor gmp.
 */
final readonly class Decimal implements \Stringable
{
    public const int MAX_SCALE = 28;
    /** 2^96 - 1, the largest unscaled magnitude. */
    public const string MAX_UNSCALED = '79228162514264337593543950335';

    private function __construct(
        private Natural $magnitude,
        /** The number of digits after the point, 0 to 28. */
        public int $scale,
        /** The sign bit, which a zero may carry: `-0.00` is a negative zero. */
        public bool $negative,
    ) {}

    /**
     * The decimal that text writes, with its scale as written: `[+-]digits[.digits]`, optionally with an exponent
     * (`1.5E-7`). A positive exponent multiplies the unscaled value, giving scale 0. A value whose scale would pass
     * 28, or whose unscaled magnitude would reach 2^96, is refused, never rounded: `rescale` rounds explicitly.
     */
    public static function parse(string $text): self
    {
        if (preg_match('/\A([+-]?)(?:([0-9]+)(?:\.([0-9]*))?|\.([0-9]+))(?:[eE]([+-]?[0-9]{1,6}))?\z/', $text, $match) !== 1) {
            throw new ValueException(\sprintf('"%s" is no decimal number.', $text));
        }
        $whole = ($match[2] ?? '') !== '' ? $match[2] : '0';
        $fraction = ($match[3] ?? '') !== '' ? $match[3] : ($match[4] ?? '');
        $exponent = (int) ($match[5] ?? '0');
        $digits = ltrim($whole . $fraction, '0');
        $scale = \strlen($fraction) - $exponent;
        if ($scale < 0) {
            if ($digits !== '') {
                $digits .= str_repeat('0', -$scale);
            }
            $scale = 0;
        }
        if ($scale > self::MAX_SCALE) {
            throw new ValueException(\sprintf(
                '%s has %d digits after the point; a DECIMAL holds at most 28. Rescale it with a rounding mode first.',
                $text,
                $scale,
            ));
        }
        if (\strlen($digits) > 29) {
            throw self::tooLarge($text);
        }
        $magnitude = Natural::fromDigits($digits);
        if ($magnitude->bitLength() > 96) {
            throw self::tooLarge($text);
        }
        return new self($magnitude, $scale, $match[1] === '-');
    }

    public static function fromInt(int $value): self
    {
        return self::parse((string) $value);
    }

    /** A decimal, or the decimal an int or a text names. */
    public static function of(self|int|string $value): self
    {
        if ($value instanceof self) {
            return $value;
        }
        return \is_int($value) ? self::fromInt($value) : self::parse($value);
    }

    /**
     * The decimal of the four 32-bit words of its wire form, which the caller checked: the mantissa's low, middle and
     * high words, a scale from 0 to 28 and the sign.
     *
     * @internal
     */
    public static function fromWords(int $low, int $middle, int $high, int $scale, bool $negative): self
    {
        return new self(Natural::fromLimbs([$low, $middle, $high]), $scale, $negative);
    }

    /**
     * The low, middle and high 32-bit words of the unscaled magnitude.
     *
     * @return array{int, int, int}
     *
     * @internal
     */
    public function words(): array
    {
        return [$this->magnitude->limb(0), $this->magnitude->limb(1), $this->magnitude->limb(2)];
    }

    /** The unscaled value in decimal digits, with a `-` when the sign bit is set: `-1250` for `-12.50`. */
    public function unscaled(): string
    {
        return ($this->negative ? '-' : '') . $this->magnitude->toDigits();
    }

    public function isZero(): bool
    {
        return $this->magnitude->isZero();
    }

    /** -1, 0 or 1 by value: a zero is 0 whatever its sign. */
    public function sign(): int
    {
        if ($this->magnitude->isZero()) {
            return 0;
        }
        return $this->negative ? -1 : 1;
    }

    /** Whether the sign, the unscaled value and the scale are the same, as the bytes are: `1.0` is not `1.00`. */
    public function equals(self $other): bool
    {
        return $this->negative === $other->negative
            && $this->scale === $other->scale
            && $this->magnitude->compare($other->magnitude) === 0;
    }

    /** -1, 0 or 1 by value, as MQL compares: `1.0` equals `1.00`, and `-0.00` equals `0`. */
    public function compareTo(self $other): int
    {
        $sign = $this->sign();
        $otherSign = $other->sign();
        if ($sign !== $otherSign) {
            return $sign <=> $otherSign;
        }
        if ($sign === 0) {
            return 0;
        }
        $scale = max($this->scale, $other->scale);
        $left = $this->magnitude->multiplyByPowerOfTen($scale - $this->scale);
        $right = $other->magnitude->multiplyByPowerOfTen($scale - $other->scale);
        return $sign * $left->compare($right);
    }

    /**
     * This value at another scale, keeping its sign: exact when the digits it drops are zeros, rounded by `$rounding`
     * otherwise, and refused without one; a value whose unscaled magnitude would reach 2^96 is refused.
     */
    public function rescale(int $scale, ?RoundingMode $rounding = null): self
    {
        if ($scale < 0 || $scale > self::MAX_SCALE) {
            throw new ValueException(\sprintf('A DECIMAL has a scale from 0 to 28, not %d.', $scale));
        }
        if ($scale >= $this->scale) {
            $magnitude = $this->magnitude->multiplyByPowerOfTen($scale - $this->scale);
            if ($magnitude->bitLength() > 96) {
                throw self::tooLarge($this->toString());
            }
            return new self($magnitude, $scale, $this->negative);
        }
        [$kept, $dropped] = $this->split($this->scale - $scale);
        $magnitude = Natural::fromDigits($kept);
        if ($dropped !== null) {
            if ($rounding === null) {
                throw new ValueException(\sprintf(
                    '%s has digits beyond scale %d; name a rounding mode to drop them.',
                    $this->toString(),
                    $scale,
                ));
            }
            if ($rounding->roundsUp($dropped, $this->negative, $magnitude->isOdd())) {
                $magnitude = $magnitude->multiplyAdd(1, 1);
                if ($magnitude->bitLength() > 96) {
                    throw self::tooLarge($this->toString());
                }
            }
        }
        return new self($magnitude, $scale, $this->negative);
    }

    /**
     * The value as an int, when it is a whole number in the int range; any other is refused, never truncated.
     */
    public function toInt(): int
    {
        [$kept, $dropped] = $this->split($this->scale);
        if ($dropped !== null) {
            throw new ValueException(\sprintf('%s is no whole number.', $this->toString()));
        }
        $kept = ltrim($kept, '0');
        $limit = $this->negative ? '9223372036854775808' : '9223372036854775807';
        if (\strlen($kept) > 19 || (\strlen($kept) === 19 && strcmp($kept, $limit) > 0)) {
            throw new ValueException(\sprintf('%s is outside the int range.', $this->toString()));
        }
        if ($kept === '') {
            return 0;
        }
        return $this->negative ? (int) ('-' . $kept) : (int) $kept;
    }

    /**
     * The text of the value with its scale kept, and a `-` before a zero whose sign bit is set: `12.50`, `-0.00`.
     */
    public function toString(): string
    {
        $digits = $this->magnitude->toDigits();
        if ($this->scale > 0) {
            $digits = str_pad($digits, $this->scale + 1, '0', STR_PAD_LEFT);
            $digits = substr($digits, 0, -$this->scale) . '.' . substr($digits, -$this->scale);
        }
        return ($this->negative ? '-' : '') . $digits;
    }

    public function __toString(): string
    {
        return $this->toString();
    }

    /**
     * The digits that stay when the last `$count` go, and how what goes compares with half a unit of the last digit
     * kept: null when nothing but zeros goes, otherwise -1, 0 or 1.
     *
     * @return array{string, int|null}
     */
    private function split(int $count): array
    {
        if ($count === 0) {
            return [$this->magnitude->toDigits(), null];
        }
        $digits = str_pad($this->magnitude->toDigits(), $count + 1, '0', STR_PAD_LEFT);
        $kept = substr($digits, 0, -$count);
        $gone = substr($digits, -$count);
        if (trim($gone, '0') === '') {
            return [$kept, null];
        }
        $first = $gone[0];
        if ($first !== '5') {
            return [$kept, $first > '5' ? 1 : -1];
        }
        return [$kept, trim(substr($gone, 1), '0') === '' ? 0 : 1];
    }

    private static function tooLarge(string $text): ValueException
    {
        return new ValueException(\sprintf(
            '%s does not fit a DECIMAL, whose unscaled value is below 2^96 (%s).',
            $text,
            self::MAX_UNSCALED,
        ));
    }
}
