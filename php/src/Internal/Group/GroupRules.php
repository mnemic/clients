<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Protocol\ServerGroup;
use Mnemic\ServerAddress;
use Mnemic\ServerState;

/**
 * What a client does with what it knows of several servers that hold the same data: which one a call goes to, when one is
 * checked and what is closed, by the rules of the manual's `Clients/server-groups.md`.
 *
 * It reads no clock, opens no socket and draws no random number. Every event comes in with its time in milliseconds, which
 * never goes back, and with what was drawn for it; what is to be done comes out of `take`. After each event it works out
 * anew who takes writes, what each call is given and which checks begin, so that no order of events leaves a server
 * nobody asks or a call nobody serves. Whoever runs it calls `act` at the latest when something is `due`.
 *
 * A client with background work has a watch to each server. One without has none: it checks one server after another, and
 * the next beside one that is silent, only while a call waits, and what a server said counts for one heartbeat after its
 * last answer.
 *
 * @internal
 */
final class GroupRules
{
    public readonly Knowledge $known;
    public readonly OwnWrites $ownWrites;
    private readonly GroupSettings $settings;
    private readonly Timers $timers;
    private readonly Choosing $choosing;
    /** @var list<GroupCall> the calls that have no connection yet */
    private array $calls = [];
    /** @var list<Decision> */
    private array $decisions = [];
    private bool $closed = false;
    private int $lastCheck = 0;
    private int $lastReport = 0;
    /** @var ?array{KnownServer, int} the server that took writes last, and the epoch it did in; none once another is known to have taken over */
    private ?array $tookWrites = null;
    /** Since when a server that takes writes says a lower epoch than the highest, and none that is up a higher one. */
    private ?int $epochUnsaidSince = null;
    /** Since when no server that is up has the list the client follows. */
    private ?int $listUnsaidSince = null;
    /** @var list<mixed> what the application was told last */
    private array $told;

    public function __construct(GroupSettings $settings)
    {
        $this->settings = $settings;
        $this->timers = $settings->timers;
        $this->known = new Knowledge($settings);
        $this->choosing = new Choosing($this->known);
        $this->ownWrites = new OwnWrites();
        foreach ($settings->given as $address) {
            $this->add(null)->addresses[] = new KnownAddress($address, true);
        }
        $this->told = $this->telling();
    }

    /**
     * What was decided since the last time, in order, handed over once.
     *
     * @return list<Decision>
     */
    public function take(): array
    {
        $decisions = $this->decisions;
        $this->decisions = [];
        return $decisions;
    }

    /** When `act` has something to do at the latest, or null while nothing is due. */
    public function due(): ?int
    {
        // Of a server alone, each call opens a connection itself, whose own time ends it.
        if ($this->closed || $this->known->isAlone()) {
            return null;
        }
        $due = [$this->epochDue(), $this->listDue()];
        foreach ($this->calls as $call) {
            $due[] = $call->deadline;
            $due[] = $call->waits && $call->pausedOn !== [] ? min($call->pausedOn) : null;
        }
        foreach ($this->known->servers as $server) {
            $due[] = $server->pingDue;
        }
        foreach ($this->toCheck() as $server) {
            $due[] = max($server->checkDue, $this->mayCheckFrom());
        }
        $due = array_filter($due, static fn(?int $at): bool => $at !== null);
        return $due === [] ? null : min($due);
    }

    /** Acts on every timer due up to `$now`, each at its own time, as every other event does first. */
    public function act(int $now): void
    {
        while (($due = $this->due()) !== null && $due <= $now) {
            foreach ($this->known->servers as $server) {
                $pingDue = $server->pingDue;
                if ($pingDue !== null && $pingDue <= $due) {
                    $this->decide(Action::Ping, $server);
                    $server->pingDue = $pingDue + $this->timers->heartbeatMs;
                }
            }
            $this->workOut($due);
            foreach ($this->calls as $call) {
                if ($call->deadline <= $due) {
                    $this->refuseLate($call);
                }
            }
            $this->startChecks($due);
        }
    }

    /**
     * The application makes its first call: with several addresses given, all are to be checked, the one at `$first` before
     * the others where they are checked one after another.
     */
    public function start(int $now, ?ServerAddress $first = null): void
    {
        $this->act($now);
        if ($first !== null) {
            usort($this->known->servers, static fn(KnownServer $a, KnownServer $b): int => ($b->at($first) !== null) <=> ($a->at($first) !== null));
        }
        if (!$this->known->isAlone()) {
            foreach ($this->known->servers as $server) {
                $this->checkSoon($server, $now);
            }
            $this->workOut($now);
        }
    }

    /**
     * A connection was opened, or told anew: its server's report, or null for a Connect-Ok without one though the client
     * asked. Returns the server the connection belongs to from now on, or null when it is of no use and is to be closed.
     * When a check opened it, it is that server's watch; the watch of a server that turned out to be another is closed.
     */
    public function reported(int $now, Opened $at, ?ServerGroup $report): ?KnownServer
    {
        $this->act($now);
        $server = $at->server;
        if ($this->closed || $server->gone) {
            return null;
        }
        if ($at->through) {
            // Another server may have written it.
            return $server;
        }
        if ($at->check !== 0 && $server->check !== $at->check) {
            return null;
        }
        $server->answered($now);
        if ($report === null && !$this->known->following && $this->settings->group === null && \count($this->settings->given) === 1) {
            $server->become(ServerState::Up);
            $this->workOut($now);
            return $server;
        }
        if ($report === null || ($this->known->group !== null && !$report->groupId->equals($this->known->group))) {
            if ($report !== null) {
                if ($at->check === 0 && !$at->fresh && !$server->isNewer($report)) {
                    // The connection is of a start that is over, which tells nothing of the server.
                    return null;
                }
                $server->heardOf($report->instance);
            }
            $this->toldOfAnother($server, $at, $now);
            $this->workOut($now);
            return null;
        }
        $this->known->group ??= $report->groupId;
        if ($this->settings->direct) {
            $server->become(ServerState::Up);
            if ($server->isNewer($report)) {
                $server->keep($report, ++$this->lastReport);
                $this->known->epoch = $report->epoch;
            }
            $this->workOut($now);
            return $server;
        }
        $kept = $this->answered($server, $at, $report, $now);
        $this->workOut($now);
        return $kept;
    }

