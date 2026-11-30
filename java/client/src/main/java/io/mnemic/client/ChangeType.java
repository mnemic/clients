// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import org.jspecify.annotations.Nullable;

/** The kind of change a {@link ChangeNotification} reports, by the name the push frame carries. */
public enum ChangeType {
    /** The document was inserted. */
    INSERT("Insert"),
    /** The document was changed in place. */
    UPDATE("Update"),
    /** The document was deleted. */
    DELETE("Delete"),
    /** A temporal document's validity was ended. */
    TEMPORAL_END("TemporalEnd"),
    /** A temporal document received a new version. */
    INSERT_VERSION("InsertVersion"),
    /** A temporal document's current version changed because a future version took effect. */
    VERSION_ACTIVATED("VersionActivated"),
    /** A temporal document's current version changed because the active version expired. */
    VERSION_EXPIRED("VersionExpired"),
    /** The document was sealed. */
    SEAL("Seal"),
    /** The document was unsealed. */
    UNSEAL("Unseal");

    private final String wireName;

    ChangeType(String wireName) {
        this.wireName = wireName;
    }

    /** The name the push frame carries, such as {@code InsertVersion}. */
    public String wireName() {
        return wireName;
    }

    /** The change type a push frame's name names, or {@code null} for a name no change type has. */
    public static @Nullable ChangeType ofWireName(String name) {
        for (ChangeType type : values()) {
            if (type.wireName.equals(name)) {
                return type;
            }
        }
        return null;
    }
}
