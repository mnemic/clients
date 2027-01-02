<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\Binary;
use Mnemic\SessionParameter;

/**
 * The frames a client sends. Each builder returns a frame's body, the bytes after its opcode; `frame` adds the length
 * and the opcode. Text that is not strict UTF-8 is refused before anything is built.
 */
final class ClientFrames
{
    public const int PROTOCOL_VERSION = 1;

    private function __construct() {}

    /** A whole frame: the length, which counts the opcode and the body, then the opcode and the body. */
    public static function frame(int $opcode, string $body): string
    {
        return Binary::packI32(\strlen($body) + 1) . \chr($opcode) . $body;
    }

    /**
     * A Connect body: protocol version 1, then the database name, the user name and the password, and the features asked
     * for, a `Feature` bit each, left out when there are none, as every client of the 1.0 releases does.
     */
    public static function connect(int $requestId, string $dbName, string $user, #[\SensitiveParameter] string $password, int $features = 0): string
    {
        return self::requestId($requestId) . Binary::packU16(self::PROTOCOL_VERSION)
            . self::textU16($dbName, 'The database name') . self::textU16($user, 'The user name')
            . self::textU16($password, 'The password') . ($features === 0 ? '' : Binary::packU32($features));
    }

    /**
     * A ConnectWithSessionParameters body: a Connect's with its features always present, then the session parameters
     * the session starts with, in the order of their names.
     *
     * @param array<array-key, SessionParameter> $sessionParameters
     */
    public static function connectWithSessionParameters(int $requestId, string $dbName, string $user, #[\SensitiveParameter] string $password, array $sessionParameters, int $features = 0): string
    {
        $ordered = SessionParameter::ordered($sessionParameters);
        $body = self::connect($requestId, $dbName, $user, $password) . Binary::packU32($features) . Binary::packU16(\count($ordered));
        foreach ($ordered as $parameter) {
            $body .= ($parameter->optional ? "\x01" : "\x00") . Binary::packU16(\strlen($parameter->name)) . $parameter->name
                . Binary::packU16(\strlen($parameter->value)) . $parameter->value;
        }
        return $body;
    }

    /** A ResetSession body: the request identifier and nothing else. */
    public static function resetSession(int $requestId): string
    {
        return self::requestId($requestId);
    }

    /** A CancelRequest body: the identifier of the ExecuteMql to cancel. */
    public static function cancelRequest(int $targetRequestId): string
    {
        return self::requestId($targetRequestId);
    }

    /** A Ping body: opaque bytes, which the Pong echoes cut to their first 64. */
    public static function ping(string $payload = ''): string
    {
        return $payload;
    }

    /**
     * An ExecuteMql body: the identifier, the delivery options, the transaction the statement commits in when they name
     * one, the bounds of a declared read, the statement's text as written, and its parameters.
     *
     * @param array<array-key, mixed> $parameters each name without its `@`, and its value
     */
    public static function executeMql(int $requestId, string $mql, array $parameters = [], ?RequestOptions $options = null): string
    {
        if (!Text::isUtf8($mql)) {
            throw new ValueException("The statement's text is strict UTF-8, and this text is not.");
        }
        $options ??= new RequestOptions();
        $body = self::requestId($requestId) . \chr($options->flags());
        if ($options->pageOffset !== null && $options->pageLimit !== null) {
            $body .= Binary::packI32($options->pageOffset) . Binary::packI32($options->pageLimit);
        }
        if ($options->transactionId !== null) {
            $body .= $options->transactionId->bytes;
        }
        if ($options->maxStalenessMs !== null) {
            $body .= Binary::packU32($options->maxStalenessMs) . Binary::packI64($options->minPosition);
        }
        return $body . Binary::packI32(\strlen($mql)) . $mql . Parameters::encodeAll($parameters);
    }

    private static function requestId(int $requestId): string
    {
        if ($requestId < 1 || $requestId > 0xFFFFFFFF) {
            throw new ValueException(\sprintf('A request identifier is a nonzero unsigned 32-bit integer, not %d.', $requestId));
        }
        return Binary::packU32($requestId);
    }

    /** Strict UTF-8 behind a two-byte unsigned length, refusing text longer than 65,535 bytes. */
    private static function textU16(string $text, string $what): string
    {
        if (!Text::isUtf8($text)) {
            throw new ValueException($what . ' is strict UTF-8, and this text is not.');
        }
        if (\strlen($text) > 0xFFFF) {
            throw new ValueException(\sprintf('%s is %d bytes of UTF-8, more than the 65535 its length allows.', $what, \strlen($text)));
        }
        return Binary::packU16(\strlen($text)) . $text;
    }
}