    /**
     * Something failed on a connection. `$part`, a number drawn from 0.5 to 1, is the part of its step a server that is down
     * waits for its next check. `$call` is the one the connection was opened for.
     */
    public function failed(int $now, Opened $at, Failure $failure, float $part = 1.0, ?GroupCall $call = null): void
    {
        $this->act($now);
        $server = $at->server;
        if ($this->closed || $server->gone || ($at->check !== 0 && $server->check !== $at->check)) {
            return;
        }
        $call = $call !== null && \in_array($call, $this->calls, true) ? $call : null;
        if ($at->through) {
            // It could not carry the call on, which says nothing about the server.
            if ($call !== null) {
                $call->notCarriedBy[] = $server;
                $this->release($call, $now);
            }
            $this->workOut($now);
            return;
        }
        if ($failure->isRefusal() || $failure->isOfConnect()) {
            $server->answered($now);
        }
        if ($failure->isOfConnect() && $at->check === 0) {
            // It says nothing about the server.
            if ($call !== null) {
                $this->notConnected($call, $server, $failure, $part, $now);
                $this->workOut($now);
            }
            return;
        }
        $server->lastFailure = $failure;
        $server->lastFailureAt = $now;
        if ($this->known->isAlone()) {
            if ($call !== null) {
                $this->refuse($call, self::refusalOf($failure), $server);
            }
            return;
        }
        $tookWrites = $server === $this->known->writable;
        if ($at->check !== 0) {
            $this->endCheck($server, $now, $failure->isRefusal() || $failure->isOfConnect());
        }
        $address = $server->at($at->address);
        if ($address !== null) {
            // The address stopped answering for another group, if it did.
            $address->answersForAnother = false;
        }
        if ($failure === Failure::WatchEnded) {
            // A watch the client closed itself, as of a server it stopped using, ends nothing.
            if ($server->pingDue !== null) {
                $server->pingDue = null;
                $this->checkSoon($server, $now);
            }
        } elseif ($failure->isRefusal()) {
            $this->cannotUse($server, $at, $failure, $now);
        } elseif ($failure === Failure::ConnectBusy && $server->isUp()) {
            // It works, and has no place for the watch now.
            $server->step = $this->stepAfter($server->step);
            $this->checkAt($server, $now + (int) ($server->step * $part));
        } elseif ($at->check !== 0) {
            $this->couldNotReach($server, $at->address, $part, $now);
        } else {
            $this->suspect($server, $now);
        }
        if ($call !== null) {
            $call->failedOn[] = $server;
            if ($failure === Failure::Credentials) {
                $this->signInRefused($call, $server, $tookWrites);
            }
        }
        $this->workOut($now);
    }

    /**
     * Without watches, a server kept a call waiting for as long as the next check waits: the connection opened for `$call`
     * is not open yet, or, without a call, an idle one answered no Ping. The server may only be slow, so an opening goes on,
     * as the server's check, whose number is returned. It is 0 when nobody needs the opening any more.
     */
    public function silent(int $now, Opened $at, ?GroupCall $call = null): int
    {
        $this->act($now);
        $server = $at->server;
        if ($this->closed || $server->gone || $this->settings->watches || $this->known->isAlone() || !$server->isUp()) {
            return 0;
        }
        $server->silent = true;
        if ($call !== null && $server->check === 0) {
            $server->check = ++$this->lastCheck;
            $server->checkBegan = $now - $this->timers->nextCheckMs;
            $server->checkedAt = $at->address;
            $server->checkDue = null;
        }
        $check = $call === null ? 0 : $server->check;
        $this->suspect($server, $now);
        $this->workOut($now);
        return $check;
    }

    /**
     * A server answered the Connect of a call with an error that says nothing about how well it is. One that passes has the
     * call ask another server, or the same one after a pause. Any other is final when the server takes writes, while one
     * that only reads may be behind, so a declared read goes on to the next, and last to the one that takes writes.
     */
    private function notConnected(GroupCall $call, KnownServer $server, Failure $failure, float $part, int $now): void
    {
        $final = $this->known->isAlone() || ($failure === Failure::ConnectRefused && (!$call->isDeclared() || $server->claims($this->known->epoch)));
        if ($final) {
            $this->refuse($call, self::refusalOf($failure), $server);
            return;
        }
        $call->failedOn[] = $server;
        if ($failure === Failure::ConnectBusy) {
            $call->busy = $server;
            $call->pauseMs = $call->pauseMs === 0 ? $this->timers->pauseFirstMs : min($call->pauseMs * 2, $this->timers->pauseMostMs);
            $call->pauseAt($server, $now + (int) ceil($call->pauseMs * $part));
        } else {
            $call->notServedBy[] = $server;
        }
        $this->release($call, $now);
    }

    /** The watch of a server read the Pong of its Ping. */
    public function ponged(int $now, KnownServer $server, float $roundTripMs): void
    {
        $this->act($now);
        $server->answered($now);
        $server->roundTripMs = $server->roundTripMs === null ? $roundTripMs : $server->roundTripMs * 0.8 + $roundTripMs * 0.2;
    }

    /** A statement was answered on a connection of a server, by an error too. */
    public function heard(int $now, KnownServer $server): void
    {
        $this->act($now);
        $server->answered($now);
    }

