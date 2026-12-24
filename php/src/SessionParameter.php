<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Protocol\Text;

/**
 * A session parameter a session starts with: the value `SET` would give it, which `SET` overrides and a reset returns
 * to. It is never a credential: `SHOW` reports it, and a server's refusal quotes it.
 */
final readonly class SessionParameter
{
    /** The most session parameters a connect gives. */
    public const int MAX_COUNT = 64;
    public const int MAX_NAME_BYTES = 127;
    public const int MAX_VALUE_BYTES = 4096;

    public function __construct(
        /** The parameter's name as `SET` writes it, such as `slow_query_threshold`; its case makes no difference. */
        public string $name,
        /** Its value, the text between the quotes of a `SET`. */
        public string $value,
        /**
         * Starts the session without the parameter where the database does not have it or refuses its value, and where
         * the server predates session parameters at connect. One that is not optional fails the connect there.
         */
        public bool $optional = false,
    ) {
        if (preg_match('/\A[A-Za-z0-9_.]{1,127}\z/', $name) !== 1) {
            throw new ValueException('A session parameter\'s name is 1 to 127 ASCII letters, digits, "_" and ".".');
        }
        if (!Text::isUtf8($value)) {
            throw new ValueException(\sprintf('The value of the session parameter "%s" is strict UTF-8, and this one is not.', $name));
        }
        if (\strlen($value) > self::MAX_VALUE_BYTES) {
            throw new ValueException(\sprintf('The value of the session parameter "%s" is %d bytes, more than %d.', $name, \strlen($value), self::MAX_VALUE_BYTES));
        }
    }

    /**
     * What a dump shows: no value, which may say more than a log should.
     *
     * @return array<string, mixed>
     */
    public function __debugInfo(): array
    {
        return ['name' => $this->name, 'value' => '********', 'optional' => $this->optional];
    }

    /**
     * Session parameters in the order a connect gives them, their names ascending as names compare without regard to
     * case; refused when they are more than 64 or name one twice.
     *
     * @internal
     *
     * @param array<array-key, self> $parameters
     *
     * @return list<self>
     */
    public static function ordered(array $parameters): array
    {
        if (\count($parameters) > self::MAX_COUNT) {
            throw new ValueException(\sprintf('%d session parameters are more than the %d a connect takes.', \count($parameters), self::MAX_COUNT));
        }
        $ordered = array_values($parameters);
        usort($ordered, static fn(self $a, self $b): int => strcmp($a->foldedName(), $b->foldedName()));
        foreach ($ordered as $index => $parameter) {
            if ($index > 0 && $ordered[$index - 1]->foldedName() === $parameter->foldedName()) {
                throw new ValueException(\sprintf('The session parameter "%s" is given twice; its case makes no difference.', $parameter->name));
            }
        }
        return $ordered;
    }

    /**
     * The name as names compare without regard to case: a name is ASCII, so its upper-case form is its folded one.
     *
     * @internal
     */
    public function foldedName(): string
    {
        return strtoupper($this->name);
    }
}
