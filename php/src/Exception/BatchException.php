<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

use Mnemic\Outcome;

/**
 * A batch that stopped: the statement at `$index` failed, and nothing the batch sent committed, but for what its statements
 * commit by themselves, as a `COMMIT` or a `GRANT` among them does. `$index` is -1 when `BEGIN TRANSACTION` failed and the statement count when `COMMIT` did;
 * `getPrevious()` is the failure. A `COMMIT` whose outcome the client cannot know is no such error: the batch then throws a
 * `TransactionOutcomeUnknownException`, which names the transaction that `COMMIT` was sent into, or, for one written and
 * never answered on a connection that does not report unknown commit outcomes, the connection's failure, whose message says
 * that the batch may have committed. For a `COMMIT` among the statements that was never answered it is always the latter.
 */
final class BatchException extends \RuntimeException implements MnemicException
{
    /**
     * @param list<Outcome> $outcomes the outcomes of the statements before the one that stopped the batch
     */
    public function __construct(
        public readonly int $index,
        public readonly array $outcomes,
        \Throwable $failure,
    ) {
        $at = $index < 0 ? 'BEGIN TRANSACTION' : 'statement ' . $index;
        parent::__construct(\sprintf('The batch stopped at %s: %s', $at, $failure->getMessage()), 0, $failure);
    }
}
