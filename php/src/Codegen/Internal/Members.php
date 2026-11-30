<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen\Internal;

use Mnemic\Codegen\CodegenException;

/**
 * The members of one entry of a catalog, each read as the type it holds, refusing any other as a catalog the
 * generator cannot read; a saved entry also holds exactly the members it is given, none missing and none it does not
 * know, while a row the server sent may hold columns the generator does not read.
 *
 * @internal
 */
final readonly class Members
{
    /**
     * @param array<array-key, mixed> $entry
     * @param list<string>|null       $exactly the members a saved entry holds, or null for a row the server sent
     */
    public function __construct(
        private array $entry,
        private string $what,
        ?array $exactly,
    ) {
        if ($exactly === null) {
            return;
        }
        foreach (array_keys($entry) as $key) {
            if (!\in_array((string) $key, $exactly, true)) {
                throw new CodegenException(\sprintf('%s holds the member %s, which no saved catalog does.', $what, $key));
            }
        }
        foreach ($exactly as $key) {
            if (!\array_key_exists($key, $entry)) {
                throw new CodegenException(\sprintf('%s lacks the member %s.', $what, $key));
            }
        }
    }

    public function string(string $key): string
    {
        $value = $this->entry[$key] ?? null;
        if (!\is_string($value)) {
            throw $this->wrong($key, 'text');
        }
        return $value;
    }

    public function optionalString(string $key): ?string
    {
        $value = $this->entry[$key] ?? null;
        if ($value !== null && !\is_string($value)) {
            throw $this->wrong($key, 'text or null');
        }
        return $value;
    }

    public function bool(string $key): bool
    {
        $value = $this->entry[$key] ?? null;
        if (!\is_bool($value)) {
            throw $this->wrong($key, 'true or false');
        }
        return $value;
    }

    public function int(string $key): int
    {
        $value = $this->entry[$key] ?? null;
        if (!\is_int($value)) {
            throw $this->wrong($key, 'an integer');
        }
        return $value;
    }

    public function optionalInt(string $key): ?int
    {
        $value = $this->entry[$key] ?? null;
        if ($value !== null && !\is_int($value)) {
            throw $this->wrong($key, 'an integer or null');
        }
        return $value;
    }

    /**
     * A list of text, which an absent or NULL member is empty.
     *
     * @return list<string>
     */
    public function strings(string $key): array
    {
        $value = $this->entry[$key] ?? [];
        if (!\is_array($value) || !array_is_list($value)) {
            throw $this->wrong($key, 'a list of text');
        }
        $strings = [];
        foreach ($value as $item) {
            if (!\is_string($item)) {
                throw $this->wrong($key, 'a list of text');
            }
            $strings[] = $item;
        }
        return $strings;
    }

    /**
     * A list of entries, which an absent or NULL member is empty.
     *
     * @return list<array<array-key, mixed>>
     */
    public function entries(string $key): array
    {
        $value = $this->entry[$key] ?? [];
        if (!\is_array($value) || !array_is_list($value)) {
            throw $this->wrong($key, 'a list of entries');
        }
        $entries = [];
        foreach ($value as $item) {
            if (!\is_array($item)) {
                throw $this->wrong($key, 'a list of entries');
            }
            $entries[] = $item;
        }
        return $entries;
    }

    private function wrong(string $key, string $expected): CodegenException
    {
        return new CodegenException(\sprintf('%s holds %s as its %s, which is %s.', $this->what, get_debug_type($this->entry[$key] ?? null), $key, $expected));
    }
}
