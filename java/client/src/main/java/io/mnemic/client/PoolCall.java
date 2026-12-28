// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.groups.GroupServer;
import io.mnemic.client.internal.groups.GroupTimers;
import io.mnemic.client.internal.groups.Position;
import io.mnemic.client.internal.groups.SentAgain;
import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.internal.protocol.Frames;
import java.time.Duration;
import java.util.HashSet;
import java.util.List;
import java.util.Objects;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ThreadLocalRandom;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;
import org.jspecify.annotations.Nullable;

/**
 * One call of the application on a pool: where each of its attempts goes, and whether another follows, which only the table
 * of {@link SentAgain} decides. A pool that follows no server group makes one attempt, whose failure is the call's.
 */
final class PoolCall {
    /** The longest a server is asked to wait for a commit that still runs. */
    private static final Duration LONGEST_WAIT = Duration.ofSeconds(5);

    /** How old a transaction may be for its outcome to be asked with an age. */
    private static final Duration OLDEST = Duration.ofDays(1);

    private final ConnectionPool pool;
    private final ServerConnections connections;
    private final SentAgain.Work work;
    private final @Nullable Reads reads;
    private final long stalenessMs;
    private final @Nullable Position after;
    private final ServerConnections.Limits limits;

    /** The servers the attempts before failed on. */
    private Set<GroupServer> failedOn = Set.of();

    /** The attempt before, when nothing of it was written, whose time to choose a server the next one shares. */
    private ServerConnections.@Nullable Caller before;

    private ServerConnections.@Nullable Caller current;
    private int attempt = 1;
    private boolean sent;

    /** Whether the server that takes writes has the last word on a declared read, and the refusal that says so. */
    private boolean onWritable;

    private @Nullable RuntimeException refusal;

    /** The end of the pool, when it closed while the call asked what became of its {@code COMMIT}. */
    private @Nullable IllegalStateException closed;

    private PoolCall(
            ConnectionPool pool,
            SentAgain.Work work,
            @Nullable Reads reads,
            long stalenessMs,
            @Nullable Position after,
            ServerConnections.Limits limits) {
        this.pool = pool;
        this.connections = pool.connections();
        this.work = work;
        this.reads = reads;
        this.stalenessMs = stalenessMs;
        this.after = after;
        this.limits = limits;
    }

    /** A call that goes to the server that takes writes. */
    static PoolCall writing(ConnectionPool pool, SentAgain.Work work, ServerConnections.Limits limits) {
        return new PoolCall(pool, work, null, 0, null, limits);
    }

    /**
     * A statement, or a lease, that goes where its own options say.
     *
     * @param byPool whether the pool's options say it where its own do not, as for a query
     */
    static PoolCall reading(ConnectionPool pool, RequestOptions options, boolean byPool) {
        ServerConnections.Settings settings = pool.connections().settings();
        Reads where = options.reads().orElse(byPool ? settings.reads() : Reads.WRITABLE);
        ServerConnections.Limits limits = ServerConnections.Limits.of(
                options.timeout().orElse(null), options.cancelHandle().orElse(null));
        if (where == Reads.WRITABLE || options.transactionId().isPresent()) {
            // A statement that names its transaction commits something, so it is no read.
            return writing(pool, SentAgain.Work.STATEMENT, limits);
        }
        return new PoolCall(
                pool,
                SentAgain.Work.DECLARED_READ,
                where,
                options.staleness().map(Duration::toMillis).orElse(settings.stalenessMs()),
                options.after().map(Position::ofText).orElse(null),
                limits);
    }

    /** Leases a connection for the next attempt. */
    Lease lease() {
        ServerConnections.Caller caller =
                connections.caller(onWritable ? null : reads, stalenessMs, onWritable ? null : after, failedOn);
        caller.sentBefore = sent;
        ServerConnections.Member member;
        try {
            member = connections.take(caller, before, limits);
        } catch (NoServerException none) {
            if (refusal != null) {
                // No server came to have the last word on a read another server refused.
                refusal.addSuppressed(none);
                throw refusal;
            }
            throw none;
        }
        current = caller;
        return Lease.of(pool, member, this);
    }

