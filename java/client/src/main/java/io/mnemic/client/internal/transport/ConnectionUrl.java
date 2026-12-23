// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.transport;

import io.mnemic.client.SessionParameter;
import io.mnemic.client.internal.protocol.ConnectRequest;
import io.mnemic.client.internal.protocol.Malformed;
import io.mnemic.client.internal.protocol.Text;
import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import org.jspecify.annotations.Nullable;

/**
 * A connection URL read by the grammar every client shares, the connection page's {@code URLs} section:
 * {@code scheme://[user[:password]@]host[:port][/[database]][?fingerprint=fingerprint&set.name=value]}, where the
 * scheme is {@code tcp} or {@code tcps} in any case, the user name, the password, the database and the fingerprint are
 * percent-decoded to strict UTF-8, the host is a name, an IPv4 address or an IPv6 address in brackets without a zone,
 * the port is 5150 when the URL names none, and the query holds, on a {@code tcps} URL alone, one {@code fingerprint}
 * parameter, the server certificate's {@link Fingerprint} read by its one grammar, and on either scheme {@code set.}
 * parameters, such as {@code set.slow_query_threshold=250ms}, each a session parameter the session starts with.
 *
 * @param tls whether the scheme is {@code tcps}
 * @param host the host name or address, without the brackets of an IPv6 literal
 * @param port the port
 * @param user the decoded user name, empty when the URL carries no user information
 * @param password the decoded password, empty when the URL carries none
 * @param database the decoded database, empty for a server-level connection
 * @param hasUserInfo whether the URL carries user information
 * @param hasPassword whether its user information holds a {@code :} and a password after it, which may be empty
 * @param fingerprint the canonical text of the URL's certificate fingerprint, its 64 hexadecimal digits in upper case,
 *     or {@code null} when it names none
 * @param sessionParameters the session parameters its {@code set.} parameters give, each required, in the order a
 *     Connect gives them
 */
