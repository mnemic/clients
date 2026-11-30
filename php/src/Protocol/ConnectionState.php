<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

/**
 * Where a connection is in its life.
 */
enum ConnectionState
{
    /** Requests may be sent. */
    case Open;
    /** The server ended the session with SessionTerminated; every request fails with it. */
    case Terminated;
    /** The server broke the protocol; the connection is closed. */
    case Faulted;
    /** The stream ended, a session reset failed, or the connection was closed here. */
    case Closed;
}
