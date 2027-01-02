// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.ConnectionException;
import io.mnemic.client.ErrorClass;
import io.mnemic.client.FaultCategory;
import io.mnemic.client.ProtocolException;
import io.mnemic.client.RequestOutcome;
import io.mnemic.client.SessionTerminatedException;
import io.mnemic.client.testing.FakeServer;
import java.util.List;
import java.util.Map;
import java.util.concurrent.TimeoutException;
import java.util.function.Consumer;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.Test;

/**
 * The core's rules beyond the kit's scenarios: the pending-request window, the frame limits before and after a
 * Connect, withdrawing a request not written, the session's dirtiness, and what a request learns after a fault.
 */
class ClientProtocolTest {
    private static byte[] connectOk(long id) {
        WireWriter writer = new WireWriter();
        byte[] version = {'1'};
        writer.i32((int) id).i32(0).i16(1).i16(version.length).bytes(version);
        return Frames.frame(Frames.OK, writer.toByteArray());
    }

    private static byte[] mqlOk(long id, int state) {
        return Frames.frame(
                Frames.MQL_OK,
                new WireWriter()
                        .i32((int) id)
                        .u8(state)
                        .u8(2)
                        .i64(0)
                        .i16(0)
                        .u8(0)
                        .u8(0)
                        .toByteArray());
    }

    private static ClientProtocol connected() {
        ClientProtocol core = new ClientProtocol();
        long id = core.connect(new ConnectRequest("shop", "app", "pw", List.of()));
        core.dataToSend();
        core.receiveData(connectOk(id));
        assertTrue(core.authenticated());
        return core;
    }

    private static int frames(byte[] data) {
        FrameReader reader = new FrameReader();
        reader.feed(data, 0, data.length);
        int count = 0;
        while (reader.next() != null) {
            count++;
        }
        return count;
    }

    @Test
    void theWindowHoldsSixtyFourRequestsAndWritesTheNextAsOneIsAnswered() {
        ClientProtocol core = connected();
        for (int index = 0; index < 65; index++) {
            core.execute("FROM [S].[T]", Map.of(), Frames.ExecuteOptions.NONE);
        }
        assertEquals(64, frames(core.dataToSend()));
        assertEquals(65, core.pendingRequests());
        assertFalse(core.written(66));
        core.receiveData(mqlOk(2, 0));
        assertEquals(1, frames(core.dataToSend()));
        assertTrue(core.written(66));
    }

    @Test
    void theWindowsBytesAreBoundedTooButOneRequestAlwaysFits() {
        ClientProtocol core = connected();
        String big = "-- " + "x".repeat(9_000_000);
        core.execute(big, Map.of(), Frames.ExecuteOptions.NONE);
        core.execute(big, Map.of(), Frames.ExecuteOptions.NONE);
        assertEquals(1, frames(core.dataToSend()));
        core.receiveData(mqlOk(2, 0));
        assertEquals(1, frames(core.dataToSend()));
    }

    @Test
    void beforeAConnectSucceededAFrameHoldsAtMost16384Bytes() {
        ClientProtocol core = new ClientProtocol();
        ConnectRequest large = new ConnectRequest("shop", "app", "x".repeat(16_400), List.of());
        assertThrows(IllegalArgumentException.class, () -> core.connect(large));
        assertThrows(IllegalArgumentException.class, () -> ClientProtocol.check(large));
        core.connect(new ConnectRequest("shop", "app", "pw", List.of()));
        assertThrows(
                IllegalArgumentException.class,
                () -> core.execute("x".repeat(16_384), Map.of(), Frames.ExecuteOptions.NONE));
        assertThrows(IllegalStateException.class, () -> core.cancel(1));
    }

    @Test
    void aRequestStillWaitingForRoomIsWithdrawnAndNeverWritten() {
        ClientProtocol core = connected();
        for (int index = 0; index < 64; index++) {
            core.execute("FROM [S].[T]", Map.of(), Frames.ExecuteOptions.NONE);
        }
        long waiting = core.execute("FROM [S].[Waiting]", Map.of(), Frames.ExecuteOptions.NONE);
        core.dataToSend();
        assertTrue(core.withdraw(waiting));
        assertFalse(core.withdraw(2));
        core.receiveData(mqlOk(2, 0));
        assertEquals(0, core.dataToSend().length);
    }

