<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Event;

/**
 * What `ClientProtocol` turns the server's bytes, the end of its stream or a close into: an `Answer` to a request, a
 * `Push` the server sent on its own, a `RouteClosed` or the `ConnectionClosed` that ends every connection.
 */
interface Event {}
