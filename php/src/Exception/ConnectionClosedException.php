<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * The request never reached the server: the connection was closed, had ended or failed its reset before the request
 * was written, so it never ran, or the connection was closed here while its answer was awaited.
 *
 * Its previous exception is why the connection ended: the fault, the end of the server's stream, the transport's
 * failure, or the failure the client closed it with, such as the `TimeoutException` of a bound of its own that
 * passed; none when the application closed it. Telemetry and a retried transaction read the end from it.
 */
final class ConnectionClosedException extends ConnectionException {}
