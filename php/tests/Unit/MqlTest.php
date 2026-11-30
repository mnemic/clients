<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Exception\NameException;
use Mnemic\Exception\NameRule;
use Mnemic\Mql\BracketedName;
use Mnemic\Mql\Region;
use Mnemic\Mql\Scanner;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * The MQL text rules the kit leaves out: names that are not UTF-8, qualified names, a statement's first word, and the
 * parameters and places a scan finds.
 */
final class MqlTest extends TestCase
{
    public function testANameThatIsNotUtf8IsRefused(): void
    {
        $rules = [];
        foreach ([static fn(): string => BracketedName::write("a\xFF"), static fn(): string => BracketedName::read("[a\xFF]")] as $call) {
            try {
                $call();
            } catch (NameException $error) {
                $rules[] = $error->rule;
            }
        }
        self::assertSame([NameRule::Utf8, NameRule::Utf8], $rules);
    }

    public function testQualifiedNamesReadIntoTheirParts(): void
    {
        self::assertSame(['Sales [EU]', 'Orders'], BracketedName::readQualified('[Sales [EU]]].[Orders]'));
        self::assertSame(['', 'x].[y'], BracketedName::readQualified('[x]].[y]'));
        $rules = [];
        foreach (['Orders', '[a].b', '[a].[b].[c]', '[a][b]'] as $text) {
            try {
                BracketedName::readQualified($text);
            } catch (NameException $error) {
                $rules[] = $error->rule;
            }
        }
        self::assertSame([NameRule::Unopened, NameRule::Trailing, NameRule::Trailing, NameRule::Trailing], $rules);
    }

    /**
     * @return array<string, array{string, string|null}>
     */
    public static function leadingWords(): array
    {
        return [
            'a keyword' => ['FROM [a].[b]', 'FROM'],
            'in its own case' => ["  insert\tINTO", 'insert'],
            'past comments' => ["-- note\r/* a /* nested */ one */ SUBSCRIBE TO x", 'SUBSCRIBE'],
            'a word with digits' => ['SUBSCRIBE1 x', 'SUBSCRIBE1'],
            'a letter beyond ASCII ends the word' => ["SUBSCRIBE\u{00E9}", 'SUBSCRIBE'],
            'a zero-width space ends the word' => ["SUBSCRIBE\u{200B}TO", 'SUBSCRIBE'],
            'a no-break space begins no word' => ["\u{00A0}SUBSCRIBE", null],
            'an ideographic space begins no word' => ["\u{3000}FROM", null],
            'a digit begins no word' => ['1 + 1', null],
            'an unclosed comment holds no token' => ['/* FROM', null],
            'nothing' => ['  ', null],
            'an underscore begins one' => ['_x', '_x'],
        ];
    }

    #[DataProvider('leadingWords')]
    public function testAStatementsFirstWordIsReadPastWhatTheLexerSkips(string $text, ?string $word): void
    {
        self::assertSame($word, Scanner::leadingWord($text));
    }

    public function testAScanFindsTheParametersOutsideStringsCommentsAndNames(): void
    {
        $text = "FROM [a@p1] WHERE [x] = @p2 AND [y] = '@p3' -- @p4\n AND [z] = @_p5x /* @p6 */ @";
        $scan = Scanner::scan($text);
        self::assertSame([[strpos($text, '@p2'), 'p2'], [strpos($text, '@_p5x'), '_p5x']], $scan->parameters);
        self::assertNull($scan->unclosed);
        self::assertSame(Region::NAME, $scan->placeAt(7));
        self::assertSame(Region::STRING, $scan->placeAt((int) strpos($text, '@p3')));
        self::assertSame(Region::COMMENT, $scan->placeAt((int) strpos($text, '@p4')));
        self::assertNull($scan->placeAt((int) strpos($text, '@p2')));
        self::assertSame(Region::STRING, Scanner::scan("SELECT 'it''s")->unclosed);
        self::assertSame(Region::NAME, Scanner::scan('FROM [a]]')->unclosed);
        self::assertSame(Region::COMMENT, Scanner::scan('FROM /* /* */')->unclosed);
    }
}