    /** What a statement of this call is sent with now. */
    WireConnection.Delivery delivery() {
        return WireConnection.Delivery.ofStatement(bounds());
    }

    /** The bounds of a declared read as they are now, or {@code null} for any other statement. */
    Frames.@Nullable ReadBounds bounds() {
        return reads == null ? null : connections.bounds(connections.caller(reads, stalenessMs, after, Set.of()));
    }

    /** The options with what is left of the caller's time. */
    RequestOptions remaining(RequestOptions options) {
        Duration left = connections.following() ? limits.left() : null;
        return left == null ? options : options.toBuilder().timeout(left).build();
    }

    /** The options with what is left of the caller's time. */
    BatchOptions remaining(BatchOptions options) {
        Duration left = connections.following() ? limits.left() : null;
        return left == null ? options : options.timeout(left);
    }

    /** Whether the call may make several attempts. */
    boolean following() {
        return connections.following();
    }

    /**
     * Returns when the statement goes on with another attempt, after its pause, and throws its failure when it does not.
     *
     * @param delivery what became of the request
     */
    void failed(RuntimeException failure, ServerConnections.Member member, WireConnection.Delivery delivery) {
        if (!following() || !(failure instanceof MnemicException)) {
            throw failure;
        }
        noteEnd(member);
        SentAgain.Attempt ended = attempt(delivery, member);
        if (ended == null || delivery.cancelled() || Thread.currentThread().isInterrupted()) {
            throw failure;
        }
        follow(SentAgain.after(work, ended), ended, failure, member);
    }

    /**
     * Returns when a batch goes on with another attempt, and throws its failure when it does not. A batch is a transaction of
     * its own, so what ended it before its {@code COMMIT} was written left nothing behind.
     */
    void batchFailed(RuntimeException failure, ServerConnections.Member member) {
        if (!following()
                || !(failure instanceof BatchException stopped)
                || Thread.currentThread().isInterrupted()) {
            throw failure;
        }
        noteEnd(member);
        MnemicException decisive = stopped.failure();
        SentAgain.Attempt ended;
        if (WireConnection.endsSession(decisive)) {
            boolean unwrittenYet = stopped.index() < 0
                    && decisive instanceof ConnectionException lost
                    && lost.outcome() == RequestOutcome.NOT_SENT;
            ended = ended(unwrittenYet ? SentAgain.End.NOT_WRITTEN : SentAgain.End.NOT_RUN);
        } else if (decisive instanceof ServerException answered) {
            ended = new SentAgain.Attempt(
                    SentAgain.End.ANSWERED, answered.errorClass(), Boolean.FALSE, false, false, false);
        } else {
            throw failure;
        }
        follow(SentAgain.after(work, ended), ended, failure, member);
    }

    private static SentAgain.Attempt ended(SentAgain.End how) {
        return new SentAgain.Attempt(how, null, null, false, false, false);
    }

    /** Tells the rules of the end of a connection before the call chooses anew, since its reader may come later. */
    static void noteEnd(ServerConnections.Member member) {
        if (!member.connection.isOpen()) {
            member.ended();
        }
    }

    /** How the attempt ended, or {@code null} when the client refused the request before it was sent. */
    private SentAgain.@Nullable Attempt attempt(WireConnection.Delivery delivery, ServerConnections.Member member) {
        return switch (delivery.terminal()) {
            case null -> delivery.refusedOnEnd() ? ended(SentAgain.End.NOT_WRITTEN) : null;
            case Event.RequestFailed failed -> ended(how(failed));
            case Event.ErrorFrame error -> {
                boolean refusedUser = reads != null
                        && (error.code().equals("AUTHENTICATION_FAILED")
                                || error.code().equals("INSUFFICIENT_PRIVILEGE"))
                        && !connections.takesWrites(member);
                yield new SentAgain.Attempt(
                        SentAgain.End.ANSWERED, error.errorClass(), error.outcomeUnknown(), refusedUser, false, false);
            }
            default -> null;
        };
    }

