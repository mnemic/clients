<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\DateOnly;
use Mnemic\DateTime;
use Mnemic\Decimal;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\Exception\ValueException;
use Mnemic\TimeOnly;
use PHPUnit\Framework\TestCase;

/**
 * The locale an application sets changes nothing the client reads or writes. PCRE's `\d` follows the character tables
 * of the locale, and on Windows a code page's tables take the superscript digits for digits, and `sprintf`'s `%f` writes
 * the locale's decimal separator: so a number, a date or a time is read by its ASCII digits alone, under every locale
 * the platform can set, and a message writes its numbers with a point.
 */
final class LocaleTest extends TestCase
{
    /** Locales whose tables differ from C's: Windows' names, which take bytes beyond ASCII for digits, and POSIX ones. */
    private const array LOCALES = ['C', 'English_United States.1252', 'de-DE', 'de_DE.ISO-8859-1', 'de_DE.UTF-8', 'de_DE'];

    public function testTheLocaleChangesNeitherTheValuesTextNorAMessagesNumbers(): void
    {
        $previous = setlocale(\LC_ALL, '0');
        try {
            foreach (self::LOCALES as $locale) {
                if (setlocale(\LC_ALL, $locale) === false) {
                    continue;
                }
                $texts = [
                    'a decimal' => static fn(): Decimal => Decimal::parse("1\xB2"),
                    'a decimal of a superscript alone' => static fn(): Decimal => Decimal::parse("\xB9"),
                    'a date' => static fn(): DateOnly => DateOnly::parse("2024-01-1\xB9"),
                    'a time' => static fn(): TimeOnly => TimeOnly::parse("1\xB2:00:00"),
                    'a date and time' => static fn(): DateTime => DateTime::parse("2024-01-01T1\xB2:00:00Z"),
                ];
                foreach ($texts as $what => $parse) {
                    try {
                        $parse();
                        self::fail(\sprintf('Under the locale %s, %s holding a superscript digit was read.', $locale, $what));
                    } catch (ValueException) {
                        // Refused, as under every locale.
                    }
                }
                self::assertSame('12.50', Decimal::parse('12.50')->toString(), $locale);
                $exhausted = new PoolExhaustedException('db:5150', 'shop', 1, 0.5);
                self::assertStringContainsString('0.500 s', $exhausted->getMessage(), $locale);
            }
        } finally {
            setlocale(\LC_ALL, \is_string($previous) ? $previous : 'C');
        }
    }
}
