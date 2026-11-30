<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Random\Engine\Xoshiro256StarStar;
use Random\Randomizer;

/**
 * Seeded inputs for the fuzz tests: random bytes, and seeds mutated by bytes replaced, cut, inserted and truncated, so
 * every run draws the same inputs and a failure replays from its seed.
 */
final class Mutator
{
    private readonly Randomizer $random;

    public function __construct(int $seed)
    {
        $this->random = new Randomizer(new Xoshiro256StarStar($seed));
    }

    public function bytes(int $maxLength): string
    {
        $length = $this->random->getInt(0, $maxLength);
        return $length === 0 ? '' : $this->random->getBytes($length);
    }

    public function int(int $min, int $max): int
    {
        return $this->random->getInt($min, $max);
    }

    /**
     * @template T
     *
     * @param non-empty-list<T> $items
     *
     * @return T
     */
    public function pick(array $items): mixed
    {
        return $items[$this->random->getInt(0, \count($items) - 1)];
    }

    /** A seed with one to four mutations: a byte replaced, a run cut out, bytes inserted, or the tail cut off. */
    public function mutate(string $seed): string
    {
        $data = $seed;
        for ($count = $this->random->getInt(1, 4); $count > 0; $count--) {
            $length = \strlen($data);
            $position = $this->random->getInt(0, $length);
            switch ($this->random->getInt(0, 4)) {
                case 0:
                    if ($length > 0) {
                        $at = min($position, $length - 1);
                        $data[$at] = \chr($this->random->getInt(0, 255));
                    }
                    break;
                case 1:
                    $data = substr($data, 0, $position) . substr($data, $position + $this->random->getInt(1, 8));
                    break;
                case 2:
                    $data = substr($data, 0, $position) . $this->random->getBytes($this->random->getInt(1, 8)) . substr($data, $position);
                    break;
                case 3:
                    $data = substr($data, 0, $position);
                    break;
                default:
                    // A boundary value where a length or a count stands: the interesting integers of every width.
                    $value = $this->pick(["\x00", "\xFF", "\x7F", "\x80", "\xFF\xFF\xFF\x7F", "\x00\x00\x00\x80", "\xFF\xFF\xFF\xFF"]);
                    $data = substr($data, 0, $position) . $value . substr($data, $position + \strlen($value));
            }
        }
        return $data;
    }
}
