// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.ClientProtocol;
import io.mnemic.client.internal.protocol.ConnectRequest;
import io.mnemic.client.internal.transport.ConnectionUrl;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Objects;
import java.util.Optional;
import java.util.function.Consumer;
import org.jspecify.annotations.Nullable;

/**
 * How {@link Mnemic#connect(String, ConnectionOptions)} opens and keeps a connection. Every option has a default:
 * {@link #defaults()} is a connection with credentials from its URL, a 5-second connect timeout, a 10-second TLS
 * handshake, a 30-second wait for the Connect's answer, a Ping after 20 seconds without a frame sent, a 5-second
 * cancellation grace, 1,024 rows or 4 MiB held of each result and 1,024 notifications of each subscription, and the
 * platform's TLS trust.
 */
public final class ConnectionOptions {
    /** The default bound on opening the TCP connection: resolving the host's name and trying every address. */
    public static final Duration DEFAULT_CONNECT_TIMEOUT = Duration.ofSeconds(5);

    /** The default bound on the TLS handshake. */
    public static final Duration DEFAULT_HANDSHAKE_TIMEOUT = Duration.ofSeconds(10);

    /** The default bound on the server's answer to the Connect, the server's own authentication deadline. */
    public static final Duration DEFAULT_CONNECT_ANSWER_TIMEOUT = Duration.ofSeconds(30);

    /** The default bytes of rows a cancelled request may send before its terminal frame. */
    public static final int DEFAULT_CANCELLED_ROW_LIMIT = 1024 * 1024;

    /** The default time without a frame sent after which the connection sends a Ping. */
    public static final Duration DEFAULT_HEARTBEAT_INTERVAL = Duration.ofSeconds(20);

    /** The default time a cancelled request's answer may take before the connection is closed. */
    public static final Duration DEFAULT_CANCELLATION_GRACE = Duration.ofSeconds(5);

    /** The default number of a result's rows the connection holds unread before it stops reading the socket. */
    public static final int DEFAULT_ROW_BUFFER = 1024;

    /** The default bytes of a result's rows the connection holds unread before it stops reading the socket. */
    public static final int DEFAULT_ROW_BUFFER_BYTES = 4 * 1024 * 1024;

    /** The default number of a subscription's notifications held unread before the connection stops reading. */
    public static final int DEFAULT_NOTIFICATION_BUFFER = 1024;

    private static final ConnectionOptions DEFAULTS = new Builder().build();

    private final @Nullable String user;
    private final @Nullable String password;
    private final Duration connectTimeout;
    private final Duration handshakeTimeout;
    private final Duration connectAnswerTimeout;
    private final int cancelledRowLimit;
    private final Duration heartbeatInterval;
    private final Duration cancellationGrace;
    private final TlsOptions tls;

    // Whether the application gave TLS options, which a tcp:// URL refuses.
    private final boolean tlsGiven;
    private final int rowBuffer;
    private final int rowBufferBytes;
    private final int notificationBuffer;
    private final @Nullable Instrumentation instrumentation;
    private final List<SessionParameter> sessionParameters;
    private final @Nullable Consumer<? super StatementAnswer> onStatementAnswered;
    private final boolean reportUnknownCommitOutcomes;

    private ConnectionOptions(Builder builder) {
        this.user = builder.user;
        this.password = builder.password;
        this.connectTimeout = builder.connectTimeout;
        this.handshakeTimeout = builder.handshakeTimeout;
        this.connectAnswerTimeout = builder.connectAnswerTimeout;
        this.cancelledRowLimit = builder.cancelledRowLimit;
        this.heartbeatInterval = builder.heartbeatInterval;
        this.cancellationGrace = builder.cancellationGrace;
        this.tls = builder.tls;
        this.tlsGiven = builder.tlsGiven;
        this.rowBuffer = builder.rowBuffer;
        this.rowBufferBytes = builder.rowBufferBytes;
        this.notificationBuffer = builder.notificationBuffer;
        this.instrumentation = builder.instrumentation;
        this.sessionParameters = ConnectRequest.ordered(builder.sessionParameters);
        this.onStatementAnswered = builder.onStatementAnswered;
        this.reportUnknownCommitOutcomes = builder.reportUnknownCommitOutcomes;
    }

    /** Every option at its default. */
    public static ConnectionOptions defaults() {
        return DEFAULTS;
    }

    /** Options to build, from the defaults. */
    public static Builder builder() {
        return new Builder();
    }