    /**
     * Without watches, the client has no connection left on which `$server` could push what changes. A call that waits for
     * a change would then wait until what the server said last is old, so it has the server asked.
     */
    public function unheard(int $now, KnownServer $server): void
    {
        $this->act($now);
        if (!$this->settings->watches && !$this->closed && !$this->known->isAlone() && !$server->gone && $server->isUp() && $server->checkDue === null) {
            $this->checkSoon($server, $now);
            $this->startChecks($now);
        }
    }

    /** A call asks for a server. What it is given is in the next decision that names it. */
    public function choose(int $now, GroupCall $call): void
    {
        $this->act($now);
        if ($this->closed) {
            $this->refuse($call, Refusal::Closed);
            return;
        }
        if (!$this->settings->watches && !$this->known->isAlone()) {
            $this->doubtWhatIsOld($now);
        }
        $made = $call->attempts;
        // A row of attempts has one time, which no move starts again.
        $call->deadline = $made->until ?? $made->deadline ?? $now + $this->timers->selectMs;
        $call->moved = $made->until !== null || $made->moved;
        if ($made->pausedUntil !== null && $made->pausedUntil > $now) {
            foreach ($call->failedOn as $server) {
                $call->pauseAt($server, $made->pausedUntil);
            }
        }
        $this->calls[] = $call;
        if (!$this->tryGive($call, $now)) {
            $this->wait($call, $now);
            if ($call->deadline <= $now) {
                $this->refuseLate($call);
            }
        }
        $this->startChecks($now);
    }

    /** A call has its connection, or its caller gave up. Nothing moves it any more. */
    public function leave(int $now, GroupCall $call): void
    {
        // Its time to choose ends no call that has what it asked for.
        $this->drop($call);
        $this->act($now);
        $this->startChecks($now);
    }

    /** The pool closes: every connection does, every call fails, and no later event changes anything. */
    public function close(int $now): void
    {
        $this->act($now);
        if ($this->closed) {
            return;
        }
        $this->closed = true;
        foreach ($this->known->servers as $server) {
            $this->decide(Action::Forget, $server);
            $server->check = 0;
            $server->checkDue = $server->pingDue = null;
        }
        foreach ($this->calls as $call) {
            $this->refuse($call, Refusal::Closed);
        }
    }

    /**
     * What a declared read that has its server is sent with, or null when it is sent without the Read flag, as a statement
     * that is no declared read is, and every one on a server that told of no group.
     */
    public function bounds(GroupCall $call): ?ReadBounds
    {
        if (!$call->isDeclared() || $this->known->group === null || $call->server?->report === null) {
            return null;
        }
        if ($call->stalenessMs === null || ($this->settings->ownWrites && $this->ownWrites->isLost($call->database))) {
            return new ReadBounds();
        }
        $own = $this->settings->ownWrites ? $this->ownWrites->highest($call->database) : null;
        return new ReadBounds($call->stalenessMs, max($call->after->value ?? -1, $own ?? -1));
    }

    /**
     * The attempt of a call that had its connection ended, and `$next` follows, another attempt. Returns the pause before it,
     * `$unit` of its step, a number drawn from 0 up to 1, 1 not included, or null when nothing is sent again: after `$most`
     * attempts that ended in a conflict or for a lack of resources, or when the time is over that attempts in a row have whose
     * server changed or went away. With 1 for `$most`, work that ran never runs again. After `Next::Again` the caller waits the
     * pause out. After any other it chooses at once with a call that goes on from this one, since the pause then holds for the
     * servers the work failed on alone, and the moment another one fits is not to be slept through.
     */
    public function attemptEnded(int $now, GroupCall $call, Next $next, float $unit, int $most): ?int
    {
        $this->act($now);
        $before = $call->attempts;
        if ($next !== Next::Again && $call->server !== null && !\in_array($call->server, $call->failedOn, true)) {
            $call->failedOn[] = $call->server;
        }
        switch ($next) {
            case Next::Again:
                $counted = $before->counted + 1;
                if ($counted >= $most) {
                    return null;
                }
                $call->attempts = new AttemptsMade($counted);
                return $this->pauseAfter($counted, $unit);
            case Next::Changed:
                $until = $before->until ?? $now + $this->timers->selectMs;
                if ($most === 1 || $until <= $now) {
                    return null;
                }
                $pause = $this->pauseAfter($before->changed + 1, $unit);
                $call->attempts = new AttemptsMade($before->counted, $before->changed + 1, $until, pausedUntil: $now + $pause);
                return $pause;
            case Next::Uncounted:
                // Its connection may only have been idle for too long. A server that ends each session as it begins is not to be stormed.
                $pause = $before->unwritten === 0 ? 0 : $this->pauseAfter($before->unwritten, $unit);
                $call->attempts = new AttemptsMade($before->counted, $before->changed, $before->until, $before->unwritten + 1, $call->deadline, $call->moved, $now + $pause);
                return $pause;
            case Next::OnWritable:
                $call->attempts = new AttemptsMade($before->counted, $before->changed, $before->until);
                return 0;
            default:
                return null;
        }
    }

    /** The pause after the `$attempt`th of its kind, counted from 1. */
    private function pauseAfter(int $attempt, float $unit): int
    {
        return (int) (min($this->timers->pauseMostMs, $this->timers->pauseFirstMs * 2 ** min($attempt - 1, 30)) * $unit);
    }

    /** The fingerprint the client trusts for a server because the group's list names it, or null. */
    public function toldFingerprint(KnownServer $server): ?string
    {
        return $this->settings->trustsFingerprints ? $server->fingerprint : null;
    }