    private static SentAgain.End how(Event.RequestFailed failed) {
        if (!failed.written()) {
            return SentAgain.End.NOT_WRITTEN;
        }
        return failed.error() instanceof ConnectionException ? SentAgain.End.LOST : SentAgain.End.NOT_RUN;
    }

    private void follow(
            SentAgain.Next next, SentAgain.Attempt ended, RuntimeException failure, ServerConnections.Member member) {
        switch (next) {
            case UNCOUNTED -> notWritten(member);
            case AGAIN -> {
                if (attempt >= GroupTimers.ATTEMPTS) {
                    throw failure;
                }
                again(
                        failure,
                        SentAgain.keepsServer(ended.errorClass()) ? null : member,
                        GroupTimers.pauseMs(attempt, ThreadLocalRandom.current().nextDouble()));
            }
            case ON_WRITABLE -> {
                refusal = failure;
                onWritable = true;
                again(failure, member, 0);
            }
            default -> throw failure;
        }
    }

    /** Goes on after an attempt of which nothing was written, which counts as none; the next one pauses as it has to. */
    void notWritten(ServerConnections.Member member) {
        before = current;
        avoid(member);
        if (current != null) {
            current.unwritten++;
        }
    }

    /**
     * Goes on with the next attempt after a pause, which is left out before the second one when another server that fits is
     * known.
     *
     * @param member the connection whose server goes last from now on, or {@code null} when it does not
     */
    void again(RuntimeException failure, ServerConnections.@Nullable Member member, long pauseMs) {
        sent = true;
        before = null;
        if (member != null) {
            avoid(member);
        }
        boolean elsewhere = attempt == 1
                && member != null
                && connections.anotherFits(connections.caller(onWritable ? null : reads, stalenessMs, after, failedOn));
        attempt++;
        if (!elsewhere) {
            pause(pauseMs, failure);
        }
    }

    private void avoid(ServerConnections.Member member) {
        Set<GroupServer> all = new HashSet<>(failedOn);
        if (current != null) {
            all.addAll(current.failedOn());
        }
        all.add(member.server());
        failedOn = all;
    }

    /** Waits before the next attempt, unless the caller gives up. */
    private void pause(long millis, RuntimeException last) {
        CancelHandle cancel = limits.cancel();
        CountDownLatch cancelled = new CountDownLatch(1);
        Runnable detach = cancel == null ? () -> {} : cancel.attach(cancelled::countDown);
        Runnable closed = connections.onClose(cancelled::countDown);
        try {
            Duration left = limits.left();
            if (millis > 0) {
                cancelled.await(left == null ? millis : Math.min(millis, left.toMillis() + 1), TimeUnit.MILLISECONDS);
            }
            limits.check(sent);
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
            CancelledException stopped = new CancelledException(
                    "The thread was interrupted before the work was sent again.", null, interruption);
            stopped.addSuppressed(last);
            throw stopped;
        } catch (CancelledException stopped) {
            stopped.addSuppressed(last);
            throw stopped;
        } finally {
            detach.run();
            closed.run();
        }
    }

    // A lost COMMIT

    /** When a transaction began, by the two clocks that measure its age: either may be wrong, and never says too much. */
    record Began(long nanos, long millis) {
        static Began now() {
            return new Began(System.nanoTime(), System.currentTimeMillis());
        }

        /** The longer of the two times since then, rounded up. */
        Duration age() {
            long steady = Math.ceilDiv(System.nanoTime() - nanos, 1_000_000L);
            long wall = System.currentTimeMillis() - millis + 1;
            return Duration.ofMillis(Math.max(1, Math.max(steady, wall)));
        }
    }

