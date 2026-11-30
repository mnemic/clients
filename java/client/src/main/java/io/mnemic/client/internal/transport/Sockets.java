// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.transport;

import java.io.IOException;
import java.io.InterruptedIOException;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.net.UnknownHostException;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import org.jspecify.annotations.Nullable;

/**
 * Opens the TCP connection a URL names, racing the addresses its host resolves to as RFC 8305 (Happy Eyeballs v2) has
 * it: the families interleaved, the next attempt started 250 milliseconds after the last or as soon as it fails, the
 * first connection kept and every other attempt ended, all within the connect timeout.
 */
public final class Sockets {
    private Sockets() {}

    /** Opens a TCP connection to one address within a time, closing what it opened when it fails. */
    @FunctionalInterface
    interface Connector {
        Socket connect(InetSocketAddress address, int timeoutMillis) throws IOException;
    }

    /**
     * How {@link #connect} opens a connection to each address: {@link #open}, which a test replaces, as with an address
     * that never answers, and restores.
     */
    static volatile Connector connector = Sockets::open;

    /**
     * Runs after an attempt connected and before it hands its socket to the race, which a test sets to hold an attempt
     * there while the race ends, and restores.
     */
    static volatile @Nullable Runnable beforeHandOverForTests;

    /** A socket connected to an address within a time, with Nagle's algorithm off and TCP keep-alive on. */
    private static Socket open(InetSocketAddress address, int timeoutMillis) throws IOException {
        Socket socket = new Socket();
        try {
            socket.setTcpNoDelay(true);
            socket.setKeepAlive(true);
            socket.connect(address, timeoutMillis);
            return socket;
        } catch (IOException failure) {
            closeQuietly(socket);
            throw failure;
        }
    }

    /** How long an attempt that has neither connected nor failed holds the next one back (RFC 8305, section 5). */
    static final long ATTEMPT_DELAY_NANOS = TimeUnit.MILLISECONDS.toNanos(250);

    /**
     * Connects to the first address that accepts, IPv6 and IPv4 alike, racing them in the order {@link #interleave}
     * gives, with Nagle's algorithm off, before a deadline that bounds resolving the name and every address tried
     * together.
     *
     * @param deadline the {@link System#nanoTime()} by which the connection is open
     * @throws SocketTimeoutException when the deadline passes, while the name resolves or an address is tried
     * @throws InterruptedIOException when an interrupt of the calling thread ends resolving the name or trying an
     *     address, which keeps its interrupt
     * @throws IOException when no address accepts or the name does not resolve
     */
    public static Socket connect(String host, int port, long deadline) throws IOException {
        return connect(host, resolve(host, deadline), port, deadline);
    }

    /**
     * The addresses in the order they are tried (RFC 8305, section 4): the resolver's first address's family first,
     * then the families taking turns, each in the resolver's order.
     */
    static InetAddress[] interleave(InetAddress[] addresses) {
        if (addresses.length < 2) {
            return addresses;
        }
        boolean firstIsV6 = addresses[0] instanceof java.net.Inet6Address;
        List<InetAddress> first = new ArrayList<>();
        List<InetAddress> second = new ArrayList<>();
        for (InetAddress address : addresses) {
            ((address instanceof java.net.Inet6Address) == firstIsV6 ? first : second).add(address);
        }
        InetAddress[] ordered = new InetAddress[addresses.length];
        int at = 0;
        for (int index = 0; index < Math.max(first.size(), second.size()); index++) {
            if (index < first.size()) {
                ordered[at++] = first.get(index);
            }
            if (index < second.size()) {
                ordered[at++] = second.get(index);
            }
        }
        return ordered;
    }

    /** One attempt's end: its socket, or its failure. */
    private record Outcome(
            @Nullable Socket socket, @Nullable IOException failure) {}

