<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\ErrorClass;
use Mnemic\Mql\Scanner;

/**
 * The one table that says what is sent again on servers that hold the same data, so that no write is ever sent twice.
 * Whatever may have taken effect is not repeated, and what the table does not know, a class of errors a later server has
 * among it, is not either.
 *
 * @internal
 */
final class SentAgain
{
    /**
     * The first words of the statements that the end of a session takes back with their transaction. Any other may commit by
     * itself: a `COMMIT`, what stands behind a `ROLLBACK`, and what commits beside an open transaction, such as `GRANT` or a
     * statement a plugin adds. No list of those stays complete.
     */
    private const array TAKEN_BACK = ['FROM', 'WITH', 'INSERT', 'UPDATE', 'REPLACE', 'DELETE', 'SEAL', 'UNSEAL'];

    private function __construct() {}

    /**
     * Whether something of a batch of these statements may be saved before the `COMMIT` its client sends, so that all of it sent
     * again might be saved twice. Such a batch is sent again only when nothing of it was written.
     *
     * @param list<string> $texts
     */
    public static function maySave(array $texts): bool
    {
        foreach ($texts as $text) {
            if (!\in_array(strtoupper(Scanner::leadingWord($text) ?? ''), self::TAKEN_BACK, true)) {
                return true;
            }
        }
        return false;
    }

    /** Whether a statement only takes back what its transaction did. */
    public static function isRollback(string $text): bool
    {
        return strtoupper(Scanner::leadingWord($text) ?? '') === 'ROLLBACK';
    }

    public static function after(Work $work, AttemptEnd $end): Next
    {
        return match ($work) {
            Work::Statement => self::afterStatement($end),
            Work::DeclaredRead => self::afterRead($end),
            Work::Transaction => self::afterTransaction($end),
            Work::Pinned => Next::Fail,
        };
    }

    /**
     * Whether the server of an attempt that ended so is one the work failed on, which goes last when the next is chosen. A
     * conflict and a lack of resources say nothing about the server.
     */
    public static function failedOn(AttemptEnd $end): bool
    {
        return $end->kind !== EndKind::Answered || ($end->class !== ErrorClass::Conflict && $end->class !== ErrorClass::ResourcePressure);
    }

    /** What follows an answer to what became of a transaction. A word this client does not know decides nothing. */
    public static function afterAnswer(string $state): Settled
    {
        return match ($state) {
            'committed' => Settled::Return,
            'not-committed' => Settled::Changed,
            'running' => Settled::Ask,
            default => Settled::Unknown,
        };
    }

    /** What follows an error in answer to that question, null for a class this client does not know. */
    public static function afterRefusal(?ErrorClass $class): Settled
    {
        return $class === ErrorClass::Transient ? Settled::Ask : Settled::Unknown;
    }

    private static function afterStatement(AttemptEnd $end): Next
    {
        return match (true) {
            $end->kind === EndKind::Lost, $end->kind === EndKind::Answered && $end->outcome === true => Next::Unknown,
            $end->rows => Next::Fail,
            $end->kind === EndKind::NotWritten => Next::Uncounted,
            $end->kind === EndKind::NotRun, $end->outcome === false && $end->class === ErrorClass::Transient => Next::Changed,
            default => Next::Fail,
        };
    }

    private static function afterRead(AttemptEnd $end): Next
    {
        return match (true) {
            $end->rows => Next::Fail,
            $end->kind === EndKind::NotWritten => Next::Uncounted,
            $end->kind !== EndKind::Answered => Next::Changed,
            $end->refusedUser => Next::OnWritable,
            $end->outcome !== true && $end->class === ErrorClass::Transient => Next::Changed,
            default => Next::Fail,
        };
    }

    private static function afterTransaction(AttemptEnd $end): Next
    {
        return match (true) {
            $end->kind === EndKind::NotWritten => Next::Uncounted,
            $end->kind === EndKind::NotRun => Next::Changed,
            $end->kind === EndKind::Lost => $end->commitWritten ? Next::Settle : Next::Changed,
            $end->outcome === true, $end->outcome === null && $end->commitWritten => Next::Settle,
            $end->class === ErrorClass::Transient => Next::Changed,
            $end->class?->isRetryable() === true => Next::Again,
            default => Next::Fail,
        };
    }
}
