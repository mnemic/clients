<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\Group\Position;
use Mnemic\Internal\Group\ReadBounds;
use Mnemic\Internal\Group\Reads;
use Mnemic\Internal\Group\Staleness;
use Mnemic\Uuid;

/**
 * How a statement's result is delivered, its total count, its read sources and which page of it, what its failure says of
 * a commit, which transaction it commits in, and whether it only reads. None of them changes what the statement computes.
 */
final readonly class RequestOptions
{
    /** The greatest age of a declared read, an hour. */
    public const int MAX_STALENESS_MS = 3_600_000;

    public function __construct(
        /** The answer's ResultEnd carries the number of rows the statement returns. */
        public bool $includeTotalCount = false,
        /** The result schema carries the read sources of its columns. */
        public bool $readSources = false,
        /** The offset of the page's first row, 0 to 2,147,483,647; given with `$pageLimit`. */
        public ?int $pageOffset = null,
        /** The number of rows of the page, 1 to 2,147,483,647; given with `$pageOffset`. */
        public ?int $pageLimit = null,
        /**
         * An error answering the statement says whether its failure left a commit in doubt, and names that commit's
         * transaction. A server of the 1.0 releases refuses the statement as malformed, so set it only for a server
         * known to take it.
         */
        public bool $reportCommitOutcome = false,
        /**
         * The transaction the statement commits in on its own, never the all-zero GUID, so the program knows it before
         * the commit. The server refuses it, and ends what the session holds, inside a transaction or a migration, and a
         * server of the 1.0 releases refuses it as malformed. It identifies the commit and deduplicates nothing.
         */
        public ?Uuid $transactionId = null,
        /**
         * Declares that the statement only reads, from data at most this many milliseconds behind, 0 to 3,600,000, 0 asking
         * for current data. The server refuses a statement that writes before it runs. Only a server that told of a group
         * is sure to know it; a pool sets it itself for a read its `reads` lets go elsewhere.
         */
        public ?int $maxStalenessMs = null,
        /** The position the data of a declared read must have reached, 0 or more, or -1 for none; given with `$maxStalenessMs`. */
        public int $minPosition = -1,
        /**
         * Which server of a group the statement may go to, `writable`, `prefer-writable`, `read-only`,
         * `prefer-read-only` or `nearest`, in place of what the pool or the connection says. With any but `writable` it is
         * declared to only read, and one that writes is refused before it runs.
         */
        public ?string $reads = null,
        /** Seconds the data of such a read may be behind, in place of what the pool or the connection says. */
        public ?float $staleness = null,
        /** The `position` another call or process told, whose write such a read sees. */
        public ?string $after = null,
    ) {
        if (($pageOffset === null) !== ($pageLimit === null)) {
            throw new ValueException('A page needs both its offset and its limit.');
        }
        if ($pageOffset !== null && ($pageOffset < 0 || $pageOffset > 0x7FFFFFFF)) {
            throw new ValueException(\sprintf('A page offset lies from 0 to 2147483647, not %d.', $pageOffset));
        }
        if ($pageLimit !== null && ($pageLimit < 1 || $pageLimit > 0x7FFFFFFF)) {
            throw new ValueException(\sprintf('A page limit lies from 1 to 2147483647, not %d.', $pageLimit));
        }
        if ($maxStalenessMs !== null && ($maxStalenessMs < 0 || $maxStalenessMs > self::MAX_STALENESS_MS)) {
            throw new ValueException(\sprintf('The age of a declared read lies from 0 to 3600000 ms, not %d.', $maxStalenessMs));
        }
        if ($minPosition < -1 || ($minPosition !== -1 && $maxStalenessMs === null)) {
            throw new ValueException('A position a read must have reached is 0 or more, and belongs to a declared read.');
        }
        if ($maxStalenessMs !== null && $transactionId !== null) {
            throw new ValueException('A declared read commits nothing, so it names no transaction.');
        }
        if ($reads !== null) {
            Reads::of($reads);
        }
        if ($staleness !== null) {
            Staleness::of($staleness);
        }
        if ($after !== null) {
            Position::parse($after);
        }
        if ($transactionId?->isNil() === true) {
            throw new ValueException('The transaction a statement names is not the all-zero GUID.');
        }
    }

    /**
     * These options on a connection that reports unknown commit outcomes: they ask for the commit's outcome, and name
     * `$transaction` where they name none.
     *
     * @internal
     */
    public function reporting(?Uuid $transaction): self
    {
        $named = $this->maxStalenessMs === null ? $this->transactionId ?? $transaction : null;
        return new self($this->includeTotalCount, $this->readSources, $this->pageOffset, $this->pageLimit, true, $named, $this->maxStalenessMs, $this->minPosition);
    }

    /**
     * These options for the server the statement goes to: declared to only read within `$bounds`, or, without them, sent
     * as any other statement.
     *
     * @internal
     */
    public function declared(?ReadBounds $bounds): self
    {
        return new self($this->includeTotalCount, $this->readSources, $this->pageOffset, $this->pageLimit, $this->reportCommitOutcome, $bounds === null ? $this->transactionId : null, $bounds->maxStalenessMs ?? $this->maxStalenessMs, $bounds->minPosition ?? $this->minPosition);
    }

    /**
     * The options of a statement without any that only reads within `$bounds`, or null without them.
     *
     * @internal
     */
    public static function declaring(?ReadBounds $bounds): ?self
    {
        return $bounds === null ? null : (new self())->declared($bounds);
    }

    /** The `flags` byte of the ExecuteMql that carries these options. */
    public function flags(): int
    {
        return ($this->includeTotalCount ? 0x01 : 0) | ($this->readSources ? 0x02 : 0) | ($this->pageOffset !== null ? 0x04 : 0)
            | ($this->reportCommitOutcome ? 0x08 : 0) | ($this->transactionId !== null ? 0x10 : 0) | ($this->maxStalenessMs !== null ? 0x20 : 0);
    }
}
