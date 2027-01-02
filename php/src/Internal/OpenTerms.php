<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\CancelHandle;
use Mnemic\Exception\CancelledException;
use Mnemic\TlsOptions;

/**
 * On what terms a connection is opened, beside its URL and options: whether it is a server-level one, whether its server
 * may carry it on to the one that takes writes, and how long it may take.
 *
 * @internal
 */
final readonly class OpenTerms
{
    public function __construct(
        /** Whether it binds no database and starts with no session parameters, as a watch and a check do. */
        public bool $serverLevel = false,
        /** Whether the server may carry the session on to the one that takes writes. */
        public bool $through = false,
        /** The clock's time by which it must be open. */
        public ?float $deadline = null,
        /** The clock's time by which its Connect must be written, before that. */
        public ?float $writeBy = null,
        /** Gives the opening up. */
        public ?CancelHandle $cancel = null,
        /** What the pool trusts its servers by, joined from the URL and the options, or null to join them now. */
        public ?TlsOptions $tls = null,
        /** The 32 bytes of the fingerprint the server's group names for it. */
        public ?string $fingerprint = null,
    ) {}

    /** When something that begins now and may take `$seconds` must be done. */
    public function until(float $now, float $seconds, bool $written): float
    {
        return min($now + $seconds, $this->deadline ?? \INF, $written ? \INF : $this->writeBy ?? \INF);
    }

    public function check(): void
    {
        if ($this->cancel?->isCancelled() === true) {
            throw new CancelledException('The connection was given up before it was open.', false);
        }
    }
}
