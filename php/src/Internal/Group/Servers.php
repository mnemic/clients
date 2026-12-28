<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\ConnectionUrl;
use Mnemic\ErrorClass;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionFailedException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\NoServerException;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\TimeoutException;
use Mnemic\Exception\ValueException;
use Mnemic\Internal\Background;
use Mnemic\Internal\Failures;
use Mnemic\Internal\OpenTerms;
use Mnemic\Internal\Socket;
use Mnemic\Internal\StreamWait;
use Mnemic\Internal\TlsTrust;
use Mnemic\PoolOptions;
use Mnemic\Protocol\ServerGroup;
use Mnemic\ServerAddress;
use Mnemic\ServerInfo;
use Mnemic\Telemetry\PoolTelemetry;
use Mnemic\TlsOptions;
use Mnemic\Transport\Waiter;

/**
 * The servers of a pool: it tells `GroupRules` what happens, with the time, and does what they decide, with a pool of
 * connections and, on an event loop, a watch for each server.
 *
 * On an event loop the checks run beside the calls. Without one nothing runs between two calls, so the checks go on inside
 * a call that waits, all over one wait and beside the connection the call opens, and the connection of the first one that
 * serves the call is the one it then uses.
 *
 * A server alone, one address of no group, is a pool of its own and nothing else: no watch, no check and no timer.
 *
 * @internal
 */
final class Servers
{
    /** How long after its time a timer may run before it tells of a loop that stood still, in milliseconds. */
    private const int LATE_MS = 100;
    /** How often a call that waits without an event loop reads what the servers pushed, in seconds. */
    private const float LISTEN = 0.025;

    public readonly GroupSettings $settings;
    private readonly ?FirstAsked $firstAsked;
    private readonly GroupRules $rules;
    private readonly Waiter $waiter;
    private readonly ?Background $loop;
    /** What the clock said when the pool was made: the rules count from there. */
    private readonly float $zero;
    private readonly ?TlsOptions $tls;
    private readonly ConnectionOptions $watching;
    /** @var \SplObjectStorage<KnownServer, ServerConnections> */
    private readonly \SplObjectStorage $pools;
    /** @var \SplObjectStorage<KnownServer, ServerConnections> the connections opened for a server to carry calls on */
    private readonly \SplObjectStorage $through;
    /** @var list<ServerConnections> those of servers the client knows no more, until their last lease came back */
    private array $retired = [];
    /** The last server that took writes, as far as it was measured. */
    private ?KnownServer $tookWrites = null;
    /** @var \SplObjectStorage<KnownServer, Watch> */
    private readonly \SplObjectStorage $watches;
    /** @var array<int, CancelHandle> what gives up each check that runs on the loop, by its number */
    private array $checks = [];
    /** @var array<int, Opening> each check that runs without a loop, by its number */
    private array $checking = [];
    /** What is being opened without a loop, for checks and for calls. */
    private readonly Openings $openings;
    /** @var \SplObjectStorage<GroupCall, Seat> */
    private readonly \SplObjectStorage $seats;
    /** @var \SplObjectStorage<KnownServer, array{\Throwable, float}> why each server failed last, and when */
    private readonly \SplObjectStorage $failures;
    /** @var ?\Closure(list<ServerInfo>): void */
    private readonly ?\Closure $onChanged;
    private bool $started = false;
    private bool $closed = false;
    private bool $carrying = false;
    private bool $followed = false;
    private bool $changed = false;
    private bool $telling = false;
    private ?PoolTelemetry $telemetry = null;
    private ?string $timer = null;
    private ?int $timerDue = null;
    private readonly object $drained;
    private readonly object $ending;

    public function __construct(
        private readonly ConnectionUrl $url,
        private readonly PoolOptions $options,
    ) {
        $connection = $options->connection;
        $this->waiter = $connection->waiter;
        $this->loop = $this->waiter instanceof Background ? $this->waiter : null;
        $this->zero = $this->waiter->now();
        $this->tls = TlsTrust::resolve($url, $connection->tls);
        $timers = $options->timers ?? new Timers();
        $this->settings = new GroupSettings(
            $connection->addressesOf($url),
            $connection->directOf($url),
            $connection->groupOf($url),
            $options->ownWrites,
            $this->tls !== null && $this->tls->trusted !== [],
            $this->loop !== null,
            $timers->within($connection->selectTimeout, $options->settleTimeout),
        );
        $this->rules = new GroupRules($this->settings);
        // On a loop every address is asked at once, and one alone has no order.
        $memory = $this->loop !== null || $this->settings->direct || \count($this->settings->given) === 1 ? null : $connection->memory();
        $this->firstAsked = $memory === null ? null : new FirstAsked($memory, $this->settings->given, $url->tls, $connection->readsOf($url));
        $this->watching = $connection->forWatch($this->settings->timers->signInMs / 1000);
        $this->onChanged = $options->onServersChanged;
        $this->openings = new Openings($this->waiter);
        $this->pools = new \SplObjectStorage();
        $this->through = new \SplObjectStorage();
        $this->watches = new \SplObjectStorage();
        $this->seats = new \SplObjectStorage();
        $this->failures = new \SplObjectStorage();
        $this->drained = new \stdClass();
        $this->ending = new \stdClass();
    }

