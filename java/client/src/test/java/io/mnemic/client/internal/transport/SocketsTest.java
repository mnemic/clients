// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.transport;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.CancelledException;
import io.mnemic.client.Connection;
import io.mnemic.client.ConnectionException;
import io.mnemic.client.ConnectionOptions;
import io.mnemic.client.Mnemic;
import io.mnemic.client.RequestOutcome;
import java.net.ConnectException;
import java.net.SocketException;
import java.net.SocketTimeoutException;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

/**
 * How opening the TCP connection fails, each address's connect replaced through {@link Sockets#connector} by one that
 * behaves as an address can: one that never answers fails the open at the connect timeout, not later, as a timeout, a
 * {@link SocketTimeoutException} among the causes, which the conventions' telemetry reports as {@code Timeout}; one
 * that refuses at once fails it as no timeout, {@code ConnectionFailed}; and an interrupt that ends a virtual thread's
 * connect, which the JDK reports as the socket closed, fails it as the caller's cancellation, the interrupt kept.
 */
class SocketsTest {
    /** The connect timeout every open here is given. */
    private static final Duration BOUND = Duration.ofMillis(500);

    /** How much later than the bound an open may fail on a loaded host. */
    private static final Duration SLACK = Duration.ofSeconds(2);

    private static final String URL = "tcp://a:b@127.0.0.1:5150/shop";

    private final Sockets.Connector real = Sockets.connector;

    @AfterEach
    void restoreTheConnector() {
        Sockets.connector = real;
        Sockets.beforeHandOverForTests = null;
    }

    /**
     * An attempt that connects as the race ends, its socket not yet handed to the race when the connect timeout passes, is
     * closed all the same: no connection of a race that ended outlives it, whichever side of the end it lands on.
     */
    @Test
    void anAttemptThatConnectsAsTheRaceEndsIsClosed() throws Exception {
        try (java.net.ServerSocket listener =
                new java.net.ServerSocket(0, 50, java.net.InetAddress.getLoopbackAddress())) {
            java.net.InetAddress answering = address(new byte[] {127, 0, 0, 1});
            AtomicReference<java.net.Socket> late = new AtomicReference<>();
            java.util.concurrent.CountDownLatch raceEnded = new java.util.concurrent.CountDownLatch(1);
            Sockets.connector = (address, timeoutMillis) -> {
                java.net.Socket socket = real.connect(address, timeoutMillis);
                late.set(socket);
                return socket;
            };
            Sockets.beforeHandOverForTests = () -> {
                try {
                    raceEnded.await();
                } catch (InterruptedException interrupted) {
                    // The race interrupts its attempts as it ends, which is the moment this waits for.
                }
            };
            long started = System.nanoTime();
            try {
                java.net.Socket kept = Sockets.connect(
                        "localhost",
                        new java.net.InetAddress[] {answering},
                        listener.getLocalPort(),
                        started + Duration.ofMillis(300).toNanos());
                kept.close();
                throw new AssertionError("the race kept a socket its connect timeout had passed for");
            } catch (java.io.IOException timedOut) {
                // The connect timeout passed while the only attempt was held before its hand-over.
            } finally {
                raceEnded.countDown();
            }
            for (int waited = 0; (late.get() == null || !late.get().isClosed()) && waited < 200; waited++) {
                Thread.sleep(10);
            }
            assertTrue(
                    late.get() != null && late.get().isClosed(),
                    "the socket that connected as the race ended was closed");
        }
    }

    /** The address the bytes name, read, never looked up. */
    private static java.net.InetAddress address(byte[] bytes) throws java.net.UnknownHostException {
        return java.net.InetAddress.getByAddress(bytes);
    }

    private static ConnectionOptions options() {
        return ConnectionOptions.builder().connectTimeout(BOUND).build();
    }

    private static List<Throwable> causes(Throwable failure) {
        List<Throwable> chain = new ArrayList<>();
        for (Throwable cause = failure; cause != null && !chain.contains(cause); cause = cause.getCause()) {
            chain.add(cause);
        }
        return chain;
    }

    /** An open's failure, and how long it took. */
    private record Failed(Throwable failure, Duration took, boolean stillInterrupted) {}

    /** Opens a connection on a virtual thread of its own, interrupting it once its connect began when asked to. */
    private static Failed open(boolean interrupt, AtomicBoolean connecting) throws InterruptedException {
        AtomicReference<Throwable> ended = new AtomicReference<>();
        AtomicLong took = new AtomicLong();
        AtomicBoolean stillInterrupted = new AtomicBoolean();
        Thread opening = Thread.ofVirtual().start(() -> {
            long started = System.nanoTime();
            try (Connection connection = Mnemic.connect(URL, options())) {
                ended.set(new AssertionError("connected to " + connection));
            } catch (RuntimeException failure) {
                ended.set(failure);
            }
            took.set(System.nanoTime() - started);
            stillInterrupted.set(Thread.currentThread().isInterrupted());
        });
        if (interrupt) {
            while (!connecting.get()) {
                Thread.sleep(5);
            }
            opening.interrupt();
        }
        assertTrue(opening.join(BOUND.plus(SLACK).plus(SLACK)), "the open ended");
        return new Failed(ended.get(), Duration.ofNanos(took.get()), stillInterrupted.get());
    }

