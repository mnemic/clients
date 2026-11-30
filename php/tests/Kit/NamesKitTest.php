<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Kit;

use Mnemic\Exception\NameException;
use Mnemic\Mql\BracketedName;
use Mnemic\Mql\Scanner;
use Mnemic\Tests\Support\Kit;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * Every vector of the kit's `names.json`: each name written as its bracketed text and placed as a field or a subtype
 * where it may be, each refused name refused by its rule, each bracketed text read as its name or refused by its rule,
 * and each statement scanned to what every `[` in it opens and where that ends.
 */
final class NamesKitTest extends TestCase
{
    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function written(): array
    {
        return Kit::cases('names.json', 'written', 'case');
    }

    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function refused(): array
    {
        return Kit::cases('names.json', 'refused', 'case');
    }

    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function read(): array
    {
        return Kit::cases('names.json', 'read', 'case');
    }

    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function unread(): array
    {
        return Kit::cases('names.json', 'unread', 'case');
    }

    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function brackets(): array
    {
        return Kit::cases('names.json', 'brackets', 'case');
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('written')]
    public function testANameIsWrittenAsItsText(array $entry): void
    {
        $name = Kit::string($entry['name']);
        self::assertSame($entry['text'], BracketedName::write($name));
        self::assertSame($name, BracketedName::read(Kit::string($entry['text'])));
        self::assertSame($entry['field'], BracketedName::isFieldName($name));
        self::assertSame($entry['subtype'], BracketedName::isSubtypeName($name));
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('refused')]
    public function testARefusedNameIsRefusedByItsRule(array $entry): void
    {
        $this->assertRefused($entry['rule'], static fn() => BracketedName::write(Kit::string($entry['name'])));
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('read')]
    public function testABracketedTextReadsAsItsName(array $entry): void
    {
        self::assertSame($entry['name'], BracketedName::read(Kit::string($entry['text'])));
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('unread')]
    public function testAnUnreadTextIsRefusedByItsRule(array $entry): void
    {
        $this->assertRefused($entry['rule'], static fn() => BracketedName::read(Kit::string($entry['text'])));
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('brackets')]
    public function testEachBracketOfAStatementOpensWhatTheKitSays(array $entry): void
    {
        $text = Kit::string($entry['text']);
        $found = [];
        foreach (Scanner::brackets($text) as $bracket) {
            $found[] = ['at' => self::utf16($text, $bracket->at), 'end' => self::utf16($text, $bracket->end), 'kind' => $bracket->kind->value];
        }
        self::assertSame($entry['opens'], $found);
    }

    public function testEverySectionOfTheKitIsRead(): void
    {
        self::assertSame(['written', 'refused', 'read', 'unread', 'brackets'], array_keys(Kit::load('names.json')));
    }

    /** The offset in UTF-16 code units of the byte offset `$offset` of UTF-8 text, as the kit counts offsets. */
    private static function utf16(string $text, int $offset): int
    {
        $units = 0;
        for ($index = 0; $index < $offset; $index++) {
            $byte = \ord($text[$index]);
            if (($byte & 0xC0) !== 0x80) {
                $units += $byte >= 0xF0 ? 2 : 1;
            }
        }
        return $units;
    }

    private function assertRefused(mixed $rule, \Closure $call): void
    {
        try {
            $call();
        } catch (NameException $refused) {
            self::assertSame($rule, $refused->rule->value);
            return;
        }
        self::fail('The name was not refused.');
    }
}
