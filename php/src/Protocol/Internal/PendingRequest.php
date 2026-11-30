<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Internal;

use Mnemic\Protocol\RequestKind;
use Mnemic\Protocol\RowDecoder;

/**
 * A request the core holds until its terminal answer: its frame until it enters the pending-request window, whether
 * the transport took that frame to write, whether it was cancelled, and the decoder of its rows.
 *
 * @internal
 */
final class PendingRequest
{
    /** The length of the body, which counts toward the window's bytes. */
    public readonly int $size;
    public bool $written = false;
    public bool $cancelled = false;
    public ?RowDecoder $decoder = null;

    public function __construct(
        public readonly int $id,
        public readonly RequestKind $kind,
        public readonly int $opcode,
        public string $body,
        /** The ExecuteMql's flags byte, which says whether a total count was asked for. */
        public readonly int $flags = 0,
        /** The database a Connect names, byte for byte. */
        public readonly string $dbName = '',
    ) {
        $this->size = \strlen($body);
    }
}
