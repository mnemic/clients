<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * The connection ended after the request was written and before its answer arrived, so its outcome is unknown: a
 * write it carried may have committed.
 */
final class ConnectionLostException extends ConnectionException {}
