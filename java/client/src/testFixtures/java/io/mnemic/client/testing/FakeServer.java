// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import io.mnemic.client.ErrorClass;
import io.mnemic.client.internal.protocol.Bytes;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.WireWriter;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.List;
import java.util.UUID;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.locks.ReentrantLock;

/**
 * A scripted server on loopback for the transport's tests: it answers a Connect with Connect-Ok and a Ping with its
 * Pong, records every frame it reads, and hands every other frame to the test's handler, which answers with the frame
 * builders here, at once or later from another thread. A session reads its frames in order on one thread, so a handler
 * that answers before it returns answers in order.
 */
public final class FakeServer implements AutoCloseable {
    /** What the server does with a frame other than a Connect or a Ping. */
    @FunctionalInterface
    public interface Handler {
        void handle(Session session, int opcode, byte[] body) throws IOException;
    }

    /** A frame the server read. */
    @SuppressWarnings("ArrayRecordComponent") // A frame read once by the test that waits for it.
    public record Received(int opcode, byte[] body) {
        /** The request identifier at the start of the body. */
        public long requestId() {
            return Bytes.i32(body, 0) & 0xFFFF_FFFFL;
        }

        /** An ExecuteMql's text. */
        public String mql() {
            int flags = body[4] & 0xFF;
            int at = 5 + ((flags & 0x04) != 0 ? 8 : 0) + ((flags & 0x10) != 0 ? 16 : 0);
            int length = Bytes.i32(body, at);
            return new String(body, at + 4, length, StandardCharsets.UTF_8);
        }

        /** An ExecuteMql's flags. */
        public int flags() {
            return body[4] & 0xFF;
        }

        /** The transaction an ExecuteMql names, or none. */
        public UUID txId() {
            return (flags() & 0x10) == 0 ? null : Bytes.guid(body, 5 + ((flags() & 0x04) != 0 ? 8 : 0));
        }
    }

    private final ServerSocket listener;
    private final Handler handler;
    private final List<Session> sessions = new CopyOnWriteArrayList<>();

    /** Every frame every session read, in order. */
    public final BlockingQueue<Received> received = new LinkedBlockingQueue<>();

    /** Whether a Connect is answered with Connect-Ok. */
    public volatile boolean answerConnect = true;

    /** Whether a Connect that asks for features is refused, as a server of the 1.0 releases refuses it. */
    public volatile boolean refuseFeatures;

    /** Whether a Ping is answered with its Pong. */
    public volatile boolean answerPings = true;

    public FakeServer(Handler handler) throws IOException {
        this(new ServerSocket(0, 50, InetAddress.getLoopbackAddress()), handler);
    }

    public FakeServer(ServerSocket listener, Handler handler) {
        this.listener = listener;
        this.handler = handler;
        Thread.ofVirtual().start(this::accept);
    }

    public int port() {
        return listener.getLocalPort();
    }

    public String url(String database) {
        return "tcp://app:s3cret@127.0.0.1:" + port() + "/" + database;
    }

    /** The sessions accepted so far, the connections the client opened. */
    public int sessionsAccepted() {
        return sessions.size();
    }

    /** The sessions accepted so far. */
    public List<Session> sessions() {
        return List.copyOf(sessions);
    }

    /** The next frame the server read of an opcode, skipping others, waiting up to five seconds. */
    public Received next(int opcode) throws InterruptedException {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        while (true) {
            Received frame = received.poll(deadline - System.nanoTime(), TimeUnit.NANOSECONDS);
            if (frame == null) {
                throw new AssertionError("The server read no frame 0x" + Integer.toHexString(opcode));
            }
            if (frame.opcode() == opcode) {
                return frame;
            }
        }
    }

    /** The frames read so far of an opcode, without waiting or consuming them. */
    public List<Received> readSoFar(int opcode) {
        return received.stream().filter(frame -> frame.opcode() == opcode).toList();
    }

    private void accept() {
        while (!listener.isClosed()) {
            try {
                Socket socket = listener.accept();
                Session session = new Session(socket, sessions.size() + 1);
                sessions.add(session);
                Thread.ofVirtual().start(session::serve);
            } catch (IOException closed) {
                return;
            }
        }
    }

    @Override
    public void close() throws IOException {
        listener.close();
        for (Session session : sessions) {
            session.close();
        }
    }

    /** One accepted connection. */
    public final class Session {
        private final Socket socket;
        private final OutputStream out;
        private final int number;
        private final ReentrantLock writing = new ReentrantLock();
        private final CountDownLatch served = new CountDownLatch(1);

        Session(Socket socket, int number) throws IOException {
            this.socket = socket;
            this.out = socket.getOutputStream();
            this.number = number;
        }

        /** The session's number, from 1 in the order accepted. */
        public int number() {
            return number;
        }

