// SPDX-License-Identifier: Apache-2.0
@file:JvmName("Pools")

package io.mnemic.client.kotlin

import io.mnemic.client.BatchOptions
import io.mnemic.client.Connection
import io.mnemic.client.ConnectionPool
import io.mnemic.client.Notification
import io.mnemic.client.Outcome
import io.mnemic.client.PoolTransactionOutcome
import io.mnemic.client.RequestOptions
import io.mnemic.client.Row
import io.mnemic.client.Statement
import io.mnemic.client.Subscription
import java.time.Duration
import java.util.UUID
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.withContext

/**
 * Leases a connection, waiting in arrival order for one to come free. When the coroutine is cancelled, the wait ends,
 * and a lease granted anyway is given back.
 *
 * @throws io.mnemic.client.PoolExhaustedException when none came free within the acquire timeout
 */
public suspend fun ConnectionPool.awaitAcquire(): Connection = blocking(Connection::close) { acquire() }

/**
 * Leases a connection to a server that fits the options' [RequestOptions.reads], or else the pool's, whose statements
 * are then declared reads, as [ConnectionPool.acquireRead] does. When the coroutine is cancelled, the wait ends, and a
 * lease granted anyway is given back.
 *
 * @throws io.mnemic.client.PoolExhaustedException when none came free within the acquire timeout
 * @throws io.mnemic.client.NoServerException when none of several servers fitted in time
 */
public suspend fun ConnectionPool.awaitAcquireRead(options: RequestOptions): Connection =
    blocking(Connection::close) { acquireRead(options) }

/**
 * Asks the server that takes writes what became of a transaction, as [ConnectionPool.transactionOutcome] does; [age] is
 * how long ago it began, never less than it was, or `null` when it is not known.
 */
public suspend fun ConnectionPool.awaitTransactionOutcome(
    transaction: UUID,
    age: Duration? = null,
): PoolTransactionOutcome = blocking { transactionOutcome(transaction, age) }

/**
 * Runs [block] with a leased connection and gives the lease back when it returns or fails, also when the coroutine is
 * cancelled.
 */
public suspend fun <T> ConnectionPool.withConnection(block: suspend (Connection) -> T): T {
    val lease = awaitAcquire()
    try {
        return block(lease)
    } finally {
        withContext(NonCancellable) { blocking { lease.close() } }
    }
}

/** Runs a statement on a connection leased for the call and returns its whole answer, as [awaitExecute] does. */
public suspend fun ConnectionPool.awaitExecute(
    statement: Statement,
    options: RequestOptions = RequestOptions.none(),
): Outcome = blocking { execute(statement, options) }

/** Runs MQL text with its parameters on a connection leased for the call and returns its whole answer. */
public suspend fun ConnectionPool.awaitExecute(
    mql: String,
    parameters: Map<String, Any?> = emptyMap(),
    options: RequestOptions = RequestOptions.none(),
): Outcome = awaitExecute(Statement.of(mql, parameters), options)

/** The rows of a statement as a cold flow, each collection on a connection leased until its rows end. */
public fun ConnectionPool.queryFlow(statement: Statement, options: RequestOptions = RequestOptions.none()): Flow<Row> =
    produced { emit ->
        query(statement, options).use { rows -> rows.forEach(emit) }
    }

/** The rows of MQL text with its parameters as a cold flow, each collection on a connection leased for it. */
public fun ConnectionPool.queryFlow(
    mql: String,
    parameters: Map<String, Any?> = emptyMap(),
    options: RequestOptions = RequestOptions.none(),
): Flow<Row> = queryFlow(Statement.of(mql, parameters), options)

/** Runs statements as one atomic batch on a connection leased for the call, as [awaitBatch] does on a connection. */
public suspend fun ConnectionPool.awaitBatch(
    statements: List<Statement>,
    options: BatchOptions = BatchOptions.none(),
): List<Outcome> = blocking { batch(statements, options) }

/** Subscribes on a connection leased until the subscription ends, as [awaitSubscribe] does on a connection. */
public suspend fun ConnectionPool.awaitSubscribe(
    statement: Statement,
    options: RequestOptions = RequestOptions.none(),
): Subscription = blocking(Subscription::close) { subscribe(statement, options) }

/** Subscribes with `SUBSCRIBE` text and its parameters on a connection leased until the subscription ends. */
public suspend fun ConnectionPool.awaitSubscribe(
    mql: String,
    parameters: Map<String, Any?> = emptyMap(),
): Subscription = awaitSubscribe(Statement.of(mql, parameters))

/**
 * A subscription's notifications as a cold flow, each collection subscribing on a connection leased until the
 * subscription ends, as [subscriptionFlow] does on a connection.
 */
public fun ConnectionPool.subscriptionFlow(
    statement: Statement,
    options: RequestOptions = RequestOptions.none(),
): Flow<Notification> = produced { emit ->
    subscribe(statement, options).use { subscription -> subscription.forEach(emit) }
}

/**
 * The notifications of `SUBSCRIBE` text with its parameters as a cold flow on a connection leased for each collection.
 */
public fun ConnectionPool.subscriptionFlow(
    mql: String,
    parameters: Map<String, Any?> = emptyMap(),
): Flow<Notification> = subscriptionFlow(Statement.of(mql, parameters))

/**
 * Closes the pool: refuses new acquires, waits up to its close timeout for the leases out to come back, and closes
 * every connection.
 */
public suspend fun ConnectionPool.awaitClose(): Unit = blocking { close() }

/**
 * Closes the pool: refuses new acquires, waits up to [timeout] for the leases out to come back, and closes every
 * connection.
 */
public suspend fun ConnectionPool.awaitClose(timeout: Duration): Unit = blocking { close(timeout) }
