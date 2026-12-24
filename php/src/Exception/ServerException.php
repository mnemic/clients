<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

use Mnemic\ErrorClass;
use Mnemic\SessionState;

/**
 * An error the server answered: its class, its stable code and its message, with one subclass per class, so a retry
 * decides by the class alone. A program decides from the class and the code, never from the message.
 */
abstract class ServerException extends \RuntimeException implements MnemicException
{
    /** The server's code for a commit whose outcome it cannot know. */
    public const string COMMIT_OUTCOME_UNKNOWN = 'COMMIT_OUTCOME_UNKNOWN';

    public function __construct(
        string $message,
        public readonly ErrorClass $errorClass,
        public readonly string $errorCode,
        /** What the session held once the request settled, when the error was a request's own answer. */
        public readonly ?SessionState $sessionState = null,
        ?\Throwable $previous = null,
    ) {
        parent::__construct($message, 0, $previous);
    }

    /**
     * Whether running the whole transaction again can help: an error of the class `Transient`, `Conflict` or
     * `ResourcePressure`, and never one that leaves a commit's outcome unknown.
     */
    public function isRetryable(): bool
    {
        return $this->errorClass->isRetryable() && $this->errorCode !== self::COMMIT_OUTCOME_UNKNOWN;
    }

    /**
     * The exception of an error's class: `SessionTerminatedException` for `Cancellation / SESSION_TERMINATED`.
     */
    public static function of(string $message, ErrorClass $class, string $code, ?SessionState $state = null): self
    {
        return match ($class) {
            ErrorClass::User => new UserException($message, $class, $code, $state),
            ErrorClass::Transient => new TransientException($message, $class, $code, $state),
            ErrorClass::Conflict => new ConflictException($message, $class, $code, $state),
            ErrorClass::Cancellation => $code === 'SESSION_TERMINATED'
                ? new SessionTerminatedException($message, $class, $code, $state)
                : new CancellationException($message, $class, $code, $state),
            ErrorClass::Validation => new ValidationException($message, $class, $code, $state),
            ErrorClass::ResourcePressure => new ResourcePressureException($message, $class, $code, $state),
            ErrorClass::StructuralCorruption => new StructuralCorruptionException($message, $class, $code, $state),
            ErrorClass::ContractViolation => new ContractViolationException($message, $class, $code, $state),
            ErrorClass::PluginFault => new PluginFaultException($message, $class, $code, $state),
            ErrorClass::Internal => new InternalException($message, $class, $code, $state),
        };
    }
}