    /** A builder holding these options, to change some of them. */
    public Builder toBuilder() {
        Builder builder = new Builder();
        builder.user = user;
        builder.password = password;
        builder.connectTimeout = connectTimeout;
        builder.handshakeTimeout = handshakeTimeout;
        builder.connectAnswerTimeout = connectAnswerTimeout;
        builder.cancelledRowLimit = cancelledRowLimit;
        builder.heartbeatInterval = heartbeatInterval;
        builder.cancellationGrace = cancellationGrace;
        builder.tls = tls;
        builder.tlsGiven = tlsGiven;
        builder.rowBuffer = rowBuffer;
        builder.rowBufferBytes = rowBufferBytes;
        builder.notificationBuffer = notificationBuffer;
        builder.instrumentation = instrumentation;
        builder.sessionParameters.addAll(sessionParameters);
        builder.onStatementAnswered = onStatementAnswered;
        builder.reportUnknownCommitOutcomes = reportUnknownCommitOutcomes;
        return builder;
    }

    /**
     * The options of a connection that only watches a server: it runs no statement, keeps no session and is reported to no
     * telemetry, and the pool sends its Pings.
     */
    ConnectionOptions watching(Duration answerTime) {
        Builder builder = toBuilder();
        builder.connectAnswerTimeout = answerTime;
        builder.heartbeatInterval = Duration.ZERO;
        builder.instrumentation = null;
        builder.sessionParameters.clear();
        builder.onStatementAnswered = null;
        return builder.build();
    }

    /** The user name that replaces the URL's. */
    public Optional<String> user() {
        return Optional.ofNullable(user);
    }

    /** The password that replaces the URL's. */
    public Optional<String> password() {
        return Optional.ofNullable(password);
    }

    /**
     * The bound on opening the TCP connection: resolving the host's name and trying every address, in total. A bound of
     * opening that passes fails it with a {@link ConnectionException} that a {@code SocketTimeoutException} causes, which
     * telemetry names {@code Timeout}.
     */
    public Duration connectTimeout() {
        return connectTimeout;
    }

    /**
     * The bound on the TLS handshake, the server certificate's revocation check and every OCSP or CRL fetch it makes
     * included: the handshake runs on a virtual thread of its own, which the opening thread gives up at the bound by
     * closing the socket and interrupting that thread.
     */
    public Duration handshakeTimeout() {
        return handshakeTimeout;
    }

    /** The bound on the server's answer to the Connect, past which the connection closes. */
    public Duration connectAnswerTimeout() {
        return connectAnswerTimeout;
    }

    /**
     * The bytes of rows a cancelled request may send before its terminal frame, which the connection holds until the
     * frame says whether they are the statement's outcome; past them it closes and reports the outcome unknown.
     */
    public int cancelledRowLimit() {
        return cancelledRowLimit;
    }

    /** The time without a frame sent after which the connection sends a Ping; zero never pings. */
    public Duration heartbeatInterval() {
        return heartbeatInterval;
    }

    /** How long a cancelled request's answer may take before the connection is closed, since what it did is unknown. */
    public Duration cancellationGrace() {
        return cancellationGrace;
    }

    /** How a {@code tcps://} connection trusts its server and presents itself. */
    public TlsOptions tls() {
        return tls;
    }

    /** Whether the application gave TLS options, rather than the default, which a {@code tcp://} URL refuses. */
    boolean tlsGiven() {
        return tlsGiven;
    }

    /**
     * Refuses TLS options given with a {@code tcp://} URL, which connects without TLS, as every client refuses them,
     * before a socket opens.
     *
     * @throws IllegalArgumentException when {@code url} is no {@code tcps://} URL and TLS options were given
     */
    void refuseTlsOptionsWithoutTls(ConnectionUrl url) {
        if (!url.tls() && tlsGiven) {
            throw new IllegalArgumentException(
                    "TLS options were given for a tcp:// URL, which connects without TLS. Use a"
                            + " tcps:// URL to connect over TLS, or give no TLS options.");
        }
    }

    /** The rows of a result held unread before the connection stops reading the socket. */
    public int rowBuffer() {
        return rowBuffer;
    }

    /** The bytes of a result's rows held unread before the connection stops reading the socket. */
    public int rowBufferBytes() {
        return rowBufferBytes;
    }

    /** The notifications of a subscription held unread before the connection stops reading the socket. */
    public int notificationBuffer() {
        return notificationBuffer;
    }

    /** What observes the connection's operations, for telemetry. */
    public Optional<Instrumentation> instrumentation() {
        return Optional.ofNullable(instrumentation);
    }

    /** The session parameters a session starts with, beside the URL's, in the order a Connect gives them. */
    public List<SessionParameter> sessionParameters() {
        return sessionParameters;
    }

    /** What receives each statement's answer, with the values the server's plugins set on it. */
    public Optional<Consumer<? super StatementAnswer>> onStatementAnswered() {
        return Optional.ofNullable(onStatementAnswered);
    }

