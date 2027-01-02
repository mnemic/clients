// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.util.Objects;

/**
 * A session parameter a session starts with: the value a {@code SET} would give it, which {@code SET} overrides and a
 * reset returns to. It is never a credential: {@code SHOW} reports its value, and a server's refusal quotes it.
 *
 * @param name the parameter's name as {@code SET} writes it, such as {@code slow_query_threshold}, whose case makes no
 *     difference
 * @param value its value, the text between the quotes of a {@code SET}
 * @param optional whether the session starts without the parameter where the database does not have it or refuses its
 *     value, and where the server predates session parameters at connect; one that is not optional fails the connect
 *     there
 */
public record SessionParameter(String name, String value, boolean optional) {
    /** Checks that both texts are there. */
    public SessionParameter {
        Objects.requireNonNull(name, "name");
        Objects.requireNonNull(value, "value");
    }
}