        private void serve() {
            try (socket) {
                InputStream in = socket.getInputStream();
                while (true) {
                    byte[] header = in.readNBytes(4);
                    if (header.length < 4) {
                        return;
                    }
                    int length = Bytes.i32(header, 0);
                    byte[] frame = in.readNBytes(length);
                    if (frame.length < length) {
                        throw new EOFException();
                    }
                    int opcode = frame[0] & 0xFF;
                    byte[] body = Arrays.copyOfRange(frame, 1, frame.length);
                    received.add(new Received(opcode, body));
                    if (opcode == Frames.CONNECT || opcode == Frames.CONNECT_WITH_SESSION_PARAMETERS) {
                        long id = Bytes.i32(body, 0) & 0xFFFF_FFFFL;
                        if (refuseFeatures && asksForFeatures(body)) {
                            send(error(id, ErrorClass.USER, "MALFORMED_REQUEST"));
                        } else if (answerConnect) {
                            send(connectOk(id));
                        }
                    } else if (opcode == Frames.PING) {
                        if (answerPings) {
                            send(Frames.frame(Frames.PONG, Arrays.copyOf(body, Math.min(64, body.length))));
                        }
                    } else {
                        handler.handle(this, opcode, body);
                    }
                }
            } catch (IOException ended) {
                // The client closed its side, or the test closed the server.
            } finally {
                served.countDown();
            }
        }

        /** Writes whole frames. */
        public void send(byte[]... frames) throws IOException {
            writing.lock();
            try {
                for (byte[] frame : frames) {
                    out.write(frame);
                }
                out.flush();
            } finally {
                writing.unlock();
            }
        }

        /** Writes frames from another thread, ignoring a client that already left. */
        public void sendLater(long delayMillis, byte[]... frames) {
            Thread.ofVirtual().start(() -> {
                try {
                    Thread.sleep(delayMillis);
                    send(frames);
                } catch (IOException | InterruptedException ignored) {
                    // The client left.
                }
            });
        }

        /**
         * Ends the stream the client reads, as a server does behind its last frame, and keeps reading until the client
         * closes its side, which it does once it read that end.
         */
        public void endStream() {
            try {
                socket.shutdownOutput();
            } catch (IOException ignored) {
                // The client left already.
            }
        }

        /** Waits up to five seconds for the client to close its side of the session, as it does once its stream ended. */
        public void awaitClientClosed() throws InterruptedException {
            if (!served.await(5, TimeUnit.SECONDS)) {
                throw new AssertionError("The client kept session " + number + " open.");
            }
        }

        /** Ends the session's stream at once. */
        public void close() {
            try {
                socket.close();
            } catch (IOException ignored) {
                // Already closed.
            }
        }
    }

    // Frames

    /** Whether a Connect's body goes on behind its three texts. */
    private static boolean asksForFeatures(byte[] body) {
        int at = 6;
        for (int text = 0; text < 3; text++) {
            at += 2 + (Bytes.i16(body, at) & 0xFFFF);
        }
        return at < body.length;
    }

    public static byte[] connectOk(long requestId) {
        byte[] version = "1.0.0-test".getBytes(StandardCharsets.UTF_8);
        return Frames.frame(
                Frames.OK,
                new WireWriter()
                        .i32((int) requestId)
                        .i32(0)
                        .i16(1)
                        .i16(version.length)
                        .bytes(version)
                        .toByteArray());
    }

    public static byte[] resetOk(long requestId) {
        return Frames.frame(
                Frames.OK, new WireWriter().i32((int) requestId).i32(0).toByteArray());
    }

    public static byte[] mqlOk(long requestId, int state, int kind, long count) {
        return mqlOk(requestId, state, kind, count, null, null, 0);
    }

    /** An MqlOk with a transaction identity or a subscription, each when given. */
    public static byte[] mqlOk(
            long requestId, int state, int kind, long count, UUID txId, String subscriptionId, int subscriptionKind) {
        WireWriter writer = new WireWriter()
                .i32((int) requestId)
                .u8(state)
                .u8(kind)
                .i64(count)
                .i16(0);
        if (txId == null) {
            writer.u8(0);
        } else {
            writer.u8(1).guid(txId);
        }
        if (subscriptionId == null) {
            writer.u8(0);
        } else {
            byte[] raw = subscriptionId.getBytes(StandardCharsets.UTF_8);
            writer.u8(1).i16(raw.length).bytes(raw).u8(subscriptionKind);
        }
        return Frames.frame(Frames.MQL_OK, writer.toByteArray());
    }

    public static byte[] affected(long requestId, long count) {
        return mqlOk(requestId, 0, 1, count);
    }

    public static byte[] error(long requestId, ErrorClass errorClass, String code) {
        return error(requestId, errorClass, code, 0);
    }

    public static byte[] error(long requestId, ErrorClass errorClass, String code, int state) {
        byte[] message = ("Refused: " + code).getBytes(StandardCharsets.UTF_8);
        byte[] raw = code.getBytes(StandardCharsets.UTF_8);
        return Frames.frame(
                Frames.ERROR,
                new WireWriter()
                        .i32((int) requestId)
                        .u8(state)
                        .i16(message.length)
                        .bytes(message)
                        .u8(errorClass.wireByte())
                        .u8(raw.length)
                        .bytes(raw)
                        .toByteArray());
    }

