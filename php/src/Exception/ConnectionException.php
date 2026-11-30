<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * A request that failed because its connection could not carry it: the connection was lost, or had closed before the
 * request was written.
 */
abstract class ConnectionException extends \RuntimeException implements MnemicException {}
