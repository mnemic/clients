<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Otel;

use OpenTelemetry\API\Metrics\ObservableCallbackInterface;

final class RecordingCallback implements ObservableCallbackInterface
{
    public function __construct(
        private readonly RecordingObservable $observable,
        private readonly int $index,
    ) {}

    public function detach(): void
    {
        unset($this->observable->callbacks[$this->index]);
    }
}
