<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * The connection could not be opened: the host resolved to no address that connected, the TLS handshake failed or
 * refused the server's certificate, or the server did not answer the Connect in time. Nothing was sent on it.
 */
class ConnectionFailedException extends ConnectionException {}
