// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import org.jspecify.annotations.Nullable;

/** The kind of a subscription, which decides the pushes its identifier carries. */
public enum SubscriptionKind {
    /** {@code SUBSCRIBE TO …}: change notifications without a source. */
    CHANGE(1),
    /** {@code SUBSCRIBE TO DEPENDENCY …}: change notifications with a source. */
    DEPENDENCY(2),
    /** {@code SUBSCRIBE TO PLUGIN … CHANNEL …}: plugin notifications. */
    PLUGIN(3);

    private final int wireByte;

    SubscriptionKind(int wireByte) {
        this.wireByte = wireByte;
    }

    /** The byte an MqlOk names the kind by. */
    public int wireByte() {
        return wireByte;
    }

    /** The kind a wire byte names, or {@code null} for a byte no kind has. */
    public static @Nullable SubscriptionKind ofWireByte(int value) {
        for (SubscriptionKind kind : values()) {
            if (kind.wireByte == value) {
                return kind;
            }
        }
        return null;
    }
}
