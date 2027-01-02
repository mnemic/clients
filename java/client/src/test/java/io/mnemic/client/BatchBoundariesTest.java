// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Bytes;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeServer;
import java.io.IOException;
import java.time.Duration;
import java.util.AbstractList;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import java.util.function.IntConsumer;
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * Batches whose statements end the batch's transaction or begin another: what is written before which answer, and what the
 * application is told once a statement of the batch saved something.
 */
@Timeout(60)
class BatchBoundariesTest {
    private static final String ANSWER = "(answer)";

    /**
     * A server that keeps what is saved. It answers a session's statements one after the other, each a while after it read
     * it, so its log tells what a client wrote before it had an answer. {@code INSERT <n>} saves a row with its
     * transaction, or by itself without one; {@code FAILS} fails as a read does, which leaves the transaction to commit;
     * {@code WAIT} runs until it is cancelled, which nothing else heeds; {@code LOST} ends the stream; {@code SILENT <n>}
     * saves as {@code INSERT} does and is never answered, nor is anything behind it.
     */
    private static final class Ledger implements FakeServer.Handler {
        private static final int TRANSACTION = 0x01;
        private static final int JOINED = 0x02;
        private static final int MIGRATION = 0x04;

        private final Map<FakeServer.Session, BlockingQueue<FakeServer.Received>> lines = new ConcurrentHashMap<>();
        private final Set<Long> cancelled = ConcurrentHashMap.newKeySet();

        /** What was read and when it was answered, in that order. */
        final List<String> log = new CopyOnWriteArrayList<>();

        /** The rows that are saved. */
        final List<String> saved = new CopyOnWriteArrayList<>();

        /** The transactions begun, in order. */
        final List<UUID> begun = new CopyOnWriteArrayList<>();

        /** Told of each statement once it was read, before it is answered. */
        volatile Consumer<String> onRead = mql -> {};

        /** The {@code COMMIT}, counted from 1, under which the stream ends once it saved its rows; none when 0. */
        volatile int lostCommit;

        /** Whether a {@code COMMIT} loses a conflict, its answer written with the one of the {@code BEGIN} behind it. */
        volatile boolean conflict;

        /** Whether a {@code COMMIT} that succeeds is answered so. */
        volatile boolean together;

        @Override
        public void handle(FakeServer.Session session, int opcode, byte[] body) {
            switch (opcode) {
                case Frames.EXECUTE_MQL, Frames.RESET_SESSION -> {
                    FakeServer.Received request = new FakeServer.Received(opcode, body);
                    String mql = opcode == Frames.EXECUTE_MQL ? request.mql() : "(reset)";
                    log.add(mql);
                    lines.computeIfAbsent(session, this::serve).add(request);
                    onRead.accept(mql);
                }
                case Frames.CANCEL_REQUEST -> cancelled.add(Bytes.i32(body, 0) & 0xFFFF_FFFFL);
                default -> {}
            }
        }

        private BlockingQueue<FakeServer.Received> serve(FakeServer.Session session) {
            BlockingQueue<FakeServer.Received> line = new LinkedBlockingQueue<>();
            Thread.ofVirtual().start(() -> {
                try {
                    answer(session, line);
                } catch (IOException | InterruptedException left) {
                    // The client left.
                }
            });
            return line;
        }

