<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Internal\Group\Action;
use Mnemic\Internal\Group\Decision;
use Mnemic\Internal\Group\Failure;
use Mnemic\Internal\Group\GroupCall;
use Mnemic\Internal\Group\GroupRules;
use Mnemic\Internal\Group\GroupSettings;
use Mnemic\Internal\Group\KnownServer;
use Mnemic\Internal\Group\Next;
use Mnemic\Internal\Group\Opened;
use Mnemic\Internal\Group\OwnWrites;
use Mnemic\Internal\Group\Position;
use Mnemic\Internal\Group\Reads;
use Mnemic\Internal\Group\Refusal;
use Mnemic\Internal\Group\Timers;
use Mnemic\Protocol\GroupServer;
use Mnemic\Protocol\ServerGroup;
use Mnemic\ServerAddress;
use Mnemic\Uuid;
use PHPUnit\Framework\Assert;

/**
 * Plays one trace of the kit's `group-rules.json` to `GroupRules`, as the conformance page says: each step acts on what is
 * due up to its time, then on its event, and every member of its `then` is compared whole. A member the page does not name
 * fails the trace, so that a misspelt one is never passed over.
 */
final class GroupTrace
{
    private const int PORT = 5150;

    private readonly GroupRules $rules;
    private readonly float $part;
    /** @var array<int, GroupCall> */
    private array $calls = [];
    /** @var array<int, ServerAddress> the address each check was begun at, by its number */
    private array $checks = [];
    /** @var array<string, int> */
    private array $numbers = [];

    /**
     * @param array<string, mixed> $trace
     */
    private function __construct(
        private readonly array $trace,
        Timers $timers,
    ) {
        $options = Kit::object($trace['options'] ?? []);
        $given = array_map(static fn(mixed $letter): ServerAddress => self::address(Kit::string($letter)), Kit::list($trace['given']));
        \assert($given !== []);
        $this->part = self::number($trace['random'] ?? 1);
        $this->rules = new GroupRules(new GroupSettings(
            $given,
            direct: (bool) ($options['direct'] ?? false),
            group: isset($options['group']) ? self::group(Kit::int($options['group'])) : null,
            ownWrites: (bool) ($options['ownWrites'] ?? true),
            trustsFingerprints: (bool) ($options['trustsFingerprints'] ?? false),
            watches: (bool) ($options['watches'] ?? true),
            timers: $timers,
        ));
    }

    /**
     * @param array<string, mixed> $trace
     */
    public static function play(array $trace, Timers $timers): void
    {
        $player = new self($trace, $timers);
        foreach (Kit::list($trace['steps']) as $step) {
            $player->step(Kit::object($step));
        }
    }

    public static function group(int $number): Uuid
    {
        return Uuid::parse(\sprintf('00000000-0000-4000-8000-%012d', $number));
    }

    /** The bit of a flag the kit names. */
    public static function flag(mixed $name): int
    {
        return match ($name) {
            'writes' => ServerGroup::TAKES_WRITES,
            'reads' => ServerGroup::CURRENT_READS,
            'staleReads' => ServerGroup::STALE_READS,
            'outcomes' => ServerGroup::OUTCOMES,
            default => Assert::fail('No such flag.'),
        };
    }

    public static function address(string $letter): ServerAddress
    {
        return new ServerAddress($letter . '.test', self::PORT);
    }

