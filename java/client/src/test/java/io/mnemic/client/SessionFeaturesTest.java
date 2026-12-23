// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.ConnectRequest;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import io.mnemic.client.testing.Kit;
import java.io.IOException;
import java.time.Duration;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.BiConsumer;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * What a connection asks its server for and gives it: session parameters from the URL and the options, the features whose
 * answers it reads, and what it makes of those answers.
 */
class SessionFeaturesTest {
    private static ConnectionOptions options(Consumer<ConnectionOptions.Builder> with) {
        ConnectionOptions.Builder builder = ConnectionOptions.builder();
        with.accept(builder);
        return builder.build();
    }

    // Session parameters at connect

    @Test
    void sessionParametersOfTheUrlAndTheOptionsGoTogetherInTheOrderOfTheirNames() throws Exception {
        ConnectionOptions options = options(
                with -> with.sessionParameter("Slow_Query_Threshold", "250ms").optionalSessionParameter("kit.p", "x"));
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(
                        server.url("kit") + "?set.slow_query_threshold=250ms&set.a=1",
                        options.toBuilder().build())) {
            assertTrue(connection.isOpen());
            ConnectRequest expected = new ConnectRequest(
                    "kit",
                    "app",
                    "s3cret",
                    List.of(
                            new SessionParameter("a", "1", false),
                            new SessionParameter("kit.p", "x", true),
                            new SessionParameter("Slow_Query_Threshold", "250ms", false)));
            assertEquals(
                    Kit.hex(Frames.connect(1, expected)),
                    Kit.hex(server.next(Frames.CONNECT_WITH_SESSION_PARAMETERS).body()));
        }
    }

    @Test
    void sessionParametersNoServerTakesAreRefusedBeforeASocketOpens() throws Exception {
        Map<String, Consumer<ConnectionOptions.Builder>> refused = Map.of(
                "another value than the URL's",
                with -> with.sessionParameter("SLOW_QUERY_THRESHOLD", "1s"),
                "the URL's value as optional",
                with -> with.optionalSessionParameter("slow_query_threshold", "250ms"),
                "a name twice",
                with -> with.sessionParameter("a", "1").sessionParameter("A", "1"),
                "more than fits the Connect",
                with -> List.of("b", "c", "d", "e").forEach(name -> with.sessionParameter(name, "v".repeat(4096))));
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            String url = server.url("kit") + "?set.slow_query_threshold=250ms";
            refused.forEach((what, with) -> {
                assertThrows(IllegalArgumentException.class, () -> Mnemic.connect(url, options(with)), what);
                assertThrows(
                        IllegalArgumentException.class,
                        () -> ConnectionPool.open(
                                url,
                                PoolOptions.builder().connection(options(with)).build()),
                        what);
            });
            assertEquals(0, server.sessionsAccepted());
        }
    }

    // The features a connection asks for

    @Test
    void aConnectionAsksForEveryFeatureItReadsAndForNoneWhereAServerOfTheFirstReleasesRefusesThem() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            server.refuseFeatures = true;
            try (Connection connection = Mnemic.connect(server.url("kit"))) {
                assertEquals(1, connection.execute("INSERT").affectedCount());
                ConnectRequest asking = new ConnectRequest("kit", "app", "s3cret", List.of());
                ConnectRequest plain = new ConnectRequest("kit", "app", "s3cret", 0, List.of());
                assertEquals(
                        List.of(Kit.hex(Frames.connect(1, asking)), Kit.hex(Frames.connect(2, plain))),
                        server.readSoFar(Frames.CONNECT).stream()
                                .map(frame -> Kit.hex(frame.body()))
                                .toList());
            }
        }
    }

    @ParameterizedTest
    @ValueSource(strings = {"Transient STATEMENT_DRAINED", "Transient CATALOG_PUBLICATION_RETRY", "END", "TERMINATE"})
    void whatStopsACancelledStatementWithoutAnOutcomeIsItsCancellation(String answer) throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.cancelAnswer = answer;
        Statement hang = Statement.of("HANG");
        RequestOptions soon =
                RequestOptions.builder().timeout(Duration.ofMillis(50)).build();
        try (FakeServer server = new FakeServer(engine)) {
            for (BiConsumer<Connection, Statement> run : List.<BiConsumer<Connection, Statement>>of(
                    (connection, statement) -> connection.execute(statement, soon),
                    (connection, statement) -> connection.query(statement, soon).close())) {
                try (Connection connection = Mnemic.connect(server.url("kit"))) {
                    RequestTimeoutException cancelled =
                            assertThrows(RequestTimeoutException.class, () -> run.accept(connection, hang));
                    assertTrue(cancelled.serverError().isPresent());
                }
            }
        }
    }

    @Test
    void aSessionAPluginEndedNamesItsReasonForTheStatementItMetAndEveryLaterOne() throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.script = SessionFeaturesTest::endSession;
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("kit"))) {
            for (int met = 0; met < 2; met++) {
                SessionEndedException ended =
                        assertThrows(SessionEndedException.class, () -> connection.execute("INSERT"));
                assertEquals("MAINTENANCE", ended.reason());
                assertEquals(ErrorClass.TRANSIENT, ended.errorClass());
                assertEquals("SESSION_ENDED", ended.code());
                assertTrue(ended.isRetryable());
            }
            assertFalse(connection.isOpen());
            assertEquals(1, engine.statements.size());
        }
    }

    @ParameterizedTest
    @ValueSource(strings = {"INSERT", "COMMIT", "BEGIN TRANSACTION"})
    void aTransactionRunsAgainOnANewConnectionWhereASessionAPluginEndedMetIt(String met) throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.script = (session, request, mql) ->
                session.number() == 1 && mql.equals(met) && endSession(session, request, mql);
        AtomicInteger runs = new AtomicInteger();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = ConnectionPool.open(server.url("kit"))) {
            pool.runTransaction(transaction -> {
                runs.incrementAndGet();
                return transaction.execute("INSERT");
            });
            assertEquals(met.startsWith("BEGIN") ? 1 : 2, runs.get());
            assertEquals(2, server.sessionsAccepted());
            assertEquals("COMMIT", engine.statements.getLast());
            assertEquals(met.equals("COMMIT") ? 2 : 1, Collections.frequency(engine.statements, "COMMIT"));
        }
    }

    // Statement answers

    /** Options whose handler records each answer it is told of, as text, and then fails. */
    private static ConnectionOptions recording(List<String> seen) {
        return options(with -> with.onStatementAnswered(answer -> {
            seen.add(answer.mql() + " " + answer.succeeded() + " " + answer.annotations());
            throw new IllegalStateException("The handler failed.");
        }));
    }

    @Test
    void aStatementsAnswerReachesTheApplicationWithItsValuesBeforeItsCallerSeesItEnd() throws Exception {
        List<String> seen = new CopyOnWriteArrayList<>();
        FakeEngine engine = new FakeEngine();
        engine.script = (session, request, mql) -> {
            long id = request.requestId();
            switch (mql) {
                case "FROM [A].[B]" ->
                    session.send(
                            FakeServer.schema(id), FakeServer.annotated(id, "rows"), FakeServer.resultEnd(id, false));
                case "INSERT 2" ->
                    session.send(
                            FakeServer.annotated(id, "refused"),
                            FakeServer.error(id, ErrorClass.USER, "UNIQUE_VIOLATION"));
                default -> {
                    return false;
                }
            }
            return true;
        };
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("kit"), recording(seen))) {
            connection.execute("FROM [A].[B]");
            assertEquals(List.of("FROM [A].[B] true {kit.note=rows}"), seen);
            connection.execute("INSERT 1");
            assertEquals("INSERT 1 true {}", seen.getLast());
            assertThrows(ServerException.class, () -> connection.execute("INSERT 2"));
            assertEquals("INSERT 2 false {kit.note=refused}", seen.getLast());
        }
    }

    @Test
    void everyStatementTheClientSendsIsToldOnceAndNeverAResetOneNeverSentOrOneNeverAnswered() throws Exception {
        List<String> seen = new CopyOnWriteArrayList<>();
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(server.url("kit"), recording(seen))) {
            connection.runTransaction(transaction -> transaction.execute("INSERT"));
            assertThrows(
                    BatchException.class,
                    () -> connection.batch(List.of(Statement.of("UPDATE"), Statement.of("FAIL User X"))));
            connection.subscribe("SUBSCRIBE TO [A].[B]").close();
            connection.reset();
            CancelHandle cancelled = new CancelHandle();
            cancelled.cancel();
            assertThrows(
                    CancelledException.class,
                    () -> connection.execute(
                            Statement.of("NEVER"),
                            RequestOptions.builder().cancelHandle(cancelled).build()));
            assertThrows(ConnectionException.class, () -> connection.execute("DROP"));
            assertThrows(ConnectionException.class, () -> connection.execute("AFTER"));
            assertEquals(
                    List.of(
                            "BEGIN TRANSACTION true {}",
                            "INSERT true {}",
                            "COMMIT true {}",
                            "BEGIN TRANSACTION true {}",
                            "UPDATE true {}",
                            "FAIL User X false {}",
                            "ROLLBACK true {}",
                            "SUBSCRIBE TO [A].[B] true {}",
                            "UNSUBSCRIBE @id true {}"),
                    seen);
        }
    }

    /** Ends the session for a plugin's reason, in place of the statement's answer, and the stream behind the notice. */
    private static boolean endSession(FakeServer.Session session, FakeServer.Received request, String mql)
            throws IOException {
        session.send(FakeServer.sessionEnded("MAINTENANCE"));
        session.endStream();
        return true;
    }
}
