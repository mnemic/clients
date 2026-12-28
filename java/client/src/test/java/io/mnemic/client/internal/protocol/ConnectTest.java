// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertThrows;

import io.mnemic.client.ErrorClass;
import io.mnemic.client.FaultCategory;
import io.mnemic.client.ProtocolException;
import io.mnemic.client.SessionEndedException;
import io.mnemic.client.SessionParameter;
import io.mnemic.client.testing.FakeServer;
import io.mnemic.client.testing.Kit;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.stream.IntStream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;

/**
 * The Connect a client sends: the features it asks for, the session parameters it gives and what goes in its place where
 * a server predates them; the answers it gets only when it asked for them; and what the client reads in an answer to a
 * cancelled request.
 */
class ConnectTest {
    private static final SessionParameter OPTIONAL = new SessionParameter("kit.p", "x", true);

    private static ConnectRequest shop(int features, SessionParameter... parameters) {
        return new ConnectRequest("shop", "app", "s3cret", features, List.of(parameters));
    }

    private static ConnectRequest shop(SessionParameter... parameters) {
        return shop(ConnectRequest.FEATURES_READ, parameters);
    }

    private static List<FrameReader.Frame> written(ClientProtocol core) {
        byte[] data = core.dataToSend();
        FrameReader reader = new FrameReader();
        reader.feed(data, 0, data.length);
        List<FrameReader.Frame> frames = new ArrayList<>();
        for (FrameReader.Frame frame = reader.next(); frame != null; frame = reader.next()) {
            frames.add(frame);
        }
        return frames;
    }

    /** A core whose Connect asked for these features and was answered. */
    private static ClientProtocol connected(int features) {
        ClientProtocol core = new ClientProtocol();
        core.receiveData(FakeServer.connectOk(core.connect(shop(features))));
        core.dataToSend();
        return core;
    }

    /** Sends a Connect, the first request, and answers it with a refusal of class User. */
    private static List<Event> refuse(ClientProtocol core, ConnectRequest connect, String code) {
        assertEquals(1, core.connect(connect));
        core.dataToSend();
        return core.receiveData(FakeServer.error(1, ErrorClass.USER, code));
    }

    @Test
    void goesAgainWithoutTheFeaturesAServerOfTheFirstReleasesRefusesAsMalformed() {
        ClientProtocol core = new ClientProtocol();
        assertEquals(List.of(new Event.ConnectRepeated(1, 2)), refuse(core, shop(), "MALFORMED_REQUEST"));
        List<FrameReader.Frame> again = written(core);
        assertEquals(1, again.size());
        assertEquals(Frames.CONNECT, again.get(0).opcode());
        assertEquals(
                "020000000100040073686f70030061707006007333637265" + "74",
                Kit.hex(again.get(0).body()));
        core.receiveData(FakeServer.connectOk(2));
        assertEquals(ClientProtocol.State.OPEN, core.state());
        assertEquals(0, core.features());
    }

    @Test
    void goesAgainWithoutOptionalParametersWhereTheirOpcodeIsUnknownAskingForTheSameFeatures() {
        ClientProtocol core = new ClientProtocol();
        core.connect(shop(OPTIONAL));
        core.execute("FROM [S].[T]", Map.of(), Frames.ExecuteOptions.NONE);
        assertEquals(
                Frames.CONNECT_WITH_SESSION_PARAMETERS, written(core).get(0).opcode());
        core.receiveData(FakeServer.error(1, ErrorClass.USER, "UNKNOWN_OPCODE"));
        List<FrameReader.Frame> again = written(core);
        assertEquals(Frames.CONNECT, again.get(0).opcode());
        assertEquals(
                "1f000000",
                Kit.hex(again.get(0).body()).substring(2 * (again.get(0).body().length - 4)));
        core.receiveData(FakeServer.error(2, ErrorClass.USER, "AUTHENTICATION_REQUIRED"));
        core.receiveData(FakeServer.connectOk(3));
        assertEquals(ConnectRequest.FEATURES_READ, core.features());
    }

    @Test
    void standsRefusedForARequiredParameterForAnyOtherCodeAndOnceItWentWithoutWhatWasRefused() {
        Map<ConnectRequest, String> refusals = Map.of(
                shop(OPTIONAL, new SessionParameter("kit.q", "y", false)), "UNKNOWN_OPCODE",
                shop(OPTIONAL), "MALFORMED_REQUEST",
                shop(), "AUTHENTICATION_FAILED",
                shop(0), "MALFORMED_REQUEST");
        refusals.forEach((connect, code) -> {
            ClientProtocol core = new ClientProtocol();
            List<Event> events = refuse(core, connect, code);
            assertEquals(
                    1, assertInstanceOf(Event.ErrorFrame.class, events.get(0)).requestId());
            assertFalse(core.hasDataToSend(), code);
        });
        ClientProtocol twice = new ClientProtocol();
        refuse(twice, shop(), "MALFORMED_REQUEST");
        List<Event> events = twice.receiveData(FakeServer.error(2, ErrorClass.USER, "MALFORMED_REQUEST"));
        assertEquals(2, assertInstanceOf(Event.ErrorFrame.class, events.get(0)).requestId());
    }

