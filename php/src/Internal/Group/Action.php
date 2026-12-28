<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * What the rules decided is to be done.
 *
 * @internal
 */
enum Action
{
    /** Open a connection to the server's address, whose Connect-Ok, or failure, ends its check. */
    case Check;
    /** Close what the server's check has opened: no call needs it any more. */
    case CloseCheck;
    /** Send a Ping on the server's watch. */
    case Ping;
    /** Send a Ping on every connection of the server that awaits an answer. */
    case Probe;
    /** Send a Ping, with the short time for a sign of life, on the server's watch and on every connection of it that awaits an answer. */
    case ProbeShort;
    /** Close the server's idle connections. */
    case Close;
    /** Close the connections to the server that were opened for it to carry work on. */
    case CloseThrough;
    /** Close everything the client has with the server, whose leased connections finish their work first. */
    case Forget;
    /** The call has its answer: a server, a refusal, or that it waits. */
    case Answer;
    /** Tell the application that the servers known changed. */
    case Changed;
}