    @Test
    void aNonzeroSessionStateMakesTheSessionDirtyUntilAReset() {
        ClientProtocol core = connected();
        long begin = core.execute("BEGIN TRANSACTION", Map.of(), Frames.ExecuteOptions.NONE);
        core.receiveData(mqlOk(begin, 1));
        long rollback = core.execute("ROLLBACK", Map.of(), Frames.ExecuteOptions.NONE);
        core.receiveData(mqlOk(rollback, 0));
        assertTrue(core.sessionState().isEmpty());
        assertTrue(core.sessionDirty(), "a session that reported state stays dirty until it is reset");
        long reset = core.resetSession();
        core.receiveData(
                Frames.frame(Frames.OK, new WireWriter().i32((int) reset).i32(0).toByteArray()));
        assertFalse(core.sessionDirty());
    }

    @Test
    void aFaultFailsWrittenRequestsAsUnknownAndWaitingOnesAsNotSent() {
        ClientProtocol core = connected();
        for (int index = 0; index < 65; index++) {
            core.execute("FROM [S].[T]", Map.of(), Frames.ExecuteOptions.NONE);
        }
        List<Event> events = core.receiveData(Frames.frame(0x99, new byte[0]));
        long unknown = events.stream()
                .filter(event -> event instanceof Event.RequestFailed failed
                        && ((ProtocolException) failed.error()).outcome() == RequestOutcome.UNKNOWN)
                .count();
        long notSent = events.stream()
                .filter(event -> event instanceof Event.RequestFailed failed
                        && ((ProtocolException) failed.error()).outcome() == RequestOutcome.NOT_SENT)
                .count();
        assertEquals(64, unknown);
        assertEquals(1, notSent);
        assertEquals(ClientProtocol.State.FAULTED, core.state());
    }

    @Test
    void everyRequestAfterSessionTerminatedFailsWithItsNotice() {
        ClientProtocol core = connected();
        byte[] message = "bye".getBytes(java.nio.charset.StandardCharsets.UTF_8);
        byte[] code = "SESSION_TERMINATED".getBytes(java.nio.charset.StandardCharsets.UTF_8);
        core.receiveData(Frames.frame(
                Frames.SESSION_TERMINATED,
                new WireWriter()
                        .i16(message.length)
                        .bytes(message)
                        .u8(3)
                        .u8(code.length)
                        .bytes(code)
                        .toByteArray()));
        assertThrows(
                SessionTerminatedException.class,
                () -> core.execute("FROM [S].[T]", Map.of(), Frames.ExecuteOptions.NONE));
        core.receiveEof();
        assertInstanceOf(
                SessionTerminatedException.class, assertThrows(RuntimeException.class, () -> core.ping(new byte[0])));
        assertInstanceOf(
                SessionTerminatedException.class,
                assertThrows(
                        RuntimeException.class,
                        () -> core.execute("FROM [S].[T]", Map.of(), Frames.ExecuteOptions.NONE)));
    }

    private static byte[] sessionTerminated() {
        byte[] message = "bye".getBytes(java.nio.charset.StandardCharsets.UTF_8);
        byte[] code = "SESSION_TERMINATED".getBytes(java.nio.charset.StandardCharsets.UTF_8);
        return Frames.frame(
                Frames.SESSION_TERMINATED,
                new WireWriter()
                        .i16(message.length)
                        .bytes(message)
                        .u8(3)
                        .u8(code.length)
                        .bytes(code)
                        .toByteArray());
    }

    /** A way a connection ends, and the failure a request the core refuses after it reports. */
    private record End(
            String what,
            Consumer<ClientProtocol> end,
            Class<? extends RuntimeException> refusal,
            @Nullable Class<? extends Throwable> cause) {}