    /** Works out what follows from what changed: who takes writes, what each call is given, which checks begin, what the application is told. */
    private function workOut(int $now): void
    {
        $this->noteWhatNobodySays($now);
        if (($due = $this->epochDue()) !== null && $due <= $now) {
            $this->startEpochAgain($now);
        }
        if (($due = $this->listDue()) !== null && $due <= $now) {
            $this->startListAgain($now);
        }
        $this->findWritable();
        if ($this->settings->watches && $this->known->writable !== null) {
            $this->tookWrites = [$this->known->writable, $this->known->epoch];
        }
        foreach ($this->calls as $call) {
            $this->reconsider($call, $now);
        }
        foreach ($this->known->isAlone() ? [] : $this->known->servers as $server) {
            // Whatever took a server's watch away, somebody asks it again. Without watches nobody asks one that is up.
            if ($server->check === 0 && $server->checkDue === null && $server->pingDue === null && ($this->settings->watches || !$server->isUp())) {
                $this->checkSoon($server, $now);
            }
        }
        $this->startChecks($now);
        $telling = $this->telling();
        if ($telling !== $this->told) {
            $this->told = $telling;
            $this->decide(Action::Changed);
        }
    }

    /** @return list<mixed> what the application is told of when it changes */
    private function telling(): array
    {
        $telling = [$this->known->state(), $this->known->group?->bytes];
        foreach ($this->known->servers as $server) {
            $report = $server->report;
            $telling[] = [$server->id, $server->address()->key(), $server->state(), $server === $this->known->writable, $report?->epoch, $report?->stalenessMs, $report?->reason];
        }
        return $telling;
    }

    private function decide(Action $action, ?KnownServer $server = null, ?GroupCall $call = null): void
    {
        $this->decisions[] = new Decision($action, $server, $server?->address(), $server->check ?? 0, $call);
    }

    /**
     * The servers whose check is to begin once its time has come: with watches all. Without, all while a call waits, and
     * only the one named as taking writes while another carries a call on, which could go there directly.
     *
     * @return list<KnownServer>
     */
    private function toCheck(): array
    {
        $waits = $this->settings->watches;
        $carried = false;
        foreach ($this->calls as $call) {
            $waits = $waits || $call->server === null;
            $carried = $carried || $call->through;
        }
        $named = $waits || !$carried ? null : $this->known->named();
        return array_values(array_filter($this->known->servers, static fn(KnownServer $server): bool => ($waits || $server === $named) && $server->check === 0 && $server->checkDue !== null));
    }

    /** From when on a check may begin: at any time with watches, and without once each check that runs has had its time alone. */
    private function mayCheckFrom(): int
    {
        $from = 0;
        foreach ($this->settings->watches ? [] : $this->known->servers as $server) {
            $from = $server->check === 0 ? $from : max($from, (int) $server->checkBegan + $this->timers->nextCheckMs);
        }
        return $from;
    }

    /** Begins the checks that are due. Without watches it is one, in their order, and those that run end with the last call that needs a server. */
    private function startChecks(int $now): void
    {
        if ($this->closed) {
            return;
        }
        if (!$this->settings->watches && $this->calls === []) {
            $this->closeChecks($now);
            return;
        }
        if ($this->known->isAlone() || $this->mayCheckFrom() > $now) {
            return;
        }
        $due = array_values(array_filter($this->toCheck(), static fn(KnownServer $server): bool => $server->checkDue <= $now));
        if (!$this->settings->watches && $due !== []) {
            $named = $this->known->named();
            // The silent ones last, and of the others the one named as taking writes first.
            usort($due, static fn(KnownServer $a, KnownServer $b): int => [$a->silent, $a !== $named] <=> [$b->silent, $b !== $named]);
            $due = [$due[0]];
        }
        foreach ($due as $server) {
            $server->check = ++$this->lastCheck;
            $server->checkBegan = $now;
            $server->checkedAt = $server->address();
            $server->checkDue = null;
            $server->pingDue = null;
            $this->decide(Action::Check, $server);
        }
    }

    /** Without watches: no call needs a server any more, so nothing runs on. A check closed here says nothing of its server. */
    private function closeChecks(int $now): void
    {
        foreach ($this->known->servers as $server) {
            if ($server->check !== 0) {
                $this->decide(Action::CloseCheck, $server);
                $this->endCheck($server, $now);
                if (!$server->isUp()) {
                    $this->checkSoon($server, $now);
                }
            }
        }
    }

    /**
     * The check of a server ended without a report. Without watches, one that had its time alone and no answer at all leaves
     * the server silent, and the next asks it at another of its addresses, where it has one.
     */
    private function endCheck(KnownServer $server, int $now, bool $answered = false): void
    {
        $server->check = 0;
        if (!$answered && !$this->settings->watches && $server->checkedAt !== null && $now - (int) $server->checkBegan >= $this->timers->nextCheckMs) {
            $server->silent = true;
            $this->turnFrom($server, $server->checkedAt);
        }
    }

    /** Has a server checked now, or as soon as the gap since its last check began has passed. */
    private function checkSoon(KnownServer $server, int $now): void
    {
        if ($server->check === 0 && ($server->checkDue === null || $server->checkDue > $now)) {
            $this->checkAt($server, $now);
        }
    }

    private function checkAt(KnownServer $server, int $due): void
    {
        $server->checkDue = $server->checkBegan === null ? $due : max($due, $server->checkBegan + $this->timers->checkGapMs);
    }