    /** Where the measurements of the connections go. */
    public function measuredBy(?PoolTelemetry $telemetry): void
    {
        $this->telemetry = $telemetry;
    }

    /** The time of the rules, in milliseconds. */
    public function now(): int
    {
        return (int) floor(($this->waiter->now() - $this->zero) * 1000);
    }

    /**
     * Tell the rules of something, and do what they decide.
     *
     * @template T
     *
     * @param \Closure(GroupRules, int): T $event
     *
     * @return T
     */
    public function tell(\Closure $event): mixed
    {
        $result = $event($this->rules, $this->now());
        $this->carryOut();
        return $result;
    }

    /**
     * Tell the rules of something from inside a connection, which nothing may use now: what they decide is done by the next
     * `carryOut`.
     *
     * @template T
     *
     * @param \Closure(GroupRules, int): T $event
     *
     * @return T
     */
    public function note(\Closure $event): mixed
    {
        return $event($this->rules, $this->now());
    }

    /** Whether the client follows a server group, rather than work with one server. */
    public function follows(): bool
    {
        return !$this->rules->known->isAlone();
    }

    /** How many connections may be opened to one server at once: few to one many clients may turn to in the same moment. */
    public function openingsAtOnce(): int
    {
        return $this->follows() ? 2 : \PHP_INT_MAX;
    }

    public function database(): string
    {
        return $this->options->connection->database ?? $this->url->database;
    }

    /** What the pool says of a server's last failure. */
    public function failed(KnownServer $server, ?\Throwable $error): void
    {
        if ($error !== null) {
            $this->failures[$server] = [$error, $this->waiter->now()];
        }
    }

    /** A watch is one no more. */
    public function unwatched(KnownServer $server, Watch $watch): void
    {
        if (isset($this->watches[$server]) && $this->watches[$server] === $watch) {
            unset($this->watches[$server]);
        }
    }

    /**
     * A connection for a call, leased to it alone: an idle one of the server the rules give it, or a new one. It chooses
     * again whenever that server stops fitting, until the time to choose a server ends or, when a group is followed,
     * `$deadline`, the end of the caller's own time. `$acquire` is how long an acquire waits while every connection is
     * leased. `$nothingSent` tells whether the caller's work has sent nothing yet, and `$last` what its last attempt failed with.
     *
     * @throws MnemicException
     */
    public function connection(GroupCall $call, float $acquire, ?float $deadline, ?CancelHandle $cancel, bool $nothingSent = true, ?\Throwable $last = null): Connection
    {
        $began = $this->waiter->now();
        $seat = new Seat($call);
        $this->seats[$call] = $seat;
        $listener = $cancel?->subscribe(static function () use ($seat): void {
            $seat->giveUp?->cancel();
        });
        try {
            if (!$this->started) {
                $this->started = true;
                $first = $this->firstAsked?->address();
                $this->tell(static fn(GroupRules $rules, int $now) => $rules->start($now, $first));
            }
            $this->catchUp();
            $this->tell(static fn(GroupRules $rules, int $now) => $rules->choose($now, $call));
            while (true) {
                if ($call->refusal !== null) {
                    if ($call->refusal === Refusal::NoServerAnswered) {
                        $this->firstAsked?->failed($this->rules->known);
                    }
                    $refused = $this->refusal($call, $seat, $began, $nothingSent, $last);
                    if ($refused instanceof NoServerException && $this->follows()) {
                        $this->telemetry?->choseServer($this->waiter->now() - $began, $call->isDeclared(), false);
                    }
                    throw $refused;
                }
                if ($cancel?->isCancelled() === true) {
                    throw new CancelledException('The acquire was cancelled before a connection was leased.', false);
                }
                // A server alone has the whole of the caller's time for the statement, as one that tells of no group always had.
                $ends = $this->follows() ? $deadline : null;
                if ($ends !== null && $this->waiter->now() >= $ends) {
                    throw new RequestTimeoutException('The timeout passed before a connection was leased, so nothing was sent.', false);
                }
                $chosen = $this->waiter->now() - $began;
                $connection = $call->server === null
                    ? $this->await($seat, $ends, $cancel)
                    : $this->attempt($seat, $began, $acquire, $ends, $cancel);
                if ($connection !== null) {
                    if ($this->follows()) {
                        $this->telemetry?->choseServer($chosen, $call->isDeclared(), true);
                        if ($call->before !== null && $call->before !== $call->server) {
                            $this->telemetry?->movedServer();
                        }
                    }
                    if ($call->server !== null) {
                        $this->firstAsked?->served($call->server, $this->rules->known);
                    }
                    return $connection;
                }
            }
        } finally {
            if ($listener !== null) {
                $cancel?->unsubscribe($listener);
            }
            unset($this->seats[$call]);
            $this->tell(static fn(GroupRules $rules, int $now) => $rules->leave($now, $call));
            if ($this->loop === null) {
                $this->tellApplication();
            }
        }
    }

