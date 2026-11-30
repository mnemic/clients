<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

/**
 * The kind of change a change notification reports, by its exact name, matched with case.
 */
enum ChangeType: string
{
    case Insert = 'Insert';
    case Update = 'Update';
    case Delete = 'Delete';
    case TemporalEnd = 'TemporalEnd';
    case InsertVersion = 'InsertVersion';
    case VersionActivated = 'VersionActivated';
    case VersionExpired = 'VersionExpired';
    case Seal = 'Seal';
    case Unseal = 'Unseal';
}