    /** A server told a report of the client's group; the server the connection belongs to, or null when it is of no use. */
    private function answered(KnownServer $expected, Opened $at, ServerGroup $report, int $now): ?KnownServer
    {
        $byCheck = $at->check !== 0;
        if ($byCheck) {
            $expected->check = 0;
        }
        $server = $this->identify($expected, $at->address, $report, $now);
        if ($server === null) {
            if (!$byCheck && $expected->at($at->address) === null) {
                // It was opened before the server moved, which tells nothing of it.
                return null;
            }
            // The list names this address for one server and another answered there, so the one it names was not reached.
            $expected->lastFailure = Failure::Opening;
            $expected->lastFailureAt = $now;
            if ($byCheck) {
                $this->couldNotReach($expected, $at->address, 1.0, $now);
            } else {
                $this->suspect($expected, $now);
            }
            return null;
        }
        $this->known->following = true;
        $server->answered($now);
        $this->claimAddress($server, $at->address, $now);
        $address = $server->at($at->address);
        if ($address !== null) {
            $address->answeredForGroup = true;
            $server->useAddress($address);
        }
        $newer = $server->isNewer($report);
        if ($newer) {
            $server->keep($report, ++$this->lastReport);
        }
        if ($newer || $byCheck) {
            $this->accept($server, $newer, $now);
        }
        $this->askTheOneBefore($server);
        foreach ($server->addresses as $known) {
            $known->answersForAnother = false;
        }
        if (!$byCheck) {
            // A server that refused the client is believed again only by a check.
            if ($newer && $server->state() !== ServerState::Refused && !$server->isUp()) {
                $server->become(ServerState::Up);
                $server->step = 0;
            }
            return $server;
        }
        $server->become(ServerState::Up);
        $server->check = 0;
        $server->checkDue = null;
        $server->step = 0;
        if ($server->pingDue !== null) {
            // It has a watch already.
            return null;
        }
        if ($this->settings->watches) {
            $this->decide(Action::Ping, $server);
            $server->pingDue = $now + $this->timers->heartbeatMs;
        }
        return $server;
    }

    /**
     * When a report names another server as taking writes, in a higher epoch than the one that took them before did, that one
     * is asked whether it still answers: it may have frozen or been cut off, and what is under way there would otherwise wait
     * for the next Ping of its watch. When `$teller` is that one itself, it has just answered.
     */
    private function askTheOneBefore(KnownServer $teller): void
    {
        [$before, $epoch] = $this->tookWrites ?? [null, 0];
        $next = $before === null || $this->known->epoch <= $epoch ? null : $this->known->named();
        if ($before === null || $next === null || $next === $before) {
            return;
        }
        $this->tookWrites = null;
        if ($teller !== $before && \in_array($before->state(), [ServerState::Up, ServerState::Suspect], true)) {
            $this->decide(Action::ProbeShort, $before);
        }
    }

    /**
     * The server of the client's group that answered at an address where `$expected` was, by what the report says of itself;
     * null when the list names the address for `$expected` and another answered.
     */
    private function identify(KnownServer $expected, ServerAddress $address, ServerGroup $report, int $now): ?KnownServer
    {
        $self = $report->writer()?->id;
        if ($self === $expected->id || ($self === null && !$this->wouldNameItself($expected, $report))) {
            return $expected;
        }
        $known = $self === null ? null : $this->known->withId($self);
        if ($expected->id === null) {
            if ($known === null) {
                $expected->id = $self;
                return $expected;
            }
            $this->forget($expected);
            foreach ($expected->addresses as $entry) {
                $this->giveAddress($known, $entry);
            }
            return $known;
        }
        $given = $expected->at($address);
        if ($given === null || !$given->given) {
            return null;
        }
        $this->loseAddress($expected, $given, $now);
        $known ??= $this->add($self);
        $this->giveAddress($known, $given);
        return $known;
    }

    /** A given address is of the server that answered there last, so it is taken from any other that has it. */
    private function claimAddress(KnownServer $server, ServerAddress $address, int $now): void
    {
        foreach ($this->known->servers as $other) {
            $entry = $other === $server ? null : $other->at($address);
            if ($entry !== null && $entry->given) {
                $this->loseAddress($other, $entry, $now);
                $this->giveAddress($server, $entry);
            }
        }
    }

    /** Another server answered at one of a server's given addresses. */
    private function loseAddress(KnownServer $server, KnownAddress $entry, int $now): void
    {
        $inUse = $server->addresses[$server->place];
        $server->addresses = array_values(array_filter($server->addresses, static fn(KnownAddress $known): bool => $known !== $entry));
        if ($server->addresses !== []) {
            $server->useAddress($inUse);
            return;
        }
        $listed = $this->known->listed($server);
        if ($listed === null) {
            $server->addresses = [$entry];
            $server->place = 0;
            $this->forget($server);
            return;
        }
        // Nobody can reach it but where the list says, which may be the same address, until it names itself again.
        $server->addresses = [new KnownAddress($listed->address(), false)];
        $server->place = 0;
        $this->suspect($server, $now);
    }

    /** Whether a server would name itself in a report that names nobody: a list names it, and the report is not of the start that named it last. */
    private function wouldNameItself(KnownServer $server, ServerGroup $report): bool
    {
        if ($server->namedBy === $report->instance) {
            return false;
        }
        return $this->known->listed($server) !== null
            || array_filter($report->servers, static fn($listed): bool => $listed->id === $server->id) !== [];
    }

    /** What a server told last is taken into what is known of the group; again, too, when a check brought back what was known. */
    private function accept(KnownServer $server, bool $newer, int $now): void
    {
        $report = $server->report;
        \assert($report !== null);
        $this->known->epoch = max($this->known->epoch, $report->epoch);
        if ($this->known->revision === null || strcmp($report->revision, $this->known->revision) > 0) {
            $this->takeList($report, $now);
        }
        $named = $newer && $report->epoch === $this->known->epoch ? $report->writableServer() : null;
        $named = $named === null ? null : $this->known->withId($named->id);
        if ($named?->state() === ServerState::Down) {
            $named->step = 0;
            $this->checkSoon($named, $now);
        }
    }