    /**
     * Asks the server that takes writes what became of a transaction whose {@code COMMIT} was not answered, until it knows,
     * the settling time ends or the caller gives up.
     *
     * @return {@link SentAgain.Next#RETURN} when it committed, {@link SentAgain.Next#AGAIN} when it did not, and
     *     {@link SentAgain.Next#UNKNOWN}
     */
    SentAgain.Next settle(UUID transaction, Began began) {
        long deadline = System.nanoTime() + pool.options().settleTimeout().toNanos();
        PoolCall asking = writing(
                pool,
                SentAgain.Work.DECLARED_READ,
                new ServerConnections.Limits(pool.options().settleTimeout(), deadline, null));
        for (int asked = 1; ; asked++) {
            Answer answer;
            try {
                answer = asking.ask(transaction, () -> began.age().compareTo(OLDEST) > 0, began::age, deadline);
            } catch (NoServerException none) {
                if (!none.isRetryable()) {
                    connections.settled(null, 0);
                    return SentAgain.Next.UNKNOWN;
                }
                // It waited already.
                continue;
            } catch (RuntimeException given) {
                // The caller gave up, the time ended, or the pool closed.
                if (given instanceof IllegalStateException ended) {
                    closed = ended;
                }
                connections.settled(null, 0);
                return SentAgain.Next.UNKNOWN;
            }
            switch (answer.next()) {
                case ASK -> {
                    try {
                        asking.pause(
                                GroupTimers.pauseMs(
                                        asked, ThreadLocalRandom.current().nextDouble()),
                                new IllegalStateException("The transaction was not settled yet."));
                    } catch (CancelledException stopped) {
                        connections.settled(null, 0);
                        return SentAgain.Next.UNKNOWN;
                    }
                }
                case AGAIN -> {
                    return SentAgain.Next.AGAIN;
                }
                case RETURN -> {
                    connections.settled(answer.position(), answer.askedAt());
                    return SentAgain.Next.RETURN;
                }
                default -> {
                    connections.settled(null, 0);
                    return SentAgain.Next.UNKNOWN;
                }
            }
        }
    }

    /** The failure of a {@code COMMIT} that {@link #settle} could not settle, which says so when the pool closed meanwhile. */
    TransactionOutcomeUnknownException unsettled(MnemicException lost, UUID transaction) {
        IllegalStateException ended = closed;
        if (ended == null) {
            return TransactionOutcomeUnknownException.unsettled(lost, transaction);
        }
        ended.addSuppressed(lost);
        return TransactionOutcomeUnknownException.closed(ended, transaction);
    }

    /** Asks for the application, which may give the age of the transaction at its call. */
    static PoolTransactionOutcome outcome(ConnectionPool pool, UUID transaction, @Nullable Duration age) {
        if (pool.connections().isClosed()) {
            throw new IllegalStateException("The pool is closed.");
        }
        long called = System.nanoTime();
        long deadline = called + pool.options().settleTimeout().toNanos();
        PoolCall asking = writing(pool, SentAgain.Work.DECLARED_READ, ServerConnections.Limits.NONE);
        for (int asked = 1; ; asked++) {
            Answer answer;
            try {
                answer = asking.ask(
                        transaction,
                        () -> false,
                        () -> {
                            if (age == null) {
                                return null;
                            }
                            Duration grown =
                                    age.plusNanos(System.nanoTime() - called).plusNanos(999_999);
                            return grown.compareTo(OLDEST) > 0 ? null : grown;
                        },
                        deadline);
            } catch (IllegalStateException ended) {
                throw TransactionOutcomeUnknownException.closed(ended, transaction);
            }
            if (answer.failure() == null) {
                Long position = answer.position();
                UUID group = pool.connections().group();
                return new PoolTransactionOutcome(
                        switch (answer.word()) {
                            case "committed" -> PoolTransactionOutcome.State.COMMITTED;
                            case "not-committed" -> PoolTransactionOutcome.State.NOT_COMMITTED;
                            case "running" -> PoolTransactionOutcome.State.RUNNING;
                            default -> PoolTransactionOutcome.State.UNKNOWN;
                        },
                        position == null || group == null
                                ? null
                                : new Position(group, position, pool.database()).toString(),
                        answer.reason());
            }
            RuntimeException last = answer.failure();
            if (answer.next() != SentAgain.Next.ASK) {
                throw last;
            }
            if (deadline - System.nanoTime() <= 0) {
                throw last instanceof MnemicException unanswered
                        ? TransactionOutcomeUnknownException.unanswerable(unanswered, transaction)
                        : last;
            }
            asking.pause(GroupTimers.pauseMs(asked, ThreadLocalRandom.current().nextDouble()), last);
        }
    }