    /**
     * Open a connection for the pool `$home`, whose server is at `$address`, or null when what answered there is another
     * server, whose pool has the connection then.
     *
     * @throws SilentOpening when the opening goes on, and the call is to look for another server
     */
    public function open(ServerConnections $home, ServerAddress $address, ?float $deadline, CancelHandle $giveUp): ?Connection
    {
        $opened = new Opened($home->server, $address, 0, $home->through, true);
        $fingerprint = $this->rules->toldFingerprint($home->server);
        $connection = $this->loop === null && $this->follows()
            ? $this->openBeside($opened, new OpenTerms(through: $home->through, tls: $this->tls, fingerprint: $fingerprint), $deadline, $giveUp)
            : Connection::open($this->url->at($address), $this->options->connection, new OpenTerms(
                through: $home->through,
                deadline: $deadline,
                cancel: $giveUp,
                tls: $this->tls,
                fingerprint: $fingerprint,
            ));
        $kept = $this->joined($opened, $connection, true);
        if ($kept === $home->server) {
            return $connection;
        }
        $kept === null ? $connection->close() : $this->poolOf($kept)->keep($connection);
        return null;
    }

    /**
     * Open a connection for a call without a loop, beside the checks that run. A server that keeps the call waiting for as
     * long as the next check waits is silent, unless it is to carry the call on, which needs two servers to answer.
     */
    private function openBeside(Opened $at, OpenTerms $terms, ?float $deadline, CancelHandle $giveUp): Connection
    {
        $began = $this->waiter->now();
        $silentFrom = $at->through ? \INF : $began + $this->settings->timers->nextCheckMs / 1000;
        $opening = new Opening($at, (fn(): \Generator => [yield from Connection::opening($this->url->at($at->address), $this->options->connection, $terms), true])());
        $this->openings->add($opening);
        $goesOn = false;
        try {
            while (!$opening->isOver()) {
                $now = $this->waiter->now();
                if ($giveUp->isCancelled()) {
                    throw new CancelledException('The connection was given up before it was open.', false);
                }
                if ($deadline !== null && $now >= $deadline) {
                    throw self::notInTime($at->address, $now - $began);
                }
                if ($now >= $silentFrom) {
                    $goesOn = true;
                    throw new SilentOpening($opening);
                }
                $this->goOn(min($deadline ?? \INF, $silentFrom, $now + self::LISTEN), $giveUp, $opening);
            }
            return $opening->take()[0];
        } finally {
            if (!$goesOn) {
                $this->openings->close($opening);
            }
        }
    }

    /**
     * How long a server may keep a call waiting for one answer until the call looks for another server, in seconds, or null
     * where nothing says so: on a loop, whose watches find a silent server out, and for a server alone.
     */
    public function silentAfter(): ?float
    {
        return $this->loop === null && $this->follows() ? $this->settings->timers->nextCheckMs / 1000 : null;
    }

    /** An idle connection to a server had no answer for that long, and is closed. */
    public function silent(KnownServer $server, ServerAddress $address): void
    {
        $this->failed($server, self::notInTime($address, $this->settings->timers->nextCheckMs / 1000));
        $this->tell(static fn(GroupRules $rules, int $now) => $rules->silent($now, new Opened($server, $address)));
    }

    private static function notInTime(ServerAddress $address, float $waited): ConnectionFailedException
    {
        return new ConnectionFailedException(
            \sprintf('The server at %s did not answer in time.', $address),
            0,
            new TimeoutException(\sprintf('The wait took %.3F s.', $waited)),
        );
    }

    /** Take a leased connection back. */
    public function giveBack(Connection $connection): void
    {
        $member = $connection->link()->observer();
        if ($member instanceof Member) {
            $member->home->giveBack($connection, $member);
        }
    }

    /** Give a connection to the application for good: the pool knows it no more. */
    public function handOver(Connection $connection): void
    {
        $connection->link()->observedBy(null);
        $connection->link()->unfollow();
    }

    /** Close idle connections past the idle timeout. */
    public function evict(): void
    {
        $now = $this->waiter->now();
        foreach ($this->all() as $pool) {
            $pool->evict($now);
        }
    }

