// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.transport;

import io.mnemic.client.Reads;
import io.mnemic.client.SessionParameter;
import io.mnemic.client.internal.protocol.Address;
import io.mnemic.client.internal.protocol.ConnectRequest;
import io.mnemic.client.internal.protocol.Ipv6;
import io.mnemic.client.internal.protocol.Malformed;
import io.mnemic.client.internal.protocol.Text;
import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Collection;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import org.jspecify.annotations.Nullable;

/**
 * A connection URL read by the grammar every client shares, the connection page's {@code URLs} section:
 * {@code scheme://[user[:password]@]host[:port][,host[:port]...][/[database]][?name=value&...]}, where the
 * scheme is {@code tcp} or {@code tcps} in any case, the user name, the password, the database and the fingerprint are
 * percent-decoded to strict UTF-8, the host is a name, an IPv4 address or an IPv6 address in brackets without a zone,
 * the port is 5150 when the URL names none, and the query holds, on a {@code tcps} URL alone, one {@code fingerprint}
 * parameter, the server certificate's {@link Fingerprint} read by its one grammar, several of them with several addresses,
 * and on either scheme {@code reads}, {@code staleness}, {@code direct} and {@code group}, which say how a client works with
 * several servers, and {@code set.} parameters, such as {@code set.slow_query_threshold=250ms}, each a session parameter
 * the session starts with. No refusal quotes the URL: a character of a password that was not percent-encoded moves the
 * rest of it into another part.
 *
 * @param tls whether the scheme is {@code tcps}
 * @param host the host name or address, without the brackets of an IPv6 literal, of the first address
 * @param port the port of the first address
 * @param addresses every address of the URL in its order, the first one's host and port among them
 * @param user the decoded user name, empty when the URL carries no user information
 * @param password the decoded password, empty when the URL carries none
 * @param database the decoded database, empty for a server-level connection
 * @param hasUserInfo whether the URL carries user information
 * @param hasPassword whether its user information holds a {@code :} and a password after it, which may be empty
 * @param fingerprint the canonical text of the URL's certificate fingerprint, its 64 hexadecimal digits in upper case,
 *     or {@code null} when it names none
 * @param fingerprints the canonical text of every fingerprint of the URL in its order, the first one among them
 * @param reads which server a declared read goes to, or {@code null} when the URL does not say
 * @param staleness how old the data of a declared read may be, or {@code null}
 * @param direct whether the client stays on the one address, or {@code null}
 * @param group the only server group the client accepts, or {@code null}
 * @param sessionParameters the session parameters its {@code set.} parameters give, each required, in the order a
 *     Connect gives them
 */
