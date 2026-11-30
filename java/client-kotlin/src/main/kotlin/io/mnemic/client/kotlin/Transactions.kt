// SPDX-License-Identifier: Apache-2.0
@file:JvmName("Transactions")

package io.mnemic.client.kotlin

import io.mnemic.client.CancelledException
import io.mnemic.client.Connection
import io.mnemic.client.ConnectionPool
import io.mnemic.client.Outcome
import io.mnemic.client.RequestOptions
import io.mnemic.client.Row
import io.mnemic.client.Statement
import io.mnemic.client.Transaction
import io.mnemic.client.TransactionOptions
import io.mnemic.client.TransactionWork
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ExecutionException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withContext

/**
 * Runs [block] in a transaction and commits it through [Connection.runTransaction], which runs it again as the failure
 * that decides an attempt says, with the attempts and backoff of the options' retry policy: the first failure of a
 * statement the block sent, an error the server answered or the end of the session under it, caught by the block or
 * not, and without one what the block threw or the `COMMIT`'s failure. An error of a class the policy retries runs the
 * block again on the same session; a statement refused because the session had already ended decides only when the
 * block throws that refusal, and one refused for what it holds is the block's own failure; nothing runs it again after
 * a `COMMIT` whose outcome is unknown or a written `ROLLBACK` that failed, and a connection that ended fails it. The
 * block runs in the calling coroutine's context, once per attempt, and runs its statements through the transaction's
 * [awaitExecute] and [queryFlow]; it must not commit or roll back, which the builder does.
 *
 * Cancelling the coroutine cancels the statement in flight and ends the transaction function: a transaction whose
 * `COMMIT` completed first returns its result, and the cancellation surfaces at the coroutine's next suspension; any
 * other is rolled back, and the coroutine's [CancellationException] is thrown.
 */
public suspend fun <T> Connection.transaction(
    options: TransactionOptions = TransactionOptions.defaults(),
    block: suspend Transaction.() -> T,
): T = bridged(block) { work -> runTransaction(options, work) }

/**
 * Runs [block] in a transaction on a leased connection through [ConnectionPool.runTransaction], as
 * [Connection.transaction] does, keeping the lease for every attempt while its connection lives, and runs it again on a
 * new lease where the failure that decides an attempt is the end of the session before the `COMMIT` was written, since
 * a session that ends rolls its transaction back, or an error of a retried class the connection ended behind.
 */
public suspend fun <T> ConnectionPool.transaction(
    options: TransactionOptions = TransactionOptions.defaults(),
    block: suspend Transaction.() -> T,
): T = bridged(block) { work -> runTransaction(options, work) }

/**
 * Runs a statement of the transaction and returns its whole answer. When the coroutine is cancelled, the statement is
 * cancelled, which makes the transaction fail; a statement that completed anyway returns its outcome.
 */
public suspend fun Transaction.awaitExecute(
    statement: Statement,
    options: RequestOptions = RequestOptions.none(),
): Outcome = blocking { execute(statement, options) }

/** Runs MQL text with its parameters in the transaction and returns its whole answer. */
public suspend fun Transaction.awaitExecute(
    mql: String,
    parameters: Map<String, Any?> = emptyMap(),
    options: RequestOptions = RequestOptions.none(),
): Outcome = awaitExecute(Statement.of(mql, parameters), options)

/** The rows of a statement of the transaction as a cold flow, each collection running it once. */
public fun Transaction.queryFlow(statement: Statement, options: RequestOptions = RequestOptions.none()): Flow<Row> =
    produced { emit ->
        query(statement, options).use { rows -> rows.forEach(emit) }
    }

/** The rows of MQL text with its parameters, in the transaction, as a cold flow. */
public fun Transaction.queryFlow(
    mql: String,
    parameters: Map<String, Any?> = emptyMap(),
    options: RequestOptions = RequestOptions.none(),
): Flow<Row> = queryFlow(Statement.of(mql, parameters), options)