    /** @return array{int, int, int, int, int} idle, leased, opening and resetting connections, and the acquires that wait */
    public function counts(): array
    {
        $sums = [0, 0, 0, 0, 0];
        foreach ($this->all() as $pool) {
            $counts = $pool->counts();
            $sums = [$sums[0] + $counts[0], $sums[1] + $counts[1], $sums[2] + $counts[2], $sums[3] + $counts[3], $sums[4] + $counts[4]];
        }
        foreach ($this->seats as $call) {
            $sums[4] += $call->server === null ? 1 : 0;
        }
        return $sums;
    }

    /**
     * What the client knows of the servers now.
     *
     * @return list<ServerInfo>
     */
    public function view(): array
    {
        $view = [];
        foreach ($this->rules->known->servers as $server) {
            $report = $server->report;
            [$failure, $at] = $this->failures[$server] ?? [null, null];
            $view[] = new ServerInfo(
                $server->id,
                $server->address(),
                $server->state(),
                $server === $this->rules->known->writable,
                $report?->epoch,
                $report === null || $report->stalenessMs === ServerGroup::UNKNOWN_STALENESS ? null : $report->stalenessMs / 1000,
                $report->reason ?? '',
                $server->roundTripMs === null ? null : $server->roundTripMs / 1000,
                $failure === null ? null : self::described($failure),
                $at === null ? null : max(0.0, $this->waiter->now() - $at),
            );
        }
        return $view;
    }

    /** The position of the pool's own writes, as text, or null while it knows none. */
    public function position(): ?string
    {
        $group = $this->rules->known->group;
        $highest = $this->rules->ownWrites->highest($this->database());
        return $group === null || $highest === null ? null : (string) new Position($group, $highest, $this->database());
    }

    /**
     * Close every connection and watch: calls that wait fail, idle connections close, and once every lease came back, or
     * `$within` seconds passed under a waiter that runs other fibers, every connection still leased closes too.
     */
    public function close(float $within): void
    {
        if (!$this->end()) {
            return;
        }
        if ($this->waiter->isConcurrent()) {
            $deadline = $this->waiter->now() + $within;
            while (!$this->isDrained() && $this->waiter->now() < $deadline) {
                try {
                    $this->waiter->wait(null, 0, $deadline, null, $this->drained);
                } catch (\FiberError) {
                    // A destructor on PHP 8.3, where no fiber may switch, so none could give a lease back meanwhile.
                    break;
                }
            }
        }
        foreach ($this->all() as $pool) {
            $pool->closeLeased();
        }
    }

    /** Close everything nobody uses, and wait for nothing; whether this ended it. */
    public function end(): bool
    {
        if ($this->closed) {
            return false;
        }
        $this->closed = true;
        foreach ($this->checks as $check) {
            $check->cancel();
        }
        $this->tell(static fn(GroupRules $rules, int $now) => $rules->close($now));
        $this->closeChecks();
        $this->waiter->notify($this->ending);
        return true;
    }

    public function isClosed(): bool
    {
        return $this->closed;
    }

    /**
     * Wait until `$until`, unless the caller cancels or the pool closes before, which the next call for a connection says;
     * false when the pool is closed.
     */
    public function pause(float $until, ?CancelHandle $cancel): bool
    {
        while (!$this->closed && $cancel?->isCancelled() !== true && $this->waiter->now() < $until) {
            $this->waiter->wait(null, 0, $until, $cancel, $this->ending);
        }
        return !$this->closed;
    }

    /** Somebody who waits for the last lease is to look again. */
    public function mayBeDrained(): void
    {
        if ($this->retired !== [] && !$this->closed) {
            $this->retired = array_values(array_filter($this->retired, static fn(ServerConnections $pool): bool => !$pool->isDrained()));
        }
        $this->waiter->notify($this->drained);
    }

    /** Do what the rules decided. A decision that sets off another event starts no second round: this one takes it. */
    public function carryOut(): void
    {
        if ($this->carrying) {
            return;
        }
        $this->carrying = true;
        try {
            $this->followIfTold();
            while (($decisions = $this->rules->take()) !== []) {
                foreach ($decisions as $decision) {
                    $this->do($decision);
                }
                $this->followIfTold();
            }
        } finally {
            $this->carrying = false;
        }
        $writable = $this->rules->known->writable;
        if ($writable !== null && $writable !== $this->tookWrites) {
            if ($this->tookWrites !== null) {
                $this->telemetry?->changedWritable();
            }
            $this->tookWrites = $writable;
        }
        $this->closeChecks();
        $this->arm();
        if ($this->changed && $this->loop !== null) {
            $this->waiter->defer($this->tellApplication(...));
        }
    }