        private void answer(FakeServer.Session session, BlockingQueue<FakeServer.Received> line)
                throws IOException, InterruptedException {
            int state = 0;
            boolean aborted = false;
            int commits = 0;
            List<String> rows = new ArrayList<>();
            while (true) {
                FakeServer.Received request = line.take();
                long id = request.requestId();
                Thread.sleep(60);
                if (request.opcode() == Frames.RESET_SESSION) {
                    state = 0;
                    rows.clear();
                    session.send(FakeServer.resetOk(id));
                    continue;
                }
                String mql = request.mql();
                byte[] answer;
                switch (mql.split(" ", -1)[0]) {
                    case "BEGIN" -> {
                        if ((state & (TRANSACTION | MIGRATION)) != 0) {
                            answer = FakeServer.error(id, ErrorClass.USER, "INVALID_TRANSACTION_STATE", state);
                            break;
                        }
                        aborted = false;
                        rows.clear();
                        if (mql.startsWith("BEGIN MIGRATION")) {
                            state = MIGRATION;
                            answer = FakeServer.mqlOk(id, state, 2, 0);
                        } else {
                            state = TRANSACTION;
                            UUID transaction = UUID.randomUUID();
                            begun.add(transaction);
                            answer = FakeServer.mqlOk(id, state, 2, 0, transaction, null, 0);
                        }
                    }
                    case "JOIN" -> {
                        state = JOINED;
                        answer = FakeServer.mqlOk(id, state, 2, 0, UUID.randomUUID(), null, 0);
                    }
                    case "COMMIT" -> {
                        commits++;
                        if (conflict || together) {
                            byte[] ended = conflict
                                    ? FakeServer.error(id, ErrorClass.CONFLICT, "TX_CONFLICT_FWW", 0)
                                    : FakeServer.mqlOk(id, 0, 2, 0);
                            saved.addAll(conflict ? List.of() : rows);
                            conflict = false;
                            together = false;
                            rows.clear();
                            state = TRANSACTION;
                            UUID behind = UUID.randomUUID();
                            begun.add(behind);
                            long next = line.take().requestId();
                            byte[] began = FakeServer.mqlOk(next, state, 2, 0, behind, null, 0);
                            byte[] both = Arrays.copyOf(ended, ended.length + began.length);
                            System.arraycopy(began, 0, both, ended.length, began.length);
                            session.send(both);
                            continue;
                        }
                        if ((state & (TRANSACTION | MIGRATION)) == 0) {
                            answer = FakeServer.error(id, ErrorClass.USER, "INVALID_TRANSACTION_STATE", state);
                        } else if (aborted) {
                            state = 0;
                            answer = FakeServer.error(id, ErrorClass.USER, "TX_ABORTED", state);
                        } else {
                            state = 0;
                            saved.addAll(rows);
                            answer = FakeServer.mqlOk(id, state, 2, 0);
                        }
                        rows.clear();
                        if (commits == lostCommit) {
                            session.endStream();
                            return;
                        }
                    }
                    case "ROLLBACK", "ABORT" -> {
                        state = 0;
                        rows.clear();
                        answer = FakeServer.mqlOk(id, state, 2, 0);
                    }
                    case "INSERT" -> {
                        (state == 0 ? saved : rows).add(mql.substring("INSERT ".length()));
                        answer = FakeServer.mqlOk(id, state, 1, 1);
                    }
                    case "FAILS" -> answer = FakeServer.error(id, ErrorClass.CONFLICT, "READ_FAILED", state);
                    case "WAIT" -> {
                        while (!cancelled.contains(id)) {
                            Thread.sleep(5);
                        }
                        aborted = true;
                        answer = FakeServer.error(id, ErrorClass.CANCELLATION, "CANCELLED", state);
                    }
                    case "LOST" -> {
                        session.endStream();
                        return;
                    }
                    case "SILENT" -> {
                        (state == 0 ? saved : rows).add(mql.substring("SILENT ".length()));
                        return;
                    }
                    default -> answer = FakeServer.mqlOk(id, state, 2, 0);
                }
                log.add(ANSWER);
                session.send(answer);
            }
        }
    }

    private static List<Statement> statements(String list) {
        return Stream.of(list.split(", ", -1)).map(Statement::of).toList();
    }

    /** These statements, of which each tells before it is handed out, once the batch began. */
    private static List<Statement> telling(Ledger ledger, String list, IntConsumer handing) {
        List<Statement> statements = statements(list);
        return new AbstractList<>() {
            @Override
            public Statement get(int index) {
                if (!ledger.begun.isEmpty()) {
                    handing.accept(index);
                }
                return statements.get(index);
            }

            @Override
            public int size() {
                return statements.size();
            }
        };
    }

    /** What the server read, each statement answered before the next. */
    private static List<String> oneByOne(String list) {
        return Stream.of(list.split(", ", -1))
                .flatMap(mql -> Stream.of(mql, ANSWER))
                .toList();
    }

    /** Options whose handle is cancelled once the server read this statement, which it then answers in its time. */
    private static BatchOptions cancelledAt(Ledger ledger, String statement) {
        CancelHandle handle = new CancelHandle();
        ledger.onRead = mql -> {
            if (mql.equals(statement)) {
                handle.cancel();
            }
        };
        return BatchOptions.none().cancelHandle(handle);
    }

