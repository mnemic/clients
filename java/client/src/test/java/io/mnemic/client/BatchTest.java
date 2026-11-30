// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.Test;

/** Batches by the requests page's recipe, against the scripted engine. */
class BatchTest {
    private static List<Statement> inserts(int count) {
        List<Statement> statements = new ArrayList<>();
        for (int index = 0; index < count; index++) {
            statements.add(Statement.of("INSERT INTO [S].[T] ([Id]: " + index + ")"));
        }
        return statements;
    }

    @Test
    void aBatchBeginsSendsEveryStatementAndCommits() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            List<Outcome> outcomes = connection.batch(inserts(100));
            assertEquals(100, outcomes.size());
            assertTrue(outcomes.stream().allMatch(outcome -> outcome.affectedCount() == 1));
            assertEquals("BEGIN TRANSACTION", engine.statements.get(0));
            assertEquals("COMMIT", engine.statements.get(engine.statements.size() - 1));
            assertEquals(102, engine.statements.size());
            assertTrue(connection.batch(List.of()).isEmpty());
        }
    }

    @Test
    void theFirstFailureCancelsTheRestAndRollsBack() throws Exception {
        FakeEngine engine = new FakeEngine();
        List<Statement> statements = new ArrayList<>(inserts(3));
        statements.add(Statement.of("FAIL User UNIQUE_VIOLATION"));
        statements.add(Statement.of("HANG"));
        statements.addAll(inserts(80));
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            BatchException stopped = assertThrows(BatchException.class, () -> connection.batch(statements));
            assertEquals(3, stopped.index());
            assertEquals(3, stopped.outcomes().size());
            assertEquals("UNIQUE_VIOLATION", ((ServerException) stopped.failure()).code());
            assertEquals("ROLLBACK", engine.statements.get(engine.statements.size() - 1));
            assertFalse(engine.statements.contains("COMMIT"));
            assertTrue(server.readSoFar(Frames.CANCEL_REQUEST).size() >= 1, "the written statements are cancelled");
            // Of the 86 statements only those the window let out were written: the four answered before the failure
            // was read, then a full window of 64. The rest were withdrawn and never reached the server.
            long written = server.readSoFar(Frames.EXECUTE_MQL).size();
            assertTrue(written <= 1 + 4 + 64 + 1, "written " + written);
            assertTrue(server.readSoFar(Frames.EXECUTE_MQL).stream()
                    .noneMatch(frame -> frame.mql().equals("INSERT INTO [S].[T] ([Id]: 79)")));
            assertTrue(connection.isOpen());
            assertEquals(1, connection.execute("INSERT INTO [S].[T] ([Id]: 9)").affectedCount());
        }
    }

    @Test
    void aRefusedBeginIsIndexMinusOneAndARefusedCommitTheStatementCount() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            connection.execute("BEGIN TRANSACTION");
            BatchException begin = assertThrows(BatchException.class, () -> connection.batch(inserts(2)));
            assertEquals(-1, begin.index());
            connection.execute("ROLLBACK");
            engine.commitConflicts.set(1);
            BatchException commit = assertThrows(BatchException.class, () -> connection.batch(inserts(2)));
            assertEquals(2, commit.index());
            assertEquals(2, commit.outcomes().size());
            assertEquals(ErrorClass.CONFLICT, ((ServerException) commit.failure()).errorClass());
        }
    }

    @Test
    void aCancelledOrTimedOutBatchCommitsNothingAndThrowsTheCancellation() throws Exception {
        FakeEngine engine = new FakeEngine();
        List<Statement> statements = List.of(Statement.of("INSERT INTO [S].[T] ([Id]: 1)"), Statement.of("HANG"));
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            assertThrows(
                    RequestTimeoutException.class,
                    () -> connection.batch(statements, BatchOptions.none().timeout(Duration.ofMillis(200))));
            CancelHandle handle = new CancelHandle();
            Thread.ofVirtual().start(() -> {
                try {
                    Thread.sleep(150);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
                handle.cancel();
            });
            CancelledException cancelled = assertThrows(
                    CancelledException.class,
                    () -> connection.batch(statements, BatchOptions.none().cancelHandle(handle)));
            assertFalse(cancelled instanceof RequestTimeoutException);
            assertFalse(engine.statements.contains("COMMIT"));
            assertEquals(
                    2,
                    engine.statements.stream()
                            .filter(text -> text.equals("ROLLBACK"))
                            .count());
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    @Test
    void aStatementTheClientCannotSendStopsTheBatchBeforeAnythingIsSent() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            List<Statement> statements = List.of(
                    Statement.of("INSERT INTO [S].[T] ([Id]: 1)"),
                    Statement.of(
                            "INSERT INTO [S].[T] ([At]: @at)",
                            java.util.Map.of("at", java.time.LocalDateTime.of(2024, 1, 1, 0, 0))));
            assertThrows(IllegalArgumentException.class, () -> connection.batch(statements));
            assertTrue(engine.statements.isEmpty());
        }
    }
}
