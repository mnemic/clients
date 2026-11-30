<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Integration;

use Mnemic\Exception\UserException;
use Mnemic\Exception\ValueException;
use Mnemic\PinnedReference;
use Mnemic\Pool;
use Mnemic\Statement;
use Mnemic\StatementBuilder;

/**
 * The client reads statement text as the live server does: a statement's first word past the six characters MQL skips
 * and comments, and no other white space, which `subscribe` refuses before sending; and the statement builder's names
 * holding brackets and apostrophes, which the catalog spells as the builder writes them, its values inside array
 * literals and array edits, a name that begins as a value does copied in parentheses after a `:`, and the array of
 * pinned arrays `COLLECT_ARRAY` gathers.
 */
final class StatementTextTest extends IntegrationTestCase
{
    public function testTheFirstWordIsReadAsTheServerReadsIt(): void
    {
        $connection = $this->prepared('php_first_word', [
            'BEGIN MIGRATION 0',
            'CREATE COLLECTION [App].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY)',
            'COMMIT MIGRATION',
        ]);
        $pool = new Pool(self::url($connection->database()));
        try {
            foreach ([' ', "\t", "\n", "\x0B", "\x0C", "\r", "/* a note */\x0B", "-- a note\r"] as $skipped) {
                self::assertSame(0, $pool->execute($skipped . 'FROM [App].[Items]')->rowCount, json_encode($skipped, \JSON_THROW_ON_ERROR));
                $pool->subscribe($skipped . 'SUBSCRIBE TO [App].[Items]')->close();
            }
            foreach (["\u{00A0}", "\u{0085}", "\u{2028}", "\u{3000}", "/* a note */\u{202F}"] as $other) {
                $shown = json_encode($other, \JSON_THROW_ON_ERROR);
                try {
                    $pool->execute($other . 'FROM [App].[Items]');
                    self::fail($shown . ' before the first word was read past.');
                } catch (UserException $error) {
                    self::assertSame('SYNTAX_ERROR', $error->errorCode, $shown);
                }
                try {
                    $pool->subscribe($other . 'SUBSCRIBE TO [App].[Items]');
                    self::fail($shown . ' before SUBSCRIBE was sent.');
                } catch (ValueException) {
                    // Refused before it was sent.
                }
            }
        } finally {
            $pool->close();
        }
    }

    public function testTheBuildersNamesAndValuesAreReadAsTheServerReadsThem(): void
    {
        $connection = $this->connect($this->database('php_builder'));
        $collection = ['Sales [EU]', "O'Brien]s"];
        $connection->execute('BEGIN MIGRATION 0');
        $connection->execute('CREATE COLLECTION [Shop].[Customers] (Temporal: TRUE) WITH SCHEMA ([Id] INT64 PRIMARY KEY)');
        $connection->execute(Statement::builder()->text('CREATE COLLECTION ')->name(...$collection)
            ->text(' WITH SCHEMA ([Id] INT32 PRIMARY KEY, ')->name("it's")->text(' STRING, ')->name('1st')
            ->text(' STRING, [Copy] STRING, [Tags] ARRAY STRING, [Pins] ARRAY INT64 PINNED REFERENCES [Shop].[Customers])')->build());
        $connection->execute('COMMIT MIGRATION');

        $written = Statement::builder()->name(...$collection)->build()->text;
        self::assertSame("[Sales [EU]]].[O'Brien]]s]", $written);
        $spelled = $connection->query('FROM [Mnemic].[Collections] WHERE [Name] = @name SELECT [Name]', ['name' => $written])->toList();
        self::assertSame([$written], array_map(static fn($row): mixed => $row['Name'], $spelled));

        $connection->execute('INSERT INTO [Shop].[Customers] ([Id]: 7)');
        $connection->execute(Statement::builder()->text('INSERT INTO ')->name(...$collection)->text(' ([Id]: 1, ')->name("it's")->text(': ')->value("o'clock")
            ->text(', ')->name('1st')->text(': ')->value('first')->text(', [Tags]: [')->value('b')->text(', ')->value('c')->text('], [Pins]: [PIN(7, 1), PIN(7, 1)])')->build());
        $connection->execute(Statement::builder()->text('UPDATE ')->name(...$collection)->text(' SET ([Copy]: ')->name('1st')
            ->text(', ALTER [Tags] (APPEND [')->value('d')->text('], INSERT [')->value('a')->text('] AT 0, REPLACE [')->value('B')->text('] AT 1)) WHERE [Id] = ')->value(1)->build());

        $read = Statement::builder()->text('FROM ')->name(...$collection)->text(' [t] WHERE [t].')->name("it's")->text(' = ')->value("o'clock")
            ->text(' SELECT [t].')->name("it's")->text(' AS [Quote], [t].[Copy] AS [Copy], [t].[Tags] AS [Tags]')->build();
        $rows = $connection->query($read)->toList();
        self::assertCount(1, $rows);
        self::assertSame(['Quote' => "o'clock", 'Copy' => 'first', 'Tags' => ['a', 'B', 'c', 'd']], $rows[0]->toArray());

        // COLLECT_ARRAY over a pinned array is an array of arrays of pins.
        $lists = $connection->query(self::select($collection, ' SELECT COLLECT_ARRAY([Pins]) AS [Lists]'))->toList();
        self::assertCount(1, $lists);
        $collected = $lists[0]['Lists'];
        self::assertIsArray($collected);
        self::assertCount(1, $collected);
        self::assertIsArray($collected[0]);
        self::assertCount(2, $collected[0]);
        foreach ($collected[0] as $pin) {
            self::assertInstanceOf(PinnedReference::class, $pin);
            self::assertSame([7, 1], [$pin->key, $pin->revision]);
        }
    }

    /**
     * @param list<string> $collection
     */
    private static function select(array $collection, string $rest): Statement
    {
        return (new StatementBuilder())->text('FROM ')->name(...$collection)->text($rest)->build();
    }
}