    /**
     * Whether a commit that was written and never answered is reported as a {@link TransactionOutcomeUnknownException}.
     */
    public boolean reportUnknownCommitOutcomes() {
        return reportUnknownCommitOutcomes;
    }

    /**
     * The Connect to a URL's server with these options, whose user name and password replace the URL's, and whose session
     * parameters join the URL's; refused before a socket opens.
     *
     * @throws IllegalArgumentException when both give a session parameter with other values, or the options give one as
     *     optional that the URL gives, and for a Connect no server takes
     */
    ConnectRequest connectRequest(ConnectionUrl url) {
        List<SessionParameter> joined = new ArrayList<>(sessionParameters);
        for (SessionParameter parameter : url.sessionParameters()) {
            SessionParameter other = null;
            for (SessionParameter given : sessionParameters) {
                if (MqlNames.same(given.name(), parameter.name())) {
                    other = given;
                }
            }
            if (other == null) {
                joined.add(parameter);
            } else if (other.optional() || !other.value().equals(parameter.value())) {
                throw new IllegalArgumentException(
                        "The connection URL and the options both give the session parameter '"
                                + parameter.name()
                                + "'; give it the same value in both, required in both, or give it once.");
            }
        }
        ConnectRequest connect = new ConnectRequest(
                url.database(),
                Objects.requireNonNullElse(user, url.user()),
                Objects.requireNonNullElse(password, url.password()),
                joined);
        ClientProtocol.check(connect);
        return connect;
    }

    @Override
    public String toString() {
        return "ConnectionOptions[user=" + user + ", password=" + (password == null ? "none" : "given")
                + ", connectTimeout=" + connectTimeout + ", handshakeTimeout=" + handshakeTimeout
                + ", connectAnswerTimeout=" + connectAnswerTimeout + ", cancelledRowLimit=" + cancelledRowLimit
                + ", heartbeatInterval=" + heartbeatInterval
                + ", cancellationGrace=" + cancellationGrace + ", tls=" + tls + ", rowBuffer=" + rowBuffer
                + ", rowBufferBytes=" + rowBufferBytes + ", sessionParameters="
                + sessionParameters.stream().map(SessionParameter::name).toList() + "]";
    }

    /** Builds {@link ConnectionOptions}. */
    public static final class Builder {
        private @Nullable String user;
        private @Nullable String password;
        private Duration connectTimeout = DEFAULT_CONNECT_TIMEOUT;
        private Duration handshakeTimeout = DEFAULT_HANDSHAKE_TIMEOUT;
        private Duration connectAnswerTimeout = DEFAULT_CONNECT_ANSWER_TIMEOUT;
        private int cancelledRowLimit = DEFAULT_CANCELLED_ROW_LIMIT;
        private Duration heartbeatInterval = DEFAULT_HEARTBEAT_INTERVAL;
        private Duration cancellationGrace = DEFAULT_CANCELLATION_GRACE;
        private TlsOptions tls = TlsOptions.platform();
        private boolean tlsGiven;
        private int rowBuffer = DEFAULT_ROW_BUFFER;
        private int rowBufferBytes = DEFAULT_ROW_BUFFER_BYTES;
        private int notificationBuffer = DEFAULT_NOTIFICATION_BUFFER;
        private @Nullable Instrumentation instrumentation;
        private final List<SessionParameter> sessionParameters = new ArrayList<>();
        private @Nullable Consumer<? super StatementAnswer> onStatementAnswered;
        private boolean reportUnknownCommitOutcomes;

        private Builder() {}

        /** Signs in with this user name and password instead of the URL's, so no secret needs to be in the URL. */
        public Builder credentials(String user, String password) {
            this.user = Objects.requireNonNull(user, "user");
            this.password = Objects.requireNonNull(password, "password");
            return this;
        }

        /** Bounds opening the TCP connection: resolving the host's name and trying every address, in total. */
        public Builder connectTimeout(Duration timeout) {
            this.connectTimeout = positive(timeout, "connect timeout");
            return this;
        }

        /** Bounds the TLS handshake. */
        public Builder handshakeTimeout(Duration timeout) {
            this.handshakeTimeout = positive(timeout, "handshake timeout");
            return this;
        }

        /** Bounds the server's answer to the Connect; a connection whose answer is later closes. */
        public Builder connectAnswerTimeout(Duration timeout) {
            this.connectAnswerTimeout = positive(timeout, "Connect answer timeout");
            return this;
        }

        /**
         * Holds at most this many bytes of rows a cancelled request sends before its terminal frame; past them the
         * connection closes and the request's outcome is unknown, so its memory stays bounded.
         */
        public Builder cancelledRowLimit(int bytes) {
            if (bytes < 1) {
                throw new IllegalArgumentException("A cancelled request may send at least one byte of rows.");
            }
            this.cancelledRowLimit = bytes;
            return this;
        }

