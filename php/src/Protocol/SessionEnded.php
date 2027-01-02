<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\ErrorClass;
use Mnemic\Exception\SessionEndedException;
use Mnemic\Protocol\Event\Push;
use Mnemic\Protocol\Internal\FrameFields;
use Mnemic\Protocol\Internal\Reader;

/**
 * The last frame of a connection whose session a server plugin ended for a reason of its own, once the session ran no
 * request and held no transaction or migration: always `Transient / SESSION_ENDED`. A server sends it only to a session
 * whose Connect asked for it, and it fails the requests SessionTerminated would.
 */
final readonly class SessionEnded implements Push
{
    public const string CODE = 'SESSION_ENDED';

    public function __construct(
        /** The plugin's reason, a stable code such as `MAINTENANCE`. */
        public string $reason,
        public string $message,
        public ErrorClass $errorClass,
        public string $code,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'A SessionEnded');
        $reason = $reader->textU8('the reason');
        if (preg_match('/\A[A-Z][A-Z0-9_]{0,63}\z/', $reason) !== 1) {
            throw $reader->malformed('the reason is not 1 to 64 of the letters A to Z, digits and "_" behind a letter.');
        }
        $message = $reader->textU16('the message');
        $class = FrameFields::errorClass($reader);
        $code = FrameFields::code($reader);
        $reader->finish();
        if ($class !== ErrorClass::Transient || $code !== self::CODE) {
            throw $reader->malformed(\sprintf('it carries %s/%s, not Transient/SESSION_ENDED.', $class->name, $code));
        }
        return new self($reason, $message, $class, $code);
    }

    public function toException(): SessionEndedException
    {
        return new SessionEndedException($this->message, $this->reason);
    }
}
