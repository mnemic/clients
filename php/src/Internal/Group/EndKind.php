<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * How one attempt ended, when it did not succeed.
 *
 * @internal
 */
enum EndKind: string
{
    /** Not one byte of a request was written, for a transaction not one of its `BEGIN`. */
    case NotWritten = 'notWritten';
    /** A SessionEnded or a SessionTerminated failed the request, which the server therefore never ran. */
    case NotRun = 'notRun';
    /** The server answered with an error. */
    case Answered = 'answered';
    /** The connection failed after the first byte was written and before the answer was whole. */
    case Lost = 'lost';
}