    /** A server answered and is of another group than the client's, or of none. */
    private function toldOfAnother(KnownServer $server, Opened $at, int $now): void
    {
        $server->lastFailure = Failure::AnotherGroup;
        $server->lastFailureAt = $now;
        if ($this->settings->direct) {
            foreach ($this->calls as $call) {
                $this->refuse($call, Refusal::ServersNotOneGroup);
            }
            return;
        }
        $address = $server->at($at->address);
        if ($address !== null && $address->given && !$address->answeredForGroup) {
            // A mistake in the addresses, though the list names this one too: which group the client follows depends on who
            // answered first, and the outcome must not.
            $address->answersForAnother = true;
        }
        $this->cannotUse($server, $at, Failure::AnotherGroup, $now);
    }

    /** A server that worked failed: it gets no new work, and is checked at once. */
    private function suspect(KnownServer $server, int $now): void
    {
        if ($server->isUp()) {
            $server->become(ServerState::Suspect);
            $server->pingDue = null;
            $this->decide(Action::Probe, $server);
            $this->checkSoon($server, $now);
        }
    }

    /** The check of a server could not reach it. */
    private function couldNotReach(KnownServer $server, ServerAddress $at, float $part, int $now): void
    {
        $this->turnFrom($server, $at);
        if ($server->isUp()) {
            $this->suspect($server, $now);
            return;
        }
        $server->step = $this->stepAfter($server->state() === ServerState::Down ? $server->step : 0);
        $this->takeOutOfUse($server, ServerState::Down);
        $this->checkAt($server, $now + (int) ($server->step * $part));
    }

    /** How long a check waits after one that failed, when that one had waited `$step` or was the first. */
    private function stepAfter(int $step): int
    {
        return $step === 0 ? $this->timers->downFirstMs : min($step * 2, $this->timers->downMostMs);
    }

    /** A server answered and is none the client can use. It is asked again after a longer while. */
    private function cannotUse(KnownServer $server, Opened $at, Failure $why, int $now): void
    {
        if ($at->check === 0 && $server->state() === ServerState::Refused && $server->refusedFor === $why) {
            // Told again on another connection, it puts off no check.
            return;
        }
        $this->turnFrom($server, $at->address);
        $this->takeOutOfUse($server, ServerState::Refused);
        $server->refusedFor = $why;
        $server->step = 0;
        $server->checkDue = $now + $this->timers->refusedMs;
    }

    private function takeOutOfUse(KnownServer $server, ServerState $state): void
    {
        $this->closeIdle($server);
        $server->become($state);
        $server->hasConnections = false;
        $server->check = 0;
        $server->pingDue = null;
        $server->roundTripMs = null;
    }

    private function closeIdle(KnownServer $server): void
    {
        if ($server->hasConnections) {
            $this->decide(Action::Close, $server);
        }
    }

    /** Has a server asked next at the address after the one that failed, unless it answered at another meanwhile. */
    private function turnFrom(KnownServer $server, ServerAddress $failed): void
    {
        if ($server->address()->key() === $failed->key()) {
            $server->place = ($server->place + 1) % \count($server->addresses);
        }
    }

    /** Follows the server list of a report: checks who is new in it, and forgets who is gone from it. */
    private function takeList(ServerGroup $report, int $now): void
    {
        $before = array_filter($this->known->servers, fn(KnownServer $server): bool => $this->known->listed($server) !== null);
        $this->known->revision = $report->revision;
        $this->known->list = $report->servers;
        foreach ($report->servers as $listed) {
            $address = $listed->address();
            $server = $this->known->withId($listed->id);
            $unnamed = $this->unnamedAt($address);
            if ($unnamed !== null) {
                // A given address nobody named itself at is the listed server's at once.
                if ($server === null) {
                    $unnamed->id = $listed->id;
                    $server = $unnamed;
                } else {
                    $this->merge($server, $unnamed, $now);
                }
            }
            $server ??= $this->add($listed->id);
            $server->fingerprint = $listed->fingerprint;
            $this->tellAddress($server, $address, $now);
            if ($server->report !== null && $server->report->writer() === null) {
                // It told nothing of itself, so what it told may have been another server's.
                $this->checkSoon($server, $now);
            }
        }
        foreach ($before as $server) {
            if ($this->known->listed($server) !== null) {
                continue;
            }
            $server->fingerprint = null;
            if ($server->hasGivenAddress()) {
                $this->removeTold($server, null);
                $this->closeIdle($server);
            } else {
                $this->forget($server);
            }
        }
    }

    private function unnamedAt(ServerAddress $address): ?KnownServer
    {
        foreach ($this->known->servers as $server) {
            if ($server->id === null && $server->at($address)?->given === true) {
                return $server;
            }
        }
        return null;
    }

    private function merge(KnownServer $server, KnownServer $unnamed, int $now): void
    {
        $inUse = $server->addresses[$server->place];
        $this->forget($unnamed);
        foreach ($unnamed->addresses as $entry) {
            $this->giveAddress($server, $entry);
        }
        if ($server->isUp()) {
            $server->useAddress($inUse);
        } else {
            $server->step = 0;
            $this->checkSoon($server, $now);
        }
    }

    /** Has a server reached at a given address too, ahead of the one its group's list names. */
    private function giveAddress(KnownServer $server, KnownAddress $entry): void
    {
        $others = array_filter($server->addresses, static fn(KnownAddress $known): bool => $known->key !== $entry->key);
        $server->addresses = [
            ...array_filter($others, static fn(KnownAddress $known): bool => $known->given),
            $entry,
            ...array_filter($others, static fn(KnownAddress $known): bool => !$known->given),
        ];
        $server->place = 0;
    }

