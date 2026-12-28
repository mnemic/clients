<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * The connection opened for a call is not open after the time a server may keep a call waiting. It is no failure: the
 * opening goes on as the server's check, and the call looks for another server.
 *
 * @internal
 */
final class SilentOpening extends \Exception
{
    public function __construct(
        public readonly Opening $opening,
    ) {
        parent::__construct('The connection is not open yet.');
    }
}
