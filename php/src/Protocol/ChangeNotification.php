<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Bytes;
use Mnemic\DateTime;
use Mnemic\MqlType;
use Mnemic\Protocol\Event\Push;
use Mnemic\Protocol\Internal\FrameFields;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\Uuid;

/**
 * A committed change to a document a change or dependency subscription watches: its collection and key, never its
 * contents, the kind of change and when it happened, and for a dependency subscription the document whose change
 * reached it.
 */
final readonly class ChangeNotification implements Push
{
    public function __construct(
        public string $subscriptionId,
        /** The changed document's collection, in its `[Namespace].[Collection]` form. */
        public string $collection,
        /** The changed document's primary key. */
        public int|string|Uuid|Bytes $key,
        public MqlType $keyType,
        public ChangeType $changeType,
        /** The instant of the commit, or of the temporal boundary that caused the change, at offset 0. */
        public DateTime $timestamp,
        public ?string $sourceCollection,
        public int|string|Uuid|Bytes|null $sourceKey,
        public ?MqlType $sourceKeyType,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'A ChangeNotification');
        $subscriptionId = FrameFields::subscriptionId($reader);
        $collection = $reader->textU16('the collection');
        [$key, $keyType] = FrameFields::key($reader);
        $name = $reader->textU16('the change type');
        $changeType = ChangeType::tryFrom($name) ?? throw $reader->malformed(\sprintf('"%s" is no change type.', $name));
        $ticks = $reader->i64('the timestamp');
        if (!DateTime::isValid($ticks, 0)) {
            throw $reader->malformed(\sprintf('the timestamp %d is outside the DATETIME range.', $ticks));
        }
        $sourceCollection = null;
        $sourceKey = null;
        $sourceKeyType = null;
        if ($reader->marker('the source marker')) {
            $sourceCollection = $reader->textU16('the source collection');
            [$sourceKey, $sourceKeyType] = FrameFields::key($reader);
        }
        $reader->finish();
        return new self(
            $subscriptionId,
            $collection,
            $key,
            $keyType,
            $changeType,
            new DateTime($ticks),
            $sourceCollection,
            $sourceKey,
            $sourceKeyType,
        );
    }
}
