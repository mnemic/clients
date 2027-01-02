// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import io.mnemic.client.ErrorClass;
import io.mnemic.client.MqlNames;
import io.mnemic.client.SessionParameter;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import org.jspecify.annotations.Nullable;

/**
 * What a Connect carries: the database and the credentials, the features whose answers the client reads, and the
 * session parameters the session starts with.
 *
 * @param dbName the database to bind, empty for a server-level connection
 * @param user the user name
 * @param password the password
 * @param features the features asked for, a bit each; none are left out of a plain Connect
 * @param parameters the session parameters, in the order a Connect gives them; any at all make the frame a
 *     ConnectWithSessionParameters
 */
public record ConnectRequest(
        String dbName, String user, String password, int features, List<SessionParameter> parameters) {
    /** {@code Transient / STATEMENT_DRAINED} for a statement the database stopped as it drained its statements. */
    public static final int STATEMENT_DRAINED = 0x01;

    /** The SessionEnded frame, with a reason, when a server plugin ends the session. */
    public static final int SESSION_ENDED = 0x02;

    /** The class and code the loss names, for each statement of a transaction the session lost. */
    public static final int LOST_TRANSACTION_REFUSAL = 0x04;

    /** A StatementAnnotations frame before the end of each answer whose values a server plugin set. */
    public static final int STATEMENT_ANNOTATIONS = 0x08;

    /** The report of the server's group in the Connect-Ok, and a ServerGroup frame whenever it changes. */
    public static final int SERVER_GROUP = 0x10;

    /** The server the client reached serves the session itself, since the client chose it; no answer changes by it. */
    public static final int SERVED_HERE = 0x20;

    /** Every feature the client reads, which each of its connections asks for. */
    public static final int FEATURES_READ =
            STATEMENT_DRAINED | SESSION_ENDED | LOST_TRANSACTION_REFUSAL | STATEMENT_ANNOTATIONS | SERVER_GROUP;

    /** The most session parameters a Connect gives. */
    public static final int MAX_PARAMETERS = 64;

    /** The most bytes a session parameter's name holds. */
    public static final int MAX_NAME_BYTES = 127;

    /** The most bytes a session parameter's value holds. */
    public static final int MAX_VALUE_BYTES = 4_096;

    /** Orders the session parameters as a Connect gives them, refusing those {@link #ordered} refuses. */
    public ConnectRequest {
        parameters = ordered(parameters);
    }

    /** A Connect that asks for every feature the client reads. */
    public ConnectRequest(String dbName, String user, String password, List<SessionParameter> parameters) {
        this(dbName, user, password, FEATURES_READ, parameters);
    }

    /** The same Connect, asking for these features. */
    public ConnectRequest withFeatures(int asked) {
        return new ConnectRequest(dbName, user, password, asked, parameters);
    }

    /** The database and the user; never the password, nor a session parameter's value. */
    @Override
    public String toString() {
        return "ConnectRequest[dbName=" + dbName + ", user=" + user + ", features=" + features + ", parameters="
                + parameters.stream().map(SessionParameter::name).toList() + "]";
    }

    /**
     * Session parameters in the order a Connect gives them, their names ascending as names compare without regard to
     * case. No refusal quotes a value.
     *
     * @throws IllegalArgumentException where no server takes them: more than 64, a name twice, a name that is not 1 to
     *     127 ASCII letters, digits, {@code _} and {@code .}, or a value over 4,096 bytes of strict UTF-8
     */
    public static List<SessionParameter> ordered(List<SessionParameter> parameters) {
        if (parameters.size() > MAX_PARAMETERS) {
            throw new IllegalArgumentException(parameters.size() + " session parameters are more than the "
                    + MAX_PARAMETERS + " a connect takes.");
        }
        for (SessionParameter parameter : parameters) {
            String name = parameter.name();
            if (name.isEmpty()
                    || name.length() > MAX_NAME_BYTES
                    || !name.chars().allMatch(ConnectRequest::isNameCharacter)) {
                throw new IllegalArgumentException(
                        "The session parameter name '" + name + "' is not 1 to 127 ASCII letters, digits, _ and '.'.");
            }
            int size = Text.encode(parameter.value(), "The value of the session parameter '" + name + "'").length;
            if (size > MAX_VALUE_BYTES) {
                throw new IllegalArgumentException("The value of the session parameter '" + name + "' is " + size
                        + " bytes, more than " + MAX_VALUE_BYTES + ".");
            }
        }
        List<SessionParameter> ordered = new ArrayList<>(parameters);
        // A name is ASCII, so its folded form compares by its characters as by its code points.
        ordered.sort(Comparator.comparing(parameter -> Text.foldCase(parameter.name())));
        for (int index = 1; index < ordered.size(); index++) {
            if (MqlNames.same(ordered.get(index - 1).name(), ordered.get(index).name())) {
                throw new IllegalArgumentException("The session parameter '"
                        + ordered.get(index).name() + "' is given twice; its case makes no difference.");
            }
        }
        return List.copyOf(ordered);
    }

    private static boolean isNameCharacter(int character) {
        return (character >= 'A' && character <= 'Z')
                || (character >= 'a' && character <= 'z')
                || (character >= '0' && character <= '9')
                || character == '_'
                || character == '.';
    }

    /**
     * What the Connect goes with once more when the server refused it for what the server does not know, or
     * {@code null} when the refusal is the answer. A server that predates session parameters at connect refuses their
     * opcode, and one of the 1.0 releases the features as malformed, each keeping the connection open: parameters that
     * are all optional are left out first, and then the features.
     */
    @Nullable
    ConnectRequest withoutRefused(ErrorClass errorClass, String code) {
        if (errorClass != ErrorClass.USER) {
            return null;
        }
        if (!parameters.isEmpty()) {
            return code.equals("UNKNOWN_OPCODE") && parameters.stream().allMatch(SessionParameter::optional)
                    ? new ConnectRequest(dbName, user, password, features, List.of())
                    : null;
        }
        return features != 0 && code.equals("MALFORMED_REQUEST")
                ? new ConnectRequest(dbName, user, password, 0, List.of())
                : null;
    }
}
