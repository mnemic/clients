<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * The answer to one statement a connection sent, with the values the server's plugins set on it, as
 * `ConnectionOptions::$onStatementAnswered` is told of it.
 */
final readonly class StatementAnswer
{
    /**
     * @param array<string, string|int|bool> $annotations
     */
    public function __construct(
        /** The statement's text. */
        public string $mql,
        /** Whether the server answered with rows or an acknowledgement, not with an error. */
        public bool $succeeded,
        /**
         * The values the server's plugins set on the answer, each a text, an INT64 or a flag, by name, a plugin's
         * namespace, a dot and a name; empty when it carried none.
         */
        public array $annotations,
    ) {}
}
