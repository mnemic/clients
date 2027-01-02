<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Telemetry;

use Mnemic\Exception\BatchException;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\NameException;
use Mnemic\Exception\NoServerException;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TimeoutException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Exception\UrlException;
use Mnemic\Exception\ValueException;

/**
 * The conventions' `error.type` of a failure, and `db.response.status_code` when the server answered, the same for
 * every telemetry: `<Class>/<CODE>` of an error the server answered, the `Cancellation` error a cancelled statement
 * was answered with included; otherwise `Cancelled`, `Timeout`, `ConnectionFailed`, `ProtocolFault`, `PoolExhausted`,
 * `Refused` or `_OTHER`. A statement on a connection that already ended reports how it ended, through the previous
 * exception it is refused with: `Timeout` after a bound of the client's closed it, `ProtocolFault` after a fault, and
 * `ConnectionFailed` after any other end; after a SessionTerminated or SessionEnded notice it is refused with the
 * notice's error. A commit written and never answered is named by the connection's failure too.
 */
final class ErrorType
{
    private function __construct() {}

    /**
     * @return array{string, ?string} the `error.type`, and the code of an error the server answered
     */
    public static function of(\Throwable $error): array
    {
        if ($error instanceof BatchException && $error->getPrevious() !== null) {
            return self::of($error->getPrevious());
        }
        if ($error instanceof CancelledException) {
            if ($error->server !== null) {
                return [$error->server->errorClass->name . '/' . $error->server->errorCode, $error->server->errorCode];
            }
            return [$error instanceof RequestTimeoutException ? 'Timeout' : 'Cancelled', null];
        }
        if ($error instanceof TransactionOutcomeUnknownException && $error->getPrevious() !== null) {
            // The server answered nothing: the connection's failure names it.
            return self::of($error->getPrevious());
        }
        if ($error instanceof ServerException) {
            return [$error->errorClass->name . '/' . $error->errorCode, $error->errorCode];
        }
        for ($cause = $error instanceof NoServerException ? null : $error; $cause !== null; $cause = $cause->getPrevious()) {
            if ($cause instanceof TimeoutException) {
                return ['Timeout', null];
            }
            if ($cause instanceof ProtocolException) {
                return ['ProtocolFault', null];
            }
        }
        return match (true) {
            $error instanceof ProtocolException => ['ProtocolFault', null],
            $error instanceof ConnectionException => ['ConnectionFailed', null],
            $error instanceof PoolExhaustedException => ['PoolExhausted', null],
            $error instanceof NoServerException => ['NoServer', null],
            $error instanceof ValueException, $error instanceof NameException, $error instanceof UrlException,
            $error instanceof InvalidOperationException, $error instanceof \InvalidArgumentException => ['Refused', null],
            default => ['_OTHER', null],
        };
    }
}
