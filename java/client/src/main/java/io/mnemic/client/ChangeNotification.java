// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.time.OffsetDateTime;
import java.util.Objects;
import java.util.Optional;
import org.jspecify.annotations.Nullable;

/**
 * One committed change to a document a change or dependency subscription watches: the document's identity, the kind of
 * change and when it happened, never the document's contents, which an application reads when it needs them.
 *
 * @param subscriptionId the subscription the change reached
 * @param collection the changed document's collection, as {@code [Namespace].[Collection]}
 * @param keyType the type of the document's primary key
 * @param key the document's primary key, as its type decodes
 * @param changeType the kind of change; for a dependency subscription, the change of the referenced document
 * @param committedAt the instant of the commit, or of the temporal boundary that caused the change, at offset 0
 * @param sourceCollection for a dependency subscription, the collection of the referenced document whose change reached
 *     this one
 * @param sourceKeyType for a dependency subscription, the type of the referenced document's key
 * @param sourceKey for a dependency subscription, the referenced document's key
 */
public record ChangeNotification(
        String subscriptionId,
        String collection,
        MqlType keyType,
        Object key,
        ChangeType changeType,
        OffsetDateTime committedAt,
        @Nullable String sourceCollection,
        @Nullable MqlType sourceKeyType,
        @Nullable Object sourceKey)
        implements Notification {
    /** Checks the identity is present. */
    public ChangeNotification {
        Objects.requireNonNull(subscriptionId, "subscriptionId");
        Objects.requireNonNull(collection, "collection");
        Objects.requireNonNull(key, "key");
        Objects.requireNonNull(changeType, "changeType");
    }

    /** Whether the notification is a dependency subscription's, naming the referenced document whose change reached it. */
    public boolean isDependency() {
        return sourceCollection != null;
    }

    /** The referenced document's collection, for a dependency subscription. */
    public Optional<String> source() {
        return Optional.ofNullable(sourceCollection);
    }
}
