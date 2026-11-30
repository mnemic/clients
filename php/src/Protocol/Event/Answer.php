<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Event;

/**
 * An event of one request, by its identifier: a frame of its answer, or the `RequestFailed` of a request that can no
 * longer get one.
 */
interface Answer extends Event
{
    /** The identifier of the request the event belongs to. */
    public function requestId(): int;
}
