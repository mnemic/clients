// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.transport.ConnectionUrl;

/**
 * Opens connections to a Mnemic server.
 *
 * <pre>{@code
 * try (Connection connection = Mnemic.connect("tcps://app:secret@db.example.com/shop");
 *         Rows rows = connection.query("FROM [Shop].[Orders] WHERE [Qty] > @min", Map.of("min", 1))) {
 *     for (Row row : rows) {
 *         System.out.println(row.get("Item"));
 *     }
 * }
 * }</pre>
 */
public final class Mnemic {
    private Mnemic() {}

    /**
     * Opens a connection with the default options.
     *
     * @see #connect(String, ConnectionOptions)
     */
    public static Connection connect(String url) {
        return connect(url, ConnectionOptions.defaults());
    }

    /**
     * Opens a connection to the server a URL names and signs in, all within the connect timeout. The URL is
     * {@code tcps://user:password@host:port/database} for TLS, or {@code tcp://} for plain TCP; the port is 5150 when
     * it names none, the host may be an IPv6 address in brackets, and a URL without a database opens a server-level
     * connection. A {@code tcps://} URL may end in {@code ?fingerprint=} and the fingerprint of a server's own
     * certificate, which trusts the server as {@link TlsOptions.Builder#fingerprint(String)} does. A host name is tried
     * at every address it resolves to, in the resolver's order, until one accepts.
     *
     * <p>Of a server group it chooses the server that fits the URL's {@code reads}, by default the one that takes writes, and
     * then stays on it: a {@link ConnectionPool} follows the group. The URL may name several addresses of the group.
     *
     * @throws IllegalArgumentException for a URL the grammar refuses, and for a URL's fingerprint that the options'
     *     fingerprint, trust store or authorities contradict, before any connection opens
     * @throws ServerException when the server refused the Connect, such as {@code AUTHENTICATION_FAILED}
     * @throws ConnectionException when no address accepted, TLS failed, or the server did not answer in time
     * @throws NoServerException when none of several servers fits in time
     * @throws CancelledException when the thread was interrupted before the server answered; the connection is closed
     */
    public static Connection connect(String url, ConnectionOptions options) {
        return SingleConnection.open(ConnectionUrl.parse(url), options);
    }

    /**
     * A pool of connections to the server a URL names, or to every server of its group, for one database, user and set of
     * options; it opens none until an acquire needs one.
     *
     * @throws IllegalArgumentException for a URL the grammar refuses, and for a URL's fingerprint that the options'
     *     fingerprint, trust store or authorities contradict
     */
    public static ConnectionPool pool(String url, PoolOptions options) {
        return ConnectionPool.open(url, options);
    }

    /** A pool with the default options. */
    public static ConnectionPool pool(String url) {
        return ConnectionPool.open(url, PoolOptions.defaults());
    }
}
