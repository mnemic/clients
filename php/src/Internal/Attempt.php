<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\Internal\Group\AttemptEnd;
use Mnemic\Uuid;

/**
 * One attempt of a transaction function: the work's value, or the failure and what it allows.
 *
 * @internal
 */
final readonly class Attempt
{
    private function __construct(
        public bool $succeeded,
        public mixed $value,
        public \Throwable $error,
        /** Whether the attempt certainly committed nothing. */
        public bool $committedNothing,
        /** Whether the deciding failure is of a class a retry may cure. */
        public bool $retryable,
        /** Whether the deciding failure is the end of the session before `COMMIT` was written. */
        public bool $sessionEnded,
        /** Whether nothing may run again, as after a failed `ROLLBACK`. */
        public bool $final,
        /** How it ended for a pool that follows several servers, or null when nothing runs again whatever its table says. */
        public ?AttemptEnd $end = null,
        /** Its transaction, once it began. */
        public ?Uuid $transaction = null,
        /** Whether its `COMMIT` may have committed, which nobody noted. One the work sent itself was noted as it was answered. */
        public bool $inDoubt = false,
    ) {}

    public static function succeeded(mixed $value): self
    {
        return new self(true, $value, new \LogicException('The attempt succeeded.'), false, false, false, false);
    }

    public static function failed(\Throwable $error, bool $committedNothing, bool $retryable, bool $sessionEnded, bool $final): self
    {
        return new self(false, null, $error, $committedNothing, $retryable, $sessionEnded, $final);
    }

    /** This attempt, with how it ended, and with what its work returned when only its `COMMIT` failed. */
    public function ending(?AttemptEnd $end, ?Uuid $transaction, mixed $value = null): self
    {
        return new self($this->succeeded, $value, $this->error, $this->committedNothing, $this->retryable, $this->sessionEnded, $this->final, $this->final ? null : $end, $transaction, !$this->committedNothing);
    }
}
