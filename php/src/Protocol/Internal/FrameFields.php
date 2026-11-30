<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Internal;

use Mnemic\Bytes;
use Mnemic\ErrorClass;
use Mnemic\Exception\ProtocolException;
use Mnemic\MqlType;
use Mnemic\Protocol\Parameters;
use Mnemic\Protocol\ParameterTag;
use Mnemic\SessionState;
use Mnemic\Uuid;

/**
 * The fields several server frames share: the session-state byte, a subscription identifier, an error class and code,
 * and a typed document key.
 *
 * @internal
 */
final class FrameFields
{
    public const int MAX_SUBSCRIPTION_ID = 255;

    private function __construct() {}

    public static function sessionState(Reader $reader): SessionState
    {
        $bits = $reader->u8('the session state');
        if (!SessionState::isDefined($bits)) {
            throw $reader->malformed(\sprintf('0x%02x is no session state.', $bits));
        }
        return new SessionState($bits);
    }

    /** A subscription identifier: a two-byte length of 1 to 255, then strict UTF-8. */
    public static function subscriptionId(Reader $reader): string
    {
        $length = $reader->u16("the subscription identifier's length");
        if ($length < 1 || $length > self::MAX_SUBSCRIPTION_ID) {
            throw $reader->malformed(\sprintf('a subscription identifier is %d bytes, outside 1 to 255.', $length));
        }
        return $reader->text($length, 'the subscription identifier');
    }

    public static function errorClass(Reader $reader): ErrorClass
    {
        $value = $reader->u8('the error class');
        return ErrorClass::tryFrom($value) ?? throw $reader->malformed(\sprintf('%d is no error class.', $value));
    }

    /** An error code: a one-byte length, never 0, then strict UTF-8. */
    public static function code(Reader $reader): string
    {
        $length = $reader->u8("the error code's length");
        if ($length === 0) {
            throw $reader->malformed('the error code is empty.');
        }
        return $reader->text($length, 'the error code');
    }

    /**
     * A document key: the tag of one of the seven primary-key types, then that tag's encoding of the key.
     *
     * @return array{int|string|Uuid|Bytes, MqlType}
     */
    public static function key(Reader $reader): array
    {
        $tag = ParameterTag::tryFrom($reader->u8("a document key's tag"));
        if ($tag === null || !$tag->isKey()) {
            throw $reader->malformed('a document key has a tag that names no primary-key type.');
        }
        $type = $tag->type();
        $key = Parameters::decode($tag->value, $reader);
        \assert($type !== null && (\is_int($key) || \is_string($key) || $key instanceof Uuid || $key instanceof Bytes));
        return [$key, $type];
    }

    /** Raise the protocol fault of a frame whose fields break a rule beyond their layout. */
    public static function fault(string $message): ProtocolException
    {
        return new ProtocolException($message);
    }
}
