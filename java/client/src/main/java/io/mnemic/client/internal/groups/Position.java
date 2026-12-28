// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

import io.mnemic.client.internal.protocol.Address;
import java.util.UUID;
import java.util.regex.Pattern;
import org.jspecify.annotations.Nullable;

/**
 * A position of one database of one server group, which a server whose data has reached it shows every write up to.
 *
 * @param group the group
 * @param value the position, 0 or more
 * @param database the database, whose name's ASCII letters compare without regard to case
 */
public record Position(UUID group, long value, String database) {
    private static final Pattern GROUP = Pattern.compile("[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}");
    private static final Pattern VALUE = Pattern.compile("0|[1-9][0-9]{0,18}");

    /** The position a text names, or {@code null} when it is not of the form a client writes. */
    public static @Nullable Position ofText(String text) {
        int first = text.indexOf(':');
        int second = first < 0 ? -1 : text.indexOf(':', first + 1);
        if (second < 0 || second == text.length() - 1) {
            return null;
        }
        String group = text.substring(0, first);
        String value = text.substring(first + 1, second);
        if (!GROUP.matcher(group).matches() || !VALUE.matcher(value).matches()) {
            return null;
        }
        UUID id = UUID.fromString(group);
        if (id.getMostSignificantBits() == 0 && id.getLeastSignificantBits() == 0) {
            return null;
        }
        try {
            return new Position(id, Long.parseLong(value), text.substring(second + 1));
        } catch (NumberFormatException beyond) {
            return null;
        }
    }

    /** What names that differ only in the case of ASCII letters have in common. */
    public static String key(String database) {
        return Address.asciiLower(database);
    }

    /** The text a program passes on: the group, the position and the database's name, joined by colons. */
    @Override
    public String toString() {
        return group + ":" + value + ":" + database;
    }
}
