// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

/**
 * What a {@link Subscription} delivers: a {@link ChangeNotification} to a change or dependency subscription, or a
 * {@link PluginNotification} to a plugin subscription, as the subscription's kind decides.
 */
public sealed interface Notification permits ChangeNotification, PluginNotification {
    /** The subscription the notification reached, as its {@code SUBSCRIBE} answer named it. */
    String subscriptionId();
}
