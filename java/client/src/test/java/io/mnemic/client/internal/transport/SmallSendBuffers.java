// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.transport;

import java.net.Socket;

/**
 * Until it is closed, a connection the client opens holds no more than 64 KiB that the other side has not taken. On the
 * loopback the system takes up to 4 MB at once, so what a slow server has not read looks sent.
 */
public final class SmallSendBuffers implements AutoCloseable {
    private final Sockets.Connector before;

    private SmallSendBuffers(Sockets.Connector before) {
        this.before = before;
    }

    /** Begins with the next connection. */
    public static SmallSendBuffers begin() {
        Sockets.Connector before = Sockets.connector;
        Sockets.connector = (address, timeoutMillis) -> {
            Socket socket = before.connect(address, timeoutMillis);
            socket.setSendBufferSize(64 * 1024);
            return socket;
        };
        return new SmallSendBuffers(before);
    }

    @Override
    public void close() {
        Sockets.connector = before;
    }
}
