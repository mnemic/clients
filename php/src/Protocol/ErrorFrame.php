<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\ErrorClass;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Protocol\Event\Answer;
use Mnemic\Protocol\Internal\FrameFields;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\SessionState;
use Mnemic\Uuid;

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
        /**
         * For a request that asked for its commit's outcome, 1 when the commit of the transaction `$txId` may have taken
         * effect and 0 when the failure left none in doubt; null for any other request, and for an Error that ends after
         * its code, the answer of a server that does not know the option or had not read the request.
         */
        public ?int $outcome = null,
        /** The transaction whose commit may have taken effect. */
        public ?Uuid $txId = null,
    ) {}

    /** Parse the body, whose layout `$withOutcome`, whether the request it answers asked for its commit's outcome, decides. */
    public static function parse(string $body, bool $withOutcome = false): self
    {
        $reader = new Reader($body, 'An Error');
        $requestId = $reader->u32('the request identifier');
        $state = FrameFields::sessionState($reader);
        $message = $reader->textU16('the message');
        $class = FrameFields::errorClass($reader);
        $code = FrameFields::code($reader);
        $outcome = null;
        $txId = null;
        if ($withOutcome && $reader->remaining() > 0) {
            $outcome = $reader->marker('the outcome') ? 1 : 0;
            $txId = $outcome === 1 ? $reader->nonzeroGuid('the transaction in doubt') : null;
        }
        $reader->finish();
        return new self($requestId, $state, $message, $class, $code, $outcome, $txId);
    }

    /** The exception of the error's class, or of a commit of unknown outcome where the error names its transaction. */
    public function toException(): ServerException
    {
        if ($this->txId !== null) {
            return new TransactionOutcomeUnknownException($this->message, $this->errorClass, $this->code, $this->txId, $this->sessionState);
        }
        return ServerException::of($this->message, $this->errorClass, $this->code, $this->sessionState, $this->outcome === null ? null : $this->outcome === 1);
    }

    public function requestId(): int
    {
        return $this->requestId;
    }
}
