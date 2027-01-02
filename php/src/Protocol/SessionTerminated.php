<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\ErrorClass;
use Mnemic\Exception\SessionTerminatedException;
use Mnemic\Protocol\Event\Push;
use Mnemic\Protocol\Internal\FrameFields;
use Mnemic\Protocol\Internal\Reader;

/**
 * The last frame of a connection whose session the server ended, always `Cancellation / SESSION_TERMINATED`, or of one a
 * server plugin ended that did not ask for SessionEnded: every request still awaiting its answer, and every later one,
 * fails with it.
 */
final readonly class SessionTerminated implements Push
{
    public const string CODE = 'SESSION_TERMINATED';

    public function __construct(
        public string $message,
        public ErrorClass $errorClass,
        public string $code,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'A SessionTerminated');
        $message = $reader->textU16('the message');
        $class = FrameFields::errorClass($reader);
        $code = FrameFields::code($reader);
        $reader->finish();
        if ($class !== ErrorClass::Cancellation || $code !== self::CODE) {
            throw $reader->malformed(\sprintf('it carries %s/%s, not Cancellation/SESSION_TERMINATED.', $class->name, $code));
        }
        return new self($message, $class, $code);
    }

    public function toException(): SessionTerminatedException
    {
        return new SessionTerminatedException($this->message, $this->errorClass, $this->code);
    }
}
