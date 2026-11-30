// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import java.io.Serializable;

/**
 * What a session holds once a request settled, as the session-state byte of every terminal answer reports it.
 *
 * @param bits the byte: {@code 0x01} a transaction, {@code 0x02} a joined transaction, {@code 0x04} a migration,
 *     {@code 0x08} settings, {@code 0x10} subscriptions; at most one of the first three
 */
public record SessionState(int bits) implements Serializable {
    @Serial
    private static final long serialVersionUID = 1L;

    /** A session that holds nothing, as a successful Connect or ResetSession leaves it. */
    public static final SessionState NONE = new SessionState(0);

    private static final int TRANSACTION = 0x01;
    private static final int JOINED_TRANSACTION = 0x02;
    private static final int MIGRATION = 0x04;
    private static final int SETTINGS = 0x08;
    private static final int SUBSCRIPTIONS = 0x10;

    /** Checks that the byte sets only defined bits and at most one of the transaction and migration bits. */
    public SessionState {
        if (!isDefined(bits)) {
            throw new IllegalArgumentException("0x%02x is no session state.".formatted(bits));
        }
    }

    /** Whether a byte is a session state: only defined bits, and at most one of {@code 0x01}, {@code 0x02}, {@code 0x04}. */
    public static boolean isDefined(int bits) {
        if ((bits & ~0x1F) != 0) {
            return false;
        }
        int held = bits & (TRANSACTION | JOINED_TRANSACTION | MIGRATION);
        return (held & (held - 1)) == 0;
    }

    /** The state a byte names. */
    public static SessionState of(int bits) {
        return bits == 0 ? NONE : new SessionState(bits);
    }

    /** Whether the session holds nothing. */
    public boolean isEmpty() {
        return bits == 0;
    }

    /** A transaction the session began, abort-only or not, or one it lost, which refuses statements until ROLLBACK. */
    public boolean holdsTransaction() {
        return (bits & TRANSACTION) != 0;
    }

    /** Another session's transaction this one joined. */
    public boolean holdsJoinedTransaction() {
        return (bits & JOINED_TRANSACTION) != 0;
    }

    /** A migration begun with {@code BEGIN MIGRATION}. */
    public boolean holdsMigration() {
        return (bits & MIGRATION) != 0;
    }

    /** Settings {@code SET} changed from the server's. */
    public boolean holdsSettings() {
        return (bits & SETTINGS) != 0;
    }

    /** One or more subscriptions. */
    public boolean holdsSubscriptions() {
        return (bits & SUBSCRIPTIONS) != 0;
    }
}
