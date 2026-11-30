<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Otel;

use OpenTelemetry\API\Metrics\ObservableCallbackInterface;
use OpenTelemetry\API\Metrics\ObservableUpDownCounterInterface;

/**
 * An observable instrument whose callbacks `collect` runs, returning what they observed; a callback detaches by its
 * token.
 */
final class RecordingObservable implements ObservableUpDownCounterInterface
{
    /** @var array<int, callable> */
    public array $callbacks = [];

    public function observe(callable $callback): ObservableCallbackInterface
    {
        $this->callbacks[] = $callback;
        return new RecordingCallback($this, (int) array_key_last($this->callbacks));
    }

    public function isEnabled(): bool
    {
        return true;
    }

    /**
     * @return list<array{float|int, array<array-key, mixed>}>
     */
    public function collect(): array
    {
        $observer = new RecordingObserver();
        foreach ($this->callbacks as $callback) {
            $callback($observer);
        }
        return $observer->observed;
    }
}
