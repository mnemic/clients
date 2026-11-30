<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

/**
 * What a subscription receives, as the MqlOk answering its `SUBSCRIBE` names it.
 */
enum SubscriptionKind: int
{
    /** `SUBSCRIBE TO …`: ChangeNotification without a source, and possibly SubscriptionEnded. */
    case Change = 1;
    /** `SUBSCRIBE TO DEPENDENCY …`: ChangeNotification with a source, and possibly SubscriptionEnded. */
    case Dependency = 2;
    /** `SUBSCRIBE TO PLUGIN … CHANNEL …`: PluginNotification, ending only with its session or its `UNSUBSCRIBE`. */
    case Plugin = 3;
}
