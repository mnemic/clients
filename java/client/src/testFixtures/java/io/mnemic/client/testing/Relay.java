// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import java.io.FilterInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.locks.LockSupport;
import java.util.function.IntSupplier;

/**
 * A relay on loopback in front of a scripted server, as a balancer or a floating address is: each new connection goes to the
 * port it leads to then, and what the client sends may pass slowly.
 */
public final class Relay implements AutoCloseable {
    private static final int BUFFER = 32 * 1024;
    private static final long CATCH_UP = TimeUnit.MILLISECONDS.toNanos(500);

    private final ServerSocket listener;
    private final List<Socket> sockets = new CopyOnWriteArrayList<>();

    /** The port new connections lead to. */
    public volatile int target;

    /** How many bytes a second pass from a client to its server; 0 for no bound. */
    public volatile int upBytesPerSecond;

    /** A relay that leads to a port. */
    public Relay(int target) throws IOException {
        this.target = target;
        this.listener = new ServerSocket();
        // Small, so that what waits for its turn waits at the client and not here.
        listener.setReceiveBufferSize(BUFFER);
        listener.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
        Thread.ofVirtual().start(this::accept);
    }

    /** The port it listens on. */
    public int port() {
        return listener.getLocalPort();
    }

    private void accept() {
        while (true) {
            try {
                Socket client = listener.accept();
                sockets.add(client);
                Socket server = new Socket(InetAddress.getLoopbackAddress(), target);
                sockets.add(server);
                client.setTcpNoDelay(true);
                server.setTcpNoDelay(true);
                Thread.ofVirtual().start(() -> carry(client, server, true));
                Thread.ofVirtual().start(() -> carry(server, client, false));
            } catch (IOException ended) {
                if (listener.isClosed()) {
                    return;
                }
            }
        }
    }

    private void carry(Socket from, Socket to, boolean up) {
        byte[] buffer = new byte[BUFFER];
        try (from;
                to) {
            InputStream in = up ? new Slow(from.getInputStream(), () -> upBytesPerSecond) : from.getInputStream();
            OutputStream out = to.getOutputStream();
            for (int count = in.read(buffer); count >= 0; count = in.read(buffer)) {
                out.write(buffer, 0, count);
                out.flush();
            }
        } catch (IOException ended) {
            // One side ended, and both are closed.
        }
    }

    @Override
    public void close() {
        try {
            listener.close();
            for (Socket socket : sockets) {
                socket.close();
            }
        } catch (IOException ignored) {
            // Closed already.
        }
    }

    /** A stream that gives no more than so many bytes a second; 0 for no bound. */
    static final class Slow extends FilterInputStream {
        private final IntSupplier bytesPerSecond;
        private long due = System.nanoTime();

        Slow(InputStream in, IntSupplier bytesPerSecond) {
            super(in);
            this.bytesPerSecond = bytesPerSecond;
        }

        @Override
        public int read() throws IOException {
            byte[] one = new byte[1];
            return read(one, 0, 1) < 0 ? -1 : one[0] & 0xFF;
        }

        @Override
        public int read(byte[] bytes, int offset, int length) throws IOException {
            int count = super.read(bytes, offset, Math.min(length, BUFFER));
            int rate = bytesPerSecond.getAsInt();
            if (count > 0 && rate > 0) {
                // By the clock and not by each part, so that a busy machine passes no less.
                long now = System.nanoTime();
                due = Math.max(due, now - CATCH_UP) + TimeUnit.SECONDS.toNanos(count) / rate;
                LockSupport.parkNanos(due - now);
            }
            return count;
        }
    }
}
