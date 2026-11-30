<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Otel;

use OpenTelemetry\API\Metrics\ObserverInterface;

final class RecordingObserver implements ObserverInterface
{
    /** @var list<array{float|int, array<array-key, mixed>}> */
    public array $observed = [];

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function observe(float|int $amount, iterable $attributes = []): void
    {
        $this->observed[] = [$amount, \is_array($attributes) ? $attributes : iterator_to_array($attributes)];
    }
}
