<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Protocol\Event\Answer;
use Mnemic\Protocol\Internal\Reader;

/**
 * The values server plugins set on a statement's answer, right before the answer's terminal frame, at most once for a
 * statement. A server sends the frame only to a session whose Connect asked for it, and the protocol gives no name a
 * meaning: each is its plugin's.
 */
final readonly class StatementAnnotations implements Answer
{
    private const int MAX_COUNT = 16;
    private const int MAX_BODY_BYTES = 4096;
    private const int MAX_TEXT_BYTES = 256;

    /**
     * @param array<string, string|int|bool> $annotations
     */
    public function __construct(
        public int $requestId,
        /** Each value, a text, an INT64 or a flag, by its name: the plugin's namespace, a dot and a name of its own. */
        public array $annotations,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'A StatementAnnotations');
        if (\strlen($body) > self::MAX_BODY_BYTES) {
            throw $reader->malformed(\sprintf('its body is %d bytes, more than %d.', \strlen($body), self::MAX_BODY_BYTES));
        }
        $requestId = $reader->u32('the request identifier');
        $count = $reader->u8('the count');
        if ($count < 1 || $count > self::MAX_COUNT) {
            throw $reader->malformed(\sprintf('%d values are not 1 to %d.', $count, self::MAX_COUNT));
        }
        $annotations = [];
        for ($i = 0; $i < $count; $i++) {
            $name = $reader->textU8("a value's name");
            if (preg_match('/\A[a-z_][a-z0-9_]{0,62}\.[a-z_][a-z0-9_]{0,62}\z/', $name) !== 1) {
                throw $reader->malformed("a value's name is not a namespace, a dot and a name.");
            }
            if (\array_key_exists($name, $annotations)) {
                throw $reader->malformed(\sprintf('the value "%s" is named twice.', $name));
            }
            $annotations[$name] = self::value($reader);
        }
        $reader->finish();
        return new self($requestId, $annotations);
    }

    public function requestId(): int
    {
        return $this->requestId;
    }

    private static function value(Reader $reader): string|int|bool
    {
        $tag = $reader->u8("a value's tag");
        switch (ParameterTag::tryFrom($tag)) {
            case ParameterTag::STRING:
                $length = $reader->lengthI32("a value's length");
                if ($length > self::MAX_TEXT_BYTES) {
                    throw $reader->malformed(\sprintf("a value's text is %d bytes, more than %d.", $length, self::MAX_TEXT_BYTES));
                }
                return $reader->text($length, 'a value');
            case ParameterTag::INT64:
                return $reader->i64('a value');
            case ParameterTag::BOOL:
                return $reader->marker('a value');
            default:
                throw $reader->malformed(\sprintf('a value has the tag %d, which is no text, INT64 or flag.', $tag));
        }
    }
}
