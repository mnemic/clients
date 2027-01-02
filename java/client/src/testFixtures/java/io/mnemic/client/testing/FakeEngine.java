// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import io.mnemic.client.ErrorClass;
import io.mnemic.client.internal.protocol.Bytes;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.MqlText;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * A scripted engine behind a {@link FakeServer}, whose statements are commands, so timing and failures are
 * deterministic: it keeps each session's transaction, settings and subscriptions, reports them in every answer's session
 * state, and answers the requests of a session strictly in order.
 *
 * <ul>
 *   <li>{@code BEGIN …}, {@code COMMIT}, {@code ROLLBACK}: a transaction; {@link #commitConflicts} makes the next
 *       {@code COMMIT}s fail with {@code Conflict / TX_CONFLICT_FWW}, {@link #terminatedCommits} end the session with
 *       SessionTerminated instead, {@link #dropOnCommit} ends the stream instead, {@link #rollbackFailure} fails
 *       every {@code ROLLBACK}, {@link #rollbackEnd} ends the session in place of its answer, and
 *       {@link #rollbackDelayMillis} answers it that late; {@link #cancelRequests} counts the CancelRequests received.
 *   <li>{@code FAIL <Class> <CODE>}: that error; {@code ROWS <n>}: n rows of {@link FakeServer#SCHEMA}, and with
 *       {@code ROWS <n> DROP} the stream ends behind them, before the answer's end, and with
 *       {@code ROWS <n> FAIL <Class> <CODE>} that error ends the answer behind them.
 *   <li>{@code HANG}: no answer until it is cancelled, the requests behind it queued; {@code DROP}: the stream ends;
 *       {@code DROP AFTER} and {@code TERMINATE AFTER}: done, and then the stream ends, or the session with
 *       SessionTerminated, while no request awaits its answer.
 *   <li>{@code LATE <ms>}: one document affected, answered that late whether it was cancelled or not, as a write that
 *       completed before the cancellation reached it; the requests behind it are answered without waiting for it.
 *   <li>{@code SET …}: settings; {@code SUBSCRIBE … [PUSH n]}: a change subscription, with n pushes right behind its
 *       answer; {@code UNSUBSCRIBE @id}; {@code END <id>}: the server ends a subscription; {@code TERMINATE}.
 *   <li>Anything else is done, or with {@code INSERT}, {@code UPDATE} or {@code DELETE} first, one document affected.
 * </ul>
 */
public final class FakeEngine implements FakeServer.Handler {
    /** What a test answers in the engine's place. */
    @FunctionalInterface
    public interface Script {
        /** Answers a statement, or returns {@code false} for the engine to answer it. */
        boolean answer(FakeServer.Session session, FakeServer.Received request, String mql) throws IOException;
    }

    private static final class State {
        boolean transaction;
        boolean settings;
        final Set<String> subscriptions = new LinkedHashSet<>();
        long hanging;
        final ArrayDeque<byte[]> queued = new ArrayDeque<>();
        final Set<Long> cancelled = new java.util.HashSet<>();
    }

    private static final java.util.regex.Pattern WHITE = java.util.regex.Pattern.compile("\\s+");

    private final Map<FakeServer.Session, State> states = new ConcurrentHashMap<>();
    private final Map<FakeServer.Session, List<String>> logs = new ConcurrentHashMap<>();
    private final AtomicInteger subscriptions = new AtomicInteger();

    /** What stands for a ResetSession in a session's log. */
    public static final String RESET = "(ResetSession)";

    /** Every statement's text, in the order sessions ran them. */
    public final List<String> statements = new CopyOnWriteArrayList<>();

    /** How many of the next {@code COMMIT}s fail with a conflict. */
    public final AtomicInteger commitConflicts = new AtomicInteger();

    /** Whether a {@code COMMIT} ends the stream instead of being answered, so its outcome is unknown. */
    public volatile boolean dropOnCommit;

    /** How many of the next {@code COMMIT}s the server answers by ending the session, which rolls them back. */
    public final AtomicInteger terminatedCommits = new AtomicInteger();

    /** The {@code <Class> <CODE>} every {@code ROLLBACK} fails with, the session keeping its transaction; none when empty. */
    public volatile String rollbackFailure = "";

    /**
     * How every {@code ROLLBACK} is failed once it was written: {@code DROP} ends the stream in place of its answer, and
     * {@code TERMINATE} ends the session with SessionTerminated; answered when empty.
     */
    public volatile String rollbackEnd = "";

    /** How many milliseconds after it arrived a {@code ROLLBACK} that succeeds is answered; at once when 0. */
    public volatile long rollbackDelayMillis;

    /** How many CancelRequests the sessions sent, whatever they targeted. */
    public final AtomicInteger cancelRequests = new AtomicInteger();

    /** Asked for each statement a session runs before the engine answers it; {@code HANG} and what is behind it are not. */
    public volatile Script script = (session, request, mql) -> false;

    /**
     * How a hanging statement that is cancelled ends in place of {@code CANCELLED}: a {@code <Class> <CODE>} it is
     * answered, {@code END} for the end of the session by a plugin, or {@code TERMINATE} for its end with
     * SessionTerminated; {@code CANCELLED} when empty.
     */
    public volatile String cancelAnswer = "";

    /** Session-state bits every answer reports besides what the session holds. */
    public volatile int extraState;

    /** The transaction the last {@code BEGIN} began. */
    public volatile UUID begun = new UUID(0, 0);

    /** Whether a ResetSession is refused. */
    public volatile boolean failResets;

    private State state(FakeServer.Session session) {
        return states.computeIfAbsent(session, ignored -> new State());
    }

    private int bits(State state) {
        return extraState
                | (state.transaction ? 0x01 : 0)
                | (state.settings ? 0x08 : 0)
                | (state.subscriptions.isEmpty() ? 0 : 0x10);
    }

    /**
     * What each session read right after each of its ResetSessions, in the order it read them: a statement's text as
     * written, or {@link #RESET} for another ResetSession; nothing for a ResetSession a session read last.
     */
    public List<String> afterResets() {
        List<String> next = new ArrayList<>();
        for (List<String> log : logs.values()) {
            List<String> read = List.copyOf(log);
            for (int index = 0; index + 1 < read.size(); index++) {
                if (read.get(index).equals(RESET)) {
                    next.add(read.get(index + 1));
                }
            }
        }
        return next;
    }

    @Override
    public void handle(FakeServer.Session session, int opcode, byte[] body) throws IOException {
        State state = state(session);
        if (opcode == Frames.RESET_SESSION || opcode == Frames.EXECUTE_MQL) {
            logs.computeIfAbsent(session, ignored -> new CopyOnWriteArrayList<>())
                    .add(opcode == Frames.RESET_SESSION ? RESET : new FakeServer.Received(opcode, body).mql());
        }
        switch (opcode) {
            case Frames.RESET_SESSION -> {
                long id = Bytes.i32(body, 0) & 0xFFFF_FFFFL;
                if (failResets) {
                    session.send(FakeServer.error(id, ErrorClass.INTERNAL, "RESET_REFUSED", bits(state)));
                    return;
                }
                state.transaction = false;
                state.settings = false;
                state.subscriptions.clear();
                session.send(FakeServer.resetOk(id));
            }
            case Frames.CANCEL_REQUEST -> {
                cancelRequests.incrementAndGet();
                long target = Bytes.i32(body, 0) & 0xFFFF_FFFFL;
                if (state.hanging != target) {
                    // A queued target never runs: it is answered in its turn with CANCELLED.
                    state.cancelled.add(target);
                } else {
                    state.hanging = 0;
                    if (!cancelAnswer.isEmpty()) {
                        String[] answer = WHITE.split(cancelAnswer, -1);
                        session.send(
                                switch (answer[0]) {
                                    case "END" -> FakeServer.sessionEnded("MAINTENANCE");
                                    case "TERMINATE" -> FakeServer.sessionTerminated();
                                    default ->
                                        FakeServer.error(
                                                target,
                                                ErrorClass.valueOf(answer[0].toUpperCase(Locale.ROOT)),
                                                answer[1],
                                                bits(state));
                                });
                        return;
                    }
                    if (state.transaction) {
                        // A cancelled statement makes the transaction abort-only; the session still holds it.
                        session.send(FakeServer.error(target, ErrorClass.CANCELLATION, "CANCELLED", bits(state)));
                    } else {
                        session.send(FakeServer.cancelled(target));
                    }
                    while (state.hanging == 0 && !state.queued.isEmpty()) {
                        execute(session, state, state.queued.pollFirst());
                    }
                }
            }
            case Frames.EXECUTE_MQL -> {
                if (state.hanging != 0) {
                    state.queued.addLast(body);
                } else {
                    execute(session, state, body);
                }
            }
            default -> {}
        }
    }

    private void execute(FakeServer.Session session, State state, byte[] body) throws IOException {
        FakeServer.Received request = new FakeServer.Received(Frames.EXECUTE_MQL, body);
        long id = request.requestId();
        if (state.cancelled.remove(id)) {
            session.send(FakeServer.error(id, ErrorClass.CANCELLATION, "CANCELLED", bits(state)));
            return;
        }
        // The command begins at the statement's first token, past white space and comments as MQL reads them.
        String mql = request.mql();
        mql = MqlText.strip(mql.substring(MqlText.firstToken(mql)));
        statements.add(mql);
        if (!mql.startsWith("HANG") && script.answer(session, request, mql)) {
            return;
        }
        String[] words = WHITE.split(mql, -1);
        String first = words[0].toUpperCase(Locale.ROOT);
        switch (first) {
            case "BEGIN" -> {
                if (state.transaction) {
                    session.send(FakeServer.error(id, ErrorClass.USER, "INVALID_TRANSACTION_STATE", bits(state)));
                    return;
                }
                state.transaction = true;
                begun = UUID.randomUUID();
                session.send(FakeServer.mqlOk(id, bits(state), 2, 0, begun, null, 0));
            }
            case "COMMIT" -> {
                if (!state.transaction) {
                    session.send(FakeServer.error(id, ErrorClass.USER, "INVALID_TRANSACTION_STATE", bits(state)));
                } else if (dropOnCommit) {
                    session.close();
                } else if (terminatedCommits.getAndUpdate(left -> Math.max(0, left - 1)) > 0) {
                    state.transaction = false;
                    session.send(FakeServer.sessionTerminated());
                    session.close();
                } else if (commitConflicts.getAndUpdate(left -> Math.max(0, left - 1)) > 0) {
                    state.transaction = false;
                    session.send(FakeServer.error(id, ErrorClass.CONFLICT, "TX_CONFLICT_FWW", bits(state)));
                } else {
                    state.transaction = false;
                    session.send(FakeServer.mqlOk(id, bits(state), 2, 0));
                }
            }
            case "ROLLBACK" -> {
                switch (rollbackEnd) {
                    case "DROP" -> {
                        session.close();
                        return;
                    }
                    case "TERMINATE" -> {
                        session.send(FakeServer.sessionTerminated());
                        session.close();
                        return;
                    }
                    default -> {}
                }
                String failing = rollbackFailure;
                if (!failing.isEmpty()) {
                    String[] failure = WHITE.split(failing, -1);
                    session.send(FakeServer.error(
                            id, ErrorClass.valueOf(failure[0].toUpperCase(Locale.ROOT)), failure[1], bits(state)));
                    return;
                }
                state.transaction = false;
                long delay = rollbackDelayMillis;
                if (delay > 0) {
                    session.sendLater(delay, FakeServer.mqlOk(id, bits(state), 2, 0));
                } else {
                    session.send(FakeServer.mqlOk(id, bits(state), 2, 0));
                }
            }
            case "FAIL" ->
                session.send(FakeServer.error(
                        id, ErrorClass.valueOf(words[1].toUpperCase(Locale.ROOT)), words[2], bits(state)));
            case "ROWS" -> {
                int count = Integer.parseInt(words[1]);
                List<byte[]> frames = new ArrayList<>();
                frames.add(FakeServer.schema(id));
                for (int index = 0; index < count; index++) {
                    frames.add(FakeServer.row(id, index, "row " + index));
                }
                boolean drop = words.length > 2 && words[2].equals("DROP");
                if (words.length > 4 && words[2].equals("FAIL")) {
                    frames.add(FakeServer.error(
                            id, ErrorClass.valueOf(words[3].toUpperCase(Locale.ROOT)), words[4], bits(state)));
                } else if (!drop) {
                    frames.add(FakeServer.resultEnd(id, false, bits(state)));
                }
                session.send(frames.toArray(byte[][]::new));
                if (drop) {
                    session.close();
                }
            }
            case "HANG" -> state.hanging = id;
            case "LATE" -> session.sendLater(Long.parseLong(words[1]), FakeServer.mqlOk(id, bits(state), 1, 1));
            case "DROP", "TERMINATE" -> {
                if (words.length > 1 && words[1].equals("AFTER")) {
                    // Answered first, so the session ends while no request of it awaits an answer.
                    session.send(FakeServer.mqlOk(id, bits(state), 2, 0));
                }
                if (first.equals("TERMINATE")) {
                    session.send(FakeServer.sessionTerminated());
                }
                session.close();
            }
            case "SET" -> {
                state.settings = true;
                session.send(FakeServer.mqlOk(id, bits(state), 2, 0));
            }
            case "SUBSCRIBE" -> {
                String subscription = "sub_" + subscriptions.incrementAndGet();
                state.subscriptions.add(subscription);
                List<byte[]> frames = new ArrayList<>();
                frames.add(FakeServer.mqlOk(id, bits(state), 2, 0, null, subscription, 1));
                int push = mql.toUpperCase(Locale.ROOT).indexOf("PUSH ");
                if (push >= 0) {
                    int count =
                            Integer.parseInt(WHITE.split(mql.substring(push + 5).trim(), -1)[0]);
                    for (int key = 1; key <= count; key++) {
                        frames.add(FakeServer.changeNotification(subscription, key));
                    }
                }
                session.send(frames.toArray(byte[][]::new));
            }
            case "UNSUBSCRIBE" -> {
                String subscription = stringParameter(body);
                if (state.subscriptions.remove(subscription)) {
                    session.send(FakeServer.mqlOk(id, bits(state), 2, 0));
                } else {
                    session.send(FakeServer.error(id, ErrorClass.USER, "UNKNOWN_OBJECT", bits(state)));
                }
            }
            case "END" -> {
                state.subscriptions.remove(words[1]);
                session.send(FakeServer.mqlOk(id, bits(state), 2, 0), FakeServer.subscriptionEnded(words[1]));
            }
            case "INSERT", "UPDATE", "DELETE" -> session.send(FakeServer.mqlOk(id, bits(state), 1, 1));
            default -> session.send(FakeServer.mqlOk(id, bits(state), 2, 0));
        }
    }

    /** Pushes change notifications to a subscription, on the session that holds it. */
    public void push(FakeServer.Session session, String subscription, int from, int count) throws IOException {
        byte[][] frames = new byte[count][];
        for (int index = 0; index < count; index++) {
            frames[index] = FakeServer.changeNotification(subscription, from + index);
        }
        session.send(frames);
    }

    /** The value of the first STRING parameter of an ExecuteMql body. */
    private static String stringParameter(byte[] body) {
        int flags = body[4] & 0xFF;
        int at = 5 + ((flags & 0x04) != 0 ? 8 : 0) + ((flags & 0x10) != 0 ? 16 : 0);
        at += 4 + Bytes.i32(body, at);
        int count = Bytes.i16(body, at) & 0xFFFF;
        at += 2;
        for (int index = 0; index < count; index++) {
            int nameLength = body[at] & 0xFF;
            at += 1 + nameLength;
            int tag = body[at] & 0xFF;
            at++;
            if (tag == 1) {
                int length = Bytes.i32(body, at);
                return new String(body, at + 4, length, StandardCharsets.UTF_8);
            }
            throw new IllegalArgumentException("The fake engine reads only STRING parameters.");
        }
        throw new IllegalArgumentException("The statement has no parameter.");
    }
}
