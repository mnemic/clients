<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * A call the connection's state does not allow, such as cancelling before a Connect succeeded or sending on a
 * connection that used every request identifier.
 */
final class InvalidOperationException extends \LogicException implements MnemicException {}
