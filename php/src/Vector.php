<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\Float32;

/**
 * A `VECTOR`: 1 to 32,768 finite IEEE 754 binary32 components, held exactly in PHP's floats.
 *
 * PHP's float is a binary64, so the constructor refuses a component that is no binary32 value exactly, such as 0.1;
 * `nearest` rounds each to the nearest binary32 value when that is what the program means.
 */
final readonly class Vector implements \Countable
{
    public const int MAX_DIMENSIONS = 32_768;

    /** @var non-empty-list<float> */
    public array $components;

    /**
     * @param array<array-key, mixed> $components a list of ints and floats, each a finite binary32 value exactly
     */
    public function __construct(array $components)
    {
        $this->components = self::check($components, false);
    }

    /**
     * A vector of the binary32 values nearest the components, ties to even; a component NaN, infinite or beyond the
     * binary32 range is refused.
     *
     * @param array<array-key, mixed> $components a list of ints and floats
     */
    public static function nearest(array $components): self
    {
        return new self(self::check($components, true));
    }

    public function count(): int
    {
        return \count($this->components);
    }

    /** Whether the components are the same binary32 values, bit for bit. */
    public function equals(self $other): bool
    {
        return $this->toBytes() === $other->toBytes();
    }

    /**
     * The components as little-endian binary32 values, the bytes of a row's VECTOR field.
     *
     * @internal
     */
    public function toBytes(): string
    {
        return pack('g*', ...$this->components);
    }

    /**
     * @param array<array-key, mixed> $components
     *
     * @return non-empty-list<float>
     */
    private static function check(array $components, bool $round): array
    {
        if (!array_is_list($components)) {
            throw new ValueException('A VECTOR is a list of its components.');
        }
        $count = \count($components);
        if ($count < 1 || $count > self::MAX_DIMENSIONS) {
            throw new ValueException(\sprintf('A VECTOR has 1 to 32768 components, not %d.', $count));
        }
        $checked = [];
        foreach ($components as $index => $component) {
            if (!\is_int($component) && !\is_float($component)) {
                throw new ValueException(\sprintf('A VECTOR component is an int or a float, not %s.', get_debug_type($component)));
            }
            $value = (float) $component;
            if (!is_finite($value)) {
                throw new ValueException(\sprintf('A VECTOR component is finite; component %d is %s.', $index, var_export($value, true)));
            }
            $nearest = Float32::nearest($value);
            if (!is_finite($nearest)) {
                throw new ValueException(\sprintf('Component %d, %s, lies beyond the binary32 range.', $index, var_export($value, true)));
            }
            if (!$round && ($nearest !== $value || (\is_int($component) && (int) $value !== $component))) {
                throw new ValueException(\sprintf(
                    'Component %d, %s, is no binary32 value exactly; Vector::nearest rounds it.',
                    $index,
                    var_export($component, true),
                ));
            }
            $checked[] = $nearest;
        }
        return $checked;
    }
}