    /**
     * What a question brought.
     *
     * @param next what follows
     * @param word the server's word, empty without one
     * @param position the position of the transaction's writes
     * @param reason why the outcome is unknown
     * @param askedAt when the question was sent
     * @param failure what failed instead of an answer
     */
    private record Answer(
            SentAgain.Next next,
            String word,
            @Nullable Long position,
            @Nullable String reason,
            long askedAt,
            @Nullable RuntimeException failure) {
        static Answer none(SentAgain.Next next, RuntimeException failure) {
            return new Answer(next, "", null, null, 0, failure);
        }
    }

    /** Asks once. What fails before a connection to a server that takes writes is there, is thrown. */
    private Answer ask(
            UUID transaction,
            BooleanSupplier tooOld,
            java.util.function.Supplier<@Nullable Duration> age,
            long deadline) {
        ServerConnections.Member member;
        long leasedAt = System.nanoTime();
        try {
            member = connections.take(connections.caller(null, 0, null, Set.of()), null, limits);
        } catch (ConnectionException unopened) {
            return Answer.none(SentAgain.Next.ASK, unopened);
        }
        try {
            if (tooOld.getAsBoolean() || (following() && !connections.answersOutcomes(member))) {
                return Answer.none(
                        SentAgain.Next.UNKNOWN,
                        new IllegalStateException("The server does not say what became of a transaction."));
            }
            long left = deadline - System.nanoTime();
            Duration wait = LONGEST_WAIT.toNanos() < left ? LONGEST_WAIT : Duration.ofNanos(Math.max(1, left));
            Duration old = age.get();
            String question = "SHOW TRANSACTION OUTCOME '" + transaction + "' OPTION("
                    + (old == null ? "" : "AGE '" + Math.max(1, old.toMillis()) + "ms', ") + "WAIT '"
                    + Math.max(1, wait.toMillis()) + "ms')";
            WireConnection.Delivery delivery = WireConnection.Delivery.settled(null);
            Runnable detach = connections.onClose(() -> connections.endQuestion(member.connection));
            long askedAt = System.nanoTime();
            try {
                Duration time = limits.left();
                Outcome answered = member.connection.execute(
                        Statement.of(question),
                        time == null
                                ? RequestOptions.none()
                                : RequestOptions.builder().timeout(time).build(),
                        delivery,
                        null);
                List<Row> rows = answered.rows();
                if (rows.isEmpty()) {
                    return new Answer(SentAgain.Next.UNKNOWN, "", null, null, askedAt, null);
                }
                Row row = rows.getFirst();
                String word = Objects.toString(row.get("Outcome"), "");
                return new Answer(
                        SentAgain.settled(word),
                        word,
                        row.get("Position") instanceof Number position ? position.longValue() : null,
                        row.get("Reason") instanceof String reason && !reason.isEmpty() ? reason : null,
                        askedAt,
                        null);
            } catch (MnemicException failure) {
                noteEnd(member);
                if (delivery.cancelled()) {
                    return Answer.none(SentAgain.Next.UNKNOWN, failure);
                }
                boolean refused = failure instanceof ServerException && !WireConnection.endsSession(failure);
                ErrorClass refusedBy = refused ? ((ServerException) failure).errorClass() : null;
                return Answer.none(refused ? SentAgain.settledByRefusal(refusedBy) : SentAgain.Next.ASK, failure);
            } finally {
                detach.run();
            }
        } finally {
            connections.giveBack(member, leasedAt);
        }
    }
}
