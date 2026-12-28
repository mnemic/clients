<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * What became of a transaction, as the servers of a group remember it.
 */
final readonly class TransactionOutcome
{
    public const string COMMITTED = 'committed';
    public const string NOT_COMMITTED = 'not-committed';
    public const string RUNNING = 'running';
    public const string UNKNOWN = 'unknown';

    public function __construct(
        /** `committed` or `not-committed`, which are final, `running`, when it may still commit, or `unknown`. */
        public string $state,
        /** For `committed`, the position of what it wrote, for a read to go after, when the server knows it. */
        public ?string $position = null,
        /** For `unknown`, why no server can tell, a stable code, when it gives one. */
        public ?string $reason = null,
    ) {}
}
