<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

// The client decodes INT64 into PHP's int, which holds every INT64 only on a 64-bit build, so it refuses to load on any
// other rather than lose values.
if (PHP_INT_SIZE !== 8) {
    throw new RuntimeException('mnemic/client needs a 64-bit build of PHP, whose int holds every INT64.');
}