public record ConnectionUrl(
        boolean tls,
        String host,
        int port,
        String user,
        String password,
        String database,
        boolean hasUserInfo,
        boolean hasPassword,
        @Nullable String fingerprint,
        List<SessionParameter> sessionParameters) {
    /** The port a URL without one names. */
    public static final int DEFAULT_PORT = 5150;

    private static final String HOST_FORBIDDEN = ":/@[]%";

    /** What the name of a query's session parameter begins with. */
    private static final String SET = "set.";

    /**
     * A URL the grammar refuses, with the one rule it breaks, named as the kit's {@code urls.json} names it:
     * {@code scheme}, {@code query}, {@code fragment}, {@code path}, {@code at}, {@code user}, {@code percent},
     * {@code utf8}, {@code host}, {@code ipv6}, {@code port}, {@code fingerprint}, {@code duplicate}, {@code tls} or
     * {@code set}.
     */
    public static final class Refused extends IllegalArgumentException {
        private static final long serialVersionUID = 1L;

        private final String rule;

        Refused(String rule, String message) {
            super(message);
            this.rule = rule;
        }

        Refused(String rule, String message, Throwable cause) {
            super(message, cause);
            this.rule = rule;
        }

        /** The rule the URL breaks. */
        public String rule() {
            return rule;
        }
    }

    /** Whether the URL opens a server-level connection: its database is empty or only white space. */
    public boolean serverLevel() {
        return Text.isBlank(database);
    }

    /**
     * The database a connection to the URL is bound to, as the client reports it to the application and to telemetry:
     * the URL's database, and empty for a server-level connection, whose database of white space alone names none.
     */
    public String boundDatabase() {
        return serverLevel() ? "" : database;
    }

    /** Whether the host is an IPv6 literal, which the URL wrote in brackets. */
    public boolean ipv6() {
        return host.indexOf(':') >= 0;
    }

    /** The host and port as a URL writes them, the password left out. */
    public String authority() {
        return (ipv6() ? "[" + host + "]" : host) + ":" + port;
    }

    @Override
    public String toString() {
        return (tls ? "tcps://" : "tcp://") + (hasUserInfo ? user + "@" : "") + authority() + "/" + database
                + (fingerprint == null ? "" : "?fingerprint=" + fingerprint);
    }

    /**
     * Reads a URL, refusing before any connection opens a URL with another scheme, a fragment, a second path segment, a
     * second {@code @}, a {@code %} that two hexadecimal digits do not follow, decoded text that is not strict UTF-8,
     * an empty host, a bracketed host that is no IPv6 address, an empty {@code :port} and a port outside 1 to 65535,
     * user information with an empty user name, a query that is anything but one {@code fingerprint} and {@code set.}
     * parameters, a fingerprint named twice or of another form, a fingerprint on a {@code tcp} URL, which has no TLS to
     * check it, and session parameters no server takes.
     *
     * @throws Refused for a URL the grammar does not define, naming the rule it breaks
     */
    public static ConnectionUrl parse(String url) {
        int separator = url.indexOf("://");
        String scheme = separator < 0 ? "" : url.substring(0, separator).toLowerCase(Locale.ROOT);
        if (!scheme.equals("tcp") && !scheme.equals("tcps")) {
            throw new Refused("scheme", "A connection URL's scheme is tcp or tcps, followed by ://.");
        }
        String rest = url.substring(separator + 3);
        if (rest.indexOf('#') >= 0) {
            throw new Refused(
                    "fragment", "A connection URL has no fragment; percent-encode a # in credentials as %23.");
        }
        int question = rest.indexOf('?');
        String query = question < 0 ? null : rest.substring(question + 1);
        if (question >= 0) {
            rest = rest.substring(0, question);
        }
        int slash = rest.indexOf('/');
        String authority = slash < 0 ? rest : rest.substring(0, slash);
        String path = slash < 0 ? "" : rest.substring(slash + 1);
        if (path.indexOf('/') >= 0) {
            throw new Refused(
                    "path", "A connection URL has one database segment; percent-encode a / in a database name as %2F.");
        }
        int at = authority.indexOf('@');
        if (at >= 0 && authority.indexOf('@', at + 1) >= 0) {
            throw new Refused("at", "A connection URL has one @; percent-encode an @ in credentials as %40.");
        }
        String userInfo = at < 0 ? null : authority.substring(0, at);
        String hostPort = at < 0 ? authority : authority.substring(at + 1);
        String host;
        String portText = null;
        if (hostPort.startsWith("[")) {
            int close = hostPort.indexOf(']');
            if (close < 0) {
                throw new Refused("ipv6", "A connection URL's bracketed host has no closing ].");
            }
            host = hostPort.substring(1, close);
            if (!Ipv6.isAddress(host)) {
                throw new Refused(
                        "ipv6", "A connection URL's bracketed host '" + host + "' is no IPv6 address without a zone.");
            }
            String after = hostPort.substring(close + 1);
            if (!after.isEmpty()) {
                if (!after.startsWith(":")) {
                    throw new Refused("host", "A connection URL has text after its bracketed host.");
                }
                portText = after.substring(1);
            }
        } else {
            int colon = hostPort.indexOf(':');
            host = colon < 0 ? hostPort : hostPort.substring(0, colon);
            portText = colon < 0 ? null : hostPort.substring(colon + 1);
            if (host.isEmpty()) {
                throw new Refused("host", "A connection URL names no host.");
            }
            for (int index = 0; index < host.length(); index++) {
                if (HOST_FORBIDDEN.indexOf(host.charAt(index)) >= 0) {
                    throw new Refused(
                            "host", "A connection URL's host '" + host + "' holds a character a host cannot hold.");
                }
            }
        }
        int port = DEFAULT_PORT;
        if (portText != null) {
            if (portText.isEmpty() || portText.length() > 5 || !portText.chars().allMatch(c -> c >= '0' && c <= '9')) {
                throw new Refused(
                        "port", "A connection URL's port is 1 to 5 digits naming 1 to 65535, not '" + portText + "'.");
            }
            port = Integer.parseInt(portText);
            if (port < 1 || port > 65535) {
                throw new Refused(
                        "port", "A connection URL's port is 1 to 5 digits naming 1 to 65535, not '" + portText + "'.");
            }
        }
        String user = "";
        String password = "";
        if (userInfo != null) {
            int colon = userInfo.indexOf(':');
            user = decode(colon < 0 ? userInfo : userInfo.substring(0, colon), "user name");
            if (user.isEmpty()) {
                throw new Refused(
                        "user",
                        "A connection URL's user information names no user; leave it out to give credentials another way.");
            }
            password = colon < 0 ? "" : decode(userInfo.substring(colon + 1), "password");
        }
        String database = decode(path, "database");
        Query named = query == null ? new Query(null, List.of()) : query(query, scheme.equals("tcps"));
        return new ConnectionUrl(
                scheme.equals("tcps"),
                host,
                port,
                user,
                password,
                database,
                userInfo != null,
                userInfo != null && userInfo.indexOf(':') >= 0,
                named.fingerprint(),
                named.sessionParameters());
    }

    private record Query(@Nullable String fingerprint, List<SessionParameter> sessionParameters) {}

    /**
     * What a query, the URL's text after its {@code ?}, names: at most one {@code fingerprint} parameter, on a
     * {@code tcps} URL, whose value percent-decodes to a fingerprint, given as its canonical text, and on either scheme
     * the session parameters whose names follow {@code set.}; every name as written in lower case.
     */
    private static Query query(String query, boolean tls) {
        String value = null;
        List<SessionParameter> given = new ArrayList<>();
        for (String parameter : query.split("&", -1)) {
            int equals = parameter.indexOf('=');
            String name = equals < 0 ? parameter : parameter.substring(0, equals);
            if (name.startsWith(SET)) {
                if (equals < 0) {
                    throw new Refused(
                            "set", "A connection URL's set. parameter has a value; write it as set.<name>=<value>.");
                }
                given.add(new SessionParameter(
                        decode(name.substring(SET.length()), "session parameter's name"),
                        decode(parameter.substring(equals + 1), "session parameter's value"),
                        false));
                continue;
            }
            if (!name.equals("fingerprint")) {
                throw new Refused(
                        "query",
                        "A connection URL's query holds only its fingerprint and set. parameters, named in lower case;"
                                + " percent-encode a ? in credentials as %3F.");
            }
            if (value != null) {
                throw new Refused("duplicate", "A connection URL names its fingerprint once.");
            }
            value = equals < 0 ? "" : parameter.substring(equals + 1);
        }
        List<SessionParameter> sessionParameters;
        try {
            sessionParameters = ConnectRequest.ordered(given);
        } catch (IllegalArgumentException refused) {
            throw new Refused("set", "The URL's session parameters are refused: " + refused.getMessage(), refused);
        }
        if (value == null) {
            return new Query(null, sessionParameters);
        }
        if (!tls) {
            throw new Refused("tls", "A tcp:// URL names a certificate fingerprint, which only a tcps:// URL checks.");
        }
        byte[] fingerprint = Fingerprint.parse(decode(value, "fingerprint"));
        if (fingerprint == null) {
            throw new Refused("fingerprint", "The URL's fingerprint is no fingerprint. " + Fingerprint.MALFORMED);
        }
        return new Query(Fingerprint.text(fingerprint), sessionParameters);
    }

    /** Percent-decodes: {@code %} and two hexadecimal digits are one byte, every other character its own UTF-8. */
    private static String decode(String text, String what) {
        if (text.indexOf('%') < 0) {
            try {
                Text.checkWellFormed(text, "The URL's " + what);
            } catch (IllegalArgumentException refused) {
                throw new Refused("utf8", "The URL's " + what + " is not strict UTF-8.", refused);
            }
            return text;
        }
        ByteArrayOutputStream raw = new ByteArrayOutputStream();
        for (int index = 0; index < text.length(); ) {
            char character = text.charAt(index);
            if (character == '%') {
                if (index + 2 >= text.length()
                        || !isAsciiHex(text.charAt(index + 1))
                        || !isAsciiHex(text.charAt(index + 2))) {
                    throw new Refused(
                            "percent",
                            "The URL's " + what + " has a % that is not followed by two hexadecimal digits.");
                }
                raw.write(
                        Character.digit(text.charAt(index + 1), 16) << 4 | Character.digit(text.charAt(index + 2), 16));
                index += 3;
            } else {
                int codePoint = text.codePointAt(index);
                int width = Character.charCount(codePoint);
                String unit = text.substring(index, index + width);
                try {
                    Text.checkWellFormed(unit, "The URL's " + what);
                } catch (IllegalArgumentException refused) {
                    throw new Refused("utf8", "The URL's " + what + " is not strict UTF-8.", refused);
                }
                raw.writeBytes(unit.getBytes(StandardCharsets.UTF_8));
                index += width;
            }
        }
        byte[] bytes = raw.toByteArray();
        try {
            return Text.decode(bytes, 0, bytes.length, "The URL's " + what);
        } catch (Malformed refused) {
            throw new Refused(
                    "utf8", "The URL's " + what + " percent-encodes bytes that are not strict UTF-8.", refused);
        }
    }

    private static boolean isAsciiHex(char character) {
        return (character >= '0' && character <= '9')
                || (character >= 'a' && character <= 'f')
                || (character >= 'A' && character <= 'F');
    }
}