    private function do(Decision $decision): void
    {
        $server = $decision->server;
        switch ($decision->action) {
            case Action::Answer:
                $seat = $decision->call !== null && isset($this->seats[$decision->call]) ? $this->seats[$decision->call] : null;
                if ($seat !== null) {
                    $seat->answered();
                    $this->waiter->notify($seat);
                }
                return;
            case Action::Changed:
                $this->changed = true;
                return;
            case Action::Check:
                $this->begin($decision);
                return;
            default:
        }
        if ($server === null) {
            return;
        }
        switch ($decision->action) {
            case Action::Ping:
                ($this->watches[$server] ?? null)?->ping();
                return;
            case Action::CloseCheck:
                if ($server->silent) {
                    $this->failed($server, self::notInTime($server->address(), $this->settings->timers->nextCheckMs / 1000));
                }
                return;
            case Action::Probe:
                foreach ([$this->pools, $this->through] as $pools) {
                    ($pools[$server] ?? null)?->probe();
                }
                return;
            case Action::ProbeShort:
                $within = $this->settings->timers->shortPongMs / 1000;
                ($this->watches[$server] ?? null)?->ping($within);
                // One the next list names no more is forgotten already, and its leased connections still finish their work.
                foreach ([$this->pools[$server] ?? null, $this->through[$server] ?? null, ...$this->retired] as $pool) {
                    if ($pool?->server === $server) {
                        $pool->probe($within);
                    }
                }
                return;
            case Action::Close:
                ($this->pools[$server] ?? null)?->closeIdle();
                return;
            case Action::CloseThrough:
                $this->retire($this->through, $server);
                return;
            default:
                ($this->checks[$decision->check] ?? null)?->cancel();
                $watch = $this->watches[$server] ?? null;
                unset($this->watches[$server], $this->failures[$server]);
                $watch?->close();
                $this->retire($this->pools, $server);
                $this->retire($this->through, $server);
        }
    }

    /** @param \SplObjectStorage<KnownServer, ServerConnections> $pools */
    private function retire(\SplObjectStorage $pools, KnownServer $server): void
    {
        $pool = $pools[$server] ?? null;
        if ($pool === null) {
            return;
        }
        unset($pools[$server]);
        $this->retired[] = $pool;
        $pool->retire();
        $this->mayBeDrained();
    }

    /** The first report of a group makes every connection the pool has one of a server that is followed. */
    private function followIfTold(): void
    {
        if ($this->followed || !$this->follows()) {
            return;
        }
        $this->followed = true;
        foreach ($this->all() as $pool) {
            $pool->follow();
        }
    }

    /** Has a check begin: beside the calls on an event loop, and otherwise as soon as a call that waits has it go on. */
    private function begin(Decision $check): void
    {
        \assert($check->server !== null && $check->address !== null);
        $at = new Opened($check->server, $check->address, $check->check);
        if ($this->loop === null) {
            $this->goesOnAsCheck(new Opening($at, $this->askingForCall($at)));
            foreach ($this->seats as $call) {
                $this->waiter->notify($this->seats[$call]);
            }
            return;
        }
        $this->checks[$check->check] = $giveUp = new CancelHandle();
        $this->waiter->defer(function () use ($at, $giveUp): void {
            $this->check($at, $giveUp);
        });
    }

    /** An opening is the check its number says, from now on. */
    private function goesOnAsCheck(Opening $opening): void
    {
        $number = $opening->at->check;
        if (isset($this->checking[$number])) {
            $this->openings->close($this->checking[$number]);
        }
        $this->checking[$number] = $opening;
        $this->openings->add($opening);
    }

    /** Without a loop, close every check that the rules know no more. */
    private function closeChecks(): void
    {
        foreach ($this->checking as $number => $opening) {
            if ($this->closed || $opening->at->server->gone || $opening->at->server->check !== $number) {
                unset($this->checking[$number]);
                $this->openings->close($opening);
            }
        }
    }

    /**
     * Without a loop, what is being opened goes on until something of it is over, and until `$until` at most. What the servers
     * push meanwhile is read, and the rules do what is due.
     */
    private function goOn(float $until, ?CancelHandle $cancel, object $key): void
    {
        foreach ($this->openings->goOn($until, $cancel, $key) as $over) {
            if (($this->checking[$over->at->check] ?? null) === $over) {
                $this->checked($over);
            }
        }
        $this->catchUp();
        $this->tell(static fn(GroupRules $rules, int $now) => $rules->act($now));
    }

    /** A check without a loop is over. */
    private function checked(Opening $check): void
    {
        try {
            [$connection, $usable] = $check->take();
            $kept = $this->joined($check->at, $connection, $usable);
            $kept === null || !$usable ? $connection->close() : $this->poolOf($kept)->keep($connection);
        } catch (\Throwable $error) {
            $this->couldNotOpen($check->at, $error, null);
        } finally {
            unset($this->checking[$check->at->check]);
        }
        $this->carryOut();
    }