        /** Sends a Ping after this long without a frame sent, to keep an idle connection open; zero never pings. */
        public Builder heartbeatInterval(Duration interval) {
            if (interval.isNegative()) {
                throw new IllegalArgumentException("A heartbeat interval is zero or positive.");
            }
            this.heartbeatInterval = interval;
            return this;
        }

        /** Closes the connection when a cancelled request's answer takes longer than this. */
        public Builder cancellationGrace(Duration grace) {
            this.cancellationGrace = positive(grace, "cancellation grace");
            return this;
        }

        /** Trusts the server and presents a client certificate as these options say. */
        public Builder tls(TlsOptions options) {
            this.tls = Objects.requireNonNull(options, "options");
            this.tlsGiven = true;
            return this;
        }

        /**
         * Holds at most this many rows of a result, or this many bytes of them, unread before the connection stops
         * reading the socket, which makes the server wait rather than the application's memory fill.
         */
        public Builder rowBuffer(int rows, int bytes) {
            if (rows < 1 || bytes < 1) {
                throw new IllegalArgumentException("A row buffer holds at least one row and one byte.");
            }
            this.rowBuffer = rows;
            this.rowBufferBytes = bytes;
            return this;
        }

        /**
         * Holds at most this many notifications of a subscription unread before the connection stops reading the socket,
         * so a slow reader makes the server wait rather than the application's memory fill.
         */
        public Builder notificationBuffer(int notifications) {
            if (notifications < 1) {
                throw new IllegalArgumentException("A notification buffer holds at least one notification.");
            }
            this.notificationBuffer = notifications;
            return this;
        }

        /** Reports every operation to this instrumentation, such as the OpenTelemetry artifact's. */
        public Builder instrumentation(Instrumentation observer) {
            this.instrumentation = Objects.requireNonNull(observer, "observer");
            return this;
        }

        /**
         * Starts the session with this value of a session parameter, as a {@code SET} would give it, beside those the URL
         * gives as {@code set.} parameters. {@code SET} overrides it, and a reset, a pool's included, returns to it. A
         * database that does not have the parameter, or refuses its value, fails the connect. It is never a credential:
         * {@code SHOW} reports its value.
         */
        public Builder sessionParameter(String name, String value) {
            sessionParameters.add(new SessionParameter(name, value, false));
            return this;
        }

        /**
         * Starts the session with a session parameter as {@link #sessionParameter} does, and without it where the
         * database does not have it or refuses its value, or the server predates session parameters at connect.
         */
        public Builder optionalSessionParameter(String name, String value) {
            sessionParameters.add(new SessionParameter(name, value, true));
            return this;
        }

        /**
         * Hands this handler each statement's answer as the connection reads it, before its caller sees it end, with the
         * values the server's plugins set on it. The statements a transaction, a batch and a subscription send are among
         * them; one whose connection ended before its answer is not. The handler runs on the thread that reads the
         * connection, which waits for it, so it returns at once. What it throws is dropped, whatever it is. A request it
         * makes on the connection that calls it is refused with an {@code IllegalStateException}, and a caller that stops
         * waiting, by its timeout or its handle, does not wait for the handler either.
         */
        public Builder onStatementAnswered(Consumer<? super StatementAnswer> handler) {
            this.onStatementAnswered = Objects.requireNonNull(handler, "handler");
            return this;
        }

        /**
         * Reports a {@code COMMIT}, and a statement sent on its own, that was written and never answered as a
         * {@link TransactionOutcomeUnknownException} naming the transaction that may have committed, in place of the
         * connection's failure, which is its cause; not by default. A statement whose rows broke off is one of them,
         * however its rows are read. Every request then asks for its commit's outcome,
         * and a statement sent on its own names the transaction it commits in, which servers of the 1.0 releases refuse
         * with {@code MALFORMED_REQUEST}. A read is reported so too, since the client never reads a statement's text.
         */
        public Builder reportUnknownCommitOutcomes(boolean report) {
            this.reportUnknownCommitOutcomes = report;
            return this;
        }

        /**
         * The options.
         *
         * @throws IllegalArgumentException for session parameters no server takes: more than 64, a name twice without
         *     regard to case, a name that is not 1 to 127 ASCII letters, digits, {@code _} and {@code .}, or a value over
         *     4,096 bytes
         */
        public ConnectionOptions build() {
            return new ConnectionOptions(this);
        }

        private static Duration positive(Duration duration, String what) {
            if (duration.isNegative() || duration.isZero()) {
                throw new IllegalArgumentException("A " + what + " is positive, not " + duration + ".");
            }
            return duration;
        }
    }
}
