// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kotlin

import io.mnemic.client.CancelledException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.channels.trySendBlocking
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withContext

/**
 * Runs a blocking call of the client on a virtual thread of its own, so no thread of a coroutine dispatcher waits for
 * the network, and maps the coroutine's cancellation to the client's: the call's thread is interrupted, which cancels
 * the request it waits for by the requests page's cancellation table, and its answer decides what the coroutine gets.
 *
 * A call that completed anyway, such as a write the server committed before the cancellation reached it, returns its
 * result, and the cancellation surfaces at the coroutine's next suspension; a call the server cancelled throws the
 * coroutine's [CancellationException], with the client's [CancelledException] suppressed in it; any other failure is
 * thrown as it is. A [release] given frees a result that completed after the cancellation, such as a connection opened,
 * instead of returning it, since nothing then holds it.
 */
internal suspend fun <T> blocking(release: ((T) -> Unit)? = null, call: () -> T): T {
    val answer = CompletableDeferred<T>()
    val thread =
        Thread.ofVirtual().name("mnemic-kotlin").start {
            try {
                answer.complete(call())
            } catch (failure: Throwable) {
                answer.completeExceptionally(failure)
            }
        }
    try {
        return answer.await()
    } catch (cancelled: CancellationException) {
        if (currentCoroutineContext().isActive) {
            // The call itself threw a CancellationException: it is the call's failure, not the coroutine's.
            throw cancelled
        }
        thread.interrupt()
        val settled = withContext(NonCancellable) { runCatching { answer.await() } }
        return settled.fold(
            onSuccess = { result ->
                if (release != null) {
                    release(result)
                    throw cancelled
                }
                result
            },
            onFailure = { failure ->
                if (failure is CancelledException) {
                    cancelled.addSuppressed(failure)
                    throw cancelled
                }
                throw failure
            },
        )
    }
}

/**
 * A cold flow whose items a blocking producer emits on a virtual thread of its own, through a buffer the collector
 * reads. When the collector stops, by cancellation or by taking no more, the producer's thread is interrupted, which
 * cancels what it waits for, and the flow completes once the producer finished, so whatever it holds (rows, a
 * subscription, a lease) is closed before the collector goes on.
 */
internal fun <T : Any> produced(produce: (emit: (T) -> Unit) -> Unit): Flow<T> = channelFlow {
    val channel = this
    val finished = CompletableDeferred<Unit>()
    val producer =
        Thread.ofVirtual().name("mnemic-kotlin-flow").start {
            var failure: Throwable? = null
            try {
                produce { item -> channel.trySendBlocking(item).getOrThrow() }
            } catch (thrown: Throwable) {
                failure = thrown
            } finally {
                channel.close(failure)
                finished.complete(Unit)
            }
        }
    try {
        awaitClose()
    } finally {
        producer.interrupt()
        withContext(NonCancellable) { finished.await() }
    }
}
