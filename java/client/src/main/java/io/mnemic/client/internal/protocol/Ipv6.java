// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import org.jspecify.annotations.Nullable;

/**
 * The text forms of an IPv6 address, RFC 4291 section 2.2: eight groups of one to four hexadecimal digits, one run of
 * zero groups written {@code ::}, and a trailing dotted IPv4 address in place of the last two groups. A zone
 * ({@code %eth0}) is no part of an address a connection URL holds.
 */
public final class Ipv6 {
    private Ipv6() {}

    /** Whether the text is an IPv6 address without a zone. */
    public static boolean isAddress(String text) {
        if (text.isEmpty() || text.indexOf('%') >= 0) {
            return false;
        }
        int gap = text.indexOf("::");
        if (gap >= 0 && text.indexOf("::", gap + 1) >= 0) {
            return false;
        }
        if (gap < 0) {
            return groups(text, true) == 8;
        }
        String head = text.substring(0, gap);
        String tail = text.substring(gap + 2);
        int before = head.isEmpty() ? 0 : groups(head, false);
        int after = tail.isEmpty() ? 0 : groups(tail, true);
        return before >= 0 && after >= 0 && before + after <= 7;
    }

    /** The 16 bytes of an IPv6 address in any of its text forms, or {@code null} when the text is none. */
    public static byte @Nullable [] bytes(String text) {
        if (!isAddress(text)) {
            return null;
        }
        byte[] bytes = new byte[16];
        int gap = text.indexOf("::");
        String head = gap < 0 ? text : text.substring(0, gap);
        String tail = gap < 0 ? "" : text.substring(gap + 2);
        write(head, bytes, 0);
        write(tail, bytes, 16 - 2 * Math.max(0, tail.isEmpty() ? 0 : groups(tail, true)));
        return bytes;
    }

    private static void write(String run, byte[] bytes, int position) {
        if (run.isEmpty()) {
            return;
        }
        int at = position;
        for (String part : run.split(":", -1)) {
            if (part.indexOf('.') >= 0) {
                for (String octet : part.split("\\.", -1)) {
                    bytes[at++] = (byte) Integer.parseInt(octet);
                }
            } else {
                int group = Integer.parseInt(part, 16);
                bytes[at++] = (byte) (group >> 8);
                bytes[at++] = (byte) group;
            }
        }
    }

    /** The groups a run of {@code :}-separated groups counts, or -1 when it is no such run. */
    private static int groups(String run, boolean mayEndInIpv4) {
        String[] parts = run.split(":", -1);
        int count = 0;
        for (int index = 0; index < parts.length; index++) {
            String part = parts[index];
            if (mayEndInIpv4 && index == parts.length - 1 && part.indexOf('.') >= 0) {
                if (!isIpv4(part)) {
                    return -1;
                }
                count += 2;
                continue;
            }
            if (part.isEmpty() || part.length() > 4) {
                return -1;
            }
            for (int at = 0; at < part.length(); at++) {
                char digit = part.charAt(at);
                boolean hex = (digit >= '0' && digit <= '9')
                        || (digit >= 'a' && digit <= 'f')
                        || (digit >= 'A' && digit <= 'F');
                if (!hex) {
                    return -1;
                }
            }
            count++;
        }
        return count;
    }

    private static boolean isIpv4(String text) {
        String[] octets = text.split("\\.", -1);
        if (octets.length != 4) {
            return false;
        }
        for (String octet : octets) {
            if (octet.isEmpty() || octet.length() > 3 || (octet.length() > 1 && octet.charAt(0) == '0')) {
                return false;
            }
            for (int at = 0; at < octet.length(); at++) {
                if (octet.charAt(at) < '0' || octet.charAt(at) > '9') {
                    return false;
                }
            }
            if (Integer.parseInt(octet) > 255) {
                return false;
            }
        }
        return true;
    }
}
