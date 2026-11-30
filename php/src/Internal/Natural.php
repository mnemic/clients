<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

/**
 * An unsigned integer of any size, as little-endian limbs of 32 bits, for the exact arithmetic of `Decimal`: PHP's
 * int stops at 63 bits, and the client asks for neither bcmath nor gmp.
 *
 * @internal
 */
final readonly class Natural
{
    private const int LIMB = 0x100000000;
    private const int MASK = 0xFFFFFFFF;
    private const int CHUNK = 1_000_000_000;

    /**
     * @param list<int> $limbs each 0 to 2^32 - 1, least significant first, with no zero limb at the top; empty for zero
     */
    private function __construct(public array $limbs) {}

    public static function zero(): self
    {
        return new self([]);
    }

    /**
     * @param int $value 0 or more
     */
    public static function of(int $value): self
    {
        \assert($value >= 0);
        $limbs = [];
        while ($value > 0) {
            $limbs[] = $value & self::MASK;
            $value >>= 32;
        }
        return new self($limbs);
    }

    /**
     * The number whose limbs these are, least significant first.
     *
     * @param list<int> $limbs each 0 to 2^32 - 1
     */
    public static function fromLimbs(array $limbs): self
    {
        while ($limbs !== [] && $limbs[\count($limbs) - 1] === 0) {
            array_pop($limbs);
        }
        return new self($limbs);
    }

    /**
     * The number ASCII decimal digits write, which the caller checked are digits alone.
     */
    public static function fromDigits(string $digits): self
    {
        $result = self::zero();
        $length = \strlen($digits);
        $head = $length % 9;
        $position = 0;
        if ($head > 0) {
            $result = self::of((int) substr($digits, 0, $head));
            $position = $head;
        }
        while ($position < $length) {
            $result = $result->multiplyAdd(self::CHUNK, (int) substr($digits, $position, 9));
            $position += 9;
        }
        return $result;
    }

    public function isZero(): bool
    {
        return $this->limbs === [];
    }

    /** Whether the number is odd. */
    public function isOdd(): bool
    {
        return $this->limbs !== [] && ($this->limbs[0] & 1) === 1;
    }

    /** The number of bits it takes, 0 for zero. */
    public function bitLength(): int
    {
        $count = \count($this->limbs);
        if ($count === 0) {
            return 0;
        }
        $top = $this->limbs[$count - 1];
        $bits = 0;
        while ($top > 0) {
            $bits++;
            $top >>= 1;
        }
        return 32 * ($count - 1) + $bits;
    }

    /** The limb at `$index`, 0 above the top one. */
    public function limb(int $index): int
    {
        return $this->limbs[$index] ?? 0;
    }

    /**
     * `this × factor + addend`, for a factor and an addend from 0 to 2^31 - 1.
     */
    public function multiplyAdd(int $factor, int $addend = 0): self
    {
        \assert($factor >= 0 && $factor < 0x80000000 && $addend >= 0 && $addend < 0x80000000);
        $limbs = [];
        $carry = $addend;
        foreach ($this->limbs as $limb) {
            $product = $limb * $factor + $carry;
            $limbs[] = $product & self::MASK;
            $carry = $product >> 32;
        }
        while ($carry > 0) {
            $limbs[] = $carry & self::MASK;
            $carry >>= 32;
        }
        return self::fromLimbs($limbs);
    }

    /** `this × 10^exponent`. */
    public function multiplyByPowerOfTen(int $exponent): self
    {
        \assert($exponent >= 0);
        $result = $this;
        while ($exponent >= 9) {
            $result = $result->multiplyAdd(self::CHUNK);
            $exponent -= 9;
        }
        return $exponent > 0 ? $result->multiplyAdd(10 ** $exponent) : $result;
    }

    /**
     * The quotient and the remainder of a division by a divisor from 1 to 2^31 - 1.
     *
     * @return array{self, int}
     */
    public function divide(int $divisor): array
    {
        \assert($divisor >= 1 && $divisor < 0x80000000);
        $quotient = [];
        $remainder = 0;
        for ($index = \count($this->limbs) - 1; $index >= 0; $index--) {
            $current = $remainder * self::LIMB + $this->limbs[$index];
            $quotient[] = intdiv($current, $divisor);
            $remainder = $current % $divisor;
        }
        return [self::fromLimbs(array_reverse($quotient)), $remainder];
    }

    /** -1, 0 or 1 as this number is below, equal to or above `$other`. */
    public function compare(self $other): int
    {
        $count = \count($this->limbs);
        $otherCount = \count($other->limbs);
        if ($count !== $otherCount) {
            return $count <=> $otherCount;
        }
        for ($index = $count - 1; $index >= 0; $index--) {
            if ($this->limbs[$index] !== $other->limbs[$index]) {
                return $this->limbs[$index] <=> $other->limbs[$index];
            }
        }
        return 0;
    }

    /** The number in ASCII decimal digits, `0` for zero. */
    public function toDigits(): string
    {
        if ($this->limbs === []) {
            return '0';
        }
        $chunks = [];
        $rest = $this;
        while (!$rest->isZero()) {
            [$rest, $chunk] = $rest->divide(self::CHUNK);
            $chunks[] = $chunk;
        }
        $text = (string) array_pop($chunks);
        while ($chunks !== []) {
            $text .= str_pad((string) array_pop($chunks), 9, '0', STR_PAD_LEFT);
        }
        return $text;
    }
}