    /** Takes the addresses the list told from a server, but the one at `$kept`. It stays at the one in use, if it still has it. */
    private function removeTold(KnownServer $server, ?string $kept): void
    {
        $inUse = $server->addresses[$server->place];
        $server->addresses = array_values(array_filter($server->addresses, static fn(KnownAddress $known): bool => $known->given || $known->key === $kept));
        $server->useAddress($inUse);
    }

    /** The list names an address for a server, in place of the one it named before. */
    private function tellAddress(KnownServer $server, ServerAddress $address, int $now): void
    {
        if ($server->at($address) !== null) {
            $this->removeTold($server, $address->key());
            return;
        }
        $given = array_values(array_filter($server->addresses, static fn(KnownAddress $known): bool => $known->given));
        $moved = \count($given) !== \count($server->addresses);
        $server->addresses = [...$given, new KnownAddress($address, false)];
        if ($moved) {
            $server->place = 0;
            if (!$server->isUp()) {
                $server->step = 0;
                $this->checkSoon($server, $now);
            }
        }
    }

    private function add(?string $id): KnownServer
    {
        $server = new KnownServer();
        $server->id = $id;
        $this->known->servers[] = $server;
        return $server;
    }

    private function forget(KnownServer $server): void
    {
        $this->decide(Action::Forget, $server);
        $server->gone = true;
        $server->check = 0;
        $server->checkDue = $server->pingDue = null;
        $this->known->servers = array_values(array_filter($this->known->servers, static fn(KnownServer $other): bool => $other !== $server));
    }

    /**
     * Believes the server that says itself, in its own newest report, that it takes writes in the highest epoch. Two that
     * say so break the protocol, and the first believed stays.
     */
    private function findWritable(): void
    {
        $writable = $this->known->writable;
        if ($writable === null || $writable->gone || !$writable->claims($this->known->epoch)) {
            $writable = null;
            foreach ($this->known->servers as $server) {
                if ($server->claims($this->known->epoch) && ($writable === null || $server->claimOrder < $writable->claimOrder)) {
                    $writable = $server;
                }
            }
            $this->known->writable = $writable;
        }
        foreach ($writable === null ? [] : $this->known->servers as $server) {
            if ($server->carriesOn) {
                // It can be reached from here again.
                $server->carriesOn = false;
                $this->decide(Action::CloseThrough, $server);
            }
        }
    }

    /** Notes since when the highest epoch may have started again, and since when no server that is up has the list the client follows. */
    private function noteWhatNobodySays(int $now): void
    {
        $speaking = $this->known->speaking();
        if ($speaking === []) {
            // Without watches a server is up only shortly after a call, and what it said then still counts.
            if ($this->settings->watches) {
                $this->epochUnsaidSince = $this->listUnsaidSince = null;
            }
            return;
        }
        $saysEpoch = $hasList = false;
        foreach ($speaking as [, $report]) {
            $saysEpoch = $saysEpoch || $report->epoch === $this->known->epoch;
            $hasList = $hasList || $report->revision === $this->known->revision;
        }
        if ($this->known->epochStartedAgain() !== null) {
            $this->epochUnsaidSince ??= $now;
        } elseif ($this->settings->watches || $saysEpoch) {
            $this->epochUnsaidSince = null;
        }
        $this->listUnsaidSince = $hasList ? null : $this->listUnsaidSince ?? $now;
    }

    private function epochDue(): ?int
    {
        if ($this->settings->direct || $this->epochUnsaidSince === null || $this->known->epochStartedAgain() === null) {
            return null;
        }
        return $this->epochUnsaidSince + 2 * $this->timers->heartbeatMs;
    }

    private function listDue(): ?int
    {
        if ($this->settings->direct || $this->listUnsaidSince === null || $this->known->speaking() === []) {
            return null;
        }
        return $this->listUnsaidSince + 2 * $this->timers->heartbeatMs;
    }

    /** The group was set up again: the epoch goes on from what is said, the list with it, and every position is forgotten. */
    private function startEpochAgain(int $now): void
    {
        $epoch = $this->known->epochStartedAgain();
        \assert($epoch !== null);
        $this->known->epoch = $epoch;
        $this->epochUnsaidSince = $this->listUnsaidSince = null;
        $this->ownWrites->forget($now);
        $this->takeNewestList(array_filter($this->known->speaking(), static fn(array $speaking): bool => $speaking[1]->epoch === $epoch), $now);
    }

    private function startListAgain(int $now): void
    {
        $this->listUnsaidSince = null;
        $this->takeNewestList($this->known->speaking(), $now);
    }

    /**
     * @param array<array-key, array{KnownServer, ServerGroup}> $speaking
     */
    private function takeNewestList(array $speaking, int $now): void
    {
        $newest = null;
        foreach ($speaking as [, $report]) {
            if ($newest === null || strcmp($report->revision, $newest->revision) > 0) {
                $newest = $report;
            }
        }
        \assert($newest !== null);
        $this->takeList($newest, $now);
    }

    /** Without watches, what a server said counts for one heartbeat, a refusal too. After that a call has it checked. */
    private function doubtWhatIsOld(int $now): void
    {
        foreach ($this->known->servers as $server) {
            if (($server->isUp() || $server->state() === ServerState::Refused) && $now - $server->answeredAt >= $this->timers->heartbeatMs) {
                $server->become(ServerState::New);
                foreach ($server->addresses as $address) {
                    $address->answersForAnother = false;
                }
                $this->checkSoon($server, $now);
            }
        }
        $this->workOut($now);
    }

    /** Looks at a call again: whether the server it was given still fits, or one it waits for came. */
    private function reconsider(GroupCall $call, int $now): void
    {
        if ($call->server !== null) {
            $still = $call->address !== null && $call->server->at($call->address) !== null
                && !$this->known->isAfterAnother($call)
                && $this->known->state() !== GroupState::Split
                && ($call->through ? $this->choosing->carriesOn($call->server) : $this->choosing->fits($call, $call->server));
            if ($still) {
                return;
            }
            $this->release($call, $now);
        }
        if (!$this->tryGive($call, $now) && !$call->waits) {
            $this->wait($call, $now);
        }
    }

