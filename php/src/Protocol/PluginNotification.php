<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Protocol\Event\Push;
use Mnemic\Protocol\Internal\FrameFields;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\Uuid;

/**
 * An event a plugin emitted on a channel a plugin subscription watches; the payload's meaning belongs to the plugin.
 */
final readonly class PluginNotification implements Push
{
    public function __construct(
        public string $subscriptionId,
        public Uuid $pluginId,
        public string $channel,
        /** The event's bytes, unchanged. */
        public string $payload,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'A PluginNotification');
        $subscriptionId = FrameFields::subscriptionId($reader);
        $pluginId = $reader->guid('the plugin identity');
        $channel = $reader->textU16('the channel');
        $payload = $reader->bytesI32('the payload');
        $reader->finish();
        return new self($subscriptionId, $pluginId, $channel, $payload);
    }
}
