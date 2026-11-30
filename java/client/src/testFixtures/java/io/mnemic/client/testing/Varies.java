// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;

/**
 * The places of a kit case or scenario that hold a value a server chooses, as JSON Pointers. Offline, the kit's values
 * are compared exactly. Against a live server, the first place that holds a kit value binds it to the value the server
 * sent, and every later place that holds the same kit value must hold the bound one.
 */
public final class Varies {
    private final Set<String> pointers;
    private final boolean live;
    private final Map<String, Object> bound = new HashMap<>();

    private Varies(Set<String> pointers, boolean live) {
        this.pointers = pointers;
        this.live = live;
    }

    /** Exact comparison everywhere: the kit's values against the bytes the kit wrote. */
    public static Varies offline() {
        return new Varies(Set.of(), false);
    }

    /** Binding at the listed places, against a live server. */
    public static Varies live(List<?> pointers) {
        return new Varies(Set.copyOf(pointers.stream().map(String.class::cast).toList()), true);
    }

    /** Whether a place holds a value a server chooses, and the comparison is live. */
    public boolean varies(String pointer) {
        return live && pointers.contains(pointer);
    }

    /**
     * Compares a value at a place: exactly, or, at a varying place, by binding the kit's value to the server's.
     *
     * @return whether the place holds what it should
     */
    public boolean same(String pointer, Object expected, Object actual) {
        if (!varies(pointer)) {
            return Objects.equals(expected, actual);
        }
        String key = String.valueOf(expected);
        Object previous = bound.putIfAbsent(key, actual);
        return previous == null || previous.equals(actual);
    }
}