    /**
     * @param array<string, mixed> $step
     */
    private function step(array $step): void
    {
        $at = Kit::int($step['at']);
        $events = array_diff_key($step, ['at' => 0, 'then' => 0]);
        Assert::assertCount(1, $events);
        $event = (string) array_key_first($events);
        $body = \is_array($events[$event]) ? Kit::object($events[$event]) : [];
        $this->rules->act($at);
        $decisions = $this->taken();
        $asked = null;
        $pause = null;
        switch ($event) {
            case 'start':
                $this->rules->start($at);
                break;
            case 'report':
                $this->rules->reported($at, $this->opened($body), $this->report($body));
                break;
            case 'noReport':
                $this->rules->reported($at, $this->opened($body), null);
                break;
            case 'failed':
                $this->fail($at, $body);
                break;
            case 'pong':
                $this->rules->ponged($at, $this->server(Kit::string($body['from'])), self::number($body['roundTripMs']));
                break;
            case 'answer':
                $this->rules->heard($at, $this->server(Kit::string($body['from'])));
                break;
            case 'inUse':
                foreach ($body as $server => $count) {
                    $this->server($server)->inUse = Kit::int($count);
                }
                break;
            case 'choose':
                $asked = $this->call($body);
                $this->calls[Kit::int($body['call'])] = $asked;
                $this->rules->choose($at, $asked);
                break;
            case 'left':
                $this->rules->leave($at, $this->calls[Kit::int($body['call'])]);
                break;
            case 'ended':
                $pause = $this->rules->attemptEnded(
                    $at,
                    $this->calls[Kit::int($body['call'])],
                    Next::from(Kit::string($body['next'])),
                    self::number($body['unit']),
                    Kit::int($body['attempts'] ?? (new Timers())->attempts),
                );
                break;
            case 'position':
                $this->position($at, $body);
                break;
            case 'close':
                $this->rules->close($at);
                break;
            case 'wait':
                break;
            default:
                Assert::fail(\sprintf('No event is called "%s".', $event));
        }
        $decisions = [...$decisions, ...$this->taken()];
        foreach (Kit::object($step['then']) as $member => $expected) {
            $actual = match ($member) {
                'group' => $this->rules->known->state()->value,
                'states' => self::each($expected, fn(string $name): ?string => $this->find($name)?->state()->value),
                'writable' => $this->rules->known->writable === null ? null : self::name($this->rules->known->writable),
                'check' => self::sorted($decisions, Action::Check, static fn(Decision $decision): string => self::place($decision->server, $decision->address)),
                'closeCheck' => self::sorted($decisions, Action::CloseCheck),
                'ping' => self::sorted($decisions, Action::Ping),
                'probe' => self::sorted($decisions, Action::Probe),
                'probeShort' => self::sorted($decisions, Action::ProbeShort),
                'close' => self::sorted($decisions, Action::Close),
                'closeThrough' => self::sorted($decisions, Action::CloseThrough),
                'forget' => self::sorted($decisions, Action::Forget),
                'chosen' => $this->chosen($decisions),
                'changed' => array_filter($decisions, static fn(Decision $decision): bool => $decision->action === Action::Changed) !== [],
                'bounds' => $asked === null ? null : $this->bounds($asked),
                'trusts' => self::each($expected, function (string $name): ?string {
                    $fingerprint = $this->rules->toldFingerprint($this->server($name));
                    return $fingerprint === null ? null : strtoupper(bin2hex($fingerprint));
                }),
                'roundTrips' => self::each($expected, fn(string $name): ?float => $this->server($name)->roundTripMs),
                'pauseMs' => $pause,
                default => Assert::fail(\sprintf('No member of "then" is called "%s".', $member)),
            };
            if ($member === 'roundTrips') {
                $expected = array_map(static fn(mixed $ms): ?float => $ms === null ? null : self::number($ms), Kit::object($expected));
            } elseif ($member === 'chosen') {
                $expected = Kit::object($expected);
                ksort($expected);
            }
            Assert::assertSame($expected, $actual, \sprintf('"%s", at %d: "%s"', Kit::string($this->trace['name']), $at, $member));
        }
    }

    /**
     * What the rules decided since the last time, the checks among it noted with the address they are for.
     *
     * @return list<Decision>
     */
    private function taken(): array
    {
        $decisions = $this->rules->take();
        foreach ($decisions as $decision) {
            if ($decision->action === Action::Check && $decision->address !== null) {
                $this->checks[$decision->check] = $decision->address;
            }
        }
        return $decisions;
    }

    /**
     * The connection a report was read on: the check that runs at that address, unless the event says another.
     *
     * @param array<string, mixed> $body
     */
    private function opened(array $body): Opened
    {
        $from = Kit::string($body['from']);
        $address = self::address($from);
        $server = $this->server(Kit::string($body['openedFor'] ?? $from));
        $over = $body['over'] ?? null;
        $checked = $over === null && $server->check !== 0 && $this->checks[$server->check]->key() === $address->key();
        return new Opened($server, $address, $checked ? $server->check : 0, $over === 'through');
    }