/** Commits a transaction begun by hand, as [Transaction.commit] does. */
public suspend fun Transaction.awaitCommit(): Unit = blocking { commit() }

/** Rolls back a transaction begun by hand; rolling back one that ended does nothing. */
public suspend fun Transaction.awaitRollback(): Unit = blocking { rollback() }

/** One attempt the client's transaction function hands the coroutine: its transaction, and the block's answer. */
private class Attempt<T>(val transaction: Transaction) {
    val answer = CompletableFuture<Result<T>>()
}

/**
 * Carries a throwable the block threw that is neither unchecked nor an error through the client's transaction function,
 * which rolls back on it as on any failure of the work; it is unwrapped before the caller sees it.
 */
private class BlockFailure(val failure: Throwable) : RuntimeException(null, failure, false, false)

/**
 * Runs the client's transaction function on a virtual thread, which keeps every rule of retrying and committing in one
 * place, and runs each attempt's [block] in the calling coroutine, so the block keeps its dispatcher and its structured
 * concurrency. The function hands each attempt over and waits for the block's answer; when the coroutine is cancelled,
 * its thread is interrupted, which cancels the request or backoff it waits for, and attempts not run yet fail at once.
 */
private suspend fun <T> bridged(block: suspend Transaction.() -> T, function: (TransactionWork<T>) -> T): T {
    val attempts =
        Channel<Attempt<T>>(Channel.UNLIMITED) { undelivered ->
            undelivered.answer.complete(
                Result.failure(CancellationException("The transaction's coroutine was cancelled."))
            )
        }
    val result = CompletableDeferred<T>()
    val thread =
        Thread.ofVirtual().name("mnemic-kotlin-transaction").start {
            try {
                result.complete(
                    function { transaction ->
                        val attempt = Attempt<T>(transaction)
                        if (attempts.trySend(attempt).isFailure) {
                            throw CancellationException("The transaction's coroutine was cancelled.")
                        }
                        val answer = awaitUninterruptibly(attempt.answer)
                        answer.getOrElse { failure ->
                            throw when (failure) {
                                is RuntimeException,
                                is Error -> failure
                                else -> BlockFailure(failure)
                            }
                        }
                    }
                )
            } catch (failure: Throwable) {
                result.completeExceptionally(failure)
            } finally {
                attempts.close()
            }
        }
    try {
        for (attempt in attempts) {
            val answer =
                try {
                    Result.success(attempt.transaction.block())
                } catch (failure: Throwable) {
                    Result.failure(failure)
                }
            attempt.answer.complete(answer)
        }
        return unwrapped { result.await() }
    } catch (cancelled: CancellationException) {
        if (currentCoroutineContext().isActive) {
            throw cancelled
        }
        attempts.cancel(cancelled)
        thread.interrupt()
        val settled = withContext(NonCancellable) { runCatching { unwrapped { result.await() } } }
        return settled.getOrElse { failure ->
            when (failure) {
                is CancelledException -> {
                    cancelled.addSuppressed(failure)
                    throw cancelled
                }
                is CancellationException -> throw cancelled
                else -> throw failure
            }
        }
    }
}

/** Throws what the block threw in place of the wrapper that carried it through the transaction function. */
private inline fun <T> unwrapped(call: () -> T): T {
    try {
        return call()
    } catch (carried: BlockFailure) {
        val failure = carried.failure
        for (suppressed in carried.suppressed) {
            failure.addSuppressed(suppressed)
        }
        throw failure
    }
}

/** The future's value, waited for through interrupts, which are kept for the code after the wait. */
private fun <T> awaitUninterruptibly(future: CompletableFuture<T>): T {
    var interrupted = false
    try {
        while (true) {
            try {
                return future.get()
            } catch (interruption: InterruptedException) {
                interrupted = true
            } catch (failed: ExecutionException) {
                throw failed.cause ?: failed
            }
        }
    } finally {
        if (interrupted) {
            Thread.currentThread().interrupt()
        }
    }
}
