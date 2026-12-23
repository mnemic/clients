// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.ConnectRequest;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import io.mnemic.client.testing.Kit;
import java.util.List;
import java.util.Map;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;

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
                    0,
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
}
