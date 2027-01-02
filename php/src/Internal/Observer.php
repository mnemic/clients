<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\Protocol\ServerGroup;

/**
 * Who a connection tells what it learns of its server's group, and of its statements and its end. An observer is told while
 * the connection routes what it read, so it uses no connection and reads nothing.
 *
 * @internal
 */
interface Observer
{
    /** The server told anew of its group. */
    public function reported(ServerGroup $report): void;

    /** A statement was handed to the connection. */
    public function sent(Pending $statement): void;

    /** A statement settled, by its answer or by the failure that ended it. */
    public function settled(Pending $statement): void;

    /** Nobody waits for the answer of a statement any more, which is still to come: its caller left it, or cancelled it. */
    public function givenUp(Pending $statement): void;

    /** The connection ended by a failure or by the server, never by the application. */
    public function ended(): void;
}