    @Test
    void anAddressThatNeverAnswersFailsTheOpenAtTheConnectTimeoutAsATimeout() throws Exception {
        AtomicBoolean connecting = new AtomicBoolean();
        Sockets.connector = (address, timeoutMillis) -> {
            // A connect whose SYN nobody answers ends when its timeout passes, as the JDK reports it.
            connecting.set(true);
            try {
                Thread.sleep(timeoutMillis);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
            }
            throw new SocketTimeoutException("Connect timed out");
        };
        Failed open = open(false, connecting);
        ConnectionException timedOut = assertInstanceOf(ConnectionException.class, open.failure());
        assertTrue(
                open.took().compareTo(BOUND) >= 0 && open.took().compareTo(BOUND.plus(SLACK)) <= 0,
                "the open failed after " + open.took() + ", not at the connect timeout of " + BOUND);
        assertEquals(RequestOutcome.NOT_SENT, timedOut.outcome());
        assertTrue(
                causes(timedOut).stream().anyMatch(SocketTimeoutException.class::isInstance),
                "a timeout causes the failure, the conventions' Timeout: " + causes(timedOut));
        assertTrue(timedOut.getMessage().contains(BOUND.toString()), timedOut.getMessage());
    }

    /**
     * The addresses of a name are raced, as RFC 8305 has it: an address that never answers holds the next one back for
     * 250 milliseconds, not for the connect timeout, so the first address that accepts is connected at once, and the
     * attempt that never answered is ended.
     */
    @Test
    void anAddressThatNeverAnswersHoldsTheNextOneBackForAMomentOnly() throws Exception {
        try (java.net.ServerSocket listener =
                new java.net.ServerSocket(0, 50, java.net.InetAddress.getLoopbackAddress())) {
            java.net.InetAddress silent = address(new byte[] {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1});
            java.net.InetAddress answering = address(new byte[] {127, 0, 0, 1});
            AtomicBoolean silentEnded = new AtomicBoolean();
            Sockets.connector = (address, timeoutMillis) -> {
                if (address.getAddress().equals(silent)) {
                    try {
                        Thread.sleep(timeoutMillis);
                    } catch (InterruptedException interrupted) {
                        silentEnded.set(true);
                        throw new SocketException("Closed by interrupt");
                    }
                    throw new SocketTimeoutException("Connect timed out");
                }
                return real.connect(new java.net.InetSocketAddress(answering, listener.getLocalPort()), timeoutMillis);
            };
            long started = System.nanoTime();
            try (java.net.Socket socket = Sockets.connect(
                    "localhost",
                    new java.net.InetAddress[] {silent, answering},
                    listener.getLocalPort(),
                    started + Duration.ofSeconds(5).toNanos())) {
                Duration took = Duration.ofNanos(System.nanoTime() - started);
                assertTrue(socket.isConnected(), "the answering address is connected");
                assertTrue(took.compareTo(Duration.ofSeconds(2)) < 0, "the answering address waited " + took);
            }
            for (int waited = 0; !silentEnded.get() && waited < 200; waited++) {
                Thread.sleep(10);
            }
            assertTrue(silentEnded.get(), "the attempt that never answered was ended");
        }
    }

    /** The families of a name's addresses are interleaved, its first family first, so one family failing costs one step. */
    @Test
    void theFamiliesAreInterleavedInTheFirstFamilysOrder() throws Exception {
        java.net.InetAddress v6a = address(new byte[] {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1});
        java.net.InetAddress v6b =
                address(new byte[] {(byte) 0xfe, (byte) 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1});
        java.net.InetAddress v4a = address(new byte[] {127, 0, 0, 1});
        java.net.InetAddress v4b = address(new byte[] {127, 0, 0, 2});
        assertEquals(
                List.of(v6a, v4a, v6b, v4b),
                List.of(Sockets.interleave(new java.net.InetAddress[] {v6a, v6b, v4a, v4b})));
        assertEquals(List.of(v4a, v6a, v4b), List.of(Sockets.interleave(new java.net.InetAddress[] {v4a, v4b, v6a})));
    }

    @Test
    void anAddressThatRefusesFailsTheOpenAsNoTimeout() throws Exception {
        AtomicBoolean connecting = new AtomicBoolean();
        Sockets.connector = (address, timeoutMillis) -> {
            connecting.set(true);
            throw new ConnectException("Connection refused");
        };
        Failed open = open(false, connecting);
        ConnectionException refused = assertInstanceOf(ConnectionException.class, open.failure());
        assertEquals(RequestOutcome.NOT_SENT, refused.outcome());
        assertFalse(
                causes(refused).stream().anyMatch(SocketTimeoutException.class::isInstance),
                "a refusal is no timeout, the conventions' ConnectionFailed: " + causes(refused));
        assertTrue(open.took().compareTo(BOUND) < 0, "a refusal fails at once: " + open.took());
    }

    @Test
    void anInterruptThatEndsAConnectFailsTheOpenAsTheCallersCancellation() throws Exception {
        AtomicBoolean connecting = new AtomicBoolean();
        Sockets.connector = (address, timeoutMillis) -> {
            // An interrupt closes the socket a virtual thread connects, which the JDK reports so, the interrupt kept.
            connecting.set(true);
            try {
                Thread.sleep(timeoutMillis);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
                throw new SocketException("Closed by interrupt");
            }
            throw new SocketTimeoutException("Connect timed out");
        };
        Failed open = open(true, connecting);
        CancelledException cancelled = assertInstanceOf(CancelledException.class, open.failure());
        assertTrue(cancelled.getMessage().contains("interrupted"), cancelled.getMessage());
        assertTrue(open.took().compareTo(BOUND) < 0, "the interrupt ended the open at once: " + open.took());
        assertTrue(open.stillInterrupted(), "the interrupt is still set");
    }
}
