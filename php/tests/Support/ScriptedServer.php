<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Protocol\ClientFrames;
use Mnemic\Protocol\Opcode;
use Mnemic\Protocol\ServerGroup;
use PHPUnit\Framework\Assert;

/**
 * One server of a scenario of `groups.json`: a listener on the loopback, what it tells of its group, and its connections.
 */
final class ScriptedServer
{
    /** @var resource|null */
    public mixed $listener = null;
    public readonly int $port;
    /** @var array<string, mixed>|null what it tells, in the kit's members, or null when it tells of no group */
    public ?array $tells;
    /** @var array<string, mixed> its answers by the statement's first word */
    public array $answers;
    /** @var array<string, mixed> the frame that answers a Connect, by `watch` and `session` */
    public array $refuses;
    /** How many Connects with a database it answered. */
    private int $sessions = 0;
    public readonly bool $silent;
    public readonly int $leastAgeMs;
    /** The certificate and the key it serves `tcps://` with, or null for `tcp://`. */
    public readonly bool $tls;
    /** @var array<string, string> the 32 bytes of the fingerprint it tells of each server, by id */
    public array $fingerprints = [];
    /** @var list<ScriptedConnection> */
    public array $connections = [];
    /** @var list<string> the statements it received, each up to its first space */
    public array $received = [];
    /** @var list<array{maxStalenessMs: int, minPosition: ?int}|null> what each was declared with */
    public array $declared = [];
    public int $connects = 0;
    /** @var ?\Closure(\Closure(): void): void what a Ping runs in place of its answer, which its argument sends */
    public ?\Closure $onPing = null;
    /** The server its address leads to, as a balancer's does, or null for itself. */
    public ?self $leadsTo = null;
    /** How many of the bytes to come it reads slowly, and how many a second then. */
    public int $slowly = 0;
    public int $readsPerSecond = 6_000_000;
    /** Whether a question about a transaction may leave out how long it waits. */
    public readonly bool $needsNoWait;
    /** Whether it reads nothing any more. */
    public bool $stands = false;
    /** Whether its whole process stands still, for which the system still accepts connections. */
    public bool $frozen = false;
    /** Whether it ends each session as soon as it began. */
    public bool $hangsUp = false;
    /** Whether it ends each connection without a session as soon as it answered its Connect. */
    public bool $endsWatches = false;
    private int $number = 0;

    /**
     * @param array<string, mixed> $script
     */
    public function __construct(
        public readonly ScriptedGroup $group,
        public readonly string $id,
        array $script,
    ) {
        $this->tells = isset($script['tells']) ? Kit::object($script['tells']) : null;
        $this->answers = Kit::object($script['answers'] ?? []);
        $this->refuses = Kit::object($script['refuses'] ?? []);
        $this->silent = ($script['silent'] ?? false) === true;
        $this->needsNoWait = ($script['needsNoWait'] ?? false) === true;
        $this->leastAgeMs = Kit::int($script['leastAgeMs'] ?? 1);
        // What is pushed arrives before what is written next elsewhere, as from a server that does not batch.
        $tls = Kit::object($script['tls'] ?? []);
        $this->tls = $tls !== [];
        $context = stream_context_create(['socket' => ['tcp_nodelay' => true], 'ssl' => $tls + ['verify_peer' => false]]);
        $listener = stream_socket_server('tcp://127.0.0.1:0', context: $context);
        \assert(\is_resource($listener));
        $name = (string) stream_socket_get_name($listener, false);
        $this->port = (int) substr($name, (int) strrpos($name, ':') + 1);
        if (($script['dead'] ?? false) === true) {
            fclose($listener);
            return;
        }
        stream_set_blocking($listener, false);
        if (isset($script['readsBytesPerSecond'])) {
            [$this->slowly, $this->readsPerSecond] = [\PHP_INT_MAX, Kit::int($script['readsBytesPerSecond'])];
            if (!\extension_loaded('sockets')) {
                Assert::markTestSkipped('A server that reads slowly needs ext-sockets, for a small receive buffer.');
            }
            $socket = socket_import_stream($listener);
            \assert($socket !== false && socket_set_option($socket, \SOL_SOCKET, \SO_RCVBUF, 65_536));
        }
        $this->listener = $listener;
    }

