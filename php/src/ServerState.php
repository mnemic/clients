<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * What a client holds true of one of the servers it knows.
 */
enum ServerState: string
{
    /** Nothing answered there yet, or, in a client without background work, not lately. */
    case New = 'New';
    /** It answers, and gets new work. */
    case Up = 'Up';
    /** A connection to it failed after it had answered; it is checked, and gets no new work meanwhile. */
    case Suspect = 'Suspect';
    /** Its last check could not reach it. */
    case Down = 'Down';
    /** It refused the user, presented a certificate the client does not trust, or is not of the client's group. */
    case Refused = 'Refused';
}
