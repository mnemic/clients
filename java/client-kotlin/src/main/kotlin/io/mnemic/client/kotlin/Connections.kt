// SPDX-License-Identifier: Apache-2.0
@file:JvmName("Connections")

package io.mnemic.client.kotlin

import io.mnemic.client.BatchOptions
import io.mnemic.client.Connection
import io.mnemic.client.ConnectionOptions
import io.mnemic.client.Mnemic
import io.mnemic.client.Notification
import io.mnemic.client.Outcome
import io.mnemic.client.RequestOptions
import io.mnemic.client.Row
import io.mnemic.client.Statement
import io.mnemic.client.Subscription
import io.mnemic.client.Transaction
import io.mnemic.client.TransactionOptions
import java.time.Duration
import kotlinx.coroutines.flow.Flow

/**
 * Opens a connection to the server a URL names, without blocking a thread of the coroutine's dispatcher. When the
 * coroutine is cancelled, the connection is not opened, or closed if it opened anyway.
 *
 * @throws IllegalArgumentException for a URL the grammar refuses
 */
public suspend fun connect(url: String, options: ConnectionOptions = ConnectionOptions.defaults()): Connection =
    blocking(Connection::close) { Mnemic.connect(url, options) }

/**
 * Runs a statement and returns its whole answer. When the coroutine is cancelled, the request is cancelled, and a
 * statement that completed anyway, such as a committed write, still returns its outcome; the cancellation then surfaces
 * at the coroutine's next suspension.
 */
public suspend fun Connection.awaitExecute(
    statement: Statement,
    options: RequestOptions = RequestOptions.none(),
): Outcome = blocking { execute(statement, options) }

/** Runs MQL text with its parameters and returns its whole answer, as [awaitExecute] does a statement. */
public suspend fun Connection.awaitExecute(
    mql: String,
    parameters: Map<String, Any?> = emptyMap(),
    options: RequestOptions = RequestOptions.none(),
): Outcome = awaitExecute(Statement.of(mql, parameters), options)

/**
 * The rows of a statement as a cold flow: each collection runs the statement once and streams its rows as they arrive.
 * When the collector stops early or is cancelled, the request is cancelled and its rows closed before the flow ends.
 */
public fun Connection.queryFlow(statement: Statement, options: RequestOptions = RequestOptions.none()): Flow<Row> =
    produced { emit ->
        query(statement, options).use { rows -> rows.forEach(emit) }
    }

/** The rows of MQL text with its parameters as a cold flow, as [queryFlow] streams a statement's. */
public fun Connection.queryFlow(
    mql: String,
    parameters: Map<String, Any?> = emptyMap(),
    options: RequestOptions = RequestOptions.none(),
): Flow<Row> = queryFlow(Statement.of(mql, parameters), options)

/**
 * Runs statements as one atomic batch, by the requests page's recipe. When the coroutine is cancelled, the batch is
 * cancelled and rolled back, and nothing of it commits unless its `COMMIT` completed first. The cancellation says so
 * also when a `COMMIT` among the statements had saved something, which stays: only [BatchOptions]' own handle and
 * timeout end such a batch with a `BatchException` that says how far it came.
 */
public suspend fun Connection.awaitBatch(
    statements: List<Statement>,
    options: BatchOptions = BatchOptions.none(),
): List<Outcome> = blocking { batch(statements, options) }

/** Sends a Ping and returns the round trip. */
public suspend fun Connection.awaitPing(): Duration = blocking { ping() }

/** Resets the session: its transaction, settings and subscriptions end. */
public suspend fun Connection.awaitReset(): Unit = blocking { reset() }

/** Closes the connection. */
public suspend fun Connection.awaitClose(): Unit = blocking { close() }

/**
 * Begins a transaction to commit or roll back by hand. When the coroutine is cancelled, the transaction does not begin,
 * or is rolled back if it began anyway.
 */
public suspend fun Connection.awaitBegin(options: TransactionOptions = TransactionOptions.defaults()): Transaction =
    blocking(Transaction::close) { begin(options) }

/**
 * Runs a `SUBSCRIBE` statement and returns its subscription. When the coroutine is cancelled, the subscription is not
 * made, or closed if it was made anyway.
 */
public suspend fun Connection.awaitSubscribe(
    statement: Statement,
    options: RequestOptions = RequestOptions.none(),
): Subscription = blocking(Subscription::close) { subscribe(statement, options) }

/** Runs `SUBSCRIBE` text with its parameters and returns its subscription, as [awaitSubscribe] does a statement. */
public suspend fun Connection.awaitSubscribe(mql: String, parameters: Map<String, Any?> = emptyMap()): Subscription =
    awaitSubscribe(Statement.of(mql, parameters))

/**
 * A subscription's notifications as a cold flow: each collection subscribes, emits the notifications in the order they
 * arrived and closes the subscription when the collection ends. The flow completes when the subscription ends quietly,
 * and fails with the server's error or the connection's failure after the notifications before it.
 */
public fun Connection.subscriptionFlow(
    statement: Statement,
    options: RequestOptions = RequestOptions.none(),
): Flow<Notification> = produced { emit ->
    subscribe(statement, options).use { subscription -> subscription.forEach(emit) }
}

/**
 * The notifications of `SUBSCRIBE` text with its parameters as a cold flow, as [subscriptionFlow] does a statement's.
 */
public fun Connection.subscriptionFlow(mql: String, parameters: Map<String, Any?> = emptyMap()): Flow<Notification> =
    subscriptionFlow(Statement.of(mql, parameters))

/**
 * The notifications of a subscription made already, as a flow to collect once: it emits them in the order they arrived
 * and closes the subscription when the collection ends, completing when the subscription ends quietly and failing with
 * the server's error or the connection's failure after the notifications before it.
 */
public fun Subscription.asFlow(): Flow<Notification> = produced { emit ->
    use { subscription -> subscription.forEach(emit) }
}

/** Closes a subscription: sends `UNSUBSCRIBE` and drops the notifications not read. */
public suspend fun Subscription.awaitClose(): Unit = blocking { close() }
