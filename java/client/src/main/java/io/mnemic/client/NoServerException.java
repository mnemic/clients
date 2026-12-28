// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import java.time.Duration;
import java.util.List;
import java.util.Objects;
import org.jspecify.annotations.Nullable;

/** A call found no server that could take it. The client makes this error itself, from what it knows of the servers. */
public final class NoServerException extends MnemicException {
    /** Servers answer, and none takes writes. */
    public static final String NO_WRITABLE_SERVER = "NO_WRITABLE_SERVER";

    /** Servers answer, and none fits where the read may go and how old its data may be. */
    public static final String NO_READABLE_SERVER = "NO_READABLE_SERVER";

    /** None of several addresses answers. */
    public static final String NO_SERVER_ANSWERED = "NO_SERVER_ANSWERED";

    /**
     * The addresses tell of two server groups, of none though they are several, or not of the one the options accept.
     * Waiting does not help.
     */
    public static final String SERVERS_NOT_ONE_GROUP = "SERVERS_NOT_ONE_GROUP";

    @Serial
    private static final long serialVersionUID = 1L;

    private final String code;
    private final Duration waited;

    @SuppressWarnings("serial") // An immutable list of records of serializable values.
    private final List<PoolServer> servers;

    /**
     * Makes the exception.
     *
     * @param code one of the codes of this class
     * @param waited how long the call waited
     * @param servers the servers the pool knew
     * @param nothingSent whether nothing of the call's work was ever sent to a server
     */
    public NoServerException(String code, Duration waited, List<PoolServer> servers, boolean nothingSent) {
        this(code, waited, servers, nothingSent, null);
    }

    /** The exception of a call whose attempt before failed with the cause. */
    NoServerException(
            String code, Duration waited, List<PoolServer> servers, boolean nothingSent, @Nullable Throwable cause) {
        super(message(Objects.requireNonNull(code, "code"), waited, servers, nothingSent), cause);
        this.code = code;
        this.waited = waited;
        this.servers = List.copyOf(servers);
    }

    /** The error's stable code. */
    public String code() {
        return code;
    }

    /** The error's class: {@code Transient} when a server may be found later, and {@code User} when it takes a change. */
    public ErrorClass errorClass() {
        return code.equals(SERVERS_NOT_ONE_GROUP) ? ErrorClass.USER : ErrorClass.TRANSIENT;
    }

    /** Whether the same call may find a server later. */
    public boolean isRetryable() {
        return errorClass().isRetryable();
    }

    /** How long the call waited. */
    public Duration waited() {
        return waited;
    }

    /** The servers the pool knew, each with its address, state and last failure. */
    public List<PoolServer> servers() {
        return servers;
    }

    private static String message(String code, Duration waited, List<PoolServer> servers, boolean nothingSent) {
        StringBuilder text = new StringBuilder(
                switch (code) {
                    case NO_WRITABLE_SERVER -> "No server takes writes";
                    case NO_READABLE_SERVER -> "No server fits this read";
                    case NO_SERVER_ANSWERED -> "No server answered";
                    case SERVERS_NOT_ONE_GROUP -> "The servers do not belong to one server group";
                    default -> code;
                });
        String separator = ": ";
        for (PoolServer server : servers) {
            text.append(separator).append(server.address()).append(' ').append(describe(server));
            separator = ", ";
        }
        text.append(". ");
        if (!waited.isZero()) {
            text.append("Waited ").append(seconds(waited)).append(" s. ");
        }
        return text.append(nothingSent ? "Nothing was sent." : "An earlier attempt was sent.")
                .toString();
    }

    private static String describe(PoolServer server) {
        String failure = server.lastFailure();
        Duration age = server.lastFailureAge();
        String because =
                failure == null ? "" : " (" + failure + (age == null ? "" : ", " + seconds(age) + " s ago") + ")";
        return switch (server.state()) {
            case NEW -> "has not answered yet" + because;
            case SUSPECT, DOWN -> "did not answer" + because;
            case REFUSED ->
                server.lastFailure() == null ? "is of another server group" : "refused the client" + because;
            case UP -> {
                String reason = server.reason();
                yield server.takesWrites()
                        ? "takes writes"
                        : "reads only" + (reason == null ? "" : " (" + reason + ")") + age(server.staleness());
            }
        };
    }

    private static String age(@Nullable Duration staleness) {
        return staleness == null || staleness.isZero() ? "" : ", " + seconds(staleness) + " s behind";
    }

    /** Seconds with the decimals that say something. */
    private static String seconds(Duration duration) {
        long millis = duration.toMillis();
        return millis % 1000 == 0 || millis >= 10_000
                ? Long.toString((millis + 500) / 1000)
                : Double.toString(millis / 1000.0);
    }
}
