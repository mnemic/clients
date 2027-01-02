<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * An error of the class `Transient`: temporary contention or backpressure; back off and retry.
 */
class TransientException extends ServerException {}
