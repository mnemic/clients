<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Event;

/**
 * A frame the server sent without a request: a Pong, a change or plugin notification, a SubscriptionEnded, a
 * SchemaChanged or a SessionTerminated.
 */
interface Push extends Event {}
