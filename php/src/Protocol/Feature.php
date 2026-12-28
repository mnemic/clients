<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

/**
 * The features a Connect asks for, a bit each: answers beyond those every client gets, which a server gives the session
 * for its whole life. A server ignores a bit it does not know.
 */
enum Feature: int
{
    /** `Transient / STATEMENT_DRAINED` for a statement the database stopped as it drained its statements. */
    case StatementDrained = 0x01;
    /** The SessionEnded frame, with a reason, when a server plugin ends the session. */
    case SessionEnded = 0x02;
    /** The class and code the loss names, for each statement of a transaction the session lost, in place of `User / TX_ABORTED`. */
    case LostTransactionRefusal = 0x04;
    /** A StatementAnnotations frame before the end of each answer whose values a server plugin set. */
    case StatementAnnotations = 0x08;

    /** What the server knows of the servers that hold the same data, in the Connect-Ok and in ServerGroup frames. */
    case ServerGroup = 0x10;
    /** The server the client reached serves the session itself, since the client chose it. The answers stay as they are. */
    case ServedHere = 0x20;

    /** Every feature the client reads. */
    public const int READ = 0x1F;
}
