<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

use Mnemic\ServerInfo;
use Mnemic\ServerState;

/**
 * A call found no server to go to among those that hold the same data. The client makes this error itself: `$errorCode`
 * is `NO_WRITABLE_SERVER` or `NO_READABLE_SERVER` when servers answer and none fits, `NO_SERVER_ANSWERED` when none of
 * several addresses answers, and `SERVERS_NOT_ONE_GROUP` when the addresses do not lead to one server group, which is a
 * mistake in them.
 */
final class NoServerException extends \RuntimeException implements MnemicException
{
    public const string NO_WRITABLE_SERVER = 'NO_WRITABLE_SERVER';
    public const string NO_READABLE_SERVER = 'NO_READABLE_SERVER';
    public const string NO_SERVER_ANSWERED = 'NO_SERVER_ANSWERED';
    public const string SERVERS_NOT_ONE_GROUP = 'SERVERS_NOT_ONE_GROUP';

    /**
     * @param list<ServerInfo> $servers
     */
    public function __construct(
        public readonly string $errorCode,
        /** How long the call waited, in seconds. */
        public readonly float $waited,
        /** What the client knew of each server when it gave up. */
        public readonly array $servers,
        /** Whether nothing of the work was sent to any server. */
        public readonly bool $nothingSent,
        ?\Throwable $previous = null,
    ) {
        parent::__construct(self::text($errorCode, $waited, $servers, $nothingSent), 0, $previous);
    }

    /** Whether the same call may succeed later: it may, unless the addresses do not belong together. */
    public function isRetryable(): bool
    {
        return $this->errorCode !== self::SERVERS_NOT_ONE_GROUP;
    }

    /**
     * @param list<ServerInfo> $servers
     */
    private static function text(string $code, float $waited, array $servers, bool $nothingSent): string
    {
        $what = match ($code) {
            self::NO_WRITABLE_SERVER => 'No server takes writes',
            self::NO_READABLE_SERVER => 'No server fits the read',
            self::NO_SERVER_ANSWERED => 'No server answered',
            default => 'The addresses do not lead to one server group',
        };
        $each = implode(', ', array_map(self::state(...), $servers));
        $seconds = rtrim(rtrim(\sprintf('%.1F', $waited), '0'), '.');
        return $what . ($each === '' ? '.' : ': ' . $each . '.') . ' Waited ' . $seconds . ' s.' . ($nothingSent ? ' Nothing was sent.' : '');
    }

    private static function state(ServerInfo $server): string
    {
        $why = $server->lastFailure === null ? '' : \sprintf(' (%s, %d s ago)', rtrim($server->lastFailure, '.'), (int) $server->lastFailureAge);
        return $server->address . match ($server->state) {
            ServerState::Up => ($server->takesWrites ? ' takes writes' : ' reads only') . ($server->reason === '' ? '' : ' (' . $server->reason . ')'),
            ServerState::New => $server->lastFailure === null ? ' was not asked yet' : ' did not answer lately' . $why,
            ServerState::Refused => $server->lastFailure === null ? ' is of another server group, or of none' : ' cannot be used' . $why,
            default => ' did not answer' . $why,
        };
    }
}
