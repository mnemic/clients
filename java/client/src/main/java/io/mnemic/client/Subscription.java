// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.time.Duration;
import java.util.Iterator;
import java.util.NoSuchElementException;
import java.util.Optional;
import java.util.Spliterator;
import java.util.Spliterators;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.stream.Stream;
import java.util.stream.StreamSupport;
import org.jspecify.annotations.Nullable;

/**
 * A subscription a {@code SUBSCRIBE} statement made: its notifications in the order they arrived, read by iterating it
 * or with {@link #poll(Duration)}, until it ends.
 *
 * <p>It ends one of three ways. When the application ends it, by {@link #close()}, by resetting or closing the connection
 * or by returning its pool lease, it ends without an error, and the notifications not read are dropped. When the server
 * ends it with SubscriptionEnded, the notifications that arrived before are read first, then the server's
 * {@link ServerException}. When the connection fails, the notifications that arrived before are read first, then the
 * failure. Unread notifications wait in the subscription up to a bound; once it is reached, the connection stops reading
 * until the application takes some, so a subscription nobody reads holds up its connection. Nothing subscribes again on
 * its own after a connection ends.
 */
public final class Subscription implements Iterable<Notification>, AutoCloseable {
    /** Where the notifications come from: a connection's routing of the subscription's pushes. */
    interface Source {
        /**
         * The next notification, waiting at most {@code timeoutNanos}, or forever when it is negative; {@code null} when
         * the time passed or the subscription ended quietly.
         *
         * @throws MnemicException when the server ended the subscription or the connection failed, once every
         *     notification before was read
         */
        @Nullable
        Notification take(long timeoutNanos);

        /** Whether the subscription ended, quietly or not. */
        boolean ended();

        /** Ends the subscription with {@code UNSUBSCRIBE}, dropping the notifications not read. */
        void close();
    }

    private final String id;
    private final SubscriptionKind kind;
    private final Source source;
    private final Runnable onEnd;
    private final AtomicBoolean released = new AtomicBoolean();
    private boolean iterated;

    Subscription(String id, SubscriptionKind kind, Source source, Runnable onEnd) {
        this.id = id;
        this.kind = kind;
        this.source = source;
        this.onEnd = onEnd;
    }

    /** The subscription's identifier, which its pushes and {@code UNSUBSCRIBE} name. */
    public String id() {
        return id;
    }

    /** The subscription's kind, which decides the notifications it receives. */
    public SubscriptionKind kind() {
        return kind;
    }

    /** Whether the subscription still delivers: it has not ended, or notifications that arrived before its end wait. */
    public boolean isOpen() {
        return !source.ended();
    }

    private @Nullable Notification take(long timeoutNanos) {
        try {
            Notification next = source.take(timeoutNanos);
            if (next == null && source.ended()) {
                release();
            }
            return next;
        } catch (MnemicException ended) {
            release();
            throw ended;
        }
    }

    /**
     * The next notification, waiting up to a timeout; empty when the time passed or the subscription ended quietly.
     *
     * @throws ServerException once the notifications before it are read, when the server ended the subscription
     * @throws ConnectionException once the notifications before it are read, when the connection failed
     */
    public Optional<Notification> poll(Duration timeout) {
        return Optional.ofNullable(take(Math.max(0, timeout.toNanos())));
    }

    /**
     * The notifications, once, each waited for as it comes; the iteration ends when the subscription ends quietly, and
     * throws the server's error or the connection's failure after the notifications before it. An interrupt of the
     * waiting thread ends the wait with a {@link CancelledException} and leaves the subscription open.
     */
    @Override
    public Iterator<Notification> iterator() {
        if (iterated) {
            throw new IllegalStateException("A subscription is iterated once; it was iterated already.");
        }
        iterated = true;
        return new Iterator<>() {
            private @Nullable Notification next;

            @Override
            public boolean hasNext() {
                if (next == null) {
                    next = take(-1);
                }
                return next != null;
            }

            @Override
            public Notification next() {
                if (!hasNext()) {
                    throw new NoSuchElementException("The subscription ended.");
                }
                Notification current = next;
                next = null;
                if (current == null) {
                    throw new NoSuchElementException("The subscription ended.");
                }
                return current;
            }
        };
    }

    @Override
    public Spliterator<Notification> spliterator() {
        return Spliterators.spliteratorUnknownSize(iterator(), Spliterator.ORDERED | Spliterator.NONNULL);
    }

    /** The notifications as a stream, once; closing the stream closes the subscription. */
    public Stream<Notification> stream() {
        return StreamSupport.stream(spliterator(), false).onClose(this::close);
    }

    /**
     * Ends the subscription: sends {@code UNSUBSCRIBE}, which stops its delivery at once, drops the notifications not
     * read and gives its pool lease back, also on an interrupted thread. Closing an ended subscription does nothing.
     */
    @Override
    public void close() {
        try {
            source.close();
        } finally {
            release();
        }
    }

    private void release() {
        if (released.compareAndSet(false, true)) {
            onEnd.run();
        }
    }

    @Override
    public String toString() {
        return "Subscription[" + id + ", " + kind + (isOpen() ? "" : ", ended") + "]";
    }
}
