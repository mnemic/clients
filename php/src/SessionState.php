<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;

/**
 * What a session holds once a request settled, the byte every terminal answer carries, by which a pool tells a
 * session it can hand to another user from one that needs a ResetSession first.
 */
final readonly class SessionState
{
    /** A transaction the session began, abort-only or not, or one it lost, which refuses statements until ROLLBACK. */
    public const int TRANSACTION = 0x01;
    /** Another session's transaction the session joined. */
    public const int JOINED_TRANSACTION = 0x02;
    /** A migration begun with BEGIN MIGRATION. */
    public const int MIGRATION = 0x04;
    /** Settings SET changed from the server's: the statement timeout or a session parameter. */
    public const int SETTINGS = 0x08;
    /** One or more subscriptions the server has not begun to end on its own. */
    public const int SUBSCRIPTIONS = 0x10;

    /**
     * @param int $bits the byte: bits 0x01 to 0x10, at most one of transaction, joined transaction and migration
     */
    public function __construct(public int $bits)
    {
        if (!self::isDefined($bits)) {
            throw new ValueException(\sprintf('0x%02x is no session state.', $bits));
        }
    }

    /**
     * Whether a byte is a session state: only bits 0x01 to 0x10, and at most one of 0x01, 0x02 and 0x04.
     */
    public static function isDefined(int $bits): bool
    {
        if (($bits & ~0x1F) !== 0) {
            return false;
        }
        $exclusive = $bits & 0x07;
        return ($exclusive & ($exclusive - 1)) === 0;
    }

    public static function none(): self
    {
        return new self(0);
    }

    /** Whether the session holds nothing, so it may be handed to another user as it is. */
    public function isEmpty(): bool
    {
        return $this->bits === 0;
    }

    /** Whether every bit of `$bits` is set. */
    public function has(int $bits): bool
    {
        return ($this->bits & $bits) === $bits;
    }

    /** Whether the session holds a transaction it began, or lost, which its ROLLBACK or COMMIT ends. */
    public function holdsTransaction(): bool
    {
        return $this->has(self::TRANSACTION);
    }
}