    private function check(Opened $at, CancelHandle $giveUp): void
    {
        try {
            $this->watched($at, Connection::open($this->url->at($at->address), $this->watching, $this->checkTerms($at, true, $giveUp)));
        } catch (\Throwable $error) {
            $this->couldNotOpen($at, $error, null);
        } finally {
            unset($this->checks[$at->check]);
        }
        $this->carryOut();
    }

    /**
     * The connection a check without a loop opens is one the call that waits can use, so that no server is signed in to
     * twice. One the server refuses for a reason of the session's own, such as a database it does not have or no place for
     * another session, tells nothing of the server, so a connection without a session asks it then, which is of use for
     * nothing else.
     *
     * @return \Generator<int, StreamWait, void, array{Connection, bool}> the connection, and whether calls can use it
     */
    private function askingForCall(Opened $at): \Generator
    {
        $idle = yield from $this->askingIdle($at);
        if ($idle !== null) {
            return [$idle, true];
        }
        $pool = $this->pools[$at->server] ?? null;
        if ($pool === null || $pool->hasRoom()) {
            try {
                return [yield from Connection::opening($this->url->at($at->address), $this->options->connection, $this->checkTerms($at, false)), true];
            } catch (\Throwable $error) {
                if (self::failureOf($error)?->isOfConnect() !== true) {
                    throw $error;
                }
            }
        }
        return [yield from Connection::opening($this->url->at($at->address), $this->watching, $this->checkTerms($at, true)), false];
    }

    private function checkTerms(Opened $at, bool $serverLevel, ?CancelHandle $giveUp = null): OpenTerms
    {
        return new OpenTerms(
            serverLevel: $serverLevel,
            writeBy: $this->waiter->now() + $this->settings->timers->checkMs / 1000,
            cancel: $giveUp,
            tls: $this->tls,
            fingerprint: $this->rules->toldFingerprint($at->server),
        );
    }

    /**
     * An idle connection that answers a Ping tells what a new one would, since the server pushed what changed before the
     * Pong: a worker that rested signs in to nothing again. Null when there is none, or it is over.
     *
     * @return \Generator<int, StreamWait, void, ?Connection>
     */
    private function askingIdle(Opened $at): \Generator
    {
        $connection = ($this->pools[$at->server] ?? null)?->takeIdle($at->address);
        if ($connection === null) {
            return null;
        }
        $link = $connection->link();
        $until = $this->waiter->now() + $this->options->healthCheckTimeout;
        try {
            $ping = $link->ping();
            while ($ping->answeredAt === null && $link->isOpen() && $this->waiter->now() < $until) {
                yield $link->waitsFor($until);
                $link->flush();
            }
            if ($ping->answeredAt !== null) {
                return $connection;
            }
        } catch (CancelledException $error) {
            $connection->close();
            throw $error;
        } catch (\Throwable) {
            // It ended before it could be asked.
        }
        $connection->close();
        return null;
    }

    /** The connection of a check is the watch of the server that answered, unless that one has a watch. */
    private function watched(Opened $at, Connection $connection): void
    {
        \assert($this->loop !== null);
        $kept = $this->note(fn(GroupRules $rules, int $now): ?KnownServer => $rules->reported($now, $at, $connection->link()->core->serverGroup()));
        if ($kept === null || $this->closed) {
            $connection->close();
            return;
        }
        if ($connection->isEnded()) {
            // Its end came with the answer to its Connect, before anybody listened for it.
            $this->failed($kept, $connection->link()->end());
            $this->note(static fn(GroupRules $rules, int $now) => $rules->failed($now, new Opened($kept, $at->address), Failure::WatchEnded));
            $connection->close();
            return;
        }
        ($this->watches[$kept] ?? null)?->close();
        $this->watches[$kept] = new Watch($this, $this->loop, $kept, $at->address, $connection, $this->settings->timers->pongMs / 1000);
    }

    /** The rules learn of a connection that was opened: the server it belongs to, or null when nobody is to use it. */
    private function joined(Opened $at, Connection $connection, bool $usable): ?KnownServer
    {
        $link = $connection->link();
        $kept = $this->note(static fn(GroupRules $rules, int $now): ?KnownServer => $rules->reported($now, $at, $link->core->serverGroup()));
        if ($kept !== null && $usable) {
            $link->observedBy(new Member($this, $kept, $at->address, $this->poolOf($kept, $at->through), $at->through, $link));
            $this->follow($connection);
        }
        $this->carryOut();
        return $kept;
    }

    /** Have a connection ask what became of each commit, and whether a silent server still answers, when a group is followed. */
    public function follow(Connection $connection): void
    {
        if ($this->follows()) {
            $connection->link()->follow($this->settings->timers->heartbeatMs / 1000, $this->settings->timers->pongMs / 1000);
        }
    }

