<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\MnemicException;
use Mnemic\Protocol\RequestOptions;

/**
 * One session on a server, a connection's or a pool's lease: the statements it runs, one at a time in the order
 * they were sent, its transactions, batches and subscriptions.
 *
 * A statement is MQL text with its values as named parameters, `@name` in the text and the value under its name,
 * without the `@`, in `$parameters`, or a `Statement`. `$options` asks for a total count, read sources or a page.
 * `$timeout`, in seconds, bounds the whole answer, a query's rows included, and `$cancel` cancels it from elsewhere:
 * either sends one CancelRequest, and the answer decides what the call reports, so a write that completed returns its
 * outcome and is never reported cancelled.
 */
interface Session
{
    /**
     * Run a statement and return its outcome, reading and counting any rows it answers with.
     *
     * @param array<array-key, mixed> $parameters
     *
     * @throws MnemicException
     */
    public function execute(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Outcome;

    /**
     * Run a statement and return once its answer began, with its rows to stream.
     *
     * @param array<array-key, mixed> $parameters
     *
     * @throws MnemicException
     */
    public function query(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Rows;

    /**
     * Begin a transaction, returned once the server answered its `BEGIN TRANSACTION`.
     *
     * @throws MnemicException
     */
    public function begin(?Isolation $isolation = null, ?float $timeout = null, ?CancelHandle $cancel = null): Transaction;

    /**
     * Run `$work` inside one transaction and commit it, running it again as the failure that decides each attempt
     * says; the value `$work` returned.
     *
     * @template T
     *
     * @param callable(Transaction): T $work
     *
     * @return T
     *
     * @throws \Throwable
     */
    public function runTransaction(callable $work, ?TransactionOptions $options = null, ?CancelHandle $cancel = null): mixed;

    /**
     * Run statements as one atomic batch: `BEGIN TRANSACTION`, every statement pipelined behind its answer, and
     * `COMMIT` once every one succeeded; their outcomes in order. An empty batch sends nothing. A timeout or a cancelled handle
     * that ends the connection while a `COMMIT` is unanswered, the last one or one among the statements, throws no
     * cancellation but what is thrown for a `COMMIT` whose outcome is unknown (`BatchException`).
     *
     * The statements may end that transaction and begin another. One that does, by its first word `COMMIT`, `ROLLBACK`,
     * `BEGIN`, `JOIN` or `ABORT`, is written once every statement before it succeeded, and nothing behind it before it did. While
     * the session holds no transaction it began, the statements go one at a time, and each commits by itself. When the last of
     * those words ended what the session held, nothing is left to commit, and the client sends no `COMMIT` of its own. Once a
     * `COMMIT` among the statements, or one outside a transaction, succeeded, whatever stops the batch throws a `BatchException`,
     * which holds a cancellation or a timeout too.
     *
     * @param list<string|Statement> $statements
     *
     * @return list<Outcome>
     *
     * @throws MnemicException
     */
    public function batch(array $statements, ?Isolation $isolation = null, ?float $timeout = null, ?CancelHandle $cancel = null): array;

    /**
     * Run a `SUBSCRIBE` statement and return the subscription its answer names.
     *
     * @param array<array-key, mixed> $parameters
     *
     * @throws MnemicException
     */
    public function subscribe(string|Statement $statement, array $parameters = [], ?float $timeout = null, ?CancelHandle $cancel = null): Subscription;

    /**
     * Send a Ping and wait for its Pong; the round trip in seconds.
     *
     * @throws MnemicException
     */
    public function ping(?float $timeout = null): float;

    /**
     * Return the session to the state a new connection has: roll back its transaction or migration, end its
     * subscriptions and clear what `SET` changed. A reset cannot be cancelled, so one not answered in time closes the
     * connection, as one the server refuses does.
     *
     * @throws MnemicException
     */
    public function reset(?float $timeout = null): void;
}
