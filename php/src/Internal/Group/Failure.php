<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * What failed on a server.
 *
 * @internal
 */
enum Failure: string
{
    case Opening = 'opening';
    /** A watch got no Pong in time. */
    case Ping = 'ping';
    /** A connection ended in use, or read SessionEnded or SessionTerminated. */
    case Ended = 'ended';
    /** A watch ended while nothing was asked of it. */
    case WatchEnded = 'watchEnded';
    /** The server refused the user or the password. */
    case Credentials = 'credentials';
    case Certificate = 'certificate';
    /** The server told of another group, or of none. */
    case AnotherGroup = 'anotherGroup';

    /** Whether the server itself was reached and would not have the client, or the client not it. */
    public function isRefusal(): bool
    {
        return $this === self::Credentials || $this === self::Certificate;
    }
}