    private function poolOf(KnownServer $server, bool $through = false): ServerConnections
    {
        $pools = $through ? $this->through : $this->pools;
        if (!isset($pools[$server])) {
            $pools[$server] = $pool = new ServerConnections($this, $server, $through, $this->options, $this->telemetry);
            if ($server->gone || $this->closed) {
                $this->retire($pools, $server);
            }
            return $pool;
        }
        return $pools[$server];
    }

    /** A call tries the server it was given; null when it is to look again at what the rules say. */
    private function attempt(Seat $seat, float $began, float $acquire, ?float $deadline, ?CancelHandle $cancel): ?Connection
    {
        $call = $seat->call;
        \assert($call->server !== null && $call->address !== null);
        $at = new Opened($call->server, $call->address, 0, $call->through);
        $giveUp = $seat->aim();
        $until = $this->follows() ? min($deadline ?? \INF, $this->zero + $call->deadline / 1000) : $deadline;
        try {
            $connection = $this->poolOf($at->server, $at->through)->acquire($at->address, $began, $began + $acquire, $until, $giveUp);
        } catch (SilentOpening $silent) {
            $this->failed($at->server, self::notInTime($at->address, $this->settings->timers->nextCheckMs / 1000));
            $check = $this->note(static fn(GroupRules $rules, int $now): int => $rules->silent($now, $at, $call));
            if ($check === 0) {
                $this->openings->close($silent->opening);
            } else {
                $silent->opening->at = new Opened($at->server, $at->address, $check);
                $this->goesOnAsCheck($silent->opening);
            }
            $this->carryOut();
            return null;
        } catch (\Throwable $error) {
            // That the caller has no time left says nothing of the server.
            if (!$giveUp->isCancelled() && ($deadline === null || $this->waiter->now() < $deadline)) {
                $seat->failed($at->server, $error);
                $this->couldNotOpen($at, $error, $call);
            } elseif ($error instanceof PoolExhaustedException) {
                $seat->queued = $error;
            }
            return null;
        } finally {
            $seat->giveUp = null;
        }
        if ($connection === null) {
            return null;
        }
        $member = $connection->link()->observer();
        \assert($member instanceof Member);
        if ($call->server !== $member->server || $call->through !== $member->through || $cancel?->isCancelled() === true) {
            // What the connection just told moved the call elsewhere.
            $member->home->putBack($connection);
            return null;
        }
        $member->inUse = true;
        return $connection;
    }

    /** A call that has no server waits: for the checks that run beside it, which go on inside it where there is no loop. */
    private function await(Seat $seat, ?float $deadline, ?CancelHandle $cancel): null
    {
        $due = $this->rules->due();
        $until = min($deadline ?? \INF, $due === null ? \INF : $this->zero + $due / 1000 + 0.0005);
        if ($this->loop !== null) {
            $this->waiter->wait(null, 0, $until === \INF ? null : $until, $cancel, $seat);
            $this->catchUp();
            $this->tell(static fn(GroupRules $rules, int $now) => $rules->act($now));
            return null;
        }
        // Nothing else reads what the servers push meanwhile, such as which one takes writes from now on.
        $this->goOn(min($until, $this->waiter->now() + self::LISTEN), $cancel, $seat);
        $this->tell(function (GroupRules $rules, int $now): void {
            foreach ($rules->known->servers as $server) {
                if (!isset($this->pools[$server]) || !$this->pools[$server]->hears()) {
                    $rules->unheard($now, $server);
                }
            }
        });
        return null;
    }

    /** A connection could not be opened: what it says of the server, and of the call it was opened for, when it was for one. */
    private function couldNotOpen(Opened $at, \Throwable $error, ?GroupCall $call): void
    {
        $failure = $at->through && !$error instanceof PoolExhaustedException ? Failure::Opening : self::failureOf($error);
        if ($failure === null && $call !== null) {
            throw $error;
        }
        $this->failed($at->server, $error);
        $part = 0.5 + self::unit() / 2;
        $this->tell(static fn(GroupRules $rules, int $now) => $rules->failed($now, $at, $failure ?? Failure::Opening, $part, $call));
    }

    /** What an error of opening a connection says of the server, or null when it says nothing of it. */
    private static function failureOf(\Throwable $error): ?Failure
    {
        if (Failures::untrusted($error)) {
            return Failure::Certificate;
        }
        if ($error instanceof CancelledException || Failures::endedSession($error)) {
            return Failure::Opening;
        }
        $server = Failures::server($error);
        return match (true) {
            $server === null => null,
            $server->errorCode === 'AUTHENTICATION_FAILED' => Failure::Credentials,
            $server->errorClass === ErrorClass::Transient, $server->errorClass === ErrorClass::ResourcePressure => Failure::ConnectBusy,
            default => Failure::ConnectRefused,
        };
    }

