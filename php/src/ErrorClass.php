<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * The class of an error a server answers, the byte of an Error frame, each case named as MQL names the class.
 */
enum ErrorClass: int
{
    /** The request is wrong: an invalid statement, a constraint violation, a missing privilege. Not retryable unchanged. */
    case User = 0;
    /** Temporary contention or backpressure; back off and retry. */
    case Transient = 1;
    /** A write conflict between transactions; retry the whole transaction. */
    case Conflict = 2;
    /** The statement was cancelled, or the session was terminated. */
    case Cancellation = 3;
    /** A schema or constraint validation failure. */
    case Validation = 4;
    /** A memory, disk or connection budget was exceeded; it may pass under lower load. */
    case ResourcePressure = 5;
    /** Proven corruption of stored data. */
    case StructuralCorruption = 6;
    /** An engine invariant broke; a defect of the server. */
    case ContractViolation = 7;
    /** A plugin hook failed or timed out. */
    case PluginFault = 8;
    /** A failure no other class covers. */
    case Internal = 9;

    /**
     * Whether a retried transaction runs again after an error of this class: `Transient`, `Conflict` and
     * `ResourcePressure`.
     */
    public function isRetryable(): bool
    {
        return $this === self::Transient || $this === self::Conflict || $this === self::ResourcePressure;
    }
}
