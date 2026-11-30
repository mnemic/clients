<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

/**
 * One row of a result: its values in column order, read by column name or by position.
 *
 * A value's PHP type is the one its column's MQL type decodes to: int, float, bool, string, `Decimal`, `Uuid`,
 * `DateTime`, `DateOnly`, `TimeOnly`, `Bytes`, `Vector` or `PinnedReference`, an array of fields in schema order for an
 * `OBJECT`, a list for an `ARRAY`, whose elements are never null and which is never null when empty, and null for NULL.
 * `$extension` holds the subtype's own fields of a polymorphic collection's row, read from its envelope.
 *
 * As everywhere in PHP, a field name that is an integer's decimal text, such as `1`, is an int key of the arrays
 * `toArray` and an `OBJECT` value give.
 *
 * @implements \ArrayAccess<int|string, mixed>
 * @implements \IteratorAggregate<string, mixed>
 */
final readonly class Row implements \ArrayAccess, \IteratorAggregate, \Countable
{
    /**
     * @param array<int, mixed>         $values    the values by column position, 0 to the column count
     * @param list<string>              $names     the column names, in column order
     * @param array<array-key, int>     $index     each column's position, by its name
     * @param array<array-key, mixed>|null $extension
     */
    public function __construct(
        private array $values,
        private array $names,
        private array $index,
        public ?array $extension = null,
    ) {}

    /** The value of the column a name or a position names; a column the result does not have is refused. */
    public function get(int|string $column): mixed
    {
        $position = \is_int($column) ? $column : ($this->index[$column] ?? null);
        if ($position === null || !\array_key_exists($position, $this->values)) {
            throw new \OutOfBoundsException(\sprintf('The result has no column %s.', $column));
        }
        return $this->values[$position];
    }

    /** Whether the result has a column of this name. */
    public function has(string $name): bool
    {
        return isset($this->index[$name]);
    }

    /**
     * The column names, in column order.
     *
     * @return list<string>
     */
    public function names(): array
    {
        return $this->names;
    }

    /**
     * The values, in column order.
     *
     * @return list<mixed>
     */
    public function values(): array
    {
        return array_values($this->values);
    }

    /**
     * The row as an array of its columns by name, in column order.
     *
     * @return array<array-key, mixed>
     */
    public function toArray(): array
    {
        return $this->names === [] ? [] : array_combine($this->names, $this->values);
    }

    public function offsetExists(mixed $offset): bool
    {
        return \is_int($offset) ? \array_key_exists($offset, $this->values) : isset($this->index[$offset]);
    }

    public function offsetGet(mixed $offset): mixed
    {
        return $this->get($offset);
    }

    public function offsetSet(mixed $offset, mixed $value): never
    {
        throw new \LogicException('A row is read only.');
    }

    public function offsetUnset(mixed $offset): never
    {
        throw new \LogicException('A row is read only.');
    }

    /**
     * @return \Generator<string, mixed>
     */
    public function getIterator(): \Generator
    {
        foreach ($this->names as $position => $name) {
            yield $name => $this->values[$position];
        }
    }

    public function count(): int
    {
        return \count($this->values);
    }
}