    /**
     * Connects to the first of {@code resolved}, which {@code host} resolved to, that accepts, racing them: each attempt
     * runs on a virtual thread of its own, the next starts when the last fails or {@link #ATTEMPT_DELAY_NANOS} after it
     * started, and the first to connect is kept while every other is interrupted, a socket one of them connected late
     * closed. Every attempt that connects hands its socket to the race and then looks whether the race is over, while
     * the race marks itself over and then closes every socket handed to it, so a socket is closed by one side or the
     * other wherever its attempt ends against the race's end.
     */
    static Socket connect(String host, InetAddress[] resolved, int port, long deadline) throws IOException {
        InetAddress[] addresses = interleave(resolved);
        List<IOException> failures = new ArrayList<>();
        java.util.concurrent.BlockingQueue<Outcome> outcomes = new java.util.concurrent.LinkedBlockingQueue<>();
        java.util.concurrent.atomic.AtomicBoolean raceOver = new java.util.concurrent.atomic.AtomicBoolean();
        List<Thread> attempts = new ArrayList<>();
        int started = 0;
        int ended = 0;
        long nextStart = System.nanoTime();
        try {
            while (true) {
                long now = System.nanoTime();
                if (deadline - now <= 0) {
                    break;
                }
                if (started < addresses.length && (started == ended || now - nextStart >= 0)) {
                    InetSocketAddress target = new InetSocketAddress(addresses[started], port);
                    int timeoutMillis = (int)
                            Math.max(1, Math.min(Integer.MAX_VALUE, TimeUnit.NANOSECONDS.toMillis(deadline - now)));
                    attempts.add(Thread.ofVirtual()
                            .name("mnemic-connect-" + host)
                            .start(() -> attempt(target, timeoutMillis, raceOver, outcomes)));
                    started++;
                    nextStart = now + ATTEMPT_DELAY_NANOS;
                    continue;
                }
                if (started == ended && started == addresses.length) {
                    break;
                }
                long until = started < addresses.length ? Math.min(nextStart - now, deadline - now) : deadline - now;
                Outcome outcome = outcomes.poll(Math.max(0, until), TimeUnit.NANOSECONDS);
                if (outcome == null) {
                    continue;
                }
                ended++;
                if (outcome.socket() != null) {
                    return outcome.socket();
                }
                failures.add(java.util.Objects.requireNonNull(outcome.failure(), "failure"));
                // A failed attempt starts the next at once.
                nextStart = System.nanoTime();
            }
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
            InterruptedIOException interrupted =
                    new InterruptedIOException("Connecting to " + host + ":" + port + " was interrupted.");
            interrupted.initCause(interruption);
            throw withSuppressed(interrupted, failures);
        } finally {
            // Whatever ended the race, it is over first, then every socket handed to it is closed, the kept one being
            // out of the queue already, and the attempts still running are ended. One that hands a socket over later
            // sees the race over and closes what the queue holds itself.
            raceOver.set(true);
            closeHandedOver(outcomes);
            for (Thread running : attempts) {
                running.interrupt();
            }
        }
        if (failures.isEmpty() && addresses.length == 0) {
            throw new SocketTimeoutException("The connect timeout passed before " + host + " was tried.");
        }
        // An attempt runs for as long as the connect timeout leaves, so the deadline passing while one ran, the last
        // one timing out, or the deadline passing before the next one was tried, is the timeout passing.
        boolean timedOut = failures.isEmpty()
                || failures.get(failures.size() - 1) instanceof SocketTimeoutException
                || System.nanoTime() - deadline >= 0;
        throw withSuppressed(
                timedOut
                        ? new SocketTimeoutException("The connect timeout passed before an address of " + host + ":"
                                + port + " accepted the connection.")
                        : new IOException("No address of " + host + ":" + port + " accepted the connection."),
                failures);
    }

    /**
     * Connects to one address and hands the race its socket or its failure; a socket handed over once the race is over is
     * closed here, with any other the race left behind.
     */
    private static void attempt(
            InetSocketAddress target,
            int timeoutMillis,
            java.util.concurrent.atomic.AtomicBoolean raceOver,
            java.util.concurrent.BlockingQueue<Outcome> outcomes) {
        Socket socket;
        try {
            socket = connector.connect(target, timeoutMillis);
        } catch (IOException failure) {
            outcomes.add(new Outcome(null, failure));
            return;
        } catch (RuntimeException failure) {
            outcomes.add(new Outcome(null, new IOException("Connecting to " + target + " failed.", failure)));
            return;
        }
        Runnable handingOver = beforeHandOverForTests;
        if (handingOver != null) {
            handingOver.run();
        }
        outcomes.add(new Outcome(socket, null));
        if (raceOver.get()) {
            closeHandedOver(outcomes);
        }
    }

    /** Closes every socket handed to a race that is over, and drops the failures beside them. */
    private static void closeHandedOver(java.util.concurrent.BlockingQueue<Outcome> outcomes) {
        for (Outcome late = outcomes.poll(); late != null; late = outcomes.poll()) {
            if (late.socket() != null) {
                closeQuietly(late.socket());
            }
        }
    }

    /** A failure with every address's failure suppressed in it, in the order they were tried. */
    private static IOException withSuppressed(IOException failure, List<IOException> failures) {
        for (IOException each : failures) {
            failure.addSuppressed(each);
        }
        return failure;
    }

    /**
     * The addresses a name resolves to, before a deadline. The resolver takes no timeout, so it runs on a virtual thread
     * of its own, which finishes on its own when the deadline passed first.
     */
    private static InetAddress[] resolve(String host, long deadline) throws IOException {
        if (host.indexOf(':') >= 0 || host.chars().allMatch(each -> each == '.' || (each >= '0' && each <= '9'))) {
            // An address literal is read, never looked up.
            return InetAddress.getAllByName(host);
        }
        CompletableFuture<InetAddress[]> resolved = new CompletableFuture<>();
        Thread.ofVirtual().name("mnemic-resolve-" + host).start(() -> {
            try {
                resolved.complete(InetAddress.getAllByName(host));
            } catch (UnknownHostException | RuntimeException failure) {
                resolved.completeExceptionally(failure);
            }
        });
        try {
            return resolved.get(Math.max(0, deadline - System.nanoTime()), TimeUnit.NANOSECONDS);
        } catch (TimeoutException late) {
            SocketTimeoutException timedOut =
                    new SocketTimeoutException("The connect timeout passed while " + host + " was resolved.");
            timedOut.initCause(late);
            throw timedOut;
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
            InterruptedIOException interrupted = new InterruptedIOException("Resolving " + host + " was interrupted.");
            interrupted.initCause(interruption);
            throw interrupted;
        } catch (ExecutionException failed) {
            if (failed.getCause() instanceof IOException unresolved) {
                throw unresolved;
            }
            throw new IOException("Resolving " + host + " failed.", failed.getCause());
        }
    }

    /** Closes a socket, ignoring a failure to. */
    public static void closeQuietly(Socket socket) {
        try {
            socket.close();
        } catch (IOException ignored) {
            // Closing a socket that failed has nothing more to report.
        }
    }
}
