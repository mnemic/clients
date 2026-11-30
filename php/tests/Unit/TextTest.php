<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Protocol\NameCaseTable;
use Mnemic\Protocol\Text;
use Mnemic\Tests\Support\Kit;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * The text rules by the client's own tables: strict UTF-8, blank by Unicode's White_Space set alone, and names compared
 * by Unicode 16.0's simple uppercase mappings with U+0131 and U+017F kept, from the repository's shared table.
 */
final class TextTest extends TestCase
{
    /** Unicode's White_Space set, as the framing page lists it. */
    private const array WHITE_SPACE = [0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x20, 0x85, 0xA0, 0x1680, 0x2000, 0x2001, 0x2002,
        0x2003, 0x2004, 0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200A, 0x2028, 0x2029, 0x202F, 0x205F, 0x3000];

    public function testStrictUtf8RefusesWhatUtf8CannotHold(): void
    {
        self::assertTrue(Text::isUtf8("\u{FEFF}a\u{10FFFF}"));
        foreach (["\xC0\xAF", "\xED\xA0\x80", "\xF4\x90\x80\x80", "\xC3", "\x80", "\xFF"] as $bytes) {
            self::assertFalse(Text::isUtf8($bytes), bin2hex($bytes));
        }
    }

    public function testBlankIsTheWhiteSpaceSetExactly(): void
    {
        self::assertTrue(Text::isBlank(''));
        for ($code = 0; $code <= 0x3000; $code++) {
            $character = Kit::chr($code);
            self::assertSame(\in_array($code, self::WHITE_SPACE, true), Text::isBlank($character), \sprintf('U+%04X', $code));
        }
        foreach ([0xFEFF, 0x180E, 0x200B, 0x1C, 0x1F] as $code) {
            self::assertFalse(Text::isBlank(Kit::chr($code) . ' '), \sprintf('U+%04X', $code));
        }
    }

    /**
     * @return array<string, array{string, string, bool}>
     */
    public static function names(): array
    {
        return [
            'ASCII' => ['price', 'PRICE', true],
            'dz digraphs' => ["\u{01C6}", "\u{01C5}", true],
            'sigma forms' => ["\u{03C2}", "\u{03A3}", true],
            'dotless i is kept' => ["\u{0131}", 'I', false],
            'long s is kept' => ["\u{017F}", 'S', false],
            'the Kelvin sign is not k' => ["\u{212A}", 'k', false],
            'sharp s is not SS' => ["\u{00DF}", 'SS', false],
            'dotted capital I is not i' => ["\u{0130}", 'i', false],
            'a mapping Unicode 16.0 added' => ["\u{019B}", "\u{A7DC}", true],
            'a Garay small letter' => ["\u{10D70}", "\u{10D50}", true],
            'a mapping Unicode 17.0 added is not one' => ["\u{A7CF}", "\u{A7CE}", false],
        ];
    }

    #[DataProvider('names')]
    public function testNamesCompareByUnicode16(string $left, string $right, bool $same): void
    {
        self::assertSame($same, Text::sameName($left, $right));
    }

    public function testTheTableIsTheRepositorysSharedTable(): void
    {
        $lines = file(\dirname(__DIR__, 3) . '/unicode/name-case-16.0.0.txt', \FILE_IGNORE_NEW_LINES);
        self::assertIsArray($lines);
        $expected = [];
        foreach ($lines as $line) {
            if ($line === '' || $line[0] === '#') {
                continue;
            }
            [$from, $to] = explode(';', $line);
            $expected[Kit::chr((int) hexdec($from))] = Kit::chr((int) hexdec($to));
        }
        self::assertCount(1475, $expected);
        self::assertSame($expected, NameCaseTable::UPPER);
    }
}
