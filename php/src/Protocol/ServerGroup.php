<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\ConnectionUrl;
use Mnemic\Protocol\Event\Push;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\Uuid;

/**
 * What a server tells of the servers that hold the same data: which there are, which one takes writes, and what it serves
 * itself. It comes in the Connect-Ok of a session that asked for it, and as a frame of its own whenever it changes.
 */
final readonly class ServerGroup implements Push
{
    /** `self` and `writable` when they name no server of the list. */
    public const int NONE = 255;
    /** `stalenessMs` when the server does not know how far its data is behind. */
    public const int UNKNOWN_STALENESS = 0xFFFFFFFF;

    public const int TAKES_WRITES = 0x01;
    public const int CURRENT_READS = 0x02;
    public const int STALE_READS = 0x04;
    public const int OUTCOMES = 0x08;

    private const int MAX_SERVERS = 64;
    private const int MAX_REASON_BYTES = 64;
    private const int MAX_ID_BYTES = 64;

    /**
     * @param list<GroupServer> $servers
     */
    public function __construct(
        public Uuid $groupId,
        /** The 8 bytes the server drew when it started, only ever compared for equality. */
        public string $instance,
        /** The number of the report within its instance, which rises with each new one. */
        public int $number,
        /** Rises each time another server takes the writes. */
        public int $epoch,
        /** The 16 bytes that order the versions of the list, compared byte for byte. */
        public string $revision,
        /** What the server does, a bit each. */
        public int $flags,
        /** Milliseconds the server's data is behind at most, or `UNKNOWN_STALENESS`. */
        public int $stalenessMs,
        /** Why the server takes no writes, a stable code, or empty. */
        public string $reason,
        /** The place in the list of the server that wrote the report, or `NONE`. */
        public int $self,
        /** The place in the list of the server it believes takes writes, or `NONE`. */
        public int $writable,
        public array $servers,
    ) {}

    /** Parse a ServerGroup frame's body; one that breaks any rule of the server groups page is malformed. */
    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'A ServerGroup');
        $report = self::read($reader);
        $reader->finish();
        return $report;
    }

    /**
     * Read the report at the reader's place.
     *
     * @internal
     */
    public static function read(Reader $reader): self
    {
        $groupId = $reader->nonzeroGuid('the group');
        $instance = $reader->take(8, 'the instance');
        $number = $reader->i64("the report's number");
        if ($number < 1) {
            throw $reader->malformed(\sprintf("the report's number %d is below 1.", $number));
        }
        $epoch = $reader->i64('the epoch');
        if ($epoch < 0) {
            throw $reader->malformed(\sprintf('the epoch %d is negative.', $epoch));
        }
        $revision = $reader->take(16, 'the revision');
        $flags = $reader->u8('the flags');
        if (($flags & ~0x0F) !== 0) {
            throw $reader->malformed(\sprintf('the flags 0x%02x hold an undefined bit.', $flags));
        }
        $takesWrites = ($flags & self::TAKES_WRITES) !== 0;
        $stalenessMs = $reader->u32('the staleness');
        $reason = $reader->textU8('the reason');
        if ($reason !== '' && (\strlen($reason) > self::MAX_REASON_BYTES || preg_match('/\A[A-Z][A-Z0-9_]*\z/', $reason) !== 1)) {
            throw $reader->malformed('the reason is not at most 64 of the letters A to Z, digits and "_" behind a letter.');
        }
        if ($reason !== '' && $takesWrites) {
            throw $reader->malformed('it gives a reason not to take writes and says that it takes them.');
        }
        $self = $reader->u8('the place of the server itself');
        $writable = $reader->u8('the place of the server that takes writes');
        $count = $reader->u8('the count');
        if ($count > self::MAX_SERVERS) {
            throw $reader->malformed(\sprintf('%d servers are more than %d.', $count, self::MAX_SERVERS));
        }
        if (($self !== self::NONE && $self >= $count) || ($writable !== self::NONE && $writable >= $count)) {
            throw $reader->malformed('it names a server outside its list.');
        }
        if (($self !== self::NONE && $self === $writable) !== $takesWrites) {
            throw $reader->malformed('its flags and its list do not agree on whether the server takes writes.');
        }
        if ($self === self::NONE && ($flags & (self::TAKES_WRITES | self::CURRENT_READS | self::STALE_READS)) !== 0) {
            throw $reader->malformed('a server outside its own list serves nothing.');
        }
        return new self($groupId, $instance, $number, $epoch, $revision, $flags, $stalenessMs, $reason, $self, $writable, self::servers($reader, $count));
    }

    /** Whether the server says that it does what `$flag` stands for. */
    public function has(int $flag): bool
    {
        return ($this->flags & $flag) !== 0;
    }

    /** The server that wrote the report, or null when it is in no list. */
    public function writer(): ?GroupServer
    {
        return $this->servers[$this->self] ?? null;
    }

    /** The server the one that wrote the report believes takes writes, or null when it knows none. */
    public function writableServer(): ?GroupServer
    {
        return $this->servers[$this->writable] ?? null;
    }

    /** @return list<GroupServer> */
    private static function servers(Reader $reader, int $count): array
    {
        $servers = [];
        $ids = [];
        $addresses = [];
        for ($i = 0; $i < $count; $i++) {
            $idLength = $reader->u8("the length of a server's id");
            if ($idLength < 1 || $idLength > self::MAX_ID_BYTES) {
                throw $reader->malformed(\sprintf("a server's id is %d bytes, outside 1 to %d.", $idLength, self::MAX_ID_BYTES));
            }
            $id = $reader->text($idLength, "a server's id");
            $host = $reader->textU8("a server's host");
            if (!self::isHost($host)) {
                throw $reader->malformed("a server's host is none a URL can hold.");
            }
            $port = $reader->u16("a server's port");
            if ($port === 0) {
                throw $reader->malformed("a server's port is 0.");
            }
            $fingerprint = $reader->marker("a server's trust") ? $reader->take(32, "a server's fingerprint") : null;
            $server = new GroupServer($id, $host, $port, $fingerprint);
            $address = $server->address()->key();
            // A key PHP would read as a number is still compared as text.
            if (isset($ids['i' . $id]) || isset($addresses[$address])) {
                throw $reader->malformed('it lists an id or an address twice.');
            }
            $ids['i' . $id] = true;
            $addresses[$address] = true;
            $servers[] = $server;
        }
        return $servers;
    }

    /** Whether a URL can hold the host: a name, an IPv4 address, or an IPv6 address without brackets and without a zone. */
    private static function isHost(string $host): bool
    {
        if (str_contains($host, ':')) {
            return ConnectionUrl::addressBytes($host) !== null;
        }
        return $host !== '' && !Text::holdsSpaceOrControl($host) && strpbrk($host, ',/?#@[]%') === false;
    }
}
