<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\Mql\Scanner;
use Mnemic\Outcome;
use Mnemic\SessionState;
use Mnemic\Uuid;

/**
 * The statements of a batch as far as they were answered, and which may be written next.
 *
 * A failed read leaves a transaction to commit, so a statement that ends what the session holds or begins another, a boundary
 * by its first word, is written only once every statement in front of it succeeded, and nothing behind it before it did. While
 * the session holds no transaction it began, a statement commits by itself, and none is written before the one in front of it
 * succeeded. So nothing of a batch ever runs behind a statement of it that failed.
 *
 * @internal
 */
final class BatchSteps
{
    private const array ENDS = ['COMMIT', 'ROLLBACK', 'ABORT'];
    private const array BOUNDARIES = [...self::ENDS, 'BEGIN', 'JOIN'];

    /** Whether no statement is a boundary, so that all of them go out behind the batch's `BEGIN TRANSACTION` at once. */
    public readonly bool $whole;
    /** Whether a `COMMIT` among the statements, or one that commits by itself, succeeded, which stays saved. */
    public bool $saved = false;
    /** @var list<Outcome> the answers of the statements that succeeded, up to the first that did not */
    public array $outcomes = [];
    /**
     * Whether the batch began a transaction or a migration that no statement of it ended, by the answer to the last of its
     * boundaries. What a later answer reports may be what another caller of the connection began behind that one.
     */
    private bool $open = true;
    /** @var list<?string> each statement's first word when it is a boundary */
    private readonly array $boundaries;

    /**
     * @param list<string> $texts
     * @param SessionState $holds what the session held by the last answer
     * @param ?Uuid $own the transaction the batch began last
     */
    public function __construct(array $texts, private SessionState $holds, private ?Uuid $own)
    {
        $this->boundaries = array_map(static function (string $text): ?string {
            $word = strtoupper(Scanner::leadingWord($text) ?? '');
            return \in_array($word, self::BOUNDARIES, true) ? $word : null;
        }, $texts);
        $this->whole = array_filter($this->boundaries, is_string(...)) === [];
    }

    /** Whether the statement at `$next` may be written now, with those in front of it answered or not. */
    public function mayGo(int $next): bool
    {
        return $this->whole || $next === \count($this->outcomes)
            || ($this->open && $this->holds->holdsTransaction() && $this->boundaries[$next] === null && $this->boundaries[$next - 1] === null);
    }

    /** Take the answer of the next statement, which succeeded. */
    public function answered(Outcome $outcome): void
    {
        $boundary = $this->boundaries[\count($this->outcomes)];
        // One inside the batch's transaction that commits beside it, as a GRANT does, is not known by its answer.
        $this->saved = $this->saved || $boundary === 'COMMIT' || (!$this->whole && $boundary === null && $this->holdsNothing());
        $this->outcomes[] = $outcome;
        $this->holds = $outcome->sessionState;
        if ($boundary !== null) {
            $this->open = !\in_array($boundary, self::ENDS, true) || !$this->holdsNothing();
            $this->own = $outcome->transactionId;
        }
    }

    /**
     * Whether what the session holds by the last answer, the transaction `$held` or else a migration, is the batch's own to
     * roll back. Behind a `COMMIT` of the batch another caller of the connection may have begun one.
     */
    public function owns(?Uuid $held): bool
    {
        return $this->open && ($held === null || ($this->own !== null && $held->equals($this->own)));
    }

    /**
     * Whether the list itself ended the last that it opened, so that the client has nothing left to commit, also when a
     * statement behind that ran in a transaction another caller began.
     */
    public function endedItself(): bool
    {
        return !$this->open;
    }

    public function isCommit(int $index): bool
    {
        return $this->boundaries[$index] === 'COMMIT';
    }

    private function holdsNothing(): bool
    {
        return ($this->holds->bits & (SessionState::TRANSACTION | SessionState::JOINED_TRANSACTION | SessionState::MIGRATION)) === 0;
    }
}
