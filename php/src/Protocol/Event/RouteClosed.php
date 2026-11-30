<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Event;

use Mnemic\Exception\MnemicException;

/**
 * The core stopped routing a subscription without a SubscriptionEnded: a reset, a rebinding Connect or a close here,
 * which end it without an error, or the end of the connection, whose failure `$error` is.
 */
final readonly class RouteClosed implements Event
{
    public function __construct(
        public string $subscriptionId,
        public ?MnemicException $error,
    ) {}
}
