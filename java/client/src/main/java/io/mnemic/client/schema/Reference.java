// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.schema;

import java.util.Objects;
import org.jspecify.annotations.Nullable;

/**
 * A foreign key a field declares.
 *
 * @param targetId the target's collection identity, its {@code [Mnemic].[Collections]} row's {@code CollectionId}, or
 *     0 for a pending reference
 * @param pendingTarget the target's name, for a pending reference
 * @param removeAction the remove action: empty for the default, {@code Restrict}, {@code Cascade} or {@code SetNull}
 */
public record Reference(int targetId, @Nullable String pendingTarget, String removeAction) {
    /** Checks the remove action is present. */
    public Reference {
        Objects.requireNonNull(removeAction, "removeAction");
    }
}
