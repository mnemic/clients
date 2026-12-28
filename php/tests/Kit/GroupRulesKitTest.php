<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Kit;

use Mnemic\ErrorClass;
use Mnemic\Internal\Group\AttemptEnd;
use Mnemic\Internal\Group\EndKind;
use Mnemic\Internal\Group\Next;
use Mnemic\Internal\Group\Position;
use Mnemic\Internal\Group\SentAgain;
use Mnemic\Internal\Group\Settled;
use Mnemic\Internal\Group\Timers;
use Mnemic\Internal\Group\Work;
use Mnemic\Tests\Support\GroupTrace;
use Mnemic\Tests\Support\Kit;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * The kit's `group-rules.json`: every trace of the rules by which a client works with several servers, the table of what is
 * sent again for every combination of work and end, and the texts of a position.
 */
final class GroupRulesKitTest extends TestCase
{
    private const string FILE = 'group-rules.json';

    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function traces(): array
    {
        return Kit::cases(self::FILE, 'traces');
    }

    /**
     * @param array<string, mixed> $trace
     */
    #[DataProvider('traces')]
    public function testATraceHasTheResultItSays(array $trace): void
    {
        GroupTrace::play($trace, new Timers());
    }

    public function testTheTimesTheTracesRunByAreTheClients(): void
    {
        $kit = Kit::load(self::FILE);
        self::assertSame([...Kit::object($kit['timers']), ...Kit::object($kit['timersWithoutWatches'])], get_object_vars(new Timers()));
    }

    public function testEachPositionIsReadOrRefused(): void
    {
        foreach (Kit::entries(self::FILE, 'positions') as $entry) {
            $text = Kit::string($entry['text']);
            $position = Position::tryParse($text);
            if (($entry['valid'] ?? true) === false) {
                self::assertNull($position, $text);
                continue;
            }
            self::assertNotNull($position, $text);
            self::assertTrue(GroupTrace::group(Kit::int($entry['group']))->equals($position->group), $text);
            self::assertSame($entry['value'], (string) $position->value);
            self::assertSame($entry['database'], $position->database);
            self::assertSame($text, (string) $position);
        }
    }

    public function testEveryCombinationOfWorkAndEndHasTheOneNextStepTheTableSays(): void
    {
        $rows = Kit::entries(self::FILE, 'sentAgain');
        $combinations = 0;
        foreach (Work::cases() as $work) {
            foreach (self::ends($work) as $end) {
                $next = array_values(array_filter($rows, static fn(array $row): bool => self::covers($row, $work, $end)));
                $what = $work->value . ' ' . json_encode($end, \JSON_THROW_ON_ERROR);
                self::assertCount(1, $next, $what);
                self::assertSame($next[0]['next'], SentAgain::after($work, $end)->value, $what);
                $combinations++;
            }
        }
        self::assertGreaterThan(300, $combinations);
        foreach ($rows as $row) {
            self::assertNotNull(Next::tryFrom(Kit::string($row['next'])));
        }
    }

    public function testOnlyTheClassesTheKitNamesKeepTheServer(): void
    {
        $keeps = Kit::list(Kit::load(self::FILE)['keepsServer']);
        foreach ([...ErrorClass::cases(), null] as $class) {
            self::assertSame(!\in_array($class?->name, $keeps, true), SentAgain::failedOn(new AttemptEnd(EndKind::Answered, $class)));
        }
        self::assertTrue(SentAgain::failedOn(new AttemptEnd(EndKind::Lost)));
        self::assertTrue(SentAgain::failedOn(new AttemptEnd(EndKind::NotWritten)));
        self::assertTrue(SentAgain::failedOn(new AttemptEnd(EndKind::NotRun)));
    }

    public function testWhatBecameOfATransactionDecidesWhatFollows(): void
    {
        $refused = [];
        foreach (Kit::entries(self::FILE, 'settled') as $row) {
            $next = Settled::from(Kit::string($row['next']));
            if (isset($row['answer'])) {
                self::assertSame($next, SentAgain::afterAnswer(Kit::string($row['answer'])));
            } elseif (isset($row['refused'])) {
                foreach (Kit::list($row['refused']) as $class) {
                    $refused[] = $class;
                    self::assertSame($next, SentAgain::afterRefusal(self::class(Kit::string($class))));
                }
            } else {
                // A lost answer is asked for again, and a server that does not answer such questions leaves it unknown.
                self::assertSame(isset($row['lost']) ? Settled::Ask : Settled::Unknown, $next);
            }
        }
        self::assertCount(\count(ErrorClass::cases()) + 1, $refused);
    }

    /**
     * Every way an attempt can end, with each value of every member that means something for it.
     *
     * @return \Generator<AttemptEnd>
     */
    private static function ends(Work $work): \Generator
    {
        $rows = $work === Work::Transaction ? [false] : [false, true];
        $commits = $work === Work::Transaction ? [false, true] : [false];
        foreach (EndKind::cases() as $kind) {
            $answered = $kind === EndKind::Answered;
            foreach ($answered ? [...ErrorClass::cases(), null] : [null] as $class) {
                foreach ($answered ? [false, true, null] : [null] as $outcome) {
                    foreach ($answered && $work === Work::DeclaredRead ? [false, true] : [false] as $refusedUser) {
                        foreach ($rows as $row) {
                            foreach ($commits as $commit) {
                                yield new AttemptEnd($kind, $class, $outcome, $row, $commit, $refusedUser);
                            }
                        }
                    }
                }
            }
        }
    }

    /**
     * @param array<string, mixed> $row
     */
    private static function covers(array $row, Work $work, AttemptEnd $end): bool
    {
        $is = [
            'work' => $work->value,
            'end' => $end->kind->value,
            'class' => $end->class->name ?? 'unknown',
            'outcome' => $end->outcome === null ? null : (int) $end->outcome,
            'rows' => $end->rows,
            'commitWritten' => $end->commitWritten,
            'refusedUser' => $end->refusedUser,
        ];
        foreach (array_diff_key($row, ['next' => 0]) as $member => $values) {
            self::assertArrayHasKey($member, $is);
            if (!\in_array($is[$member], \is_array($values) ? $values : [$values], true)) {
                return false;
            }
        }
        return true;
    }

    private static function class(string $name): ?ErrorClass
    {
        foreach (ErrorClass::cases() as $class) {
            if ($class->name === $name) {
                return $class;
            }
        }
        self::assertSame('unknown', $name);
        return null;
    }
}
