<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * What the client holds true of its servers together.
 *
 * @internal
 */
enum GroupState: string
{
    /** No address has answered yet. */
    case Finding = 'Finding';
    /** The only address told of no group, or the client stays on it whatever it tells. */
    case Single = 'Single';
    /** A server told of the client's group. */
    case Following = 'Following';
    /** The given addresses are not those of one group, so every call fails. */
    case Split = 'Split';
}
