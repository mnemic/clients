<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

/**
 * The three requests, which share one identifier space; each has its own answer grammar.
 */
enum RequestKind
{
    case Connect;
    case ResetSession;
    case ExecuteMql;
}