    @Test
    void sessionParametersGoInTheOrderOfTheirNamesWithoutRegardToCaseAnUnderscoreBehindTheLetters() {
        List<SessionParameter> given = List.of("b_a", "Bz", "b.a", "b1", "a").stream()
                .map(name -> new SessionParameter(name, "", false))
                .toList();
        assertEquals(
                List.of("a", "b.a", "b1", "Bz", "b_a"),
                ConnectRequest.ordered(given).stream()
                        .map(SessionParameter::name)
                        .toList());
    }

    @Test
    void refusesSessionParametersNoServerTakesBeforeAFrameExistsAndQuotesNoValue() {
        Map<String, List<SessionParameter>> refused = Map.of(
                "an empty name", List.of(new SessionParameter("", "hidden", false)),
                "a name of 128 bytes", List.of(new SessionParameter("n".repeat(128), "hidden", false)),
                "a hyphen in a name", List.of(new SessionParameter("a-b", "hidden", false)),
                "a value over 4,096 bytes", List.of(new SessionParameter("a", "hidden".repeat(700), false)),
                "a lone surrogate in a value", List.of(new SessionParameter("a", "hidden\uD800", false)),
                "a name twice", List.of(OPTIONAL, new SessionParameter("KIT.P", "hidden", false)),
                "65 parameters",
                        IntStream.range(0, 65)
                                .mapToObj(index -> new SessionParameter("p" + index, "hidden", false))
                                .toList());
        refused.forEach((what, parameters) -> {
            IllegalArgumentException refusal = assertThrows(
                    IllegalArgumentException.class,
                    () -> new ConnectRequest("shop", "app", "s3cret", parameters),
                    what);
            assertFalse(refusal.getMessage().contains("hidden"), what);
        });
    }

    @Test
    void faultsOnAnAnswerTheSessionDidNotAskFor() {
        Map<Integer, byte[]> unasked = Map.of(
                ConnectRequest.SESSION_ENDED, FakeServer.sessionEnded("MAINTENANCE"),
                ConnectRequest.STATEMENT_ANNOTATIONS, FakeServer.annotated(99, "annotated"));
        unasked.forEach((feature, frame) -> {
            ClientProtocol core = connected(ConnectRequest.FEATURES_READ & ~feature);
            core.receiveData(frame);
            assertEquals(
                    FaultCategory.BODY,
                    assertInstanceOf(ProtocolException.class, core.error()).category());
        });
    }

    @Test
    void failsEveryRequestWithTheReasonASessionEndedFor() {
        ClientProtocol core = connected(ConnectRequest.FEATURES_READ);
        long id = core.execute("FROM [S].[T]", Map.of(), Frames.ExecuteOptions.NONE);
        List<Event> events = core.receiveData(FakeServer.sessionEnded("MAINTENANCE"));
        Event.RequestFailed failed = assertInstanceOf(Event.RequestFailed.class, events.get(1));
        assertEquals(id, failed.requestId());
        SessionEndedException ended = assertInstanceOf(SessionEndedException.class, failed.error());
        assertEquals("MAINTENANCE", ended.reason());
        assertEquals(ErrorClass.TRANSIENT, ended.errorClass());
        assertEquals("SESSION_ENDED", ended.code());
        assertThrows(SessionEndedException.class, () -> core.ping(new byte[0]));
    }

    @ParameterizedTest(name = "{0} / {1} is the cancellation: {2}")
    @CsvSource({
        "TRANSIENT, STATEMENT_DRAINED, true",
        "TRANSIENT, CATALOG_PUBLICATION_RETRY, true",
        "CANCELLATION, CANCELLED, true",
        "CANCELLATION, COMMIT_OUTCOME_UNKNOWN, false",
        "TRANSIENT, WAL_FLUSH_FAILED, false"
    })
    void readsTheAnswerToACancelledStatement(ErrorClass errorClass, String code, boolean cancelled) {
        ClientProtocol core = connected(ConnectRequest.FEATURES_READ);
        long id = core.execute("INSERT", Map.of(), Frames.ExecuteOptions.NONE);
        core.cancel(id);
        List<Event> events = core.receiveData(FakeServer.error(id, errorClass, code));
        assertEquals(
                cancelled,
                assertInstanceOf(Event.ErrorFrame.class, events.get(0)).answersCancellation());
    }

    @Test
    void aStatementNamesNoTransactionOfZeros() {
        assertThrows(
                IllegalArgumentException.class,
                () -> new Frames.ExecuteOptions(false, false, null, null, false, new UUID(0, 0)));
    }
}
