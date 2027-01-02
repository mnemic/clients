<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Internal;

use Mnemic\Protocol\RequestKind;
use Mnemic\Protocol\RowDecoder;

/**
 * A request the core holds until its terminal answer: its frame until it enters the pending-request window, whether
 * the transport took that frame to write, whether it was cancelled, the decoder of its rows, and whether the values set on
 * its answer were read, behind which only its terminal frame comes.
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
    public bool $annotated = false;

    public function __construct(
        public readonly int $id,
        public readonly RequestKind $kind,
        public readonly int $opcode,
        public string $body,
        /** The ExecuteMql's flags byte, which says whether a total count or its commit's outcome was asked for. */
        public readonly int $flags = 0,
        /** What a Connect carries. */
        public readonly ?ConnectRequest $connect = null,
    ) {
        $this->size = \strlen($body);
    }
}