    /**
     * @param array<string, mixed> $body
     */
    private function fail(int $at, array $body): void
    {
        $call = isset($body['call']) ? $this->calls[Kit::int($body['call'])] : null;
        $server = $this->server(Kit::string($body['server']));
        if ($body['by'] === 'silent') {
            $address = $call->address ?? $server->address();
            $check = $this->rules->silent($at, new Opened($server, $address), $call);
            Assert::assertSame($call !== null, $check !== 0);
            $this->checks[$check] = $address;
            return;
        }
        $failure = Failure::from(Kit::string($body['by']));
        $check = $call === null && ($failure === Failure::Opening || $failure->isRefusal() || $failure->isOfConnect()) ? $server->check : 0;
        $address = $check !== 0 ? $this->checks[$check] : $call->address ?? $server->address();
        $this->rules->failed($at, new Opened($server, $address, $check, $call->through ?? false), $failure, $this->part, $call);
    }

    /**
     * @param array<string, mixed> $body
     */
    private function position(int $at, array $body): void
    {
        $database = Kit::string($body['database']);
        if (($body['lost'] ?? false) === true) {
            $this->rules->ownWrites->lost($at, $database);
            return;
        }
        $sentAt = isset($body['sentAt']) ? OwnWrites::stampOf(Kit::int($body['sentAt'])) : $this->rules->ownWrites->stamp($at);
        $this->rules->ownWrites->told($database, Kit::int($body['value']), (bool) ($body['current'] ?? false), $sentAt);
    }

    /**
     * @param array<string, mixed> $body
     */
    private function report(array $body): ServerGroup
    {
        $from = Kit::string($body['from']);
        $servers = array_map(self::listed(...), Kit::list($body['servers'] ?? $this->trace['servers']));
        $ids = array_column($servers, 'id');
        $self = \array_key_exists('self', $body) ? $body['self'] : $from;
        $flags = 0;
        foreach (Kit::list($body['flags']) as $flag) {
            $flags |= self::flag($flag);
        }
        // Every start of every server has an instance of its own on the wire.
        $instance = pack('NN', Kit::int($body['instance'] ?? 1), \ord(\is_string($self) ? $self : $from));
        $number = Kit::int($body['number'] ?? ($this->numbers[$instance] ?? 0) + 1);
        $this->numbers[$instance] = $number;
        $staleness = \array_key_exists('stalenessMs', $body) ? $body['stalenessMs'] : 0;
        $writable = $body['writable'] ?? (($flags & ServerGroup::TAKES_WRITES) !== 0 ? $self : null);
        $place = static function (mixed $id) use ($ids): int {
            $place = array_search($id, $ids, true);
            return $place === false ? ServerGroup::NONE : (int) $place;
        };
        return new ServerGroup(
            self::group(Kit::int($body['group'] ?? 1)),
            $instance,
            $number,
            Kit::int($body['epoch']),
            pack('JJ', 0, Kit::int($body['revision'] ?? 1)),
            $flags,
            $staleness === null ? ServerGroup::UNKNOWN_STALENESS : Kit::int($staleness),
            Kit::string($body['reason'] ?? ''),
            $place($self),
            $place($writable),
            $servers,
        );
    }

    /** A server of a list: a letter, `b@x` for the server `b` at the address `x`, or an object with its fingerprint. */
    private static function listed(mixed $server): GroupServer
    {
        $body = \is_array($server) ? Kit::object($server) : ['server' => $server];
        $parts = explode('@', Kit::string($body['server']));
        return new GroupServer($parts[0], ($parts[1] ?? $parts[0]) . '.test', self::PORT, isset($body['fingerprint']) ? Kit::bytes($body['fingerprint']) : null);
    }