public record ConnectionUrl(
        boolean tls,
        String host,
        int port,
        List<Address> addresses,
        String user,
        String password,
        String database,
        boolean hasUserInfo,
        boolean hasPassword,
        @Nullable String fingerprint,
        List<String> fingerprints,
        @Nullable Reads reads,
        @Nullable Duration staleness,
        @Nullable Boolean direct,
        @Nullable UUID group,
        List<SessionParameter> sessionParameters) {
    /** The port a URL without one names. */
    public static final int DEFAULT_PORT = 5150;

    /** The most addresses a URL names, and the most fingerprints. */
    public static final int MAX_ADDRESSES = 64;

    /** The longest age of the data of a declared read. */
    public static final Duration MAX_STALENESS = Duration.ofHours(1);

    private static final String HOST_FORBIDDEN = ":,/@[]%";
    private static final Pattern STALENESS = Pattern.compile("([0-9]{1,9})(ms|s|m|h)");
    private static final Pattern GUID = Pattern.compile("[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}");
    private static final Set<String> PARAMETERS = Set.of("fingerprint", "reads", "staleness", "direct", "group");

    /** What the name of a query's session parameter begins with. */
    private static final String SET = "set.";

    /**
     * A URL the grammar refuses, with the one rule it breaks, named as the kit's {@code urls.json} names it:
     * {@code scheme}, {@code query}, {@code fragment}, {@code path}, {@code at}, {@code user}, {@code percent},
     * {@code utf8}, {@code host}, {@code ipv6}, {@code port}, {@code address}, {@code fingerprint}, {@code reads},
     * {@code staleness}, {@code direct}, {@code group}, {@code duplicate}, {@code tls} or {@code set}.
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

    /** The first address. */
    public Address address() {
        return addresses.getFirst();
    }

    /** The host and port of the first address as a URL writes them. */
    public String authority() {
        return address().text();
    }

    /** The URL of one server: this one's scheme, credentials, database and session parameters at another address. */
    public ConnectionUrl at(Address address) {
        return new ConnectionUrl(
                tls,
                address.host(),
                address.port(),
                List.of(address),
                user,
                password,
                database,
                hasUserInfo,
                hasPassword,
                fingerprint,
                fingerprints,
                reads,
                staleness,
                direct,
                group,
                sessionParameters);
    }

    /** The URL of a server-level connection to one server, which names no database and gives no session parameters. */
    public ConnectionUrl serverLevelAt(Address address) {
        return new ConnectionUrl(
                tls,
                address.host(),
                address.port(),
                List.of(address),
                user,
                password,
                "",
                hasUserInfo,
                hasPassword,
                fingerprint,
                fingerprints,
                null,
                null,
                null,
                null,
                List.of());
    }

    /** The addresses, the user and the database; never the password, nor a session parameter's value. */
    @Override
    public String toString() {
        return (tls ? "tcps://" : "tcp://") + (hasUserInfo ? user + "@" : "")
                + String.join(",", addresses.stream().map(Address::text).toList()) + "/" + database
                + (fingerprints.isEmpty() ? "" : "?fingerprint=" + String.join(",", fingerprints));
    }

    /**
     * Reads a URL, refusing before any connection opens a URL with another scheme, a fragment, a second path segment, a
     * second {@code @}, a {@code %} that two hexadecimal digits do not follow, decoded text that is not strict UTF-8,
     * an empty host, a bracketed host that is no IPv6 address, an empty {@code :port} and a port outside 1 to 65535,
     * more than 64 addresses or one twice, user information with an empty user name, a query that names another
     * parameter or one but a {@code set.} twice, a value a parameter does not have, a fingerprint on a {@code tcp} URL,
     * which has no TLS to check it, and session parameters no server takes.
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
        List<Address> addresses = addresses(hostPort);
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
        Query named = query == null
                ? new Query(List.of(), null, null, null, null, List.of())
                : query(query, scheme.equals("tcps"), addresses.size());
        return new ConnectionUrl(
                scheme.equals("tcps"),
                addresses.getFirst().host(),
                addresses.getFirst().port(),
                addresses,
                user,
                password,
                database,
                userInfo != null,
                userInfo != null && userInfo.indexOf(':') >= 0,
                named.fingerprints().isEmpty() ? null : named.fingerprints().getFirst(),
                named.fingerprints(),
                named.reads(),
                named.staleness(),
                named.direct(),
                named.group(),
                named.sessionParameters());
    }

    /** The addresses between the user information and the path, separated by commas, none of them given twice. */
    private static List<Address> addresses(String text) {
        return addresses(List.of(text.split(",", -1)));
    }

    /**
     * Reads addresses as a URL writes them, 1 to 64 of them and none twice.
     *
     * @throws Refused for text that is no address, for one given twice, and for none or more than 64
     */
    public static List<Address> addresses(Collection<String> parts) {
        if (parts.isEmpty()) {
            throw new Refused("address", "Name at least one address.");
        }
        if (parts.size() > MAX_ADDRESSES) {
            throw new Refused(
                    "address",
                    "A connection URL names " + parts.size() + " addresses, more than " + MAX_ADDRESSES + ".");
        }
        List<Address> addresses = new ArrayList<>(parts.size());
        Set<String> given = new HashSet<>();
        for (String part : parts) {
            Address address = address(part);
            if (!given.add(address.key())) {
                throw new Refused(
                        "address",
                        "A connection URL names one address twice: number " + (addresses.size() + 1)
                                + " is one before it.");
            }
            addresses.add(address);
        }
        return List.copyOf(addresses);
    }

    /** One address, {@code host[:port]}. */
    private static Address address(String text) {
        String host;
        String portText;
        if (text.startsWith("[")) {
            int close = text.indexOf(']');
            if (close < 0) {
                throw new Refused("ipv6", "A connection URL's bracketed host has no closing ].");
            }
            host = text.substring(1, close);
            if (!Ipv6.isAddress(host)) {
                throw new Refused("ipv6", "A connection URL's bracketed host is no IPv6 address without a zone.");
            }
            String after = text.substring(close + 1);
            if (!after.isEmpty() && !after.startsWith(":")) {
                throw new Refused("host", "A connection URL has text after its bracketed host.");
            }
            portText = after.isEmpty() ? null : after.substring(1);
        } else {
            int colon = text.indexOf(':');
            host = colon < 0 ? text : text.substring(0, colon);
            portText = colon < 0 ? null : text.substring(colon + 1);
            if (host.isEmpty()) {
                throw new Refused("host", "A connection URL names no host.");
            }
            if (host.chars().anyMatch(character -> HOST_FORBIDDEN.indexOf(character) >= 0)) {
                throw new Refused("host", "A connection URL's host holds a character a host cannot hold.");
            }
        }
        if (portText == null) {
            return new Address(host, DEFAULT_PORT);
        }
        boolean digits = !portText.isEmpty()
                && portText.length() <= 5
                && portText.chars().allMatch(c -> c >= '0' && c <= '9');
        int port = digits ? Integer.parseInt(portText) : 0;
        if (port < 1 || port > 65535) {
            throw new Refused(
                    "port",
                    "A connection URL's port is 1 to 5 digits naming 1 to 65535; percent-encode a : / ? # or @ in"
                            + " credentials.");
        }
        return new Address(host, port);
    }

    private record Query(
            List<String> fingerprints,
            @Nullable Reads reads,
            @Nullable Duration staleness,
            @Nullable Boolean direct,
            @Nullable UUID group,
            List<SessionParameter> sessionParameters) {}

    /**
     * What a query, the URL's text after its {@code ?}, names: each parameter but a {@code set.} at most once, every name
     * as written in lower case. A fingerprint is percent-decoded, and so are a session parameter's name and value; the
     * other values are read as they are written.
     */
    private static Query query(String query, boolean tls, int addresses) {
        Map<String, String> values = new HashMap<>();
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
            if (!PARAMETERS.contains(name)) {
                throw new Refused(
                        "query",
                        "A connection URL's query holds only fingerprint, reads, staleness, direct, group and set."
                                + " parameters, named in lower case; percent-encode a ? in credentials as %3F.");
            }
            if (values.put(name, equals < 0 ? "" : parameter.substring(equals + 1)) != null) {
                throw new Refused("duplicate", "A connection URL names its " + name + " once.");
            }
        }
        List<SessionParameter> sessionParameters;
        try {
            sessionParameters = ConnectRequest.ordered(given);
        } catch (IllegalArgumentException refused) {
            throw new Refused("set", "The URL's session parameters are refused: " + refused.getMessage(), refused);
        }
        String fingerprint = values.get("fingerprint");
        if (fingerprint != null && !tls) {
            throw new Refused("tls", "A tcp:// URL names a certificate fingerprint, which only a tcps:// URL checks.");
        }
        return new Query(
                fingerprint == null ? List.of() : fingerprints(decode(fingerprint, "fingerprint"), addresses),
                reads(values.get("reads")),
                staleness(values.get("staleness")),
                direct(values.get("direct"), addresses),
                group(values.get("group")),
                sessionParameters);
    }

    private static List<String> fingerprints(String text, int addresses) {
        String[] parts = text.split(",", -1);
        if (parts.length > (addresses == 1 ? 1 : MAX_ADDRESSES)) {
            throw new Refused(
                    "fingerprint",
                    "A connection URL names one fingerprint for one address, and at most " + MAX_ADDRESSES
                            + " for several.");
        }
        List<String> fingerprints = new ArrayList<>(parts.length);
        for (String part : parts) {
            byte[] fingerprint = Fingerprint.parse(part);
            if (fingerprint == null) {
                throw new Refused("fingerprint", "The URL's fingerprint is no fingerprint. " + Fingerprint.MALFORMED);
            }
            String canonical = Fingerprint.text(fingerprint);
            if (fingerprints.contains(canonical)) {
                throw new Refused("fingerprint", "A connection URL names one fingerprint twice.");
            }
            fingerprints.add(canonical);
        }
        return List.copyOf(fingerprints);
    }

    private static @Nullable Reads reads(@Nullable String text) {
        Reads reads = text == null ? null : Reads.ofText(text);
        if (text != null && reads == null) {
            throw new Refused(
                    "reads",
                    "A connection URL's reads is writable, prefer-writable, read-only, prefer-read-only or nearest.");
        }
        return reads;
    }

    private static @Nullable Duration staleness(@Nullable String text) {
        if (text == null) {
            return null;
        }
        Matcher matcher = STALENESS.matcher(text);
        if (matcher.matches()) {
            long number = Long.parseLong(matcher.group(1));
            Duration staleness = switch (matcher.group(2)) {
                case "ms" -> Duration.ofMillis(number);
                case "s" -> Duration.ofSeconds(number);
                case "m" -> Duration.ofMinutes(number);
                default -> Duration.ofHours(number);
            };
            if (!staleness.isZero() && staleness.compareTo(MAX_STALENESS) <= 0) {
                return staleness;
            }
        }
        throw new Refused("staleness", "A connection URL's staleness is a whole number and ms, s, m or h, 1ms to 1h.");
    }

    private static @Nullable Boolean direct(@Nullable String text, int addresses) {
        if (text == null) {
            return null;
        }
        if (!text.equals("true") && !text.equals("false")) {
            throw new Refused("direct", "A connection URL's direct is true or false.");
        }
        if (text.equals("true") && addresses > 1) {
            throw new Refused(
                    "direct", "A connection URL with direct=true names one address, which the client stays on.");
        }
        return text.equals("true");
    }

    private static @Nullable UUID group(@Nullable String text) {
        if (text == null) {
            return null;
        }
        UUID group = GUID.matcher(text).matches() ? UUID.fromString(text) : null;
        if (group == null || (group.getMostSignificantBits() == 0 && group.getLeastSignificantBits() == 0)) {
            throw new Refused("group", "A connection URL's group is a GUID written 8-4-4-4-12, and not all zero.");
        }
        return group;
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
