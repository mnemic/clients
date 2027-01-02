// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import java.util.HexFormat;

/**
 * Where a server is reached: a host name, an IPv4 address or an IPv6 address without its brackets, as it was written, and
 * a port.
 *
 * @param host the host, whose {@code :} makes it an IPv6 address
 * @param port the port, 1 to 65535
 */
public record Address(String host, int port) {
    /** What a host name never holds beside control characters and white space. */
    private static final String FORBIDDEN = ",/?#@[]%:";

    /** Whether the host is an IPv6 address, which a URL writes in brackets. */
    public boolean ipv6() {
        return host.indexOf(':') >= 0;
    }

    /** The host and the port as a URL writes them. */
    public String text() {
        return (ipv6() ? "[" + host + "]" : host) + ":" + port;
    }

    /**
     * What two addresses of one server have in common: the same port, and hosts that are equal without regard to ASCII
     * case or that are one IPv6 address in two forms.
     */
    public String key() {
        byte[] bytes = Ipv6.bytes(host);
        return (bytes == null ? asciiLower(host) : HexFormat.of().formatHex(bytes)) + ":" + port;
    }

    /** Whether both name the same port of the same host. */
    public boolean same(Address other) {
        return equals(other) || key().equals(other.key());
    }

    /** Whether a URL can hold the text as a host: an IPv6 address without a zone, or a name or IPv4 address. */
    static boolean isHost(String text) {
        if (text.indexOf(':') >= 0) {
            return Ipv6.isAddress(text);
        }
        return !text.isEmpty()
                && text.codePoints()
                        .noneMatch(c -> FORBIDDEN.indexOf(c) >= 0 || Character.isISOControl(c) || Text.isWhiteSpace(c));
    }

    /** The text with its ASCII letters in lower case and every other character as it is. */
    public static String asciiLower(String text) {
        StringBuilder lower = new StringBuilder(text);
        for (int index = 0; index < lower.length(); index++) {
            char character = lower.charAt(index);
            if (character >= 'A' && character <= 'Z') {
                lower.setCharAt(index, (char) (character + ('a' - 'A')));
            }
        }
        return lower.toString();
    }

    @Override
    public String toString() {
        return text();
    }
}
