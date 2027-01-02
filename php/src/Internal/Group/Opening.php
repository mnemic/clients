<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Connection;
use Mnemic\Exception\CancelledException;
use Mnemic\Internal\StreamWait;

/**
 * A connection that is being opened beside others in a process without an event loop, for a call or as a check. It goes on
 * only when somebody has it go on, and never waits itself.
 *
 * @internal
 */
final class Opening
{
    /** The connection it ended with, until somebody takes it. */
    private ?Connection $connection = null;
    /** Whether that is one for calls, rather than one that only asked the server. */
    private bool $usable = false;
    private ?\Throwable $error = null;
    private bool $begun = false;
    private bool $over = false;
    /** Whether its steps run right now, which nothing may go into. */
    private bool $runs = false;
    private bool $givenUp = false;

    /**
     * @param \Generator<int, StreamWait, void, array{Connection, bool}> $steps the connection, and whether calls can use it
     */
    public function __construct(
        /** Where it leads, with its number once it is a check. */
        public Opened $at,
        private readonly \Generator $steps,
    ) {}

    /** What it waits for, or null once it is over. The first question has it begin. */
    public function waitsFor(): ?StreamWait
    {
        if (!$this->begun) {
            $this->begun = true;
            $this->step(fn() => $this->steps->current());
        }
        return $this->over || $this->runs ? null : $this->steps->current();
    }

    /** Go on, since what it waits for may have come. */
    public function goOn(): void
    {
        if ($this->begun && !$this->over && !$this->runs) {
            $this->step(fn() => $this->steps->next());
        }
    }

    public function isOver(): bool
    {
        return $this->over;
    }

    /**
     * What it ended with, which is the caller's from now on.
     *
     * @return array{Connection, bool} the connection, and whether calls can use it
     */
    public function take(): array
    {
        $connection = $this->connection;
        $this->connection = null;
        if ($connection === null) {
            throw $this->error ?? self::closed();
        }
        return [$connection, $this->usable];
    }

    /** Give it up: whatever it opened closes, unless somebody took it. */
    public function close(): void
    {
        $this->givenUp = true;
        if ($this->runs) {
            return;
        }
        if ($this->begun && !$this->over) {
            $this->step(fn() => $this->steps->throw(self::closed()));
        }
        $this->over = true;
        $this->connection?->close();
        $this->connection = null;
    }

    /** @param \Closure(): mixed $step */
    private function step(\Closure $step): void
    {
        $this->runs = true;
        try {
            $step();
            if (!$this->steps->valid()) {
                $this->over = true;
                [$this->connection, $this->usable] = $this->steps->getReturn();
            }
        } catch (\Throwable $error) {
            $this->over = true;
            $this->error = $error;
        } finally {
            $this->runs = false;
        }
        if ($this->givenUp && ($this->connection !== null || !$this->over)) {
            // Its own step had somebody give it up.
            $this->close();
        }
    }

    private static function closed(): CancelledException
    {
        return new CancelledException('The connection was given up before it was open.', false);
    }
}