    private function refusal(GroupCall $call, Seat $seat, float $began, bool $nothingSent, ?\Throwable $last): \Throwable
    {
        $refusal = $call->refusal;
        if ($refusal === Refusal::LastAttempt && $last !== null) {
            return $last;
        }
        if ($seat->queued !== null && ($refusal === Refusal::Opening || $refusal === Refusal::ConnectBusy)) {
            // Its time ended, and no server failed it.
            $this->telemetry?->timedOut();
            return $seat->queued;
        }
        $waited = $this->waiter->now() - $began;
        $of = $call->refusedBy === null ? null : $this->failures[$call->refusedBy][0] ?? null;
        return match ($refusal) {
            null, Refusal::Closed => new InvalidOperationException('The pool is closed.'),
            Refusal::PositionOfAnother => new ValueException('The position to read after is of another server group or database than the one the read goes to.'),
            Refusal::ConnectRefused, Refusal::ConnectBusy => $seat->failureAt($call->refusedBy) ?? $of ?? $seat->failure ?? new ConnectionFailedException('The servers refused the connection.'),
            Refusal::Credentials, Refusal::Certificate => $of ?? $seat->failure ?? new ConnectionFailedException('Every server refused the client.'),
            // The time of a row of attempts may be over before an opening began, and then the last attempt failed last.
            Refusal::Opening => $seat->failure ?? $last ?? $of ?? new ConnectionFailedException(
                \sprintf('The connection to %s was not open in time.', $call->refusedBy?->address() ?? Socket::authority($this->url->host, $this->url->port)),
                0,
                new TimeoutException(\sprintf('The call waited %.3F s for a connection.', $waited)),
            ),
            default => new NoServerException($refusal->value, $waited, $this->view(), $nothingSent, $seat->failure ?? $last),
        };
    }

    /**
     * Read what the servers wrote that nothing else reads: without a loop on the connections nobody uses, and on a loop
     * that stood still on the watches, before anything is judged by the time.
     */
    private function catchUp(): void
    {
        if ($this->loop === null && $this->follows()) {
            foreach ($this->all() as $pool) {
                $pool->readIdle();
            }
            return;
        }
        $due = $this->rules->due();
        if ($this->loop === null || $due === null || $this->now() - $due < self::LATE_MS) {
            return;
        }
        $watches = [];
        foreach ($this->watches as $server) {
            $watches[] = $this->watches[$server];
        }
        foreach ($watches as $watch) {
            $watch->read();
        }
    }

    /** Has the loop wake the rules when something is due. */
    private function arm(): void
    {
        $due = $this->closed ? null : $this->rules->due();
        if ($this->loop === null || $due === $this->timerDue) {
            return;
        }
        if ($this->timer !== null) {
            $this->loop->cancel($this->timer);
        }
        $this->timerDue = $due;
        $this->timer = $due === null ? null : $this->loop->delay($this->zero + $due / 1000 + 0.0005 - $this->waiter->now(), function (): void {
            $this->timer = $this->timerDue = null;
            $this->catchUp();
            $this->tell(static fn(GroupRules $rules, int $now) => $rules->act($now));
        });
    }

    /** Tell the application what changed, one call at a time and only what is so now. */
    private function tellApplication(): void
    {
        if ($this->telling || $this->onChanged === null) {
            $this->changed = $this->changed && $this->onChanged !== null;
            return;
        }
        $this->telling = true;
        try {
            while ($this->changed && !$this->closed) {
                $this->changed = false;
                try {
                    ($this->onChanged)($this->view());
                } catch (\Throwable) {
                    // What the application throws here is of no call.
                }
            }
        } finally {
            $this->telling = false;
        }
    }

    private function isDrained(): bool
    {
        foreach ($this->all() as $pool) {
            if (!$pool->isDrained()) {
                return false;
            }
        }
        return true;
    }

    /** @return list<ServerConnections> */
    private function all(): array
    {
        $all = $this->retired;
        foreach ([$this->pools, $this->through] as $pools) {
            foreach ($pools as $server) {
                $all[] = $pools[$server];
            }
        }
        return $all;
    }

    /** What went wrong, in a few words, without the names and the values a message of the server may hold. */
    private static function described(\Throwable $error): string
    {
        $server = Failures::server($error);
        return match (true) {
            $server !== null => $server->errorCode,
            Failures::untrusted($error) => 'its certificate is not trusted',
            $error->getPrevious() instanceof TimeoutException => 'no answer in time',
            $error instanceof ConnectionFailedException && str_ends_with($error->getMessage(), ': refused.') => 'connection refused',
            default => rtrim($error->getMessage(), '.'),
        };
    }

    /** A number drawn from 0 up to 1, 1 not included. */
    public static function unit(): float
    {
        return random_int(0, (1 << 53) - 1) / (1 << 53);
    }
}
