<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * Why a call got no server, by the names the conformance kit uses.
 *
 * @internal
 */
enum Refusal: string
{
    case NoWritableServer = 'NO_WRITABLE_SERVER';
    case NoReadableServer = 'NO_READABLE_SERVER';
    case NoServerAnswered = 'NO_SERVER_ANSWERED';
    case ServersNotOneGroup = 'SERVERS_NOT_ONE_GROUP';
    /** The call had a server, and no connection to it opened in time. */
    case Opening = 'opening';
    case Credentials = 'credentials';
    case Certificate = 'certificate';
    /** A server that has the last word refused the Connect of the call, or none came that has it. */
    case ConnectRefused = 'connectRefused';
    /** A server refused the Connect of the call for now until the time to choose one was over. */
    case ConnectBusy = 'connectBusy';
    /** Its time is over while a server fits that its work failed on: it fails with what ended its last attempt. */
    case LastAttempt = 'last';
    /** The call reads after a position that is none of its group and database. */
    case PositionOfAnother = 'after';
    case Closed = 'closed';
}