    /**
     * @param array<string, mixed> $body
     */
    private function call(array $body): GroupCall
    {
        $draw = array_map(self::number(...), Kit::list($body['draw'] ?? [0, 0]));
        return new GroupCall(
            Reads::of(Kit::string($body['reads'] ?? 'writable')),
            isset($body['stalenessMs']) ? Kit::int($body['stalenessMs']) : null,
            Kit::string($body['database'] ?? 'shop'),
            isset($body['after']) ? Position::parse(Kit::string($body['after'])) : null,
            array_map(fn(mixed $name): KnownServer => $this->server(Kit::string($name)), Kit::list($body['failedOn'] ?? [])),
            isset($body['goesOnFrom']) ? $this->calls[Kit::int($body['goesOnFrom'])] : null,
            [$draw[0], $draw[1]],
        );
    }

    /**
     * @param list<Decision> $decisions
     *
     * @return array<int, mixed>
     */
    private function chosen(array $decisions): array
    {
        $chosen = [];
        foreach ($decisions as $decision) {
            if ($decision->action === Action::Answer && $decision->call !== null) {
                $chosen[(int) array_search($decision->call, $this->calls, true)] = self::given($decision->call);
            }
        }
        ksort($chosen);
        return $chosen;
    }

    /** What a call was given last, as the kit writes it. */
    private static function given(GroupCall $call): mixed
    {
        if ($call->refusal instanceof Refusal) {
            return ['error' => $call->refusal->value];
        }
        if ($call->server === null) {
            return 'wait';
        }
        $place = self::place($call->server, $call->address);
        return $call->through ? ['through' => $place] : $place;
    }

    /**
     * @return array<string, int>|null
     */
    private function bounds(GroupCall $call): ?array
    {
        $bounds = $this->rules->bounds($call);
        return $bounds === null ? null : ['maxStalenessMs' => $bounds->maxStalenessMs, 'minPosition' => $bounds->minPosition];
    }

    /** The server a letter names in an event: the one reached at that address, or else the one with that id. */
    private function server(string $name): KnownServer
    {
        return $this->reachedAt($name) ?? $this->rules->known->withId($name) ?? Assert::fail(\sprintf('The client knows no server "%s".', $name));
    }

    /** The server a letter names in what is compared: the one with that id, or else the one reached at that address. */
    private function find(string $name): ?KnownServer
    {
        // An address names its server only until that has an id.
        $unnamed = array_filter($this->rules->known->servers, static fn(KnownServer $server): bool => $server->id === null && $server->at(self::address($name)) !== null);
        return $this->rules->known->withId($name) ?? array_values($unnamed)[0] ?? null;
    }

    private function reachedAt(string $name): ?KnownServer
    {
        foreach ($this->rules->known->servers as $server) {
            if ($server->at(self::address($name)) !== null) {
                return $server;
            }
        }
        return null;
    }

    private static function name(KnownServer $server): string
    {
        return $server->id ?? self::letter($server->address());
    }

    private static function letter(ServerAddress $address): string
    {
        return substr($address->host, 0, -\strlen('.test'));
    }

    /** A server at an address: its name alone where the address is its own letter's, `a@g` where it is another. */
    private static function place(?KnownServer $server, ?ServerAddress $address): string
    {
        if ($server === null || $address === null) {
            Assert::fail('A decision names no server.');
        }
        $name = self::name($server);
        $letter = self::letter($address);
        return $letter === $name ? $name : $name . '@' . $letter;
    }

    /**
     * @param list<Decision>             $decisions
     * @param ?\Closure(Decision): string $name
     *
     * @return list<string>
     */
    private static function sorted(array $decisions, Action $action, ?\Closure $name = null): array
    {
        $names = [];
        foreach ($decisions as $decision) {
            if ($decision->action === $action && $decision->server !== null) {
                $names[] = $name === null ? self::name($decision->server) : $name($decision);
            }
        }
        $names = array_values(array_unique($names));
        sort($names, \SORT_STRING);
        return $names;
    }

    /**
     * @template T
     *
     * @param \Closure(string): T $value
     *
     * @return array<string, T>
     */
    private static function each(mixed $names, \Closure $value): array
    {
        $result = [];
        foreach (Kit::object($names) as $name => $_) {
            $result[$name] = $value($name);
        }
        return $result;
    }

    private static function number(mixed $value): float
    {
        if (!\is_int($value) && !\is_float($value)) {
            Assert::fail('A kit entry is no number.');
        }
        return (float) $value;
    }
}