    /** Gives a call a server, or refuses it when waiting is of no use; false when it has to wait. */
    private function tryGive(GroupCall $call, int $now): bool
    {
        if ($now < $call->deadline) {
            $call->pausedOn = array_filter($call->pausedOn, static fn(int $until): bool => $until > $now);
        }
        if ($this->known->isAfterAnother($call)) {
            $this->refuse($call, Refusal::PositionOfAnother);
            return true;
        }
        if ($this->known->isAlone()) {
            $this->give($call, $this->known->servers[0], false);
            return true;
        }
        if ($this->known->state() === GroupState::Split) {
            $this->refuse($call, Refusal::ServersNotOneGroup);
            return true;
        }
        if ($this->known->areAllRefused()) {
            $by = $this->known->latestRefusal();
            $this->refuse($call, self::refusalOf($by?->lastFailure), $by);
            return true;
        }
        $server = $this->choosing->pick($call);
        if ($server !== null) {
            $this->give($call, $server, false);
            return true;
        }
        $carrier = $this->choosing->carrier($call);
        if ($carrier === null) {
            return false;
        }
        $carrier->carriesOn = true;
        $this->give($call, $carrier, true);
        return true;
    }

    private function give(GroupCall $call, KnownServer $server, bool $through): void
    {
        $call->server = $server;
        $call->address = $server->address();
        $call->through = $through;
        $call->toWritable = !$through && $server->claims($this->known->epoch);
        $call->waits = false;
        $this->decide(Action::Answer, call: $call);
    }

    /**
     * Has a call wait. The first of the calls that wait has every server that is down checked as if it had just failed.
     * Beside it the others change nothing, or a client with many calls would never let a server's waits grow.
     */
    private function wait(GroupCall $call, int $now): void
    {
        $first = array_filter($this->calls, static fn(GroupCall $other): bool => $other !== $call && $other->waits) === [];
        $call->waits = true;
        $this->decide(Action::Answer, call: $call);
        foreach ($first ? $this->known->servers : [] as $server) {
            if ($server->state() === ServerState::Down) {
                $server->step = 0;
                $this->checkSoon($server, $now);
            }
        }
    }

    private function refuse(GroupCall $call, Refusal $refusal, ?KnownServer $by = null): void
    {
        $call->server = $call->address = null;
        $call->through = $call->waits = false;
        $call->refusal = $refusal;
        $call->refusedBy = $by;
        $this->drop($call);
        $this->decide(Action::Answer, call: $call);
    }

    private function drop(GroupCall $call): void
    {
        $this->calls = array_values(array_filter($this->calls, static fn(GroupCall $other): bool => $other !== $call));
    }

    /**
     * Takes back the server a call was given. Its time to choose starts again, once, when that server lost its right to take
     * writes: it says so itself, or a higher epoch is known. One that failed starts nothing again.
     */
    private function release(GroupCall $call, int $now): void
    {
        $server = $call->server;
        if ($server === null) {
            return;
        }
        $call->server = $call->address = null;
        $call->through = false;
        $keepsRight = $server->report !== null && $server->report->has(ServerGroup::TAKES_WRITES) && $server->report->epoch === $this->known->epoch;
        if (!$call->moved && $call->toWritable && !$keepsRight) {
            $call->moved = true;
            $call->deadline = $now + $this->timers->selectMs;
        }
    }

    /**
     * The server a call was given refused its sign-in. A server that only reads may not know the user yet, so a declared
     * read asks the one that takes writes, whose word is final.
     */
    private function signInRefused(GroupCall $call, KnownServer $by, bool $byWritable): void
    {
        if ($call->isDeclared() && !$call->writableDecides && !$byWritable) {
            $call->writableDecides = true;
            $call->refusedBy = $by;
            return;
        }
        $this->refuse($call, Refusal::Credentials, $by);
    }

    /** Ends a call whose time is over. */
    private function refuseLate(GroupCall $call): void
    {
        if ($call->busy !== null) {
            $this->refuse($call, Refusal::ConnectBusy, $call->busy);
            return;
        }
        if ($call->server !== null) {
            $this->refuse($call, Refusal::Opening, $call->server);
            return;
        }
        if ($call->pausedOn !== []) {
            // Its time is over, and with it the pause.
            $call->pausedOn = [];
            if ($this->choosing->pick($call) !== null) {
                $this->refuse($call, Refusal::LastAttempt);
                return;
            }
        }
        if ($call->writableDecides) {
            $this->refuse($call, Refusal::Credentials, $call->refusedBy);
            return;
        }
        if ($call->notServedBy !== []) {
            $this->refuse($call, Refusal::ConnectRefused, $call->notServedBy[0]);
            return;
        }
        foreach ($this->known->servers as $server) {
            if ($server->isUp()) {
                $this->refuse($call, $call->isDeclared() ? Refusal::NoReadableServer : Refusal::NoWritableServer);
                return;
            }
        }
        $by = $this->known->latestRefusal();
        $this->refuse($call, $by === null ? Refusal::NoServerAnswered : self::refusalOf($by->lastFailure), $by);
    }

    private static function refusalOf(?Failure $failure): Refusal
    {
        return match ($failure) {
            Failure::Credentials => Refusal::Credentials,
            Failure::Certificate => Refusal::Certificate,
            Failure::ConnectRefused => Refusal::ConnectRefused,
            Failure::ConnectBusy => Refusal::ConnectBusy,
            null, Failure::AnotherGroup => Refusal::ServersNotOneGroup,
            default => Refusal::Opening,
        };
    }
}
