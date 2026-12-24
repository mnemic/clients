<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Exception\ValueException;
use Mnemic\Uuid;

/**
 * How a statement's result is delivered, its total count, its read sources and which page of it, what its failure says of
 * a commit, and which transaction it commits in. None of them changes what the statement computes.
 */
final readonly class RequestOptions
{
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
        return new self($this->includeTotalCount, $this->readSources, $this->pageOffset, $this->pageLimit, true, $this->transactionId ?? $transaction);
    }

    /** The `flags` byte of the ExecuteMql that carries these options. */
    public function flags(): int
    {
        return ($this->includeTotalCount ? 0x01 : 0) | ($this->readSources ? 0x02 : 0) | ($this->pageOffset !== null ? 0x04 : 0)
            | ($this->reportCommitOutcome ? 0x08 : 0) | ($this->transactionId !== null ? 0x10 : 0);
    }
}
