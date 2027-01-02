<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\ServerAddress;

/**
 * One server in the list of a `ServerGroup`: its name in the group, compared byte for byte, and where a client reaches it.
 */
final readonly class GroupServer
{
    public function __construct(
        public string $id,
        /** The host a client connects to, an IPv6 address without its brackets. */
        public string $host,
        public int $port,
        /** The 32 bytes of the fingerprint of the certificate the server presents, or null when the list names none. */
        public ?string $fingerprint = null,
    ) {}

    public function address(): ServerAddress
    {
        return new ServerAddress($this->host, $this->port);
    }
}