    /** What stands between two statements that end or begin a transaction is one piece, and each of those one by itself. */
    @ParameterizedTest
    @CsvSource(delimiter = '|', textBlock = """
                    INSERT 1, INSERT 2, INSERT 3 | \
                    INSERT 1, INSERT 2, INSERT 3, (answer), (answer), (answer), COMMIT, (answer)
                    INSERT 1, INSERT 2, COMMIT, BEGIN TRANSACTION, INSERT 3, INSERT 4 | \
                    INSERT 1, INSERT 2, (answer), (answer), COMMIT, (answer), BEGIN TRANSACTION, (answer), \
                    INSERT 3, INSERT 4, (answer), (answer), COMMIT, (answer)
                    INSERT 1, INSERT 2, /*all*/commit, INSERT 3, INSERT 4 | \
                    INSERT 1, INSERT 2, (answer), (answer), /*all*/commit, (answer), \
                    INSERT 3, INSERT 4, (answer), (answer), COMMIT, (answer)
                    """)
    void onlyWhatWorksInsideATransactionIsWrittenBeforeTheAnswersInFrontOfIt(String batch, String log)
            throws Exception {
        // The server of this test reads no comment, so what it answers in the last case still reports the transaction.
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            List<Statement> statements = statements(batch);
            assertEquals(statements.size(), connection.batch(statements).size());
            assertEquals("BEGIN TRANSACTION, (answer), " + log, String.join(", ", ledger.log));
        }
    }

    /**
     * Outside a transaction the session began each statement waits for the one before. A list whose last such statement ended
     * what the session held leaves nothing to commit, so the client sends no COMMIT of its own.
     */
    @ParameterizedTest
    @CsvSource(delimiter = '|', textBlock = """
                    INSERT 1, COMMIT                                                            | 1
                    INSERT 1, ROLLBACK                                                          | ''
                    INSERT 1, COMMIT, INSERT 2, INSERT 3                                        | 1 2 3
                    INSERT 1, ROLLBACK, INSERT 2, INSERT 3                                      | 2 3
                    INSERT 1, COMMIT, BEGIN MIGRATION 0, CREATE A, CREATE B, COMMIT MIGRATION   | 1
                    INSERT 1, COMMIT, BEGIN MIGRATION 0, CREATE A, ABORT MIGRATION              | 1
                    INSERT 1, COMMIT, BEGIN TRANSACTION, INSERT 2, ROLLBACK, INSERT 3, INSERT 4 | 1 3 4
                    """)
    void outsideATransactionStatementsGoOneByOneAndAListThatEndedItsOwnSendsNoLastCommit(String batch, String saved)
            throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            List<Statement> statements = statements(batch);
            assertEquals(statements.size(), connection.batch(statements).size());
            assertEquals(oneByOne("BEGIN TRANSACTION, " + batch), ledger.log);
            assertEquals(saved, String.join(" ", ledger.saved));
        }
    }

    /** In a transaction the session only joined nothing is pipelined either, and the client's COMMIT is sent as ever. */
    @Test
    void inAJoinedTransactionStatementsGoOneByOneToo() throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            String batch = "ROLLBACK, JOIN TRANSACTION, INSERT 1, INSERT 2";
            BatchException stopped = assertThrows(BatchException.class, () -> connection.batch(statements(batch)));
            assertEquals(4, stopped.index());
            assertEquals(oneByOne("BEGIN TRANSACTION, " + batch + ", COMMIT"), ledger.log);
        }
    }

    /** A failed read leaves a transaction to commit, so nothing that ends one may stand behind it unanswered. */
    @ParameterizedTest
    @CsvSource(delimiter = '|', textBlock = """
                    INSERT 1, FAILS, COMMIT                                        | 1 | ''
                    INSERT 1, FAILS, COMMIT, BEGIN TRANSACTION, INSERT 2           | 1 | ''
                    FAILS, ROLLBACK, BEGIN TRANSACTION, INSERT 1, COMMIT           | 0 | ''
                    INSERT 1, COMMIT, FAILS, INSERT 2                              | 2 | 1
                    INSERT 1, COMMIT, BEGIN TRANSACTION, FAILS, ROLLBACK, INSERT 2 | 3 | 1
                    """)
    void nothingRunsBehindAStatementThatFails(String batch, int index, String saved) throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            BatchException stopped = assertThrows(BatchException.class, () -> connection.batch(statements(batch)));
            assertEquals(index, stopped.index());
            assertEquals(index, stopped.outcomes().size());
            assertEquals("READ_FAILED", ((ServerException) stopped.failure()).code());
            assertEquals(saved, String.join(" ", ledger.saved));
            assertTrue(connection.isOpen());
            assertTrue(connection.sessionState().isEmpty(), "what the session held is rolled back");
        }
    }

    /**
     * Once a COMMIT of the list, or a statement outside a transaction, saved something, a batch that stops says how far it
     * came, whatever stopped it, and is no failure to run again.
     */
    @ParameterizedTest
    @CsvSource(delimiter = '|', textBlock = """
                    handle    | INSERT 1, COMMIT, WAIT
                    handle    | INSERT 1, COMMIT, BEGIN TRANSACTION, INSERT 2, WAIT
                    handle    | ROLLBACK, INSERT 1, WAIT
                    timeout   | INSERT 1, COMMIT, WAIT
                    timeout   | INSERT 1, COMMIT, BEGIN TRANSACTION, INSERT 2, WAIT
                    interrupt | INSERT 1, COMMIT, WAIT
                    interrupt | INSERT 1, COMMIT, BEGIN TRANSACTION, INSERT 2, WAIT
                    close     | INSERT 1, COMMIT, WAIT
                    end       | INSERT 1, COMMIT, LOST
                    end       | INSERT 1, COMMIT, BEGIN TRANSACTION, INSERT 2, LOST
                    error     | INSERT 1, COMMIT, BEGIN TRANSACTION, INSERT 2, FAILS
                    """)
    void aBatchThatStopsOnceItSavedSomethingSaysHowFarItCame(String by, String batch) throws Exception {
        Ledger ledger = new Ledger();
        CancelHandle handle = new CancelHandle();
        Thread caller = Thread.currentThread();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            ledger.onRead = mql -> {
                if (mql.equals("WAIT")) {
                    switch (by) {
                        case "handle" -> handle.cancel();
                        case "interrupt" -> caller.interrupt();
                        case "close" -> Thread.ofVirtual().start(connection::close);
                        default -> {}
                    }
                }
            };
            BatchOptions options = BatchOptions.none().cancelHandle(handle);
            BatchException stopped = assertThrows(
                    BatchException.class,
                    () -> connection.batch(
                            statements(batch),
                            by.equals("timeout") ? options.timeout(Duration.ofSeconds(1)) : options));
            assertEquals(by.equals("interrupt"), Thread.interrupted(), "an interrupt stays set");
            int index = statements(batch).size() - 1;
            assertEquals(index, stopped.index());
            assertEquals(index, stopped.outcomes().size());
            Class<? extends MnemicException> kind = switch (by) {
                case "timeout" -> RequestTimeoutException.class;
                case "handle", "interrupt" -> CancelledException.class;
                case "error" -> ServerException.class;
                default -> ConnectionException.class;
            };
            assertInstanceOf(kind, stopped.failure());
            assertFalse(RetryPolicy.attempts(5).retries(stopped));
            assertEquals(List.of("1"), ledger.saved);
        } finally {
            Thread.interrupted();
        }
    }

    /** Without such a success a cancelled batch is the cancellation, since nothing took effect. */
    @ParameterizedTest
    @CsvSource(delimiter = '|', textBlock = """
                    INSERT 1, WAIT, COMMIT
                    INSERT 1, ROLLBACK, WAIT
                    INSERT 1, ROLLBACK, BEGIN TRANSACTION, INSERT 2, WAIT, COMMIT
                    """)
    void aBatchCancelledBeforeItSavedAnythingIsTheCancellation(String batch) throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            assertThrows(
                    CancelledException.class, () -> connection.batch(statements(batch), cancelledAt(ledger, "WAIT")));
            assertTrue(ledger.saved.isEmpty());
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    /** A connection whose caller waits no longer than this for the answer of what it cancelled. */
    private static Connection impatient(FakeServer server) {
        return Mnemic.connect(
                server.url("shop"),
                ConnectionOptions.builder()
                        .cancellationGrace(Duration.ofMillis(100))
                        .build());
    }

    /** Options that stop a batch once the server read a statement that begins with {@code SILENT}. */
    private static BatchOptions stoppedAtSilence(Ledger ledger, String by) {
        CancelHandle handle = new CancelHandle();
        if (by.equals("timeout")) {
            return BatchOptions.none().timeout(Duration.ofMillis(800));
        }
        ledger.onRead = mql -> {
            if (mql.startsWith("SILENT")) {
                handle.cancel();
            }
        };
        return BatchOptions.none().cancelHandle(handle);
    }

    /**
     * A statement with no transaction of the batch's around it saves by itself, so one the caller stopped and that got no
     * answer may be saved, which the cancellation or the timeout alone would hide.
     */
    @ParameterizedTest
    @CsvSource(delimiter = '|', textBlock = """
                    handle  | INSERT 1, ROLLBACK, SILENT 2              | 2
                    timeout | INSERT 1, ROLLBACK, SILENT 2              | 2
                    handle  | INSERT 1, COMMIT, SILENT 2                | 1 2
                    timeout | INSERT 1, COMMIT, SILENT 2                | 1 2
                    handle  | COMMIT, JOIN TRANSACTION, SILENT 2        | ''
                    """)
    void aStoppedBatchWhoseStatementMayBeSavedSaysSo(String by, String batch, String saved) throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = impatient(server)) {
            BatchException stopped = assertThrows(
                    BatchException.class, () -> connection.batch(statements(batch), stoppedAtSilence(ledger, by)));
            assertEquals(2, stopped.index());
            assertEquals(2, stopped.outcomes().size());
            assertEquals(
                    RequestOutcome.UNKNOWN,
                    assertInstanceOf(ConnectionException.class, stopped.failure())
                            .outcome());
            assertFalse(RetryPolicy.attempts(5).retries(stopped));
            assertEquals(saved, String.join(" ", ledger.saved));
        }
    }

    /** What the batch's own transaction holds ends with the connection, so a statement of it with no answer is not saved. */
    @ParameterizedTest
    @CsvSource(delimiter = '|', textBlock = """
                    handle  | INSERT 1, SILENT 2
                    timeout | INSERT 1, SILENT 2
                    handle  | INSERT 1, ROLLBACK, BEGIN TRANSACTION, SILENT 2
                    timeout | INSERT 1, ROLLBACK, BEGIN TRANSACTION, SILENT 2
                    handle  | INSERT 1, ROLLBACK, BEGIN MIGRATION 1, SILENT 2
                    """)
    void aStoppedBatchWhoseTransactionEndsWithTheConnectionIsTheCancellation(String by, String batch) throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = impatient(server)) {
            CancelledException stopped = assertThrows(
                    CancelledException.class, () -> connection.batch(statements(batch), stoppedAtSilence(ledger, by)));
            assertEquals(by.equals("timeout"), stopped instanceof RequestTimeoutException);
            assertTrue(ledger.saved.isEmpty());
        }
    }

    /** The same behind a COMMIT of the list, whose batch says how far it came with the cancellation as its failure. */
    @Test
    void aStoppedBatchThatSavedSomethingHoldsTheCancellationOfItsNextTransaction() throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = impatient(server)) {
            BatchException stopped = assertThrows(
                    BatchException.class,
                    () -> connection.batch(
                            statements("INSERT 1, COMMIT, BEGIN TRANSACTION, SILENT 2"),
                            stoppedAtSilence(ledger, "handle")));
            assertEquals(3, stopped.index());
            assertInstanceOf(CancelledException.class, stopped.failure());
            assertEquals(List.of("1"), ledger.saved);
        }
    }

    /**
     * An interrupt under the last statement, whose answer still comes, keeps the batch's COMMIT from being written. Nothing
     * is saved, so the batch is the cancellation.
     */
    @Test
    void aBatchInterruptedBeforeItsCommitIsWrittenIsTheCancellation() throws Exception {
        Ledger ledger = new Ledger();
        Thread caller = Thread.currentThread();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            ledger.onRead = mql -> {
                if (mql.equals("INSERT 2")) {
                    caller.interrupt();
                }
            };
            CancelledException stopped =
                    assertThrows(CancelledException.class, () -> connection.batch(statements("INSERT 1, INSERT 2")));
            assertTrue(Thread.interrupted(), "an interrupt stays set");
            assertTrue(stopped.getMessage().contains("nothing it sent committed"), stopped.getMessage());
            assertTrue(ledger.log.contains("ROLLBACK"), ledger.log.toString());
            assertFalse(ledger.log.contains("COMMIT"), ledger.log.toString());
            assertEquals(List.of(), ledger.saved);
        } finally {
            Thread.interrupted();
        }
    }

    /** Behind a COMMIT of the list another thread may begin, and the batch that stops later rolls back only its own. */
    @ParameterizedTest
    @CsvSource({"FAILS", "WAIT"})
    void aBatchThatStopsLeavesTheTransactionAnotherThreadBeganBehindItsCommit(String last) throws Exception {
        Ledger ledger = new Ledger();
        CancelHandle handle = new CancelHandle();
        CompletableFuture<Transaction> other = new CompletableFuture<>();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            ledger.onRead = mql -> {
                if (mql.equals("COMMIT") && !other.isDone()) {
                    Thread.ofVirtual().start(() -> other.complete(connection.begin()));
                } else if (mql.equals("WAIT")) {
                    handle.cancel();
                }
            };
            assertThrows(
                    BatchException.class,
                    () -> connection.batch(
                            statements("INSERT 1, COMMIT, " + last),
                            BatchOptions.none().cancelHandle(handle)));
            Transaction transaction = other.get(10, TimeUnit.SECONDS);
            assertFalse(ledger.log.contains("ROLLBACK"), ledger.log.toString());
            if (last.equals("FAILS")) {
                transaction.execute("INSERT 2");
                transaction.commit();
                assertEquals(List.of("1", "2"), ledger.saved);
            }
        }
    }

    /** What another thread begins once the server read the list's COMMIT, whose answer comes in one write with the BEGIN's. */
    private static CompletableFuture<Transaction> begunBehindTheCommit(
            Ledger ledger, Connection connection, Consumer<String> then) {
        CompletableFuture<Transaction> other = new CompletableFuture<>();
        ledger.together = true;
        ledger.onRead = mql -> {
            if (mql.equals("COMMIT") && ledger.together) {
                Thread.ofVirtual().start(() -> other.complete(connection.begin()));
            }
            then.accept(mql);
        };
        return other;
    }

    /**
     * A list that ended its transaction itself is done with its last statement, also when that ran in a transaction another
     * thread began behind the COMMIT: the state in its answer speaks of the other's, which no COMMIT of the batch may end.
     */
    @ParameterizedTest
    @CsvSource(
            delimiter = '|',
            value = {"INSERT 1, INSERT 2, COMMIT", "INSERT 1, COMMIT, INSERT 2", "INSERT 1, COMMIT, OK, INSERT 2"})
    void aBatchThatEndedItselfNeverCommitsWhatAnotherThreadBeganBehindIt(String batch) throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            CompletableFuture<Transaction> other = begunBehindTheCommit(ledger, connection, mql -> {});
            assertEquals(
                    statements(batch).size(),
                    connection.batch(statements(batch)).size());
            Transaction transaction = other.get(10, TimeUnit.SECONDS);
            assertEquals(1, ledger.log.stream().filter("COMMIT"::equals).count(), ledger.log.toString());
            assertFalse(ledger.log.contains("ROLLBACK"), ledger.log.toString());
            transaction.execute("INSERT 3");
            transaction.commit();
            assertEquals(List.of("1", "2", "3"), ledger.saved);
        }
    }

    /** The list's own BEGIN is refused while another thread's transaction is open, so nothing is ended for it. */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void aBatchWhoseBeginIsRefusedLeavesTheTransactionInItsWay(boolean stopped) throws Exception {
        Ledger ledger = new Ledger();
        CancelHandle handle = new CancelHandle();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            CompletableFuture<Transaction> other = begunBehindTheCommit(ledger, connection, mql -> {
                if (stopped && mql.equals("BEGIN TRANSACTION ISOLATION SNAPSHOT")) {
                    handle.cancel();
                }
            });
            BatchException refused = assertThrows(
                    BatchException.class,
                    () -> connection.batch(
                            statements("INSERT 1, COMMIT, BEGIN TRANSACTION ISOLATION SNAPSHOT, INSERT 2"),
                            BatchOptions.none().cancelHandle(handle)));
            assertEquals(2, refused.index());
            assertEquals(stopped, refused.failure() instanceof CancelledException);
            Transaction transaction = other.get(10, TimeUnit.SECONDS);
            assertFalse(ledger.log.contains("ROLLBACK"), ledger.log.toString());
            transaction.execute("INSERT 3");
            transaction.commit();
            assertEquals(List.of("1", "3"), ledger.saved);
        }
    }

    /** In a transaction another thread began, which may end it at any time, the batch's statements go one by one. */
    @Test
    void inTheTransactionOfAnotherThreadNothingRunsBehindAStatementThatFails() throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            CompletableFuture<Transaction> other = begunBehindTheCommit(ledger, connection, mql -> {});
            BatchException failed = assertThrows(
                    BatchException.class,
                    () -> connection.batch(statements("INSERT 1, COMMIT, INSERT 2, FAILS, INSERT 4")));
            assertEquals(3, failed.index());
            other.get(10, TimeUnit.SECONDS).commit();
            assertFalse(ledger.log.contains("INSERT 4"), ledger.log.toString());
            assertEquals(List.of("1", "2"), ledger.saved);
        }
    }

    /** That thread may have committed it under a statement with no answer, which may be saved then. */
    @Test
    void aStoppedStatementInTheTransactionOfAnotherThreadMayBeSaved() throws Exception {
        Ledger ledger = new Ledger();
        CancelHandle handle = new CancelHandle();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = impatient(server)) {
            CompletableFuture<Transaction> other = begunBehindTheCommit(ledger, connection, mql -> {
                if (mql.equals("SILENT 3")) {
                    handle.cancel();
                }
            });
            BatchException stopped = assertThrows(
                    BatchException.class,
                    () -> connection.batch(
                            statements("INSERT 1, COMMIT, INSERT 2, SILENT 3"),
                            BatchOptions.none().cancelHandle(handle)));
            assertEquals(3, stopped.index());
            assertTrue(other.isDone(), "the statement ran in the other's transaction");
            assertEquals(
                    RequestOutcome.UNKNOWN,
                    assertInstanceOf(ConnectionException.class, stopped.failure())
                            .outcome());
        }
    }

    /** A COMMIT that lost a conflict ended its transaction, so the one the session holds then is another thread's. */
    @ParameterizedTest
    @CsvSource({"transaction", "batch"})
    void aRefusedCommitLeavesTheTransactionAnotherThreadBeganBehindIt(String what) throws Exception {
        Ledger ledger = new Ledger();
        ledger.conflict = true;
        CompletableFuture<Transaction> other = new CompletableFuture<>();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            ledger.onRead = mql -> {
                if (mql.equals("COMMIT") && !other.isDone()) {
                    Thread.ofVirtual().start(() -> other.complete(connection.begin()));
                }
            };
            if (what.equals("batch")) {
                assertThrows(BatchException.class, () -> connection.batch(statements("INSERT 1")));
            } else {
                Transaction refused = connection.begin();
                refused.execute("INSERT 1");
                assertThrows(ServerException.class, refused::commit);
            }
            Transaction transaction = other.get(10, TimeUnit.SECONDS);
            transaction.execute("INSERT 2");
            transaction.commit();
            assertFalse(ledger.log.contains("ROLLBACK"), ledger.log.toString());
            assertEquals(List.of("2"), ledger.saved);
        }
    }

    /** An interrupt that comes before the BEGIN was written stops a batch that sent nothing. */
    @Test
    void aBatchInterruptedBeforeItsBeginIsWrittenIsTheCancellation() throws Exception {
        Ledger ledger = new Ledger();
        List<Statement> interrupting = new AbstractList<>() {
            @Override
            public Statement get(int index) {
                return Statement.of("INSERT 1");
            }

            @Override
            public int size() {
                return 1;
            }

            @Override
            public Stream<Statement> stream() {
                // The batch was checked by now, and nothing of it is sent yet.
                Thread.currentThread().interrupt();
                return super.stream();
            }
        };
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            CancelledException stopped = assertThrows(CancelledException.class, () -> connection.batch(interrupting));
            assertTrue(Thread.interrupted(), "an interrupt stays set");
            assertInstanceOf(InterruptedException.class, stopped.getCause());
            assertEquals(List.of(), ledger.log);
        } finally {
            Thread.interrupted();
        }
    }

    /** A COMMIT of the list that succeeds though its caller cancelled it counts, and nothing behind it is written. */
    @ParameterizedTest
    @CsvSource(delimiter = '|', textBlock = """
                    BEGIN TRANSACTION, INSERT 2
                    INSERT 2, INSERT 3
                    """)
    void aCommitOfTheListThatSucceedsThoughItWasCancelledCounts(String behind) throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            BatchException stopped = assertThrows(
                    BatchException.class,
                    () -> connection.batch(statements("INSERT 1, COMMIT, " + behind), cancelledAt(ledger, "COMMIT")));
            assertEquals(2, stopped.index());
            assertEquals(2, stopped.outcomes().size());
            assertInstanceOf(CancelledException.class, stopped.failure());
            assertEquals(oneByOne("BEGIN TRANSACTION, INSERT 1, COMMIT"), ledger.log);
            assertEquals(List.of("1"), ledger.saved);
        }
    }

    /** A cancellation that comes once nothing is left to do changes nothing, as under the client's own COMMIT. */
    @Test
    void aBatchWhoseListEndedItIsDoneThoughItIsCancelledThen() throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            assertEquals(
                    2,
                    connection
                            .batch(statements("INSERT 1, COMMIT"), cancelledAt(ledger, "COMMIT"))
                            .size());
            assertEquals(List.of("1"), ledger.saved);
        }
    }

    /** Stopped behind its last statement, whose transaction the client has yet to commit, a batch stops at its COMMIT. */
    @Test
    void aBatchStoppedInFrontOfItsLastCommitSaysThatOneOfTheListCommitted() throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            BatchException stopped = assertThrows(
                    BatchException.class,
                    () -> connection.batch(
                            statements("INSERT 1, COMMIT, BEGIN TRANSACTION, INSERT 2"),
                            cancelledAt(ledger, "INSERT 2")));
            assertEquals(4, stopped.index());
            assertEquals(4, stopped.outcomes().size());
            assertInstanceOf(CancelledException.class, stopped.failure());
            assertEquals(List.of("1"), ledger.saved);
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    /** A stop that finds a statement on its way, checked and not yet noted, reaches it too. */
    @Test
    void aStatementOnItsWayWhenTheBatchIsStoppedIsCancelledToo() throws Exception {
        Ledger ledger = new Ledger();
        CancelHandle handle = new CancelHandle();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            List<Statement> batch = telling(ledger, "INSERT 1, ROLLBACK, WAIT", index -> {
                if (index == 2) {
                    handle.cancel();
                }
            });
            assertThrows(
                    CancelledException.class,
                    () -> connection.batch(batch, BatchOptions.none().cancelHandle(handle)));
            assertTrue(connection.isOpen());
        }
    }

    /** An interrupt refuses the next statement unwritten; the answers of those before it are read and handed over. */
    @Test
    void anInterruptBetweenTwoStatementsLosesNoAnswer() throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            List<Statement> batch =
                    telling(ledger, "INSERT 1, COMMIT, BEGIN TRANSACTION, INSERT 2, INSERT 3", index -> {
                        if (index == 4) {
                            Thread.currentThread().interrupt();
                        }
                    });
            BatchException stopped = assertThrows(BatchException.class, () -> connection.batch(batch));
            assertTrue(Thread.interrupted(), "the interrupt stays set");
            assertEquals(4, stopped.index());
            assertEquals(4, stopped.outcomes().size());
            assertInstanceOf(CancelledException.class, stopped.failure());
            assertEquals(List.of("1"), ledger.saved);
            assertTrue(connection.sessionState().isEmpty());
        } finally {
            Thread.interrupted();
        }
    }

    /** A lease given back while its batch runs ends the batch, which says how far it came once it saved something. */
    @ParameterizedTest
    @CsvSource({"0, false", "2, true", "4, true"})
    void aLeaseGivenBackEndsItsBatchWhichKeepsItsAnswersOnceItSavedSomething(int before, boolean told)
            throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            Connection lease = pool.acquire();
            List<Statement> batch = telling(ledger, "INSERT 1, COMMIT, BEGIN TRANSACTION, INSERT 2, COMMIT", index -> {
                if (index == before) {
                    lease.close();
                }
            });
            RuntimeException failure = assertThrows(RuntimeException.class, () -> lease.batch(batch));
            if (!told) {
                assertInstanceOf(IllegalStateException.class, failure);
                return;
            }
            BatchException stopped = assertInstanceOf(BatchException.class, failure);
            assertEquals(before, stopped.index());
            assertEquals(before, stopped.outcomes().size());
            assertInstanceOf(IllegalStateException.class, stopped.failure().getCause());
            assertEquals(List.of("1"), ledger.saved);
        }
    }

    /** A migration the list began holds the session as a transaction does, so a batch that stops in it aborts it. */
    @Test
    void aBatchStoppedInAMigrationRollsItBack() throws Exception {
        Ledger ledger = new Ledger();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            BatchException stopped = assertThrows(
                    BatchException.class,
                    () -> connection.batch(
                            statements("COMMIT, BEGIN MIGRATION 0, CREATE A"),
                            cancelledAt(ledger, "BEGIN MIGRATION 0")));
            assertEquals(2, stopped.index());
            assertEquals(oneByOne("BEGIN TRANSACTION, COMMIT, BEGIN MIGRATION 0, ROLLBACK"), ledger.log);
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    /**
     * The statements of a transaction begun by hand may end it and begin another. A COMMIT in doubt is named by the one it was
     * sent into, and by none when the session holds none.
     */
    @ParameterizedTest
    @CsvSource({"true", "false"})
    void aTransactionBegunByHandNamesTheOneItsCommitWasSentInto(boolean another) throws Exception {
        Ledger ledger = new Ledger();
        ledger.lostCommit = 2;
        ConnectionOptions asking =
                ConnectionOptions.builder().reportUnknownCommitOutcomes(true).build();
        try (FakeServer server = new FakeServer(ledger);
                Connection connection = Mnemic.connect(server.url("shop"), asking)) {
            Transaction transaction = connection.begin();
            transaction.execute("INSERT 1");
            transaction.execute("COMMIT");
            if (another) {
                transaction.execute("BEGIN TRANSACTION");
                transaction.execute("INSERT 2");
            }
            MnemicException failure = assertThrows(MnemicException.class, transaction::commit);
            if (another) {
                TransactionOutcomeUnknownException unknown =
                        assertInstanceOf(TransactionOutcomeUnknownException.class, failure);
                assertEquals(ledger.begun.get(1), unknown.transactionId());
            } else {
                assertEquals(
                        RequestOutcome.UNKNOWN,
                        assertInstanceOf(ConnectionException.class, failure).outcome());
            }
        }
    }
}
