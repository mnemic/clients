<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\ErrorClass;
use Mnemic\Exception\ServerException;
use Mnemic\Protocol\Event\Answer;
use Mnemic\Protocol\Internal\FrameFields;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\SessionState;

/**
 * An Error frame, which ends the answer to a request that failed or was refused. A program decides from the class and
 * the code, never from the message.
 */
final readonly class ErrorFrame implements Answer
{
    public function __construct(
        public int $requestId,
        public SessionState $sessionState,
        public string $message,
        public ErrorClass $errorClass,
        public string $code,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'An Error');
        $requestId = $reader->u32('the request identifier');
        $state = FrameFields::sessionState($reader);
        $message = $reader->textU16('the message');
        $class = FrameFields::errorClass($reader);
        $code = FrameFields::code($reader);
        $reader->finish();
        return new self($requestId, $state, $message, $class, $code);
    }

    /** The exception of the error's class. */
    public function toException(): ServerException
    {
        return ServerException::of($this->message, $this->errorClass, $this->code, $this->sessionState);
    }

    public function requestId(): int
    {
        return $this->requestId;
    }
}
