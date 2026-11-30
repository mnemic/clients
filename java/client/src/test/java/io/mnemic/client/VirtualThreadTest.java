// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeServer;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordedFrame;
import jdk.jfr.consumer.RecordingStream;
import org.junit.jupiter.api.Test;

/**
 * Virtual threads waiting on the client pin no carrier thread: once its classes are loaded, while many of them run
 * statements, stream rows and ping on one connection, JFR records no {@code jdk.VirtualThreadPinned} event whose stack
 * passes through the client.
 */
class VirtualThreadTest {
    @Test
    void waitingOnTheClientPinsNoCarrier() throws Exception {
        List<RecordedEvent> pinned = new CopyOnWriteArrayList<>();
        try (RecordingStream recording = new RecordingStream();
                FakeServer server = new FakeServer((session, opcode, body) -> {
                    long id = new FakeServer.Received(opcode, body).requestId();
                    if (opcode == Frames.CANCEL_REQUEST) {
                        session.send(FakeServer.cancelled(id));
                    } else if (new FakeServer.Received(opcode, body).mql().startsWith("FROM [S].[Slow]")) {
                        // A slow statement, answered in its turn: the server runs requests one at a time.
                        sleep(20);
                        session.send(FakeServer.affected(id, 0));
                    } else {
                        session.send(
                                FakeServer.schema(id),
                                FakeServer.row(id, 1, "a"),
                                FakeServer.row(id, 2, "b"),
                                FakeServer.resultEnd(id, false));
                    }
                });
                Connection connection = Mnemic.connect(server.url("shop"))) {
            recording
                    .enable("jdk.VirtualThreadPinned")
                    .withThreshold(Duration.ZERO)
                    .withStackTrace();
            recording.onEvent("jdk.VirtualThreadPinned", pinned::add);
            // Loading and initializing the client's classes on first use is the JVM's own one-time wait, which JDK 24
            // and later report as pinning; every path runs once before the recording starts.
            connection.ping();
            connection.execute("FROM [S].[Slow]");
            try (Rows rows = connection.query("FROM [S].[T]")) {
                assertEquals(2, rows.toList().size());
            }
            recording.startAsync();
            List<Future<Integer>> work = new ArrayList<>();
            try (var executor = Executors.newVirtualThreadPerTaskExecutor()) {
                for (int index = 0; index < 200; index++) {
                    int task = index;
                    work.add(executor.submit(() -> {
                        if (task % 10 == 0) {
                            connection.ping();
                            return 2;
                        }
                        if (task % 7 == 0) {
                            connection.execute("FROM [S].[Slow]");
                            return 2;
                        }
                        try (Rows rows = connection.query("FROM [S].[T]")) {
                            return rows.toList().size();
                        }
                    }));
                }
                for (Future<Integer> each : work) {
                    assertEquals(2, each.get(30, TimeUnit.SECONDS));
                }
            }
            recording.stop();
        }
        List<String> ours = new ArrayList<>();
        for (RecordedEvent event : pinned) {
            if (event.getStackTrace() == null) {
                continue;
            }
            for (RecordedFrame frame : event.getStackTrace().getFrames()) {
                String type = frame.getMethod().getType().getName();
                if (type.startsWith("io.mnemic.client") && !type.startsWith("io.mnemic.client.FakeServer")) {
                    StringBuilder top =
                            new StringBuilder(type + "." + frame.getMethod().getName() + " <- ");
                    for (RecordedFrame each : event.getStackTrace()
                            .getFrames()
                            .subList(
                                    0,
                                    Math.min(
                                            8, event.getStackTrace().getFrames().size()))) {
                        top.append(each.getMethod().getType().getName())
                                .append('.')
                                .append(each.getMethod().getName())
                                .append(" | ");
                    }
                    ours.add(top.toString());
                    break;
                }
            }
        }
        assertTrue(ours.isEmpty(), () -> "virtual threads pinned in " + ours);
    }

    private static void sleep(long millis) {
        try {
            Thread.sleep(millis);
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
        }
    }
}