    /** An error the server marked with the transaction it left in doubt, to a request that asked for its commit's outcome. */
    public static byte[] errorInDoubt(long requestId, ErrorClass errorClass, String code, UUID txId) {
        byte[] error = error(requestId, errorClass, code);
        return Frames.frame(
                Frames.ERROR,
                new WireWriter()
                        .bytes(Arrays.copyOfRange(error, 5, error.length))
                        .u8(1)
                        .guid(txId)
                        .toByteArray());
    }

    public static byte[] cancelled(long requestId) {
        return error(requestId, ErrorClass.CANCELLATION, "CANCELLED");
    }

    /** {@code [Id] INT32 PRIMARY KEY, [Text] STRING NULLABLE}. */
    public static final byte[] SCHEMA = Kit.hex("ff010100000000000200" + "01020002004964" + "0c0100040054657874");

    public static byte[] schema(long requestId) {
        return Frames.frame(
                Frames.RESULT_SCHEMA,
                new WireWriter().i32((int) requestId).bytes(SCHEMA).toByteArray());
    }

    /** A row of {@link #SCHEMA}. */
    public static byte[] row(long requestId, int id, String text) {
        byte[] raw = text.getBytes(StandardCharsets.UTF_8);
        int header = 1 + 4 + 4;
        return Frames.frame(
                Frames.ROW,
                new WireWriter()
                        .i32((int) requestId)
                        .u8(0)
                        .i32(header)
                        .i32(id)
                        .i32(raw.length)
                        .bytes(raw)
                        .toByteArray());
    }

    public static byte[] resultEnd(long requestId, boolean statementOutcome) {
        return resultEnd(requestId, statementOutcome, 0);
    }

    public static byte[] resultEnd(long requestId, boolean statementOutcome, int state) {
        return Frames.frame(
                Frames.RESULT_END,
                new WireWriter()
                        .i32((int) requestId)
                        .u8(state)
                        .u8(statementOutcome ? 1 : 0)
                        .i64(-1)
                        .toByteArray());
    }

    public static byte[] sessionTerminated() {
        byte[] message = "The server is shutting down.".getBytes(StandardCharsets.UTF_8);
        byte[] code = "SESSION_TERMINATED".getBytes(StandardCharsets.UTF_8);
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

    /** The notice of a session a server plugin ended, with its reason. */
    public static byte[] sessionEnded(String reason) {
        byte[] why = reason.getBytes(StandardCharsets.UTF_8);
        byte[] message = "The session was ended by the server.".getBytes(StandardCharsets.UTF_8);
        byte[] code = "SESSION_ENDED".getBytes(StandardCharsets.UTF_8);
        return Frames.frame(
                Frames.SESSION_ENDED,
                new WireWriter()
                        .u8(why.length)
                        .bytes(why)
                        .i16(message.length)
                        .bytes(message)
                        .u8(1)
                        .u8(code.length)
                        .bytes(code)
                        .toByteArray());
    }

    /** A StatementAnnotations of one text value, {@code kit.note}. */
    public static byte[] annotated(long requestId, String note) {
        byte[] name = "kit.note".getBytes(StandardCharsets.UTF_8);
        byte[] value = note.getBytes(StandardCharsets.UTF_8);
        return Frames.frame(
                Frames.STATEMENT_ANNOTATIONS,
                new WireWriter()
                        .i32((int) requestId)
                        .u8(1)
                        .u8(name.length)
                        .bytes(name)
                        .u8(1)
                        .i32(value.length)
                        .bytes(value)
                        .toByteArray());
    }

    /** A change notification of an INT32 key to a change subscription. */
    public static byte[] changeNotification(String subscriptionId, int key) {
        byte[] id = subscriptionId.getBytes(StandardCharsets.UTF_8);
        byte[] collection = "[Shop].[Orders]".getBytes(StandardCharsets.UTF_8);
        byte[] change = "Insert".getBytes(StandardCharsets.UTF_8);
        return Frames.frame(
                Frames.CHANGE_NOTIFICATION,
                new WireWriter()
                        .i16(id.length)
                        .bytes(id)
                        .i16(collection.length)
                        .bytes(collection)
                        .u8(2)
                        .i32(key)
                        .i16(change.length)
                        .bytes(change)
                        .i64(638_540_370_000_000_000L)
                        .u8(0)
                        .toByteArray());
    }

    /** The server's end of a change subscription: {@code User / COLLECTION_NOT_FOUND}. */
    public static byte[] subscriptionEnded(String subscriptionId) {
        byte[] id = subscriptionId.getBytes(StandardCharsets.UTF_8);
        byte[] message = "Collection '[Shop].[Orders]' was dropped.".getBytes(StandardCharsets.UTF_8);
        byte[] code = "COLLECTION_NOT_FOUND".getBytes(StandardCharsets.UTF_8);
        return Frames.frame(
                Frames.SUBSCRIPTION_ENDED,
                new WireWriter()
                        .i16(id.length)
                        .bytes(id)
                        .i16(message.length)
                        .bytes(message)
                        .u8(0)
                        .u8(code.length)
                        .bytes(code)
                        .toByteArray());
    }
}
