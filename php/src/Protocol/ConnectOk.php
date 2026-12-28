<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Protocol\Event\Answer;
use Mnemic\Protocol\Internal\Reader;

/**
 * The Ok frame answering a successful Connect: the bound database's schema level, the protocol version and the
 * server's release, which is for diagnostics, never for choosing behaviour.
 */
final readonly class ConnectOk implements Answer
{
    public function __construct(
        public int $requestId,
        public int $schemaLevel,
        public int $protocolVersion,
        public string $serverVersion,
        /** What the server tells of its group, or null when it tells of none. */
        public ?ServerGroup $serverGroup = null,
    ) {}

    /**
     * Parse the body; one of another layout, another protocol version or a blank server version is malformed.
     * `$withGroup`, whether its Connect asked for `ServerGroup`, decides whether a report may follow the version.
     */
    public static function parse(string $body, bool $withGroup = false): self
    {
        $reader = new Reader($body, 'A Connect-Ok');
        $requestId = $reader->u32('the request identifier');
        $schemaLevel = $reader->i32('the schema level');
        if ($schemaLevel < 0) {
            throw $reader->malformed(\sprintf('the schema level %d is negative.', $schemaLevel));
        }
        $version = $reader->u16('the protocol version');
        if ($version !== ClientFrames::PROTOCOL_VERSION) {
            throw $reader->malformed(\sprintf('it reports protocol version %d; this client speaks only version 1.', $version));
        }
        $serverVersion = $reader->textU16('the server version');
        $serverGroup = $withGroup && $reader->remaining() > 0 ? ServerGroup::read($reader) : null;
        $reader->finish();
        if (Text::isBlank($serverVersion)) {
            throw $reader->malformed('the server version is empty or white space.');
        }
        return new self($requestId, $schemaLevel, $version, $serverVersion, $serverGroup);
    }

    public function requestId(): int
    {
        return $this->requestId;
    }
}
