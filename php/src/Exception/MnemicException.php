<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * What every exception the client throws for a database reason implements, so one catch takes them all.
 */
interface MnemicException extends \Throwable {}