    /** The error that answers a Connect, the one of its turn where the script holds a list, or null for a Connect-Ok. */
    public function refusal(bool $session): ?string
    {
        $refusal = $this->refuses[$session ? 'session' : 'watch'] ?? null;
        if (\is_array($refusal)) {
            $refusal = $refusal[min($this->sessions, \count($refusal) - 1)];
        }
        $this->sessions += $session ? 1 : 0;
        return $refusal === null ? null : Kit::string($refusal);
    }

    /** Nothing listens at its address any more, and every connection to it ends. */
    public function stop(): void
    {
        foreach ($this->connections as $connection) {
            $connection->close();
        }
        $this->listensNoMore();
    }

    /** Nothing listens at its address any more, and the connections it has go on. */
    public function listensNoMore(): void
    {
        if (\is_resource($this->listener)) {
            $this->group->unwatch($this->listener);
            fclose($this->listener);
        }
        $this->listener = null;
    }

    /** It listens again. */
    public function start(): void
    {
        $listener = stream_socket_server('tcp://127.0.0.1:' . $this->port, context: stream_context_create(['socket' => ['tcp_nodelay' => true]]));
        \assert(\is_resource($listener));
        stream_set_blocking($listener, false);
        $this->listener = $listener;
    }

    public function accept(): void
    {
        while (\is_resource($this->listener) && \is_resource($stream = @stream_socket_accept($this->listener, 0))) {
            stream_set_blocking($stream, false);
            $server = $this->leadsTo ?? $this;
            $server->connections[] = $connection = new ScriptedConnection($server, $stream);
            $this->group->attach($connection);
        }
    }

    /**
     * It takes `$report` as its own, and tells every connection that asked.
     *
     * @param array<string, mixed> $report
     */
    public function change(array $report): void
    {
        $this->tells = $report;
        $told = $this->report();
        foreach ($this->connections as $connection) {
            if ($told !== null && $connection->follows) {
                $connection->send(ClientFrames::frame(Opcode::ServerGroup->value, $told));
            }
        }
    }

    /** The body of a ServerGroup with what it tells now, or null when it tells of no group. */
    public function report(): ?string
    {
        if ($this->tells === null) {
            return null;
        }
        $ids = array_map(Kit::string(...), Kit::list($this->tells['servers'] ?? array_keys($this->group->servers)));
        $flags = 0;
        foreach (Kit::list($this->tells['flags']) as $flag) {
            $flags |= GroupTrace::flag($flag);
        }
        $place = static function (?string $id) use ($ids): string {
            $place = array_search($id, $ids, true);
            return \chr($place === false ? ServerGroup::NONE : (int) $place);
        };
        $writable = $this->tells['writable'] ?? (($flags & ServerGroup::TAKES_WRITES) !== 0 ? $this->id : null);
        $reason = Kit::string($this->tells['reason'] ?? '');
        $servers = '';
        foreach ($ids as $id) {
            $host = '127.0.0.1';
            $servers .= \chr(\strlen($id)) . $id . \chr(\strlen($host)) . $host . pack('v', $this->group->servers[$id]->port)
                . (isset($this->fingerprints[$id]) ? "\1" . $this->fingerprints[$id] : "\0");
        }
        return GroupTrace::group(Kit::int($this->tells['group'] ?? 1))->bytes . pack('NN', 1, \ord($this->id)) . pack('P', ++$this->number)
            . pack('P', Kit::int($this->tells['epoch'])) . pack('JJ', 0, Kit::int($this->tells['revision'] ?? 1)) . \chr($flags) . pack('V', 0)
            . \chr(\strlen($reason)) . $reason . $place($this->id) . $place(\is_string($writable) ? $writable : null)
            . \chr(\count($ids)) . $servers;
    }
}