    /**
     * A request refused because its connection had already ended reports that end, whatever ended it, so telemetry and
     * a transaction function read the end from it: the notice's {@code SessionTerminatedException} after a
     * SessionTerminated notice, whatever followed it (the stream's end, the application's close, a transport failure or
     * a frame the protocol forbids, which is never read); a {@code ProtocolException} of
     * the fault's category after a fault; and a {@code ConnectionException} that carries the end's own failure after any
     * other end, the application's own close included, each refusing the request {@code NOT_SENT}. What a request holds
     * is refused before the end, as the function's own failure.
     */
    @Test
    void aRequestAfterTheConnectionEndedReportsThatEnd() {
        List<End> ends = List.of(
                new End("closed by the application", ClientProtocol::close, ConnectionException.class, null),
                new End(
                        "the server's stream ended",
                        ClientProtocol::receiveEof,
                        ConnectionException.class,
                        ConnectionException.class),
                new End(
                        "closed because a bound of the client's passed",
                        core -> core.connectionLost(new TimeoutException("The grace passed.")),
                        ConnectionException.class,
                        TimeoutException.class),
                new End(
                        "a frame the protocol forbids",
                        core -> core.receiveData(Frames.frame(0x99, new byte[0])),
                        ProtocolException.class,
                        ProtocolException.class),
                new End(
                        "a reset the server refused",
                        core -> {
                            long id = core.resetSession();
                            core.dataToSend();
                            core.receiveData(FakeServer.error(id, ErrorClass.INTERNAL, "RESET_REFUSED"));
                        },
                        ConnectionException.class,
                        ConnectionException.class),
                new End(
                        "a SessionTerminated notice",
                        core -> core.receiveData(sessionTerminated()),
                        SessionTerminatedException.class,
                        null),
                new End(
                        "a SessionTerminated notice, and the stream's end behind it",
                        core -> {
                            core.receiveData(sessionTerminated());
                            core.receiveEof();
                        },
                        SessionTerminatedException.class,
                        null),
                new End(
                        "a SessionTerminated notice, and the application's close behind it",
                        core -> {
                            core.receiveData(sessionTerminated());
                            core.close();
                        },
                        SessionTerminatedException.class,
                        null),
                new End(
                        "a SessionTerminated notice, and a transport failure behind it",
                        core -> {
                            core.receiveData(sessionTerminated());
                            core.connectionLost(new java.io.IOException("Connection reset"));
                        },
                        SessionTerminatedException.class,
                        null),
                new End(
                        "a SessionTerminated notice, and a frame the protocol forbids behind it, in its bytes and after",
                        core -> {
                            byte[] notice = sessionTerminated();
                            byte[] forbidden = Frames.frame(0x99, new byte[0]);
                            byte[] both = java.util.Arrays.copyOf(notice, notice.length + forbidden.length);
                            System.arraycopy(forbidden, 0, both, notice.length, forbidden.length);
                            core.receiveData(both);
                            core.receiveData(forbidden);
                            core.receiveEof();
                        },
                        SessionTerminatedException.class,
                        null));
        for (End each : ends) {
            ClientProtocol core = connected();
            each.end().accept(core);
            RuntimeException refused = assertThrows(
                    RuntimeException.class,
                    () -> core.execute("FROM [S].[T]", Map.of(), Frames.ExecuteOptions.NONE),
                    each.what());
            assertInstanceOf(each.refusal(), refused, each.what());
            if (refused instanceof ConnectionException lost) {
                assertEquals(RequestOutcome.NOT_SENT, lost.outcome(), each.what());
            }
            if (refused instanceof ProtocolException fault) {
                assertEquals(FaultCategory.OPCODE, fault.category(), each.what());
            }
            Class<? extends Throwable> cause = each.cause();
            if (cause != null) {
                assertTrue(causes(refused, cause), each.what() + ": the end's own failure is among the causes");
            }
            assertInstanceOf(
                    IllegalArgumentException.class,
                    assertThrows(
                            RuntimeException.class,
                            () -> core.execute("FROM [S].[T] -- \uD800", Map.of(), Frames.ExecuteOptions.NONE)),
                    each.what() + ": what a request holds is refused before its connection's end");
        }
    }

    private static boolean causes(Throwable failure, Class<? extends Throwable> type) {
        for (Throwable each = failure.getCause(); each != null; each = each.getCause()) {
            if (type.isInstance(each)) {
                return true;
            }
        }
        return false;
    }
}
