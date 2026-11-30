<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

use Mnemic\ErrorClass;
use Mnemic\Internal\Failures;

/**
 * A transaction's failure, and the `ROLLBACK` written after it, which failed too: answered with an error, cut short by
 * the connection's end or failed by a SessionTerminated notice. The session may still have held the transaction, so
 * the client closed the connection, whose end rolls it back, and ran nothing again. It answers as the transaction's
 * failure would: `$errorClass` and `$errorCode` are those of the server's error that failure holds, read through its
 * previous exceptions as a retry reads them, `null` when it holds none, so `$errorClass?->isRetryable()` tells whether
 * a retry could cure it. `$failure`, also `getPrevious()`, is that failure, which the message names first, and
 * `$rollback` the rollback's.
 */
final class RollbackFailedException extends \RuntimeException implements MnemicException
{
    /** The class of the server's error the transaction's failure holds, or `null` when it holds none. */
    public readonly ?ErrorClass $errorClass;

    /** The code of the server's error the transaction's failure holds, such as `TX_CONFLICT_FWW`, or `null`. */
    public readonly ?string $errorCode;

    public function __construct(
        public readonly \Throwable $failure,
        public readonly \Throwable $rollback,
    ) {
        parent::__construct(
            $failure->getMessage() . ' The ROLLBACK that followed failed too, so the connection was closed: ' . $rollback->getMessage(),
            0,
            $failure,
        );
        $server = Failures::server($failure);
        $this->errorClass = $server?->errorClass;
        $this->errorCode = $server?->errorCode;
    }
}
