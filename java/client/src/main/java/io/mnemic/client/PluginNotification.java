// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.util.Arrays;
import java.util.HexFormat;
import java.util.Objects;
import java.util.UUID;

/**
 * An event a plugin emitted on a channel a plugin subscription watches.
 *
 * @param subscriptionId the subscription the event reached
 * @param pluginId the emitting plugin's identity, as {@code LIST PLUGINS} lists it
 * @param channel the channel, as the subscription named it
 * @param payload the event's bytes, whose meaning belongs to the plugin
 */
@SuppressWarnings("ArrayRecordComponent") // The accessor copies the payload, and equals and hashCode compare it.
public record PluginNotification(String subscriptionId, UUID pluginId, String channel, byte[] payload)
        implements Notification {
    /** Copies the payload. */
    public PluginNotification {
        Objects.requireNonNull(subscriptionId, "subscriptionId");
        Objects.requireNonNull(pluginId, "pluginId");
        Objects.requireNonNull(channel, "channel");
        payload = payload.clone();
    }

    /** A copy of the event's bytes. */
    @Override
    public byte[] payload() {
        return payload.clone();
    }

    @Override
    public boolean equals(Object other) {
        return other instanceof PluginNotification that
                && subscriptionId.equals(that.subscriptionId)
                && pluginId.equals(that.pluginId)
                && channel.equals(that.channel)
                && Arrays.equals(payload, that.payload);
    }

    @Override
    public int hashCode() {
        return Objects.hash(subscriptionId, pluginId, channel, Arrays.hashCode(payload));
    }

    @Override
    public String toString() {
        return "PluginNotification[" + subscriptionId + ", " + pluginId + ", " + channel + ", 0x"
                + HexFormat.of().formatHex(payload) + "]";
    }
}
