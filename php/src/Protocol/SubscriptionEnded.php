<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\ErrorClass;
use Mnemic\Exception\ServerException;
use Mnemic\Protocol\Event\Push;
use Mnemic\Protocol\Internal\FrameFields;
use Mnemic\Protocol\Internal\Reader;

/**
 * The server ended a change subscription while the session continues, always `User / COLLECTION_NOT_FOUND`: a
 * committed drop removed what it needs. It is the subscription's last frame.
 */
final readonly class SubscriptionEnded implements Push
{
    public const string CODE = 'COLLECTION_NOT_FOUND';

    public function __construct(
        public string $subscriptionId,
        public string $message,
        public ErrorClass $errorClass,
        public string $code,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'A SubscriptionEnded');
        $subscriptionId = FrameFields::subscriptionId($reader);
        $message = $reader->textU16('the message');
        $class = FrameFields::errorClass($reader);
        $code = FrameFields::code($reader);
        $reader->finish();
        if ($class !== ErrorClass::User || $code !== self::CODE) {
            throw $reader->malformed(\sprintf('it carries %s/%s, not User/COLLECTION_NOT_FOUND.', $class->name, $code));
        }
        return new self($subscriptionId, $message, $class, $code);
    }

    public function toException(): ServerException
    {
        return ServerException::of($this->message, $this->errorClass, $this->code);
    }
}
